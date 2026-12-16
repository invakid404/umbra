//! Bring-up for a real [`Overlay`] bound to real [`LocalStorage`] driven through
//! a real [`Supervisor`].
//!
//! This is a purpose-built copy of the run/lease/base bring-up in
//! `umbra-overlay`'s `engine::tests::Fixture`, not a share of it: an integration
//! test links the library built *without* `cfg(test)`, so no `#[cfg(test)]` item
//! in `umbra-overlay` — `Fixture`, `MemoryJournal`, `Recorder`, `WatchedBase` —
//! exists in the rlib this target links, whatever its visibility.
//!
//! Copying is safe here in a way the usual objection assumes it is not. What is
//! copied is compiler-checked: `open_storage`, `StorageBase::new`,
//! `SessionConfig`, and the hand-built recovery inventory `Overlay::bind`
//! requires because `bind` never calls `Journal::open`. If any of those change
//! shape, both copies fail to compile on the same commit. What drifted twice in
//! `umbra-supervisor/src/events.rs` was a *rule restated in a comment*, which is
//! exactly what this harness replaces.
//!
//! Deliberately smaller than `Fixture`: no `Setup`, no `BadReceipt`, no
//! `base_modes` (`base_root` is exposed instead, so the one test that needs a
//! read-only base object `chmod`s it itself), no storage `Recorder` and no
//! `WatchedBase`. Nothing here injects a storage failure — the one test that
//! needs a refused rollback provokes a real `EACCES` with `chmod`, the way
//! `umbra-overlay`'s own
//! `a_rollback_that_cannot_unlink_poisons_instead_of_claiming_success` does.

pub mod journal;

use std::{
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use tempfile::TempDir;
use umbra_core::{
    AbortReason, AcquireWriterRequest, Architecture, BytePath, Checkpoint, CheckpointRequest,
    CommitReceipt, EmulatedResult, Errno, FsOp, IdempotencyKey, ImmutableBaseContract,
    LaunchPolicy, LaunchSpec, OpenRunIntent, OpenRunRequest, OperationId, OperationOutcome,
    PathOperand, PathRewrite, PersistencePolicy, PhysicalOperation, PhysicalPath,
    PlatformCapabilities, PreparedAction, PreparedRewrite, ProcessContext, ProcessHandle,
    QuiescedTree, RegisterSet, RequestContext, ResolvedAction, Result, ResumeCommand, RunBinding,
    RunId, SandboxRequirement, StoragePolicy, TakeoverPolicy, TaskId, TaskIdentity,
    TerminationPolicy, ThreadId, TraceEvent, WriterId, WriterLease,
};
use umbra_overlay::{NamespaceResolver, NamespaceSession, Overlay, SessionConfig, StorageBase};
use umbra_platform::{PlatformSession, SyscallAbi, TraceBackend, TraceControl, TraceMemory};
use umbra_storage::Storage;
use umbra_storage_local::LocalStorage;
use umbra_supervisor::{RunBudget, Supervisor};
use uuid::Uuid;

use journal::{recovery, MemoryJournal};

/// The one supervised task the harness launches, and the one thread on it.
fn task() -> TaskId {
    TaskId(TaskIdentity {
        native_id: 1,
        generation: 1,
    })
}

/// What the platform was asked to do, in order.
///
/// The same shape as the `Recorded`/`Recording` pair in
/// `umbra-supervisor/src/events.rs`, so an assertion reads the same in both
/// places; the difference is that here the entry *and* the exit are driven, so
/// every exit-phase assertion is taken against a suffix.
enum Recorded {
    Namespace(String),
    /// Carries no payload, unlike the inline double's: an emulation is always a
    /// failure here — every test below asserts that the exit path emulated
    /// *nothing* — so the value would never be read, and a recorded value no
    /// assertion reads is the vacuous kind of coverage this harness exists to
    /// remove. Give it the `EmulatedResult` back when the first assertion wants
    /// it.
    Emulate,
    SetRegisters(ThreadId),
    Resume(ResumeCommand),
}

#[derive(Default)]
struct Recording {
    allow_chdir: bool,
    fail_commit: bool,
    poll_failure: bool,
    poll_cutoff: bool,
    interrupt_after_observe: bool,
    events: Vec<Recorded>,
    resolved_contexts: Vec<ProcessContext>,
    rewrites: Vec<(ThreadId, BytePath)>,
    failure: Option<(ThreadId, &'static str)>,
}

/// A platform double that records what the supervisor drives it to do.
///
/// `decode_entry` answers with whatever op the harness scripted for the entry
/// about to be driven, so no real register decoding is needed and `read_memory`
/// is never reached. `prepare_rewrite` is implemented — unlike the inline
/// tests' `Recorder`, which never drives an entry and so inherits the trait's
/// refusing default — and returns a plan echoing the prepared physical path
/// with no memory writes, which is what keeps `write_memory` unreachable too.
struct Platform {
    idle: Arc<std::sync::atomic::AtomicBool>,
    log: Arc<Mutex<Recording>>,
    op: Arc<Mutex<Option<FsOp>>>,
    scripted: Arc<Mutex<Vec<FsOp>>>,
}

impl Platform {
    fn fail(&self, thread: ThreadId, phase: &str) -> Result<()> {
        if self
            .log
            .lock()
            .unwrap()
            .failure
            .is_some_and(|(target, at)| target == thread && at == phase)
        {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::InvalidState,
                "scripted.platform",
                phase,
            ));
        }
        Ok(())
    }
    fn push(&self, event: Recorded) {
        self.log.lock().unwrap().events.push(event);
    }
}

impl TraceBackend for Platform {
    fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
        // Deliberately unrecorded: the log is the syscall-path log, and
        // `launch_prepared` runs before any test takes a mark.
        Ok(ProcessHandle(task()))
    }
    fn next_event(&mut self) -> Result<TraceEvent> {
        unreachable!("the harness hands the supervisor its events directly")
    }
    fn poll_event(&mut self, wait: std::time::Duration) -> Result<umbra_platform::EventPoll> {
        if self.log.lock().unwrap().poll_cutoff {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::StorageUnavailable,
                "provider.transport",
                "request deadline exceeded",
            ));
        }
        if self.log.lock().unwrap().poll_failure {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::InvalidState,
                "scripted.poll",
                "provider channel lost",
            ));
        }
        assert!(
            self.idle.load(std::sync::atomic::Ordering::SeqCst),
            "unexpected poll"
        );
        std::thread::sleep(wait);
        Ok(umbra_platform::EventPoll::Idle)
    }
    fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
        unreachable!("the scripted decoder reads no tracee memory")
    }
    fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
        unreachable!("the prepared rewrite carries no memory writes")
    }
    fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
        unreachable!("the harness supplies the entry's registers")
    }
    fn set_registers(&mut self, thread: ThreadId, _: &RegisterSet) -> Result<()> {
        self.fail(thread, "rewrite")?;
        self.push(Recorded::SetRegisters(thread));
        Ok(())
    }
    fn prepare_spawn_directories(&mut self, _: umbra_core::SpawnDirectories) -> Result<()> {
        if self.log.lock().unwrap().allow_chdir {
            Ok(())
        } else {
            Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::UnsupportedCapability,
                "platform.spawn",
                "spawn unsupported action CHDIR",
            ))
        }
    }
    fn resume(&mut self, command: ResumeCommand) -> Result<()> {
        self.fail(command.thread, "resume")?;
        self.push(Recorded::Resume(command));
        Ok(())
    }
}

impl TraceControl for Platform {
    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }
    fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
        unreachable!("no test quiesces the tree")
    }
    fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
        Ok(())
    }
    fn prepare_rewrite(
        &mut self,
        thread: ThreadId,
        path: &BytePath,
        operation: FsOp,
    ) -> Result<PreparedRewrite> {
        self.log
            .lock()
            .unwrap()
            .rewrites
            .push((thread, path.clone()));
        Ok(PreparedRewrite {
            operation: PhysicalOperation {
                operation,
                paths: vec![PathRewrite {
                    operand: PathOperand::Path,
                    path: PhysicalPath(path.clone()),
                }],
            },
            arguments: vec![],
            memory_writes: vec![],
        })
    }
}

impl SyscallAbi for Platform {
    fn decode_entry(
        &self,
        registers: &RegisterSet,
        _: &mut dyn TraceMemory,
    ) -> Result<Option<FsOp>> {
        if registers.as_bytes().len() == 272 {
            let bytes: [u8; 8] = registers.as_bytes()[31 * 8..32 * 8].try_into().unwrap();
            return Ok(Some(
                self.scripted.lock().unwrap()[u64::from_le_bytes(bytes) as usize].clone(),
            ));
        }
        Ok(Some(
            self.op
                .lock()
                .unwrap()
                .clone()
                .expect("the harness scripts one op before every entry"),
        ))
    }
    fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
        // Unrecorded on purpose: the `set_registers` that follows it is the
        // observable step, and recording both would make every entry-phase
        // assertion carry a step no inline test spells.
        Ok(())
    }
    fn emulate_result(&self, _: &mut RegisterSet, result: &EmulatedResult) -> Result<()> {
        self.push(Recorded::Namespace(format!(
            "emulated {:?}",
            result.outcome
        )));
        self.push(Recorded::Emulate);
        Ok(())
    }
}

/// Forwards every call to the real [`Overlay`], recording a *different* errno
/// than the one the supervisor observed.
///
/// Models an interception inconsistency — a session that journaled one kernel
/// verdict while the exit path claims another. `syscall_exit` always calls
/// `observe_result` with the outcome it is about to name in
/// `AbortReason::KernelRefused`, so corroboration can never fail while the
/// namespace sees what the supervisor saw; skewing the observed value is the
/// only way `Overlay::abort`'s corroboration gate is reachable from a driven
/// exit. `bind` happens on the inner `Overlay` before it is wrapped.
struct SkewedOutcome {
    inner: Overlay,
    skew: Errno,
}

impl NamespaceResolver for SkewedOutcome {
    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        self.inner.resolve(context, operation)
    }
}

impl NamespaceSession for SkewedOutcome {
    fn prepare(
        &mut self,
        operation: OperationId,
        action: &ResolvedAction,
    ) -> Result<PreparedAction> {
        self.inner.prepare(operation, action)
    }
    fn observe_result(&mut self, operation: OperationId, _: &OperationOutcome) -> Result<()> {
        self.inner
            .observe_result(operation, &OperationOutcome::Failure(self.skew))
    }
    fn commit(&mut self, operation: OperationId) -> Result<CommitReceipt> {
        self.inner.commit(operation)
    }
    fn abort(&mut self, operation: OperationId, reason: &AbortReason) -> Result<()> {
        self.inner.abort(operation, reason)
    }
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint> {
        self.inner.checkpoint(request)
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        self.inner.renew_writer()
    }
}

/// Receipts describe calls into the real namespace and successful returns only.
struct Receipts {
    inner: Box<dyn NamespaceSession + Send>,
    log: Arc<Mutex<Recording>>,
}

/// Retains the real backends for in-process recovery after supervisor loss.
struct SharedOverlay(Arc<Mutex<Option<Overlay>>>);
impl NamespaceResolver for SharedOverlay {
    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        self.0
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .resolve(context, operation)
    }
}
impl NamespaceSession for SharedOverlay {
    fn prepare(&mut self, id: OperationId, action: &ResolvedAction) -> Result<PreparedAction> {
        self.0.lock().unwrap().as_mut().unwrap().prepare(id, action)
    }
    fn observe_result(&mut self, id: OperationId, outcome: &OperationOutcome) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .observe_result(id, outcome)
    }
    fn commit(&mut self, id: OperationId) -> Result<CommitReceipt> {
        self.0.lock().unwrap().as_mut().unwrap().commit(id)
    }
    fn abort(&mut self, id: OperationId, reason: &AbortReason) -> Result<()> {
        self.0.lock().unwrap().as_mut().unwrap().abort(id, reason)
    }
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint> {
        self.0.lock().unwrap().as_mut().unwrap().checkpoint(request)
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        self.0.lock().unwrap().as_mut().unwrap().renew_writer()
    }
}
impl Receipts {
    fn record(&self, value: String) {
        self.log
            .lock()
            .unwrap()
            .events
            .push(Recorded::Namespace(value));
    }
}
impl NamespaceResolver for Receipts {
    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        self.log
            .lock()
            .unwrap()
            .resolved_contexts
            .push(context.clone());
        self.record(format!("resolve enter {operation:?}"));
        let result = self.inner.resolve(context, operation)?;
        self.record(format!("resolve ok {result:?}"));
        Ok(result)
    }
}
impl NamespaceSession for Receipts {
    fn set_routed_request(&mut self, request: umbra_core::RoutedRequest) -> Result<()> {
        self.inner.set_routed_request(request)
    }
    fn routed_descriptor(&self) -> Result<Option<(umbra_core::TracedFd, umbra_core::FdState)>> {
        self.inner.routed_descriptor()
    }
    fn prepare(
        &mut self,
        operation: OperationId,
        action: &ResolvedAction,
    ) -> Result<PreparedAction> {
        self.record(format!("prepare enter {operation:?} {action:?}"));
        let result = self.inner.prepare(operation, action)?;
        self.record(format!("prepare ok {operation:?} {action:?}"));
        Ok(result)
    }
    fn observe_result(&mut self, operation: OperationId, outcome: &OperationOutcome) -> Result<()> {
        self.record(format!("observe_result enter {operation:?} {outcome:?}"));
        self.inner.observe_result(operation, outcome)?;
        self.record(format!("observe_result ok {operation:?} {outcome:?}"));
        if self.log.lock().unwrap().interrupt_after_observe {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::InvalidState,
                "scripted.after_observe",
                "interrupt after durable result",
            ));
        }
        Ok(())
    }
    fn commit(&mut self, operation: OperationId) -> Result<CommitReceipt> {
        self.record(format!("commit enter {operation:?}"));
        if self.log.lock().unwrap().fail_commit {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::InvalidState,
                "scripted.commit",
                "commit unavailable",
            ));
        }
        let result = self.inner.commit(operation)?;
        self.record(format!("commit ok {operation:?}"));
        Ok(result)
    }
    fn abort(&mut self, operation: OperationId, reason: &AbortReason) -> Result<()> {
        self.record(format!("abort enter {operation:?} {reason:?}"));
        self.inner.abort(operation, reason)?;
        self.record(format!("abort ok {operation:?} {reason:?}"));
        Ok(())
    }
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint> {
        self.inner.checkpoint(request)
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        self.inner.renew_writer()
    }
}

fn open_storage(dir: &TempDir) -> (LocalStorage, RunBinding, WriterLease) {
    let mut storage = LocalStorage::new(dir.path()).unwrap();
    let run_id = RunId(Uuid::new_v4());
    let binding = storage
        .open_run(&OpenRunRequest {
            run_id,
            intent: OpenRunIntent::CreateNew,
            immutable_base: ImmutableBaseContract {
                identity: "test-base".into(),
                fingerprint: vec![1],
            },
            policy: StoragePolicy {
                read_only: false,
                require_strict_remote_persistence: false,
                require_kernel_shadow: false,
                format_version: 1,
            },
        })
        .unwrap();
    let lease = storage
        .acquire_writer(&AcquireWriterRequest {
            run_id,
            writer_id: WriterId("test".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .unwrap();
    (storage, binding, lease)
}

fn context(run_id: RunId, epoch: Option<umbra_core::LeaseEpoch>) -> RequestContext {
    RequestContext {
        run_id,
        operation_id: OperationId(Uuid::new_v4()),
        idempotency_key: IdempotencyKey(Uuid::new_v4().to_string()),
        writer_epoch: epoch,
    }
}

fn native(path: &BytePath) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(path.as_bytes()))
}

/// A real `Overlay` over real storage, inside a real `Supervisor`.
pub struct Harness {
    retained_overlay: Option<Arc<Mutex<Option<Overlay>>>>,
    recovery_binding: RunBinding,
    recovery_base_binding: RunBinding,
    recovery_lease: WriterLease,
    /// The supervisor under test; assertions read `is_poisoned` and `state`.
    pub supervisor: Supervisor,
    /// Physical root of the shadow run, where every materialised object lands.
    pub shadow_root: PathBuf,
    /// Physical root of the immutable base.
    ///
    /// Exposed so a test can `chmod` a base object after bring-up, the way the
    /// refused-rollback test already `chmod`s a shadow one: `create_dir_all` and
    /// `fs::write` go through the umask and cannot express a `0o444`. Still no
    /// `Setup` and no `base_modes` -- the mode is applied by the one test that
    /// needs it, in its own body, where the reason for it is readable.
    pub base_root: PathBuf,
    log: Arc<Mutex<Recording>>,
    op: Arc<Mutex<Option<FsOp>>>,
    scripted: Arc<Mutex<Vec<FsOp>>>,
    thread: ThreadId,
    idle: Arc<std::sync::atomic::AtomicBool>,
    records: Arc<Mutex<Vec<umbra_core::JournalRecord>>>,
    durable_flushes: Arc<Mutex<Vec<umbra_core::DurableSequence>>>,
    _dirs: [TempDir; 2],
}

#[allow(dead_code)]
pub struct Interrupted {
    pub storage: Box<dyn Storage>,
    pub journal: Box<dyn umbra_journal::Journal>,
    pub binding: RunBinding,
    pub base_binding: RunBinding,
    pub old_lease: WriterLease,
    pub dirs: [TempDir; 2],
}

impl Interrupted {
    #[allow(dead_code)]
    pub fn reopen(mut self, control: &std::path::Path) -> (Overlay, [TempDir; 2]) {
        self.journal.close().unwrap();
        // FileJournal close flushes its session; reopen needs a new client.
        self.journal = Box::new(umbra_journal_file::FileJournal::new());
        self.storage.release_writer(&self.old_lease).unwrap();
        let lease = self
            .storage
            .acquire_writer(&AcquireWriterRequest {
                run_id: self.binding.run_id,
                writer_id: WriterId("recovery".into()),
                takeover: TakeoverPolicy::Refuse,
            })
            .unwrap();
        assert_eq!(lease.epoch.0, self.old_lease.epoch.0 + 1);
        assert_eq!(
            self.storage.renew_writer(&self.old_lease).unwrap_err().kind,
            umbra_core::ErrorKind::LeaseLost,
        );
        let request = durable_journal_request(control, self.binding.run_id, lease.epoch.0);
        let inventory = self.journal.open(&request).unwrap();
        assert_eq!(inventory.pending.len(), 1);
        let old = &inventory.pending[0];
        assert_eq!(
            self.journal
                .append(&umbra_core::JournalRecord {
                    format_version: 1,
                    sequence: umbra_core::Sequence(0),
                    operation_id: old.operation_id,
                    writer_epoch: old.writer_epoch,
                    payload: umbra_core::JournalPayload::Commit,
                })
                .unwrap_err()
                .kind,
            umbra_core::ErrorKind::LeaseLost
        );
        let mut base = LocalStorage::new(self.dirs[0].path()).unwrap();
        base.open_run(&OpenRunRequest {
            run_id: self.base_binding.run_id,
            intent: OpenRunIntent::OpenExisting,
            immutable_base: ImmutableBaseContract {
                identity: "test-base".into(),
                fingerprint: vec![1],
            },
            policy: StoragePolicy {
                read_only: false,
                require_strict_remote_persistence: false,
                require_kernel_shadow: false,
                format_version: 1,
            },
        })
        .unwrap();
        let base_context = context(self.base_binding.run_id, None);
        let base = StorageBase::new(Box::new(base), self.base_binding, base_context).unwrap();
        let mut overlay = Overlay::new(self.storage, self.journal);
        overlay
            .bind(
                SessionConfig {
                    context: context(self.binding.run_id, Some(lease.epoch)),
                    recovery: inventory,
                    binding: self.binding,
                    lease,
                },
                Box::new(base),
            )
            .unwrap();
        (overlay, self.dirs)
    }
}

impl Harness {
    #[allow(dead_code)]
    pub fn durable_flushes(&self) -> Vec<umbra_core::DurableSequence> {
        self.durable_flushes.lock().unwrap().clone()
    }

    #[allow(dead_code)]
    pub fn expire_poll(&mut self) {
        self.log.lock().unwrap().poll_cutoff = true;
    }
    #[allow(dead_code)]
    pub fn fail_commit(&mut self) {
        self.log.lock().unwrap().fail_commit = true;
    }
    #[allow(dead_code)]
    pub fn fail_poll(&mut self) {
        self.log.lock().unwrap().poll_failure = true;
    }
    #[allow(dead_code)]
    pub fn interrupt_with_backends(self) -> Interrupted {
        let Self {
            supervisor,
            retained_overlay,
            recovery_binding,
            recovery_base_binding,
            recovery_lease,
            _dirs,
            ..
        } = self;
        drop(supervisor);
        let shared = retained_overlay.expect("durable recovery fixture");
        let overlay = shared.lock().unwrap().take().unwrap();
        let (storage, journal) = overlay.into_backends();
        Interrupted {
            storage,
            journal,
            binding: recovery_binding,
            base_binding: recovery_base_binding,
            old_lease: recovery_lease,
            dirs: _dirs,
        }
    }
    #[allow(dead_code)]
    pub fn interrupt_after_observe(&mut self) {
        self.log.lock().unwrap().interrupt_after_observe = true;
    }
    #[allow(dead_code)]
    pub fn clear_receipts(&mut self) {
        self.log.lock().unwrap().events.clear();
    }
    #[allow(dead_code)]
    pub fn fail_platform(&mut self, task: TaskId, phase: &'static str) {
        self.log.lock().unwrap().failure = Some((ThreadId(task.0), phase));
    }
    /// A base holding `files`, and an unskewed namespace.
    pub fn new(files: &[(&[u8], &[u8])]) -> Self {
        Self::build(files, None, false)
    }

    /// The same, with `observe_result` recording `skew` instead of the outcome
    /// the supervisor observed. See [`SkewedOutcome`].
    pub fn with_skewed_outcome(files: &[(&[u8], &[u8])], skew: Errno) -> Self {
        Self::build(files, Some(skew), false)
    }

    #[allow(dead_code)]
    pub fn with_receipts(files: &[(&[u8], &[u8])]) -> Self {
        Self::build(files, None, true)
    }

    #[allow(dead_code)]
    pub fn with_routed_receipts(files: &[(&[u8], &[u8])]) -> Self {
        Self::build_with_mode(files, None, true, None, true, None)
    }

    fn build(files: &[(&[u8], &[u8])], skew: Option<Errno>, receipts: bool) -> Self {
        Self::build_with_journal(files, skew, receipts, None)
    }

    #[allow(dead_code)]
    pub fn with_durable_receipts(
        files: &[(&[u8], &[u8])],
        control: &std::path::Path,
    ) -> (Self, umbra_core::JournalOpenRequest) {
        let harness = Self::build_with_journal(files, None, true, Some(control));
        let request = durable_journal_request(control, harness.supervisor.state().run_id, 1);
        (harness, request)
    }

    #[allow(dead_code)]
    pub fn interrupt_preserving_storage(self) -> [TempDir; 2] {
        let Self {
            supervisor, _dirs, ..
        } = self;
        drop(supervisor);
        _dirs
    }

    fn build_with_journal(
        files: &[(&[u8], &[u8])],
        skew: Option<Errno>,
        receipts: bool,
        control: Option<&std::path::Path>,
    ) -> Self {
        Self::build_with_mode(files, skew, receipts, control, false, None)
    }

    #[allow(dead_code)] // Only the supervisor unit tests use this shared fixture.
    pub fn cleanup(control: &std::path::Path, lose_writer: bool) -> Self {
        Self::build_with_mode(
            &[(b"file", b"data")],
            None,
            false,
            Some(control),
            false,
            Some(lose_writer),
        )
    }
    fn build_with_mode(
        files: &[(&[u8], &[u8])],
        skew: Option<Errno>,
        receipts: bool,
        control: Option<&std::path::Path>,
        routed: bool,
        cleanup: Option<bool>,
    ) -> Self {
        let base_dir = tempfile::tempdir().unwrap();
        let shadow_dir = tempfile::tempdir().unwrap();

        let (mut base, base_binding, base_lease) = open_storage(&base_dir);
        let base_root = native(base_binding.root.physical_path.as_ref().unwrap());
        for (name, content) in files {
            let file = base_root.join(OsStr::from_bytes(name));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        // The base is frozen before it is wrapped: an immutable base holds no
        // writer authority.
        base.release_writer(&base_lease).unwrap();
        let base = StorageBase::new(
            Box::new(base),
            base_binding.clone(),
            context(base_binding.run_id, None),
        )
        .unwrap();

        let (mut shadow, mut binding, lease) = open_storage(&shadow_dir);
        if cleanup == Some(true) {
            shadow.release_writer(&lease).unwrap();
        }
        // Hoisted before `binding` moves into `SessionConfig`, and then used by
        // every layer: the storage run, the journal, the session context, the
        // recovery inventory and the supervisor all name one run. In production
        // they do; `Supervisor::with_namespace` stores the id without checking
        // it against the namespace, so a second id here would be invisible to
        // every assertion today and would quietly make the first journal-shape
        // test assert across two unrelated runs.
        let run_id = binding.run_id;
        let shadow_root = native(binding.root.physical_path.as_ref().unwrap());
        if routed {
            binding.root.physical_path = None;
        }
        let journal = MemoryJournal::new(run_id, lease.epoch);
        let records = journal.records.clone();
        let durable_flushes = Arc::new(Mutex::new(Vec::new()));
        let (journal, inventory): (Box<dyn umbra_journal::Journal + Send>, _) =
            if let Some(control) = control {
                use umbra_journal::Journal;
                assert_eq!(lease.epoch.0, 1, "fresh fixture writer epoch");
                let mut journal = umbra_journal_file::FileJournal::new();
                let request = durable_journal_request(control, run_id, lease.epoch.0);
                let inventory = journal.open(&request).unwrap();
                (
                    Box::new(journal::ObservedJournal {
                        inner: Box::new(journal),
                        records: records.clone(),
                        flushes: durable_flushes.clone(),
                    }),
                    inventory,
                )
            } else {
                (Box::new(journal), recovery(run_id))
            };
        let config = SessionConfig {
            context: context(run_id, Some(lease.epoch)),
            recovery: inventory,
            binding: binding.clone(),
            lease: lease.clone(),
        };
        struct Searchable(StorageBase);
        impl umbra_overlay::Base for Searchable {
            fn can_search(&self, directory: &umbra_core::PhysicalPath) -> Result<bool> {
                Ok(native(&directory.0).join(".").is_dir())
            }
            fn stat(&mut self, path: &umbra_core::StoragePath) -> Result<umbra_core::BlobStat> {
                self.0.stat(path)
            }
            fn read_link(&mut self, path: &umbra_core::StoragePath) -> Result<BytePath> {
                self.0.read_link(path)
            }
            fn read_at(
                &mut self,
                path: &umbra_core::StoragePath,
                offset: u64,
                out: &mut [u8],
            ) -> Result<usize> {
                self.0.read_at(path, offset, out)
            }
            fn list(
                &mut self,
                path: &umbra_core::StoragePath,
                cursor: Option<&umbra_core::ListCursor>,
                limit: u32,
            ) -> Result<umbra_core::DirectoryPage> {
                self.0.list(path, cursor, limit)
            }
            fn physical_path(
                &self,
                path: &umbra_core::StoragePath,
            ) -> Result<umbra_core::PhysicalPath> {
                self.0.physical_path(path)
            }
        }
        let mut overlay = Overlay::new(Box::new(shadow), journal);
        let base: Box<dyn umbra_overlay::Base + Send> = if cleanup.is_some() {
            Box::new(Searchable(base))
        } else {
            Box::new(base)
        };
        overlay.bind(config, base).unwrap();
        let mut retained_overlay = None;
        let namespace: Box<dyn NamespaceSession + Send> = match skew {
            None if control.is_some() && receipts => {
                let shared = Arc::new(Mutex::new(Some(overlay)));
                retained_overlay = Some(shared.clone());
                Box::new(SharedOverlay(shared))
            }
            None => Box::new(overlay),
            Some(skew) => Box::new(SkewedOutcome {
                inner: overlay,
                skew,
            }),
        };

        let log = Arc::new(Mutex::new(Recording::default()));
        log.lock().unwrap().allow_chdir = cleanup.is_some();
        let namespace: Box<dyn NamespaceSession + Send> = if receipts {
            Box::new(Receipts {
                inner: namespace,
                log: log.clone(),
            })
        } else {
            namespace
        };
        let op = Arc::new(Mutex::new(None));
        let scripted = Arc::new(Mutex::new(Vec::new()));
        let idle = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut supervisor = Supervisor::with_namespace(
            run_id,
            PlatformSession {
                control: Box::new(Platform {
                    idle: idle.clone(),
                    log: log.clone(),
                    op: op.clone(),
                    scripted: scripted.clone(),
                }),
                abi: Box::new(Platform {
                    idle: idle.clone(),
                    log: log.clone(),
                    op: op.clone(),
                    scripted: scripted.clone(),
                }),
            },
            namespace,
            None,
        );
        // Through the public door rather than by poking private fields: the
        // double's `launch` returns the one task, and `launch_prepared` sets the
        // lifecycle, the root, the live count and the renewal deadline from it.
        supervisor
            .launch_prepared(launch_spec(), budget())
            .expect("the platform double launches");

        Self {
            retained_overlay,
            recovery_binding: binding,
            recovery_base_binding: base_binding,
            recovery_lease: lease,
            supervisor,
            idle,
            records,
            durable_flushes,
            shadow_root,
            base_root,
            log,
            op,
            scripted,
            thread: ThreadId(task().0),
            _dirs: [base_dir, shadow_dir],
        }
    }

    /// Drive one explicit quiet interval through the real supervisor.
    pub fn idle_step(&mut self) {
        self.idle.store(true, std::sync::atomic::Ordering::SeqCst);
        self.supervisor.step().unwrap();
        self.idle.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// Semantic records emitted by the real overlay.
    pub fn journal_records(&self) -> Vec<umbra_core::JournalRecord> {
        self.records.lock().unwrap().clone()
    }

    /// The single thread every event in these tests is driven on.
    pub fn thread(&self) -> ThreadId {
        self.thread
    }

    /// Current length of the platform log; exit-phase assertions are suffixes
    /// taken from a mark.
    pub fn mark(&self) -> usize {
        self.log.lock().unwrap().events.len()
    }

    /// Drive one `SyscallEntry` carrying `op`, returning what the supervisor
    /// made of it.
    pub fn entry(&mut self, op: FsOp) -> Result<()> {
        *self.op.lock().unwrap() = Some(op);
        let thread = self.thread;
        self.supervisor.handle_event(TraceEvent::SyscallEntry {
            task: task(),
            thread,
            registers: RegisterSet::new(Architecture::Aarch64, vec![]).unwrap(),
        })
    }

    /// Register a stopped child through the normal inheritance path.
    #[allow(dead_code)]
    pub fn child(&mut self, id: u64) -> TaskId {
        self.child_kind(id, umbra_core::ChildKind::Spawn)
    }

    #[allow(dead_code)]
    pub fn child_kind(&mut self, id: u64, kind: umbra_core::ChildKind) -> TaskId {
        let child = TaskId(TaskIdentity {
            native_id: id,
            generation: id,
        });
        self.supervisor
            .handle_event(TraceEvent::Child {
                parent: task(),
                child: ProcessHandle(child),
                kind,
            })
            .unwrap();
        child
    }

    #[allow(dead_code)]
    pub fn resolved_contexts(&self) -> Vec<ProcessContext> {
        self.log.lock().unwrap().resolved_contexts.clone()
    }

    #[allow(dead_code)]
    pub fn rewritten_path(&self, task: TaskId) -> std::path::PathBuf {
        use std::os::unix::ffi::OsStrExt;
        let log = self.log.lock().unwrap();
        let (_, path) = log
            .rewrites
            .iter()
            .rev()
            .find(|(thread, _)| *thread == ThreadId(task.0))
            .expect("admitted rewrite");
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes()))
    }

    /// Keep each scripted operand tied to its saved entry, including deferred decode.
    #[allow(dead_code)]
    pub fn entry_for(&mut self, task: TaskId, operation: FsOp) -> Result<()> {
        self.entry_with_flags(task, operation, 0)
    }

    #[allow(dead_code)]
    pub fn entry_with_flags(&mut self, task: TaskId, operation: FsOp, flags: u64) -> Result<()> {
        let mut script = self.scripted.lock().unwrap();
        let index = script.len() as u64;
        script.push(operation);
        drop(script);
        let mut registers = vec![0; 272];
        registers[16 * 8..17 * 8].copy_from_slice(&5_u64.to_le_bytes());
        registers[8..16].copy_from_slice(&flags.to_le_bytes());
        registers[31 * 8..32 * 8].copy_from_slice(&index.to_le_bytes());
        self.supervisor.handle_event(TraceEvent::SyscallEntry {
            task,
            thread: ThreadId(task.0),
            registers: RegisterSet::new(Architecture::Aarch64, registers).unwrap(),
        })
    }

    #[allow(dead_code)]
    pub fn outcome_for(&mut self, task: TaskId, outcome: OperationOutcome) -> Result<()> {
        self.log
            .lock()
            .unwrap()
            .events
            .push(Recorded::Namespace(format!("outcome {task:?} {outcome:?}")));
        self.supervisor.handle_event(TraceEvent::SyscallExit {
            task,
            thread: ThreadId(task.0),
            outcome,
        })
    }

    /// Drive an entry that must resolve to a `Rewrite`, assert the shared
    /// preconditions once, and return the mark the exit is asserted against.
    ///
    /// Both halves of the transaction are driven here, unlike the inline
    /// supervisor tests which seed the operation slot and skip the entry. So the
    /// platform log is never `["resume"]` on its own — a `Rewrite` entry records
    /// `["set_registers", "resume"]` first — and every exit-phase assertion must
    /// be a suffix after the returned mark rather than the whole log.
    pub fn prepared_entry(&mut self, op: FsOp, shadow_object: &str) -> usize {
        let before = self.mark();
        self.entry(op)
            .expect("the entry must resolve, prepare and resume");
        assert_eq!(
            self.order_since(before),
            vec!["set_registers", "resume"],
            "the entry must have produced a Rewrite the platform installed and resumed"
        );
        assert!(
            self.shadow_root.join(shadow_object).exists(),
            "prepare must have materialised the shadow object the exit reconciles"
        );
        self.mark()
    }

    /// Drive the matching `SyscallExit` carrying a kernel refusal.
    pub fn exit(&mut self, errno: Errno) -> Result<()> {
        let thread = self.thread;
        self.supervisor.handle_event(TraceEvent::SyscallExit {
            task: task(),
            thread,
            outcome: OperationOutcome::Failure(errno),
        })
    }

    /// What the platform was asked to do after `mark`, in order.
    pub fn order_since(&self, mark: usize) -> Vec<&'static str> {
        self.log.lock().unwrap().events[mark..]
            .iter()
            .filter_map(|e| match e {
                Recorded::Namespace(_) => None,
                Recorded::Emulate => Some("emulate"),
                Recorded::SetRegisters(_) => Some("set_registers"),
                Recorded::Resume(_) => Some("resume"),
            })
            .collect()
    }

    /// Unified namespace/platform sequence; errors have no successful-return receipt.
    #[allow(dead_code)]
    pub fn receipts(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .events
            .iter()
            .map(|event| match event {
                Recorded::Namespace(value) => value.clone(),
                Recorded::Resume(command) => format!("resume {:?}", command.thread),
                Recorded::SetRegisters(thread) => format!("registers {thread:?}"),
                Recorded::Emulate => "emulate".into(),
            })
            .collect()
    }

    /// The resume commands issued after `mark`.
    pub fn resumes_since(&self, mark: usize) -> Vec<ResumeCommand> {
        self.log.lock().unwrap().events[mark..]
            .iter()
            .filter_map(|e| match e {
                Recorded::Resume(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    /// The threads whose registers were installed after `mark`.
    pub fn set_register_threads_since(&self, mark: usize) -> Vec<ThreadId> {
        self.log.lock().unwrap().events[mark..]
            .iter()
            .filter_map(|e| match e {
                Recorded::SetRegisters(t) => Some(*t),
                _ => None,
            })
            .collect()
    }
}

/// The launch the platform double answers. Its contents are never inspected:
/// the double returns the one task whatever it is handed.
fn launch_spec() -> LaunchSpec {
    LaunchSpec {
        executable: BytePath::new(b"/usr/bin/true".to_vec()).unwrap(),
        argv: vec![b"true".to_vec()],
        environment: vec![],
        cwd: BytePath::new(b"/".to_vec()).unwrap(),
        policy: LaunchPolicy {
            persistence: PersistencePolicy::LocalDevelopment,
            inherited_fds: vec![],
            // Not a routed launch: no interposer, no descriptor fence.
            interpose: false,
            descriptor_limit: None,
        },
        sandbox: SandboxRequirement::UnsandboxedExperiment,
    }
}

/// `renew_after` is an hour, so no renewal is ever due inside a test and
/// `NamespaceSession::renew_writer` is never reached. `cwd` is the logical root,
/// which is what makes a `DirRef::Cwd` operand with a relative path resolve the
/// way `umbra-overlay`'s own fixture resolves it.
fn budget() -> RunBudget {
    RunBudget {
        // Rewrite-backed: this harness binds no routing and touches no
        // descriptor table, which is what `None` selects.
        descriptor_floor: None,
        local_descriptors: true,
        routed_chdir: false,
        renew_after: Duration::from_secs(3600),
        cwd: BytePath::new(b"/".to_vec()).unwrap(),
        architecture: Architecture::Aarch64,
        abi: "test".into(),
    }
}

/// Drive Idle on a caller-owned persistent namespace and return its ownership.
#[allow(dead_code)] // Used by reopen; this module also serves kernel_refusal.
pub fn idle_namespace(
    run_id: RunId,
    namespace: Box<dyn NamespaceSession + Send>,
) -> Box<dyn NamespaceSession + Send> {
    let log = Arc::new(Mutex::new(Recording::default()));
    let op = Arc::new(Mutex::new(None));
    let scripted = Arc::new(Mutex::new(Vec::new()));
    let idle = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let platform = || Platform {
        idle: idle.clone(),
        log: log.clone(),
        op: op.clone(),
        scripted: scripted.clone(),
    };
    let mut supervisor = Supervisor::with_namespace(
        run_id,
        PlatformSession {
            control: Box::new(platform()),
            abi: Box::new(platform()),
        },
        namespace,
        None,
    );
    supervisor.launch_prepared(launch_spec(), budget()).unwrap();
    supervisor.step().unwrap();
    assert!(
        log.lock().unwrap().events.is_empty(),
        "Idle must not resume"
    );
    assert!(!supervisor.is_poisoned());
    match supervisor.into_parts().namespace {
        umbra_supervisor::namespace_owner::NamespaceOwner::Unmanaged(namespace) => namespace,
        #[cfg(target_os = "macos")]
        umbra_supervisor::namespace_owner::NamespaceOwner::Managed(_) => {
            panic!("raw fixture unexpectedly acquired managed custody")
        }
    }
}

pub fn durable_journal_request(
    control: &std::path::Path,
    run_id: RunId,
    epoch: u64,
) -> umbra_core::JournalOpenRequest {
    use umbra_core::{
        JournalAccess, JournalControlBinding, JournalFencingEvidence, JournalFormatPolicy,
        JournalOpenRequest, JournalWriterAuthority,
    };
    let request = JournalOpenRequest {
        control: JournalControlBinding {
            run_id,
            directory: PhysicalPath(
                BytePath::new(control.as_os_str().as_bytes().to_vec()).unwrap(),
            ),
        },
        access: JournalAccess::Writer(JournalWriterAuthority {
            run_id,
            writer_instance_id: "creator".into(),
            host_fingerprint: "test".into(),
            supervisor_version: "test".into(),
            acquired_at: 0,
            renewed_at: 0,
            lease_epoch: umbra_core::LeaseEpoch(epoch),
            fencing: JournalFencingEvidence::Fenced {
                mechanism: "test".into(),
                evidence: vec![],
            },
        }),
        format: JournalFormatPolicy {
            readable_versions: vec![1],
            write_version: 1,
        },
    };
    request
}
