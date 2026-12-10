//! Cleanup-owner startup retaining process custody on every failed step.

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ConstructionResult {
    pub run: umbra_core::managed::RunIdentity,
    pub owner_setup: Result<(), String>,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(super) enum RuntimeMessage {
    Construction(ConstructionResult),
    Control(umbra_core::managed::ControlMessage),
}

#[cfg(all(test, feature = "test-managed-construction-failure"))]
mod construction_tests {
    use super::*;
    use std::{os::unix::net::UnixStream, process::Command};

    #[test]
    fn adopted_provider_is_collected_during_failed_startup() {
        rollback_collection(0);
    }

    #[test]
    fn watch_allocation_failure_still_collects_provider() {
        rollback_collection(1);
    }

    #[test]
    fn watch_install_failure_still_collects_provider() {
        rollback_collection(2);
    }

    #[test]
    fn setup_publication_failure_rolls_back_built_service() {
        rollback_collection(3);
    }

    #[test]
    fn setup_publication_after_deadline_rolls_back_built_service() {
        rollback_collection(4);
    }

    fn rollback_collection(watch_failure: u8) {
        let launch = serde_json::from_str(
            r#"{"version":1,"run":{"nonce":"00000000-0000-4000-8000-000000000001","generation":1},"capacity":64,"dispatch":"admission","payload":[]}"#,
        ).unwrap();
        let deadline = super::super::boot_nanos().unwrap() + 2_000_000_000;
        let entry = Entry::root_relay(launch, deadline).unwrap();
        let mut startup = OwnerStartup::new(entry);
        startup.entry.role = Role::CleanupOwner;
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let (cancellation, _peer) = UnixStream::pair().unwrap();
        let participant =
            super::super::process::identity(std::process::id(), Role::CleanupOwner).unwrap();
        startup.owner = Some(
            super::super::owner::Owner::new(
                participant,
                startup.entry.launch.run,
                64,
                child,
                cancellation,
                vec![],
            )
            .map_err(|failure| failure.0)
            .unwrap(),
        );
        startup.phase = 5;
        startup.rollback_watch_failure = if watch_failure >= 3 { 0 } else { watch_failure };
        if watch_failure >= 3 {
            let worker = umbra_core::managed::Participant {
                role: Role::Worker,
                ..participant
            };
            let provider = super::super::process::identity(pid, Role::Provider).unwrap();
            let (socket, peer) = UnixStream::pair().unwrap();
            let service = super::super::owner::Service::new(
                startup.owner.take().unwrap(),
                worker,
                provider,
                Channel::new(socket).unwrap(),
            )
            .map_err(|failure| failure.0)
            .unwrap();
            drop(peer);
            let error = startup
                .publish_service(
                    Ok(service),
                    Ok(if watch_failure == 4 { 0 } else { deadline }),
                )
                .err()
                .unwrap();
            assert!(matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::TimedOut
            ));
            assert!(startup.failed);
            assert!(startup.owner.is_some());
            assert!(startup.control.is_some());
        }
        startup.rollback_deadline = Some(deadline);
        // Model the retained state at the construction hook. No service has polled
        // admission, so no program acquisition can have been granted.
        let result = (|| {
            while !startup.rollback()? {
                startup.wait_for_rollback()?;
            }
            Ok::<_, io::Error>(())
        })();
        let retained_failure = startup.failed;
        // WNOWAIT observes without supplying a parent receipt for the code
        // under test. ECHILD means production already performed the wait.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let observed = unsafe {
            libc::waitid(
                libc::P_PID,
                pid,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        let collected =
            observed == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
        // Keep the failing-first reading safe: collect our fixture even when
        // production rollback refuses it, then assert on the earlier result.
        if let Some(owner) = startup.owner.take() {
            startup.launch.child = Some(owner.into_child());
        }
        if let Some(child) = startup.launch.child.as_mut() {
            if child.try_wait().unwrap().is_none() {
                child.kill().unwrap();
                child.wait().unwrap();
            }
        }
        if watch_failure == 0 || watch_failure >= 3 {
            result.expect("the real owner must collect its adopted provider");
        } else {
            assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EMFILE));
        }
        assert!(collected, "production must perform the actual parent wait");
        assert_eq!(startup.rollback_deadline, Some(deadline));
        assert!(
            retained_failure,
            "collection must not turn failed startup into success"
        );
    }
}
use super::{
    bootstrap::Bootstrap,
    executable::Entry,
    invalid,
    owner::{Handoff, Launch},
    topology::Purpose,
    Channel,
};
use std::io;
use umbra_core::managed::Role;

/// Startup resources remain available for parent-owned rollback after errors.
pub struct OwnerStartup {
    /// Registered cleanup-owner entry and its remaining endpoints.
    pub entry: Entry,
    /// Actual provider child, including unsuccessful handshake launches.
    pub launch: Launch,
    /// Prepared RPC transfer; retained until runtime adoption.
    pub handoff: Option<Handoff>,
    /// Startup watches and the independent provider bootstrap.
    pub bootstrap: Option<Bootstrap>,
    /// Worker control route, later used by the owner service.
    pub control: Option<Channel>,
    /// Provider custody retained if runtime construction fails after adoption.
    pub owner: Option<super::owner::Owner>,
    #[cfg(feature = "test-managed-construction-failure")]
    go_received_at: Option<u64>,
    phase: u8,
    stalled: bool,
    failed: bool,
    rollback_deadline: Option<u64>,
    rollback_watch: Option<super::process::ProcessWatch>,
    #[cfg(all(test, feature = "test-managed-construction-failure"))]
    rollback_watch_failure: u8,
}

impl OwnerStartup {
    /// Wait for the provider's exit while retaining its actual parent handle.
    pub fn wait_for_rollback(&mut self) -> io::Result<()> {
        let deadline = self
            .rollback_deadline
            .ok_or_else(|| invalid("rollback has not started"))?;
        let Some(child) = self.launch.child.as_mut() else {
            return Ok(());
        };
        if child.try_wait()?.is_some() {
            return Ok(());
        }
        let watch = self
            .rollback_watch
            .as_ref()
            .ok_or_else(|| invalid("rollback watch not installed"))?;
        super::readiness::wait_descriptors(
            &mut [libc::pollfd {
                fd: watch.descriptor(),
                events: libc::POLLIN,
                revents: 0,
            }],
            deadline,
        )
    }

    /// Collect a provider before the owner service starts; preserve the actual
    /// Child in Launch on errors or expiry. No admission has been polled here.
    pub fn rollback(&mut self) -> io::Result<bool> {
        self.failed = true;
        if self.phase >= 6 {
            return Err(invalid("startup rollback after service transfer"));
        }
        if self.rollback_deadline.is_none() {
            // Preparation is outside readiness. Allocate rollback once when that
            // phase fails, retaining the existing nine-second collection budget.
            let start = if self.phase >= 3 {
                super::boot_nanos()?
            } else {
                self.entry.readiness_deadline
            };
            self.rollback_deadline = Some(
                start
                    .checked_add(9_000_000_000)
                    .ok_or_else(|| invalid("rollback clock overflow"))?,
            );
        }
        if let Some(owner) = self.owner.take() {
            // Installation does not poll admission. Only Service::poll can do
            // that, after successful construction transfers custody out of here.
            self.launch.child = Some(owner.into_child());
        }
        if self.phase >= 4 {
            self.entry.close_unstarted_owner()?;
        } else {
            self.entry.close_before_go()?;
        }
        self.bootstrap.take();
        self.handoff.take();
        self.control.take();
        let Some(child) = self.launch.child.as_mut() else {
            return Ok(true);
        };
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        let deadline = self.rollback_deadline.unwrap();
        if super::boot_nanos()? >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if self.rollback_watch.is_none() {
            // Install before asking the provider to exit: a process completing
            // exit may no longer expose identity while its wait is not ready yet.
            let watched = (|| {
                #[cfg(all(test, feature = "test-managed-construction-failure"))]
                if self.rollback_watch_failure == 1 {
                    return Err(io::Error::from_raw_os_error(libc::EMFILE));
                }
                let mut watch = super::process::ProcessWatch::new()?;
                #[cfg(all(test, feature = "test-managed-construction-failure"))]
                if self.rollback_watch_failure == 2 {
                    return Err(io::Error::from_raw_os_error(libc::EMFILE));
                }
                let participant = super::process::identity(child.id(), Role::Provider)?;
                watch.install(participant)?;
                Ok(watch)
            })();
            match watched {
                Ok(watch) => self.rollback_watch = Some(watch),
                Err(error) => {
                    if child.try_wait()?.is_some() {
                        return Ok(true);
                    }
                    // Descriptor exhaustion must not prevent the real parent
                    // from stopping and collecting its unstarted provider.
                    if let Err(stop) = child.kill() {
                        if child.try_wait()?.is_none() {
                            return Err(io::Error::other(format!(
                                "rollback watch failed: {error}; provider stop failed: {stop}"
                            )));
                        }
                    }
                    loop {
                        if child.try_wait()?.is_some() {
                            return Err(error);
                        }
                        let now = super::boot_nanos()?;
                        if now >= deadline {
                            return Err(io::Error::other(format!(
                                "rollback watch failed: {error}; provider collection timed out"
                            )));
                        }
                        // No further descriptor allocation; retain the original
                        // absolute rollback cutoff for bounded parent waits.
                        std::thread::sleep(std::time::Duration::from_nanos(
                            (deadline - now).min(1_000_000),
                        ));
                    }
                }
            }
        }
        if let Err(error) = child.kill() {
            // Exit can race the bounded stop. Only the real parent wait, not
            // ESRCH by itself, establishes that the child was collected.
            return if child.try_wait()?.is_some() {
                Ok(true)
            } else {
                Err(error)
            };
        }
        Ok(child.try_wait()?.is_some())
    }

    /// Retain the entry before any provider acquisition.
    pub fn new(entry: Entry) -> Self {
        Self {
            entry,
            launch: Launch::default(),
            handoff: None,
            bootstrap: None,
            control: None,
            owner: None,
            #[cfg(feature = "test-managed-construction-failure")]
            go_received_at: None,
            phase: 0,
            stalled: false,
            failed: false,
            rollback_deadline: None,
            rollback_watch: None,
            #[cfg(all(test, feature = "test-managed-construction-failure"))]
            rollback_watch_failure: 0,
        }
    }

    /// Adopt all runtime routes after GO. On error this object still owns the
    /// provider through either `launch` or `owner`, for bounded rollback.
    /// Publish the setup result under the existing GO cutoff. Failed publication
    /// retains provider custody for startup rollback.
    pub fn take_service(&mut self) -> io::Result<super::owner::Service> {
        if self.failed || self.phase != 5 {
            return Err(invalid("runtime adoption before GO or after failure"));
        }
        let result = self.adopt_service();
        let deadline = self.entry.authorization_deadline();
        self.publish_service(result, deadline)
    }

    fn publish_service(
        &mut self,
        mut result: io::Result<super::owner::Service>,
        deadline: io::Result<u64>,
    ) -> io::Result<super::owner::Service> {
        let notice = ConstructionResult {
            run: self.entry.launch.run,
            owner_setup: result.as_ref().map(|_| ()).map_err(ToString::to_string),
        };
        let publication = (|| {
            let deadline = deadline?;
            let channel = match &mut result {
                Ok(service) => service.construction_channel(),
                Err(_) => self
                    .control
                    .as_mut()
                    .ok_or_else(|| invalid("construction control missing"))?,
            };
            channel.queue(&notice)?;
            while !channel.flush(deadline)? {
                channel.wait_until(deadline)?;
            }
            #[cfg(feature = "test-managed-construction-failure")]
            if let Some(began) = self.go_received_at {
                eprintln!(
                    "order: GO to setup publication {} ns; margin {} ns",
                    super::boot_nanos()?.saturating_sub(began),
                    deadline.saturating_sub(super::boot_nanos()?)
                );
            }
            Ok::<_, io::Error>(())
        })();
        if result.is_err() {
            self.failed = true;
        }
        match result {
            Err(primary) => Err(primary),
            Ok(service) => match publication {
                Ok(()) => Ok(service),
                Err(error) => {
                    let (owner, control) = service.into_construction_parts();
                    self.owner = Some(owner);
                    self.control = Some(control);
                    self.phase = 5;
                    self.failed = true;
                    Err(error)
                }
            },
        }
    }

    fn adopt_service(&mut self) -> io::Result<super::owner::Service> {
        use super::publication::Route;
        let inventory = self
            .entry
            .inventory()
            .ok_or_else(|| invalid("owner runtime inventory missing"))?
            .clone();
        let participant = super::process::identity(std::process::id(), Role::CleanupOwner)?;
        let worker = inventory
            .members
            .iter()
            .find(|m| m.participant.role == Role::Worker)
            .ok_or_else(|| invalid("worker missing from inventory"))?
            .participant;
        let provider = self
            .handoff
            .as_ref()
            .ok_or_else(|| invalid("provider handoff missing"))?
            .provider;
        let mut admission = None;
        let mut cancellation = None;
        let mut routes = Vec::new();
        for endpoint in self.entry.endpoints.drain(..) {
            let peer = inventory
                .members
                .iter()
                .find(|m| m.participant.role == endpoint.peer)
                .ok_or_else(|| invalid("endpoint peer missing from inventory"))?
                .participant;
            let channel = Channel::new(endpoint.stream)?;
            match (endpoint.purpose, endpoint.peer) {
                (Purpose::Admission, Role::Provider) if admission.is_none() => {
                    admission = Some(channel)
                }
                (Purpose::Cancellation, Role::Provider) if cancellation.is_none() => {
                    cancellation = Some(channel)
                }
                (Purpose::Notification, Role::Caller | Role::Relay)
                | (Purpose::GuardianControl, Role::Guardian) => {
                    routes.push(Route::new(peer, channel)?)
                }
                _ => return Err(invalid("unexpected owner runtime endpoint")),
            }
        }
        let admission = admission.ok_or_else(|| invalid("owner admission missing"))?;
        let cancellation = cancellation.ok_or_else(|| invalid("owner cancellation missing"))?;
        let watch = self
            .bootstrap
            .take()
            .ok_or_else(|| invalid("owner bootstrap missing"))?
            .into_watch()?
            .ok_or_else(|| invalid("owner startup watch missing"))?;
        let child = self
            .launch
            .child
            .take()
            .ok_or_else(|| invalid("provider custody missing"))?;
        let rpc_cancellation = self.handoff.take().unwrap().into_cancellation();
        match super::owner::Owner::new(
            participant,
            self.entry.launch.run,
            self.entry.launch.capacity,
            child,
            rpc_cancellation,
            routes,
        ) {
            Ok(owner) => self.owner = Some(owner),
            Err((error, child, _, _)) => {
                self.launch.child = Some(child);
                return Err(error);
            }
        }
        #[cfg(feature = "test-managed-construction-failure")]
        if std::env::var("UMBRA_TEST_CONSTRUCTION_FAILURE").as_deref() == Ok("owner") {
            if let Some(path) = std::env::var_os("UMBRA_TEST_CONSTRUCTION_RECORD") {
                std::fs::write(path, format!("{} {}", std::process::id(), provider.pid))?;
            }
            if std::env::var("UMBRA_TEST_CONSTRUCTION_STDIO").as_deref() == Ok("1") {
                let record = std::path::PathBuf::from(
                    std::env::var_os("UMBRA_TEST_CONSTRUCTION_RECORD")
                        .ok_or_else(|| invalid("construction record missing"))?,
                );
                let hold = std::os::unix::net::UnixDatagram::bind(record.with_file_name("o"))?;
                hold.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
                hold.send_to(b"held", record.with_file_name("c"))?;
                let mut release = [0; 7];
                let size = hold.recv(&mut release).map_err(|error| {
                    eprintln!("order: hold timeout, no verdict");
                    let _ = std::fs::write(record.with_extension("hold-timeout"), b"no verdict");
                    error
                })?;
                if size != release.len() || &release != b"adopted" {
                    eprintln!("order: hold timeout, no verdict");
                    return Err(invalid("order: hold timeout, no verdict"));
                }
                eprintln!("probe: owner failure released after caller stdio adoption");
            }
            return Err(invalid("test hook: owner runtime construction failed"));
        }
        let owner = self.owner.as_mut().unwrap();
        owner.install_admission(admission)?;
        owner.install_cancellation(cancellation)?;
        owner.install_watch(watch, &inventory)?;
        let control = self
            .control
            .take()
            .ok_or_else(|| invalid("worker control missing"))?;
        match super::owner::Service::new(self.owner.take().unwrap(), worker, provider, control) {
            Ok(service) => {
                self.phase = 6;
                Ok(service)
            }
            Err(failure) => {
                let (error, owner, control) = *failure;
                self.owner = Some(owner);
                self.control = Some(control);
                Err(error)
            }
        }
    }

    /// Advance startup. True means the owner accepted and forwarded durable GO.
    /// Any error permanently stops advancement but preserves child custody.
    pub fn poll(
        &mut self,
        descriptor: &umbra_core::provider::ProviderDescriptor,
        external_caller: bool,
        timeout_ms: u64,
    ) -> io::Result<bool> {
        if self.failed {
            return Err(invalid("owner startup already failed"));
        }
        let phase = self.phase;
        let result = self.progress(descriptor, external_caller, timeout_ms);
        self.stalled = self.phase == phase;
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Wait on the stalled phase without delaying local transitions.
    pub fn wait_for_activity(&self) -> io::Result<()> {
        if !self.stalled {
            return Ok(());
        }
        match self.phase {
            1 => self
                .bootstrap
                .as_ref()
                .unwrap()
                .wait_for_activity(&self.entry, &[]),
            2 => self
                .control
                .as_ref()
                .unwrap()
                .wait_until(self.entry.readiness_deadline),
            3 => self.entry.wait_for_preparation(
                self.bootstrap
                    .as_ref()
                    .and_then(Bootstrap::watch_descriptor),
            ),
            4 => self.bootstrap.as_ref().unwrap().wait_for_provider(),
            _ => Err(invalid("owner wait outside startup")),
        }
    }

    fn progress(
        &mut self,
        descriptor: &umbra_core::provider::ProviderDescriptor,
        external_caller: bool,
        timeout_ms: u64,
    ) -> io::Result<bool> {
        match self.phase {
            0 => {
                if self.entry.role != Role::CleanupOwner {
                    return Err(invalid("owner startup in another role"));
                }
                let matches: Vec<_> = self
                    .entry
                    .endpoints
                    .iter()
                    .enumerate()
                    .filter(|(_, endpoint)| endpoint.purpose == Purpose::OwnerControl)
                    .map(|(index, endpoint)| (index, endpoint.peer))
                    .collect();
                let [(index, Role::Worker)] = matches.as_slice() else {
                    return Err(invalid("owner worker control inventory invalid"));
                };
                let endpoint = self.entry.endpoints.remove(*index);
                self.control = Some(Channel::new(endpoint.stream)?);
                let (handoff, provider) =
                    self.entry
                        .connect_provider(&mut self.launch, descriptor, timeout_ms)?;
                self.handoff = Some(handoff);
                self.bootstrap = Some(Bootstrap::with_provider(provider)?);
                self.phase = 1;
            }
            1 => {
                if self.bootstrap.as_mut().unwrap().poll(
                    &mut self.entry,
                    &mut [],
                    external_caller,
                )? {
                    self.phase = 2;
                }
            }
            2 => {
                if self.handoff.as_mut().unwrap().publish(
                    self.control.as_mut().unwrap(),
                    self.entry.launch.run,
                    self.entry.readiness_deadline,
                )? {
                    self.phase = 3;
                }
            }
            3 => {
                if self.entry.await_go(u64::MAX)? {
                    #[cfg(feature = "test-managed-construction-failure")]
                    {
                        self.go_received_at = Some(super::boot_nanos()?);
                    }
                    self.phase = 4;
                }
            }
            4 => {
                if self
                    .bootstrap
                    .as_mut()
                    .unwrap()
                    .forward_provider_go(&self.entry)?
                {
                    self.phase = 5;
                }
            }
            5 => return Ok(true),
            6 => return Err(invalid("owner runtime already transferred")),
            _ => unreachable!(),
        }
        Ok(self.phase == 5)
    }
}
