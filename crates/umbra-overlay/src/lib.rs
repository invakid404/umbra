//! Storage-independent MVP overlay with explicit runtime and immutable-base injection.
//!
//! Reads prefer the shadow, respect whiteouts, then consult the immutable base.
//! Ordinary writes require journaled materialisation into the selected shadow.
//! Local selected-mount operations return a runtime native action before preparation.
//! Mount facts are injected; the crate performs no direct host filesystem I/O
//! and selects no backend.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub use umbra_core::{
    AbortReason, Checkpoint, CheckpointRequest, CommitReceipt, FailedRunRequest, FinishRunReceipt,
    FinishRunRequest, OperationId, OperationOutcome, PreparedAction, WriterLease,
};
use umbra_core::{
    BytePath, FdState, FsOp, MapFlags, ProcessContext, ResolvedAction, Result, RoutedRequest,
    TracedFd,
};
pub use umbra_journal::Journal;
pub use umbra_storage::{
    ApprovedBaseObject, RequestContext, Storage, StorageCapabilities, StoragePath,
};

/// A checked binding in the run. A materialized directory can have
/// different logical and kernel identities.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StartingDirectory {
    /// Canonical name in the run's view.
    pub logical: BytePath,
    /// Identity of the visible directory.
    pub object: umbra_core::ObjectId,
    /// Absolute kernel name.
    pub physical: umbra_core::PhysicalPath,
    /// Identity to compare with the stopped child.
    pub kernel_object: umbra_core::ObjectId,
    /// Routed ancestor identities, from the logical root to the parent.
    pub ancestors: Option<Vec<umbra_core::ObjectId>>,
}

/// Caller errors are distinct from a failed lookup service.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StartLookup {
    /// A visible directory.
    Found(StartingDirectory),
    /// A missing component or whiteout.
    Missing,
    /// A component was not a directory.
    NotDirectory,
    /// Search permission was denied.
    Denied,
    /// Link traversal exceeded the limit.
    Loop,
    /// The caller supplied a component the host rejected for length.
    NameTooLong,
}

/// Object-safe namespace contract from the handoff.
///
/// Resolution produces a plan; it must not copy up, change whiteouts, or perform
/// any other unjournaled mutation. The supervisor must deny/stop on an error.
pub trait NamespaceResolver {
    /// Classify the run view of one absolute launch path.
    fn base_script(
        &mut self,
        _context: &ProcessContext,
        _path: &BytePath,
    ) -> Result<umbra_core::ScriptView> {
        Ok(umbra_core::ScriptView::Unverified)
    }

    /// Look up a spawn operand without staging an operation.
    fn starting_directory(
        &mut self,
        _context: &ProcessContext,
        _path: &BytePath,
        _previous: Option<&StartingDirectory>,
    ) -> Result<StartLookup> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.spawn",
            "no starting directory lookup",
        ))
    }
    /// Resolve a candidate for publication after a native cwd change succeeds.
    /// Lookup failure does not determine the native call's answer.
    fn local_cwd_path(
        &mut self,
        _context: &ProcessContext,
        _dir: umbra_core::DirRef,
        _path: &umbra_core::BytePath,
    ) -> Result<Option<umbra_core::BytePath>> {
        Ok(None)
    }

    /// Resolve the normalized operation without performing unjournaled mutations.
    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction>;
}

/// What a program maps for a routed descriptor.
#[derive(Debug)]
pub enum Lent {
    /// This file.
    File(umbra_core::MappedFile),
    /// Umbra has no file for a valid call. The kernel still answers an invalid one.
    Refused {
        /// An empty file to ask the kernel about the arguments. `None`: there is no room for
        /// one either.
        empty: Option<umbra_core::MappedFile>,
        /// Why there is none.
        reason: umbra_core::UmbraError,
        /// Only room for a local copy is missing.
        room: bool,
    },
}

/// Transaction lifecycle; errors require retaining a stopped or recovery-required run.
pub trait NamespaceSession: NamespaceResolver {
    /// Capture the verified copy origin and any run-local creation at open.
    fn lock_origin(&self, state: &FdState) -> (umbra_core::ObjectId, Option<OperationId>) {
        (state.object, None)
    }

    /// Name the local folder for the views of mapped files. It is removed when the run
    /// completes, and kept on every other end.
    fn set_mapped_views(&mut self, _folder: std::path::PathBuf) {}
    /// The local file a program maps for a routed descriptor, or the errno of a bad one.
    fn lend_mapping(
        &mut self,
        _context: &ProcessContext,
        _fd: umbra_core::TracedFd,
        _shared: bool,
    ) -> Result<std::result::Result<Lent, umbra_core::Errno>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "mmap",
            "mapping of routed file",
        ))
    }
    /// The program's `mmap` of a lent file is over, and `worked` says whether it mapped.
    /// `true`: the run changed the file meanwhile, so the mapping must be made again.
    fn mapping_reported(
        &mut self,
        _context: &ProcessContext,
        _fd: umbra_core::TracedFd,
        _worked: bool,
    ) -> Result<bool> {
        Ok(false)
    }
    /// After `resolve` refused the first change of a file whose unchanged host bytes
    /// programs map: that file, and the name for its new view. Once every mapping shows the
    /// view, report [`NamespaceSession::mapping_moved`] and resolve the same call again.
    fn mapping_to_move(
        &mut self,
    ) -> Result<Option<(umbra_core::MappedFile, umbra_core::BytePath)>> {
        Ok(None)
    }
    /// Every mapping shows the view now.
    fn mapping_moved(&mut self) -> Result<()> {
        Ok(())
    }
    /// The views that programs can have stored to.
    fn mapped_views(&self) -> Result<Vec<umbra_core::BytePath>> {
        Ok(vec![])
    }
    /// An `msync` worked on these byte ranges of views: bring them to stable storage.
    fn sync_mapped(
        &mut self,
        _ranges: &[(umbra_core::BytePath, u64, u64)],
    ) -> Result<Option<umbra_core::Errno>> {
        Ok(None)
    }
    /// Rebind surviving directory views after exec or child descriptor inheritance.
    fn inherit_listings(
        &mut self,
        _source: umbra_core::TaskId,
        _generation: u64,
        _survivors: &ProcessContext,
    ) {
    }

    /// A successful dup or dup2 can exchange identical descriptor views
    /// without passing through resolve, even for two independent opens.
    fn descriptor_alias_changed(&mut self) {}

    /// Replace the target's listing binding when a routed descriptor is duplicated.
    fn duplicate_listing(
        &mut self,
        _context: &ProcessContext,
        _source: TracedFd,
        _target: TracedFd,
    ) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.dup",
            "provider cannot share directory position",
        ))
    }

    /// Starting entry and whether this pending page exhausts the snapshot.
    fn directory_page(&self, _id: OperationId) -> Result<(u64, bool)> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.directory_page",
            "no directory cursor",
        ))
    }

    /// Resolve a getcwd sizing or copy request separately from read(2).
    /// Neither a null sizing query nor an arbitrary caller capacity describes
    /// a valid read buffer. The implementation verifies the actual answer.
    fn query_routed_cwd(
        &mut self,
        _context: &ProcessContext,
        _request: RoutedRequest,
    ) -> Result<ResolvedAction> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.getcwd",
            "provider cannot answer logical getcwd",
        ))
    }

    /// Install a checked starting directory before publishing a spawned child.
    fn install_routed_directory(
        &mut self,
        _task: umbra_core::TaskId,
        _start: &StartingDirectory,
    ) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.spawn",
            "cannot install a routed directory",
        ))
    }
    /// Enable starting directory actions for an interposed NFS launch.
    fn set_routed_chdir(&mut self, _enabled: bool) {}
    /// Copy the parent's pinned directory while the new child is stopped.
    fn inherit_routed_directory(
        &mut self,
        _task: umbra_core::TaskId,
        _parent: Option<umbra_core::TaskId>,
    ) {
    }
    /// Drop the directory pin on process exit.
    fn release_routed_directory(&mut self, _task: umbra_core::TaskId) {}
    /// Pin the routed launch directory before the program can change it.
    fn bind_routed_start(&mut self, _cwd: &BytePath) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.routed_cwd",
            "provider cannot verify a routed launch directory",
        ))
    }

    /// Enable native directory records only for local development sessions.
    fn set_local_descriptors(&mut self, _enabled: bool) {}

    /// Forward [`Storage::stop_provider`] and [`Journal::stop_provider`] under one
    /// `ceiling`. The run's store and journal keep what they hold.
    fn stop_providers(&mut self, _ceiling: std::time::Instant) {}

    /// Versioned metadata contracts implemented by this namespace session.
    fn filesystem_metadata_capabilities(&self) -> &'static [&'static str] {
        &[]
    }
    /// Query logical filesystem metadata after resolving the input identity.
    /// The caller owns output copyout and must validate the response token.
    fn filesystem_metadata(
        &mut self,
        _context: &ProcessContext,
        _operation: &FsOp,
        _token: umbra_core::FilesystemQueryToken,
    ) -> Result<std::result::Result<umbra_core::FilesystemReply, umbra_core::Errno>> {
        Ok(Err(umbra_core::Errno(45)))
    }
    /// Read the exact logical target, following ancestors but not the final symlink.
    fn read_link(&mut self, _path: &StoragePath) -> Result<BytePath> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.read_link",
            "provider does not expose typed readlink",
        ))
    }
    /// Return logical metadata, optionally following the final symlink.
    fn stat(&mut self, _path: &StoragePath, _follow: bool) -> Result<umbra_core::BlobStat> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.stat",
            "provider does not expose typed stat",
        ))
    }
    /// Bind the next ReadLink syscall's buffer; returns bytes without a NUL terminator.
    /// Every resolution attempt consumes the binding before checking idle state,
    /// including failures and unrelated operations. Zero capacity writes nothing.
    fn set_readlink_buffer(&mut self, _address: u64, _len: u32) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.readlink_buffer",
            "provider does not support readlink buffers",
        ))
    }
    /// Bind the runtime details of the next *routed* operation; see
    /// [`RoutedRequest`]. Consumed on resolution, including a failed one.
    ///
    /// Defaulted to a refusal rather than to a no-op, and that distinction is the
    /// point: a provider that silently accepted the binding and ignored it would
    /// resolve a routed `Write` with no bytes, or answer a routed `Open` with
    /// descriptor zero. Both are wrong answers rather than refusals, which is the
    /// shape this codebase refuses elsewhere.
    ///
    /// **The IPC namespace provider inherits this default and does not carry
    /// routing.** That is not a hidden gap: `run` and `resume` refuse a registry
    /// declaring a `namespace` role outright (`admit_run`, "this supervisor does
    /// not yet route a run to a configured namespace provider"), so the only
    /// reachable implementation is the in-process [`Overlay`] this crate builds.
    /// A future namespace provider has to implement this, and it will be told so
    /// by this refusal rather than by a corrupted run.
    fn set_routed_request(&mut self, _request: RoutedRequest) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.routed_request",
            "provider does not support userspace-routed operations",
        ))
    }
    /// The descriptor binding the last [`NamespaceResolver::resolve`] produced
    /// for a routed `Open`, or `None` when it resolved something else.
    ///
    /// The caller owns [`ProcessContext::fds`] and inserts this after the
    /// operation's outcome has been *observed* successful, never before. It is
    /// read from the namespace rather than assembled by the caller because the
    /// binding carries the object identity the namespace resolved the path to,
    /// and a caller inventing one would put a fabricated identity in the process
    /// context -- where the directory-cursor key reads it.
    fn routed_descriptor(&self) -> Result<Option<(TracedFd, FdState)>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.routed_descriptor",
            "provider does not support userspace-routed operations",
        ))
    }
    /// The metadata the last [`NamespaceResolver::resolve`] produced for a
    /// routed `Fstat`, or `None` when it resolved something else.
    ///
    /// The companion to `routed_descriptor`, and read the same way: after
    /// `resolve`, by the caller that owns the tracee. It exists because the
    /// namespace resolves *what* the answer is while only the caller's ABI knows
    /// what a native `stat` image looks like, and [`umbra_core::EmulatedResult`]
    /// carries bytes -- so the typed answer has to leave the namespace beside
    /// the action rather than inside it.
    ///
    /// Defaulted to a refusal rather than to `None` for `set_routed_request`'s
    /// reason: a provider that answered `None` would have its caller write an
    /// untouched `struct stat` into the tracee and report success, which is a
    /// wrong answer rather than a refusal.
    fn routed_stat(&self) -> Result<Option<umbra_core::BlobStat>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.routed_stat",
            "provider does not support userspace-routed operations",
        ))
    }
    /// The absolute logical directory the last [`NamespaceResolver::resolve`]
    /// produced for a routed `Chdir`, or `None` when it resolved something else.
    ///
    /// The third member of the `routed_descriptor` / `routed_stat` family, and
    /// read exactly as they are: after `resolve`, by the caller that owns the
    /// tracee's [`ProcessContext`]. It exists because the working directory is
    /// the caller's state while *which* directory a path operand names is the
    /// namespace's answer -- the operand has been through symlink expansion,
    /// whiteout traversal and the logical-root containment check, none of which
    /// the caller can redo. `fchdir` needs no such channel: its answer is
    /// already in the caller's hands, on the descriptor's own binding.
    ///
    /// Defaulted to a refusal rather than to `None`, for `routed_stat`'s reason:
    /// a provider that answered `None` here would have its caller report a
    /// successful `chdir` to the tracee while leaving the logical working
    /// directory where it was -- a wrong answer rather than a refusal, and
    /// precisely the split anchor that routing this call exists to close.
    fn routed_cwd(&self) -> Result<Option<BytePath>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.routed_cwd",
            "provider does not support userspace-routed operations",
        ))
    }
    /// The position after an append write, when the pending call is one.
    fn routed_end(&self) -> Option<u64> {
        None
    }
    /// The most bytes of one short write.
    fn routed_bound(&self) -> Result<u64> {
        Ok(umbra_core::MAX_IO_BYTES as u64)
    }
    /// Inject native stat layout and the current syscall's output-buffer binding.
    fn set_stat_encoder(&mut self, _encoder: Box<dyn StatEncoder>) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.stat_encoder",
            "provider does not support stat encoding",
        ))
    }
    /// Inject native directory encoding and the current syscall's output-buffer binding.
    /// The encoder owns ABI knowledge; the overlay owns merged names and continuation.
    fn set_directory_encoder(&mut self, _encoder: Box<dyn DirectoryEncoder>) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.directory_encoder",
            "provider does not support directory encoding",
        ))
    }
    /// Bind already-open, same-run storage/journal sessions and an approved immutable base.
    fn bind(&mut self, _config: SessionConfig, _base: Box<dyn Base>) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.bind",
            "provider does not support runtime binding",
        ))
    }
    /// Whether this session requires recovery and is refusing every operation.
    ///
    /// The companion to `bind`, and defaulted the same way and for the same
    /// reason: binding is an in-process operation with no request on the provider
    /// wire, so a provider that cannot be bound has no verdict to report and says
    /// so rather than answering `false`. A silent `false` here would be the
    /// fail-open shape [#65](https://github.com/invakid404/umbra/issues/65) exists
    /// to remove — a caller would read "no recovery needed" from a session that
    /// was never classified at all.
    ///
    /// This reports the session's *current* state, not a stored bind-time
    /// verdict. Immediately after `bind` the two coincide, which is what a reopen
    /// reads; later a failed rollback or an unaccountable abort can also set it.
    fn requires_recovery(&self) -> Result<bool> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.requires_recovery",
            "provider does not support runtime binding",
        ))
    }
    /// Read logical bytes through the overlay without native ABI memory encoding.
    fn read_at(&mut self, _path: &StoragePath, _offset: u64, _out: &mut [u8]) -> Result<usize> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.read_at",
            "provider does not expose typed reads",
        ))
    }
    /// Return a merged snapshot page; cursors are session-bound and repeatable.
    fn list(
        &mut self,
        _path: &StoragePath,
        _cursor: Option<&umbra_core::ListCursor>,
        _limit: u32,
    ) -> Result<umbra_core::DirectoryPage> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "overlay.list",
            "provider does not expose typed directory pages",
        ))
    }
    /// Prepare journaled execution for the resolved operation.
    fn prepare(
        &mut self,
        operation: OperationId,
        action: &ResolvedAction,
    ) -> Result<PreparedAction>;
    /// Record the observed kernel or emulated outcome before commit.
    fn observe_result(&mut self, operation: OperationId, result: &OperationOutcome) -> Result<()>;
    /// Commit the prepared operation after its result has been observed.
    fn commit(&mut self, operation: OperationId) -> Result<CommitReceipt>;
    /// Reconcile or abandon the operation without claiming arbitrary writes were undone.
    fn abort(&mut self, operation: OperationId, reason: &AbortReason) -> Result<()>;
    /// Request a logical checkpoint after the caller establishes quiescence.
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint>;
    /// Inspect the exact durable generation after a lost acknowledgement.
    fn query_custody(
        &mut self,
        _run: umbra_core::RunId,
        _generation: uuid::Uuid,
    ) -> Result<umbra_core::CustodyState> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.query_custody",
            "provider does not support managed custody",
        ))
    }
    /// Persist Armed before GO.
    fn arm_custody(&mut self, _record: &umbra_core::CustodyRecord) -> Result<umbra_core::Sequence> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.arm_custody",
            "provider does not support managed custody",
        ))
    }
    /// Persist an attributable managed failure.
    fn fail_custody(
        &mut self,
        _record: &umbra_core::CustodyRecord,
    ) -> Result<umbra_core::Sequence> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.fail_custody",
            "provider does not support managed custody",
        ))
    }
    /// Prepare an exact terminal certificate while retaining authority.
    /// With confirmed cleanup the local overlay may settle a pending call;
    /// a change without an observed result requires recovery instead.
    fn prepare_finish(
        &mut self,
        _proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::Sequence> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.prepare_finish",
            "provider does not support managed custody",
        ))
    }
    /// Commit the prepared certificate before releasing authority.
    fn commit_custody(
        &mut self,
        _proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::FinishRunReceipt> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.commit_custody",
            "provider does not support managed custody",
        ))
    }
    /// Renew the injected writer lease through this session's own storage.
    ///
    /// The namespace owns its storage session, so renewal must go through it
    /// rather than a second mutable storage session opened to hold the lease.
    /// Failure means authority is lost or unproven: the caller must stop
    /// resuming tracees, not retry into a mutation.
    fn renew_writer(&mut self) -> Result<WriterLease> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.renew_writer",
            "provider does not support the managed run lifecycle",
        ))
    }
    /// Durably complete a fresh run: flush data, append and flush a completion
    /// record, close the journal, release the writer, close storage.
    ///
    /// Return a receipt only when every step succeeded. Before the completion
    /// record is durable, a failure leaves authority for failure cleanup. Once
    /// that record is durable, completion is terminal: attempt every remaining
    /// cleanup stage exactly once, including writer release and storage close,
    /// and return their errors. Withhold the receipt on any failure; subsequent
    /// failure cleanup must not repeat those terminal stages.
    fn finish_run(&mut self, _request: &FinishRunRequest) -> Result<FinishRunReceipt> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.finish_run",
            "provider does not support the managed run lifecycle",
        ))
    }
    /// Leave the run explicitly failed, preserving evidence.
    ///
    /// Never writes a completion record. Releases the writer lease only when the
    /// request carries independent evidence that the supervised tree is gone.
    fn fail_run(&mut self, _request: &FailedRunRequest) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "namespace.fail_run",
            "provider does not support the managed run lifecycle",
        ))
    }
}

/// Construct the standard namespace engine without I/O or backend selection.
///
/// The returned engine owns both sessions but is not yet bound; call
/// [`NamespaceSession::bind`] with an already-open run, its writer lease and an
/// approved base before use.
pub fn standard_namespace(
    storage: Box<dyn Storage>,
    journal: Box<dyn Journal>,
) -> Box<dyn NamespaceSession + Send> {
    Box::new(Overlay::new(storage, journal))
}

const _: Option<&dyn NamespaceResolver> = None;
const _: Option<&dyn NamespaceSession> = None;

/// Avoid a renewal round-trip on every fast provider boundary.
pub const MIN_RENEWAL_MILLIS: u64 = 100;

/// How long after a renewal the writer lease is renewed again: half the lease,
/// but not less than the minimum. The supervisor's steps and the storage pieces of
/// one call use the same interval.
pub fn renewal_interval(lease_millis: u64) -> std::time::Duration {
    std::time::Duration::from_millis((lease_millis / 2).max(MIN_RENEWAL_MILLIS))
}

/// Policy dispatch, not an executable action or proof of descriptor provenance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dispatch {
    /// Shadow first, whiteout means absent, otherwise immutable-base read.
    ReadThrough,
    /// Prepare parents/copy-up as necessary before any shadow mutation.
    Materialise,
    /// Remove a shadow name and commit a base whiteout after observed success.
    Whiteout,
    /// Merge base/shadow names with whiteouts and stable continuation semantics.
    MergeDirectory,
    /// Validate tracked descriptor/process state before emulation or execution.
    ProcessState,
}

/// Exhaustively classify normalized operations. Newly added core variants require
/// an explicit policy here instead of falling into a permissive default.
pub fn dispatch(operation: &FsOp) -> Dispatch {
    match operation {
        FsOp::Open { flags, .. } => {
            if flags.write || flags.append || flags.create || flags.truncate {
                Dispatch::Materialise
            } else {
                Dispatch::ReadThrough
            }
        }
        // Access is a probe of current permissions, never authorization for a
        // later mutation, so it reads through whatever the namespace already
        // shows rather than materialising the target.
        FsOp::Stat { .. }
        | FsOp::FstatFs { .. }
        | FsOp::Access { .. }
        | FsOp::ReadLink { .. }
        | FsOp::Read { .. }
        | FsOp::Fstat { .. }
        | FsOp::GetDescriptorFlags { .. } => Dispatch::ReadThrough,
        FsOp::Rename { .. }
        | FsOp::Link { .. }
        | FsOp::Symlink { .. }
        | FsOp::Mkdir { .. }
        | FsOp::Truncate { .. }
        | FsOp::Ftruncate { .. }
        | FsOp::Chmod { .. }
        | FsOp::Fchmod { .. }
        // An unchanged-ID request still materialises: whether the ownership
        // actually differs is not known until the object is in the shadow.
        | FsOp::Fchownat { .. }
        // And a time change materialises for the same reason a chown does: the
        // base is immutable, so the only object whose times can move is the
        // shadow's, which means the target has to be in the shadow first. An
        // all-`None` request is still classified here rather than short-circuited
        // to a read -- `dispatch` answers from the operation's *kind*, and a
        // classification that depended on the payload would make the journal
        // record for one `SetTimes` differ from another's.
        | FsOp::SetTimes { .. }
        | FsOp::Write { .. } => Dispatch::Materialise,
        FsOp::MmapFile {
            protection, flags, ..
        } => {
            if protection.write && *flags == MapFlags::Shared {
                Dispatch::Materialise
            } else {
                Dispatch::ReadThrough
            }
        }
        FsOp::Unlink { .. } => Dispatch::Whiteout,
        FsOp::ReadDir { .. } => Dispatch::MergeDirectory,
        FsOp::Chdir { .. }
        | FsOp::Fchdir { .. }
        | FsOp::Seek { .. } | FsOp::GetCwd
        | FsOp::Close { .. }
        | FsOp::Dup { .. }
        | FsOp::SetDescriptorTimes { .. }
        | FsOp::Sync { .. } => Dispatch::ProcessState,
    }
}

/// A lexical byte component. Dot and parent components are deliberately retained:
/// `symlink/..` cannot be collapsed before resolving the symlink itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Component<'a> {
    /// Empty.
    Empty,
    /// Current.
    Current,
    /// Parent.
    Parent,
    /// Name.
    Name(&'a [u8]),
}

/// Split on Unix separators without UTF-8 conversion or normalization.
///
/// Leading/trailing/repeated separators remain empty components, preserving the
/// evidence needed for absolute-root and trailing-directory semantics. This is
/// tokenization only, never containment validation or symlink resolution.
pub fn components(path: &BytePath) -> impl Iterator<Item = Component<'_>> {
    path.as_bytes()
        .split(|byte| *byte == b'/')
        .map(|part| match part {
            b"" => Component::Empty,
            b"." => Component::Current,
            b".." => Component::Parent,
            name => Component::Name(name),
        })
}

mod engine;
pub use engine::{
    Base, DirectoryEncoder, EncodedDirectory, HostEntry, Overlay, SessionConfig, StartEntry,
    StatEncoder, StorageBase, MAX_SYMLINK_EXPANSIONS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use umbra_core::{AccessFlags, AccessMode, ChownFlags, DirRef, OpenFlags, Prot, TracedFd};

    #[test]
    fn byte_components_retain_symlink_parent_and_directory_semantics() {
        let path = BytePath::new(b"/\xff//link/.././".to_vec()).unwrap();
        assert_eq!(
            components(&path).collect::<Vec<_>>(),
            vec![
                Component::Empty,
                Component::Name(b"\xff"),
                Component::Empty,
                Component::Name(b"link"),
                Component::Parent,
                Component::Current,
                Component::Empty,
            ]
        );
    }

    #[test]
    fn every_open_mutation_flag_requires_materialisation() {
        // Even read+create and truncate without an ordinary write bit cannot pass
        // through to the immutable base. Cover all normalized flag combinations.
        for bits in 0..16 {
            let op = FsOp::Open {
                dir: DirRef::Cwd,
                path: BytePath::new(b"file".to_vec()).unwrap(),
                flags: OpenFlags {
                    read: true,
                    write: bits & 1 != 0,
                    append: bits & 2 != 0,
                    create: bits & 4 != 0,
                    truncate: bits & 8 != 0,
                    ..OpenFlags::default()
                },
                mode: 0o600,
            };
            assert_eq!(
                dispatch(&op),
                if bits == 0 {
                    Dispatch::ReadThrough
                } else {
                    Dispatch::Materialise
                }
            );
        }
    }

    #[test]
    fn shared_writable_mapping_requires_shadow_but_private_mapping_does_not() {
        for flags in [MapFlags::Shared, MapFlags::Private] {
            for write in [false, true] {
                let op = FsOp::MmapFile {
                    fd: TracedFd(3),
                    protection: Prot {
                        read: true,
                        write,
                        execute: false,
                    },
                    flags,
                };
                assert_eq!(
                    dispatch(&op),
                    if write && flags == MapFlags::Shared {
                        Dispatch::Materialise
                    } else {
                        Dispatch::ReadThrough
                    }
                );
            }
        }
    }

    #[test]
    fn no_access_probe_materialises_whatever_it_asks_about() {
        // A write probe is still a probe: asking whether the object could be
        // written must not copy it up, or an `access(W_OK)` that never opens
        // anything would leave a shadow object behind. Cover every normalized
        // mode combination, the bare existence probe (all-false, F_OK)
        // included, against both flag polarities.
        for bits in 0..8 {
            for flags in 0..4 {
                let op = FsOp::Access {
                    dir: DirRef::Cwd,
                    path: BytePath::new(b"file".to_vec()).unwrap(),
                    mode: AccessMode {
                        read: bits & 1 != 0,
                        write: bits & 2 != 0,
                        execute: bits & 4 != 0,
                    },
                    flags: AccessFlags {
                        effective_ids: flags & 1 != 0,
                        follow: flags & 2 != 0,
                    },
                };
                assert_eq!(
                    dispatch(&op),
                    Dispatch::ReadThrough,
                    "mode {bits:#x} flags {flags:#x}"
                );
            }
        }
    }

    #[test]
    fn every_ownership_change_requires_materialisation() {
        // Including the pair of unchanged-ID sentinels: the request reaches the
        // overlay before anything is known about the object's current owner, so
        // it cannot be classified as a read on the strength of its arguments.
        for uid in [None, Some(0), Some(501)] {
            for gid in [None, Some(0), Some(20)] {
                for follow in [false, true] {
                    let op = FsOp::Fchownat {
                        dir: DirRef::Cwd,
                        path: BytePath::new(b"file".to_vec()).unwrap(),
                        uid,
                        gid,
                        flags: ChownFlags { follow },
                    };
                    assert_eq!(
                        dispatch(&op),
                        Dispatch::Materialise,
                        "uid {uid:?} gid {gid:?} follow {follow}"
                    );
                }
            }
        }
    }
}

/// Versioned provider protocol, server harness and trait proxy.
#[cfg(unix)]
pub mod provider;

/// Test only: order call boundaries and provider registrations in one trace.
#[cfg(feature = "descriptor-work")]
pub fn descriptor_mark(mark: &str) {
    use std::io::Write;
    if let Some(path) = std::env::var_os("UMBRA_DESCRIPTOR_WORK") {
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(format!("{mark}\n").as_bytes()).unwrap();
    }
}
