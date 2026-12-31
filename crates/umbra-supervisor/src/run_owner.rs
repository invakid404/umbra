//! Worker-only custody of namespace finalization.
use std::mem::ManuallyDrop;
use std::time::Instant;
use umbra_core::provider::REAP_GRACE;
use umbra_core::{CustodyFinishProof, ErrorKind, FinishRunReceipt, Result, RunId, UmbraError};
use umbra_isolation::managed::{fail_stop::WorkerBoundary, worker::SharedWorkerCleanup};
use umbra_overlay::NamespaceSession;

/// Keeps namespace destructors behind durable managed completion.
/// Abandonment ends the registered worker; its parents retain process custody.
/// A routed worker first makes one bounded attempt to stop and collect its idle
/// storage and journal providers.
pub struct RunOwner {
    generation: uuid::Uuid,
    run: umbra_core::managed::RunIdentity,
    namespace: Option<ManuallyDrop<Box<dyn NamespaceSession>>>,
    boundary: Option<WorkerBoundary>,
    cleanup: SharedWorkerCleanup,
    finish: crate::managed_finish::FinishArbitration,
    failure_reporter: Option<crate::managed_observer::Completion>,
    /// Whether this run's files are reachable only through its providers.
    routed: bool,
}

impl RunOwner {
    pub(crate) fn wait_for_construction(&self) -> Result<()> {
        self.cleanup.wait_for_construction()
    }

    /// Persist custody through the authoritative namespace and adopt the
    /// registered worker's runtime only after durable GO. From the first
    /// persistence attempt, no failure may unwind namespace destructors.
    pub fn arm_worker(
        run: RunId,
        namespace: Box<dyn NamespaceSession>,
        routed: bool,
        startup: &mut umbra_isolation::managed::worker_startup::WorkerStartup,
    ) -> Result<(Self, umbra_core::provider::Client, SharedWorkerCleanup)> {
        use umbra_core::managed::Role;
        use umbra_isolation::managed::{boot_nanos, process::identity};
        let local = identity(std::process::id(), Role::Worker)
            .map_err(|e| UmbraError::new(ErrorKind::InvalidState, "managed.arm", e.to_string()))?;
        if startup.entry.role != Role::Worker
            || !startup.entry.inventory().is_some_and(|inventory| {
                inventory
                    .members
                    .iter()
                    .any(|member| member.participant == local)
            })
            || startup.client.is_none()
        {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "managed.arm",
                "namespace arming outside registered worker",
            ));
        }
        let mut namespace = ManuallyDrop::new(namespace);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut generation = None;
            loop {
                let ready = startup.arm_and_accept_go(|record, deadline| {
                    if record.run_id != run || boot_nanos()? >= deadline {
                        return Err(std::io::Error::other(
                            "namespace custody identity or deadline mismatch",
                        ));
                    }
                    generation = Some(record.generation);
                    let sequence = namespace
                        .arm_custody(record)
                        .map_err(std::io::Error::other)?;
                    if cfg!(feature = "probe-managed-arm-reply-loss") {
                        eprintln!("order: Armed response lost");
                        Err(std::io::Error::other("injected lost Armed response"))
                    } else {
                        Ok(sequence)
                    }
                })?;
                if ready {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let generation =
                generation.ok_or_else(|| std::io::Error::other("namespace was not armed here"))?;
            let (client, cleanup, boundary) = startup.take_runtime()?;
            if !boundary.validates(&cleanup) {
                return Err(std::io::Error::other("worker cleanup identity mismatch"));
            }
            let finish = crate::managed_finish::FinishArbitration::new(run, generation)
                .map_err(std::io::Error::other)?;
            Ok::<_, std::io::Error>((generation, client, cleanup, boundary, finish))
        }));
        let (generation, client, cleanup, boundary, finish) = match result {
            Ok(Ok(value)) => value,
            Ok(Err(_)) | Err(_) => {
                // No cleanup ticket exists yet, so only the grace bounds this.
                stop_providers(&mut namespace, routed, Instant::now() + REAP_GRACE);
                let _ = startup.entry.fail_stop_worker_startup();
                std::process::abort();
            }
        };
        let owner = Self {
            generation,
            run: boundary.run_identity(),
            namespace: Some(namespace),
            boundary: Some(boundary),
            cleanup: cleanup.clone(),
            finish,
            failure_reporter: None,
            routed,
        };
        #[cfg(feature = "probe-managed-owner-drop")]
        {
            let marker = std::env::var_os("UMBRA_FIX299_OWNER_DROP_RETURNED").ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    "managed.owner",
                    "missing drop probe marker",
                )
            })?;
            let marker = std::path::PathBuf::from(marker);
            std::fs::write(marker.with_extension("entered"), b"owner armed after GO").map_err(
                |error| UmbraError::new(ErrorKind::Io, "managed.owner", error.to_string()),
            )?;
            drop(owner);
            std::fs::write(marker, b"owner destructor returned").map_err(|error| {
                UmbraError::new(ErrorKind::Io, "managed.owner", error.to_string())
            })?;
            drop(client);
            drop(cleanup);
            Err(UmbraError::new(
                ErrorKind::InvalidState,
                "managed.owner",
                "abandoned owner destructor returned",
            ))
        }
        #[cfg(not(feature = "probe-managed-owner-drop"))]
        {
            Ok((owner, client, cleanup))
        }
    }

    /// Install one best-effort final error exchange without releasing custody.
    pub fn set_failure_reporter(&mut self, reporter: crate::managed_observer::Completion) {
        self.failure_reporter = Some(reporter);
    }

    /// Notify cleanup before delivering the original failure under its cutoff.
    /// Reporter errors and unwinds cannot permit namespace destruction.
    pub fn report_failure(&mut self, failure: &UmbraError) {
        use umbra_platform::provider::ManagedCleanup;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.cleanup.failed(failure);
            if let Some(report) = self.failure_reporter.take() {
                if let Err(lost) = report(Err(failure.clone())) {
                    // The worker leaves next, so nothing else can name this loss.
                    eprintln!(
                        "umbra: final failure report not delivered: {lost}; it was: {failure}"
                    );
                }
            }
        }));
        if let Err(payload) = result {
            std::mem::forget(payload);
        }
    }

    /// Borrow namespace operations while the run owner retains finalization.
    pub fn namespace(&mut self) -> &mut (dyn NamespaceSession + 'static) {
        let namespace: &mut Box<dyn NamespaceSession> =
            self.namespace.as_mut().expect("active run owner");
        namespace.as_mut()
    }

    /// Borrow namespace state without transferring destructor ownership.
    pub fn namespace_ref(&self) -> &(dyn NamespaceSession + 'static) {
        self.namespace.as_ref().expect("active run owner").as_ref()
    }

    /// Release namespace destruction only after the matching durable receipt.
    pub fn finish_terminal(
        &mut self,
        terminal: &umbra_platform::shutdown::ManagedTerminal,
        root_result: i32,
    ) -> Result<FinishRunReceipt> {
        use sha2::{Digest, Sha256};
        if terminal.run() != self.run {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "managed.finish",
                "collection belongs to another run",
            ));
        }
        let mut digest = Sha256::new();
        digest.update(b"umbra-managed-finish-v1");
        digest.update(self.generation.as_bytes());
        digest.update(root_result.to_le_bytes());
        digest.update(terminal.encode()?);
        self.finish(&CustodyFinishProof {
            generation: self.generation,
            certificate: digest.finalize().into(),
            ledger_final: true,
            provider_collected: true,
            creators_terminal: true,
            cleanup_confirmed: true,
            root_result,
        })
    }

    /// Release namespace destruction only after the matching durable receipt.
    fn finish(&mut self, proof: &CustodyFinishProof) -> Result<FinishRunReceipt> {
        let stage = |name| {
            umbra_isolation::managed::executable::startup_observation(
                name,
                Some(umbra_core::managed::Role::Worker),
            );
        };
        stage("writer-finish-begin");
        let namespace: &mut Box<dyn NamespaceSession> =
            self.namespace.as_mut().ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    "managed.owner",
                    "already completed",
                )
            })?;
        let receipt = self.finish.finish(namespace.as_mut(), proof)?;
        stage("writer-finish-durable");
        self.boundary.take();
        drop(ManuallyDrop::into_inner(self.namespace.take().unwrap()));
        stage("namespace-destroyed");
        Ok(receipt)
    }
}

/// The immediate exits skip the provider clients' own stop-and-wait, and a
/// provider still finishing would then outlive this worker. In a routed run, make
/// one attempt to stop and collect the idle ones, under one ceiling for both,
/// while the namespace stays undestroyed. Other modes make no call.
fn stop_providers(namespace: &mut Box<dyn NamespaceSession>, routed: bool, ceiling: Instant) {
    if !routed {
        return;
    }
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        namespace.stop_providers(ceiling);
    })) {
        std::mem::forget(payload);
    }
}

/// The grace, never past the guardian's cutoff for this worker. An unknown
/// cutoff allows no waiting at all.
fn stop_ceiling(now: Instant, cutoff: Option<Instant>) -> Instant {
    cutoff.map_or(now, |cutoff| cutoff.min(now + REAP_GRACE))
}

impl Drop for RunOwner {
    fn drop(&mut self) {
        if let Some(boundary) = self.boundary.take() {
            let failure = UmbraError::new(
                ErrorKind::InvalidState,
                "managed.owner",
                "managed run abandoned before durable completion",
            );
            self.report_failure(&failure);
            if let Some(namespace) = self.namespace.as_mut() {
                let ceiling = stop_ceiling(Instant::now(), self.cleanup.worker_cutoff());
                stop_providers(namespace, self.routed, ceiling);
            }
            let _ = self.cleanup.fail_stop(boundary, &failure);
            // Returning means the registered-worker invariant was violated.
            // Never fall through to namespace destruction.
            std::process::abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use umbra_core::*;
    use umbra_overlay::NamespaceResolver;

    /// Counts the calls and then panics, which an exit in progress must survive.
    struct Stops(Arc<Mutex<Vec<Instant>>>);
    impl NamespaceResolver for Stops {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            unreachable!()
        }
    }
    impl NamespaceSession for Stops {
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            unreachable!()
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            unreachable!()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            unreachable!()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn finish_run(&mut self, _: &FinishRunRequest) -> Result<FinishRunReceipt> {
            unreachable!()
        }
        fn fail_run(&mut self, _: &FailedRunRequest) -> Result<()> {
            unreachable!()
        }
        fn stop_providers(&mut self, ceiling: Instant) {
            self.0.lock().unwrap().push(ceiling);
            std::panic::resume_unwind(Box::new("stop"));
        }
    }

    #[test]
    fn fix_537_only_a_routed_run_stops_its_providers() {
        let stops = Arc::new(Mutex::new(Vec::new()));
        let mut namespace: Box<dyn NamespaceSession> = Box::new(Stops(stops.clone()));
        let ceiling = Instant::now();
        // Local development and mounted runs both carry `routed == false`.
        stop_providers(&mut namespace, false, ceiling);
        assert_eq!(stops.lock().unwrap().len(), 0);
        stop_providers(&mut namespace, true, ceiling);
        assert_eq!(*stops.lock().unwrap(), [ceiling]);
    }

    #[test]
    fn fix_537_stop_ceiling_never_passes_the_original_cutoff() {
        let now = Instant::now();
        let short = now + Duration::from_millis(5);
        assert_eq!(stop_ceiling(now, None), now, "unknown: no waiting");
        assert_eq!(stop_ceiling(short, Some(now)), now, "exhausted");
        assert_eq!(stop_ceiling(now, Some(short)), short, "short");
        let later = now + Duration::from_secs(60);
        assert_eq!(stop_ceiling(now, Some(later)), now + REAP_GRACE);
    }
}
