use super::*;
use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use umbra_storage_local::LocalStorage;
use uuid::Uuid;
mod custody;
mod routed_calls;
mod views;

thread_local! {
    /// What `clock_now` answers on this thread; `None` is the real clock.
    pub(super) static CLOCK: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Default)]
struct Log {
    /// Ceilings the journal's provider was asked to stop under.
    provider_stops: Vec<std::time::Instant>,
    records: Vec<JournalRecord>,
    fail_custody: bool,
    fail_flush: bool,
    fail_prepare: bool,
    fail_commit: bool,
    /// Injects a failure on the `Abort` record's append.
    ///
    /// The sibling of `fail_commit`, and it exists for the one seam
    /// [#65](https://github.com/invakid404/umbra/issues/65) moved: `abort` now
    /// writes its record *after* the unwind and the storage flush, so the append
    /// failing is the one path where the undo has already happened and been made
    /// durable while the record saying so has not. The session must poison there,
    /// and the next reopen must poison too, because a `Prepare` with no terminal
    /// record is indistinguishable from an undo that never ran.
    fail_abort: bool,
    fail_close: bool,
    closes: usize,
}
struct MemoryJournal {
    log: Arc<Mutex<Log>>,
    run: RunId,
    epoch: LeaseEpoch,
}
impl Journal for MemoryJournal {
    fn open(&mut self, _: &JournalOpenRequest) -> Result<RecoveryState> {
        Ok(recovery(self.run))
    }
    fn append(&mut self, record: &JournalRecord) -> Result<Sequence> {
        let mut log = self.log.lock().unwrap();
        if (log.fail_prepare && matches!(record.payload, JournalPayload::Prepare { .. }))
            || (log.fail_custody && matches!(record.payload, JournalPayload::Custody(_)))
            || (log.fail_commit && matches!(record.payload, JournalPayload::Commit))
            || (log.fail_abort && matches!(record.payload, JournalPayload::Abort { .. }))
        {
            return Err(error(ErrorKind::Io, "injected journal failure"));
        }
        let sequence = Sequence(log.records.len() as u64 + 1);
        let mut record = record.clone();
        record.sequence = sequence;
        log.records.push(record);
        Ok(sequence)
    }
    fn flush(&mut self, through: Sequence) -> Result<DurableSequence> {
        if self.log.lock().unwrap().fail_flush {
            return Err(error(ErrorKind::Io, "injected journal durability failure"));
        }
        // A landmine for reopen tests, and cheaper to name than to hit. Since
        // #65 `bind` seeds `last_committed` from `recovery.last_valid_sequence`,
        // so a session reopened over a journal that reports N records starts
        // with `last_committed = N` while *this* double's `records` is empty --
        // it is a fresh log, and `bind` never calls `Journal::open`. Any path
        // that flushes `self.last_committed` (`checkpoint`, notably) then trips
        // this assert with a panic that says nothing about the cause. A real
        // `FileJournal` does not care: its `flush` returns `state.last_sequence`
        // regardless of what was asked for. Tests that need both want
        // `last_valid_sequence` to match the records they intend to write.
        assert!(through.0 <= self.log.lock().unwrap().records.len() as u64);
        Ok(DurableSequence {
            run_id: self.run,
            writer_epoch: self.epoch,
            sequence: through,
        })
    }
    fn replay(
        &mut self,
        after: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        let records: Vec<_> = self
            .log
            .lock()
            .unwrap()
            .records
            .iter()
            .filter(|r| r.sequence.0 > after.0)
            .cloned()
            .map(Ok)
            .collect();
        Ok(Box::new(records.into_iter()))
    }
    fn write_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<CheckpointId> {
        Ok(checkpoint.id)
    }
    fn stop_provider(&mut self, ceiling: std::time::Instant) {
        self.log.lock().unwrap().provider_stops.push(ceiling);
    }
    fn close(&mut self) -> Result<()> {
        let mut log = self.log.lock().unwrap();
        log.closes += 1;
        if log.fail_close {
            return Err(error(ErrorKind::Io, "injected close failure"));
        }
        Ok(())
    }
}
fn recovery(run_id: RunId) -> RecoveryState {
    RecoveryState {
        custody: None,
        run_id,
        checkpoint: None,
        last_valid_sequence: Sequence(0),
        durable: None,
        pending: vec![],
        tail: JournalTailRecovery::Intact,
        // Nothing declared this run unrecoverable; see the field.
        recovery_required: false,
        mapped_stores: vec![],
        clean: true,
    }
}
fn bytes(value: &[u8]) -> BytePath {
    BytePath::new(value.to_vec()).unwrap()
}
fn context(run_id: RunId, epoch: Option<LeaseEpoch>) -> RequestContext {
    RequestContext {
        run_id,
        operation_id: OperationId(Uuid::new_v4()),
        idempotency_key: IdempotencyKey(Uuid::new_v4().to_string()),
        writer_epoch: epoch,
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
fn native(path: &BytePath) -> PathBuf {
    PathBuf::from(std::ffi::OsStr::from_bytes(path.as_bytes()))
}
struct Fixture {
    overlay: Overlay,
    process: ProcessContext,
    base_root: PathBuf,
    shadow_root: PathBuf,
    control: PathBuf,
    log: Arc<Mutex<Log>>,
    _dirs: [TempDir; 2],
}

struct BadReceipt {
    inner: LocalStorage,
    mismatch: u8,
}
impl Storage for BadReceipt {
    fn capabilities(&self) -> StorageCapabilities {
        self.inner.capabilities()
    }
    fn open_run(&mut self, request: &OpenRunRequest) -> Result<RunBinding> {
        self.inner.open_run(request)
    }
    fn acquire_writer(&mut self, request: &AcquireWriterRequest) -> Result<WriterLease> {
        self.inner.acquire_writer(request)
    }
    fn renew_writer(&mut self, lease: &WriterLease) -> Result<WriterLease> {
        self.inner.renew_writer(lease)
    }
    fn release_writer(&mut self, lease: &WriterLease) -> Result<()> {
        self.inner.release_writer(lease)
    }
    fn execute(&mut self, request: &StorageRequest) -> Result<StorageResponse> {
        if self.mismatch >= 10 {
            use umbra_core::provider::{decode, encode, Frame};
            use umbra_storage::provider::{Request, Response};
            let payload = encode(&Request::Execute {
                request: request.clone(),
            })?;
            let bytes = encode(&Frame::Request { id: 1, payload })?;
            let Frame::Request { payload, .. } = decode(&bytes)? else {
                panic!()
            };
            let Request::Execute { mut request } = decode(&payload)? else {
                panic!()
            };
            let outcome = (|| {
                match &mut request.operation {
                    StorageOperation::WriteAt {
                        offset,
                        bytes: body,
                        path,
                    } if path == &root(b"large")? => {
                        WIRE.with(|n| n.set(n.get() + bytes.len() + 4));
                        COPY_WRITES.with(|w| w.borrow_mut().push((*offset, body.len())));
                        match self.mismatch {
                            11 => return Ok(StorageResponse::WriteAt(0)),
                            12 if *offset == 0 => body.truncate(1024),
                            13 => return Err(error(ErrorKind::Io, "NOSPC")),
                            14 if *offset > 0 => return Err(error(ErrorKind::Io, "partway")),
                            _ => {}
                        }
                    }
                    StorageOperation::Stat { path }
                        if self.mismatch == 15 && path == &root(b"large")? =>
                    {
                        return Err(error(ErrorKind::Io, "failed attributes"))
                    }
                    _ => {}
                }
                self.inner.execute(&request)
            })();
            let result = outcome.and_then(|v| encode(&Response::Execute(v)));
            let Frame::Response { result, .. } =
                decode(&encode(&Frame::Response { id: 1, result })?)?
            else {
                panic!()
            };
            let Response::Execute(v) = decode(&result?)? else {
                panic!()
            };
            return Ok(v);
        }
        self.inner.execute(request)
    }
    fn close_run(&mut self) -> Result<()> {
        self.inner.close_run()
    }
    fn flush(&mut self, request: &FlushRequest) -> Result<DurabilityReceipt> {
        let mut receipt = self.inner.flush(request)?;
        match self.mismatch {
            0 => receipt.run_id = RunId(Uuid::new_v4()),
            1 => receipt.writer_epoch = LeaseEpoch(receipt.writer_epoch.0 + 1),
            2 => receipt.durability = Durability::None,
            // Not a corrupt receipt but no receipt at all: the backend refusing
            // the flush. Distinct because the two take different paths out of
            // `abort` -- this one carries the backend's own kind, while 0..=2
            // reach the engine's `ProtocolMismatch` -- and only this one models
            // a store that could not make the undo durable in the first place.
            3 => return Err(error(ErrorKind::Io, "injected flush failure")),
            10.. => COPY_FLUSHES.with(|n| n.set(n.get() + 1)),
            4 => receipt.scope = FlushScope::Data { objects: vec![] },
            _ => unreachable!(),
        }
        Ok(receipt)
    }
}

/// Every `Create` the engine asked the shadow storage for, in order.
type Creates = Arc<Mutex<Vec<(StoragePath, CreateOptions)>>>;
/// Every path the engine asked the base to stat, in order.
type BaseStats = Arc<Mutex<Vec<StoragePath>>>;
/// Every `Unlink` the engine asked the shadow storage for, with the request
/// context it carried, in order.
type Unlinks = Arc<Mutex<Vec<(StoragePath, RequestContext)>>>;
/// Switch that makes every base *directory* stat fail with this kind.
type BaseFailure = Arc<Mutex<Option<ErrorKind>>>;
/// Every `SetMetadata` the engine asked the shadow storage for, in order.
///
/// The only umask-independent, filesystem-independent view of the ownership
/// carry: on a CI runner the base tree is already owned by the test process, so
/// a successful carry leaves the shadow object's uid exactly where a *missing*
/// carry would have left it. Asserting that no `SetMetadata` was emitted, or
/// that one naming the base's uid/gid was, is what distinguishes them.
type Metadata = Arc<Mutex<Vec<(StoragePath, MetadataUpdate)>>>;
/// Switch that makes every shadow `SetMetadata` fail with this kind.
///
/// How the privilege edge case is driven without root: a real `EPERM` needs a
/// base object owned by someone else, which CI cannot create. `ErrorKind::Denied`
/// is what `umbra-storage-local` maps that `EPERM` to, so injecting the kind
/// exercises the engine's fallback on exactly the value the kernel would have
/// produced.
type MetadataFailure = Arc<Mutex<Option<ErrorKind>>>;
/// Switch that makes every shadow `RemoveDirectory` fail with this kind.
///
/// The directory analogue of the mode-based `unlink(2)` injection
/// `a_rollback_that_cannot_unlink_poisons_instead_of_claiming_success` uses. A
/// mode cannot express it: the rollback's `rmdir` and the `create` that
/// materialised the directory need the same write bit on the same parent, so
/// revoking it would fail `prepare` instead of the undo. Modelled on
/// `WatchedBase::fail_directory_stat` -- a switch the test flips *between*
/// `prepare` and `abort`, so everything before the undo runs against a healthy
/// backend.
type RemoveDirectoryFailure = Arc<Mutex<Option<ErrorKind>>>;
/// Switch that makes every shadow `Unlink` under this anchor whose path starts
/// with these bytes fail with this kind.
///
/// The `Unlink` analogue of `RemoveDirectoryFailure`, and flipped the same way --
/// between `prepare` and `abort`, so the materialisation runs against a healthy
/// backend and only the undo is refused. A mode cannot express it for the Control
/// blobs at all, and for the placeholder the mode-based injection
/// `a_rollback_that_cannot_unlink_poisons_instead_of_claiming_success` uses would
/// refuse all three.
///
/// Selective rather than blanket because the symlink undo issues *three* unlinks
/// and each sibling has to refuse exactly one of them. By prefix rather than by
/// exact path because the backing index's own name is the backend object ID the
/// test never sees -- `symlinks/objects/` is the only handle a test has on it.
type UnlinkFailure = Arc<Mutex<Option<(ErrorKind, StorageAnchor, Vec<u8>)>>>;

/// Records the `CreateOptions` the engine *requests*, which is the only
/// umask-independent view of the mode `parents` chose. `LocalStorage` materialises
/// a directory with `DirBuilder::mode`, and `mkdir(2)` masks that with the process
/// umask, so a requested `0o777` is never observable on disk under the usual
/// `umask 022` -- it lands as exactly the `0o755` the #56 defect produced. Wraps
/// `LocalStorage` and delegates, like `BadReceipt`.
struct Recorder {
    reused_directory: Arc<Mutex<Option<ObjectId>>>,
    inner: LocalStorage,
    creates: Creates,
    unlinks: Unlinks,
    metadata: Metadata,
    fail_remove_directory: RemoveDirectoryFailure,
    fail_unlink: UnlinkFailure,
    fail_metadata: MetadataFailure,
    /// Report `LocalStorage`'s capabilities with `STORAGE_OWNERSHIP_FIDELITY_V1`
    /// removed, modelling a backend that has not qualified ownership carry.
    ///
    /// Removing the name from a real backend's real set, rather than returning a
    /// hand-written `StorageCapabilities`, is deliberate: the degraded mode has
    /// to be the *same* backend minus one advertisement, or the test proves
    /// nothing about the gate.
    drop_ownership_fidelity: bool,
    /// Override the shadow backend's `storage-parent-identity-v1` advertisement
    /// independent of platform: `Some(true)` adds the name, `Some(false)`
    /// removes it, `None` leaves the backend's own answer.
    ///
    /// `LocalStorage` advertises the name on macOS and not on Linux, so an
    /// overlay test that let the platform decide would exercise a different code
    /// path on each. Forcing it makes the Case-A widening and the
    /// non-advertising fallback both testable on either host.
    force_parent_identity: Option<bool>,
    /// Report this uid/gid for these *shadow* paths on `Stat`, the shadow-side
    /// mirror of [`WatchedBase::force_owners`].
    ///
    /// `identity_at`'s Case A reads a *materialised shadow parent's* live
    /// identity, and the property under test is that the sentinel widens against
    /// that observation. Constructing a real shadow object owned by another
    /// user, or bearing a gid from a real setgid parent, needs a supplementary
    /// group and privilege CI does not portably have; reporting the identity is
    /// enough for everything decided at `resolve`, which is where the predicate
    /// lives. The empty path (`b""`) is the shadow root, so a test can pin the
    /// Case-B fallback's own answer too. Intercepts `Stat` after delegating, so
    /// only the reported uid/gid change and nothing else does.
    force_shadow_owners: Vec<(Vec<u8>, (u32, u32))>,
    /// Stand in for a backend that applies timestamps: advertise
    /// `timestamp-fidelity-v1` and serve the times locally.
    ///
    /// `LocalStorage` refuses a timestamp `SetMetadata` outright, deliberately
    /// and in the same words as `umbra-storage-nfs` and `umbra-storage-tar`, so
    /// it cannot stand in for the one backend that does apply them
    /// (`umbra-storage-nfs-userspace`). Adding the name alone would only move
    /// the refusal from `resolve` to `prepare`, which would make a `SetTimes`
    /// test assert the opposite of what it means to.
    ///
    /// So the double serves the times itself: it records the request, strips the
    /// two fields and delegates whatever is left, answering from a `Stat` when
    /// nothing is. The shadow file's real mtime therefore does **not** move, and
    /// the recorded request is what a test asserts on -- the same umask- and
    /// filesystem-independent view the ownership-carry tests already read, for
    /// the same reason.
    timestamp_fidelity: bool,
}
impl Storage for Recorder {
    fn capabilities(&self) -> StorageCapabilities {
        let mut capabilities = self.inner.capabilities();
        if self.timestamp_fidelity {
            capabilities
                .features
                .insert(capabilities::STORAGE_TIMESTAMP_FIDELITY_V1.to_owned());
        }
        if self.drop_ownership_fidelity {
            capabilities
                .features
                .remove(capabilities::STORAGE_OWNERSHIP_FIDELITY_V1);
        }
        match self.force_parent_identity {
            Some(true) => {
                capabilities
                    .features
                    .insert(capabilities::STORAGE_PARENT_IDENTITY_V1.to_owned());
            }
            Some(false) => {
                capabilities
                    .features
                    .remove(capabilities::STORAGE_PARENT_IDENTITY_V1);
            }
            None => {}
        }
        capabilities
    }
    fn open_run(&mut self, request: &OpenRunRequest) -> Result<RunBinding> {
        self.inner.open_run(request)
    }
    fn acquire_writer(&mut self, request: &AcquireWriterRequest) -> Result<WriterLease> {
        self.inner.acquire_writer(request)
    }
    fn renew_writer(&mut self, lease: &WriterLease) -> Result<WriterLease> {
        self.inner.renew_writer(lease)
    }
    fn release_writer(&mut self, lease: &WriterLease) -> Result<()> {
        self.inner.release_writer(lease)
    }
    fn execute(&mut self, request: &StorageRequest) -> Result<StorageResponse> {
        STORE_REQUESTS.with(|n| n.set(n.get() + 1));
        if let StorageOperation::Stat { path } = &request.operation {
            PREFIX_STATS.with_borrow_mut(|stats| {
                if let Some(stats) = stats {
                    stats.push(path.clone())
                }
            });
        }
        let mode = PACE.with(|v| v.borrow().0);
        if !mode.is_empty() {
            match &request.operation {
                StorageOperation::Stat { path }
                    if path.anchor() == StorageAnchor::Root
                        && (if mode == "cursor" {
                            path.as_bytes().is_empty()
                        } else {
                            matches!(path.as_bytes(), b"a" | b"b")
                        }) =>
                {
                    PACE.with(|v| v.borrow_mut().2 += 1)
                }
                StorageOperation::List {
                    path,
                    cursor,
                    limit,
                } if path == &root(b"")? => {
                    PACE.with(|v| v.borrow_mut().1 += 1);
                    if mode == "error" && cursor.is_some() {
                        return Err(error(ErrorKind::Io, "list failure"));
                    }
                    let mut req = request.clone();
                    req.operation = StorageOperation::List {
                        path: path.clone(),
                        cursor: cursor.clone(),
                        limit: if mode == "single" { *limit } else { 1 },
                    };
                    let StorageResponse::List(mut page) = self.inner.execute(&req)? else {
                        panic!()
                    };
                    if cursor.is_none() {
                        let mut old = page.entries[0].clone();
                        if mode == "gone" || mode == "duplicate" || mode == "link" {
                            old.name = bytes(if mode == "gone" { b"z" } else { b"c" });
                            page.entries.push(old);
                        }
                    } else if mode == "replaced" && page.entries[0].name.as_bytes() == b"b" {
                        let StorageResponse::Stat(stale) = self.inner.execute(&StorageRequest {
                            context: request.context.clone(),
                            operation: StorageOperation::Stat { path: root(b"a")? },
                        })?
                        else {
                            panic!()
                        };
                        page.entries[0].stat = stale;
                    }
                    if mode == "bulk" && page.entries[0].name.as_bytes() == b"c" {
                        page.entries[0].stat.link_count = 7;
                    }
                    return Ok(StorageResponse::List(page));
                }
                _ => {}
            }
        }
        match &request.operation {
            StorageOperation::Create { path, options } => self
                .creates
                .lock()
                .unwrap()
                .push((path.clone(), options.clone())),
            StorageOperation::Unlink { path } => {
                self.unlinks
                    .lock()
                    .unwrap()
                    .push((path.clone(), request.context.clone()));
                // Recorded first and refused before delegating, so the sibling
                // that injected this sees both the attempt and the object the
                // engine could not remove, still standing.
                if let Some((kind, anchor, prefix)) = self.fail_unlink.lock().unwrap().as_ref() {
                    if path.anchor() == *anchor && path.as_bytes().starts_with(prefix) {
                        return Err(UmbraError::new(
                            *kind,
                            "test-storage",
                            "injected unlink failure",
                        ));
                    }
                }
            }
            StorageOperation::SetMetadata { path, update } => {
                self.metadata
                    .lock()
                    .unwrap()
                    .push((path.clone(), update.clone()));
                // Recorded first and refused before delegating, so a test can
                // assert both that the carry was attempted and that the object
                // kept the ownership the create gave it.
                if let Some(kind) = *self.fail_metadata.lock().unwrap() {
                    return Err(UmbraError::new(
                        kind,
                        "test-storage",
                        "injected set_metadata failure",
                    ));
                }
                // Serve the times here rather than pass them to a backend that
                // refuses them. See `Recorder::timestamp_fidelity`.
                if self.timestamp_fidelity
                    && (update.accessed_nanos.is_some() || update.modified_nanos.is_some())
                {
                    let rest = MetadataUpdate {
                        accessed_nanos: None,
                        modified_nanos: None,
                        ..update.clone()
                    };
                    let names_nothing_else =
                        rest.mode.is_none() && rest.uid.is_none() && rest.gid.is_none();
                    let response = self.inner.execute(&StorageRequest {
                        context: request.context.clone(),
                        operation: if names_nothing_else {
                            StorageOperation::Stat { path: path.clone() }
                        } else {
                            StorageOperation::SetMetadata {
                                path: path.clone(),
                                update: rest,
                            }
                        },
                    })?;
                    return Ok(match response {
                        StorageResponse::Stat(stat) => StorageResponse::MetadataSet(stat),
                        other => other,
                    });
                }
            }
            // Refused before delegating, so the directory the engine could not
            // remove is still standing when the test looks for it.
            StorageOperation::RemoveDirectory { .. } => {
                if let Some(kind) = *self.fail_remove_directory.lock().unwrap() {
                    return Err(UmbraError::new(
                        kind,
                        "test-storage",
                        "injected remove_directory failure",
                    ));
                }
            }
            _ => {}
        }
        let response = self.inner.execute(request)?;
        // Override the reported owner of a forced shadow path, after delegating,
        // so `identity_at`'s Case-A read of a materialised shadow parent sees the
        // identity the test named. Only uid/gid change; kind, mode and everything
        // else are the backend's own answer. When `force_shadow_owners` is empty
        // this is a no-op and the response passes straight through.
        if let StorageOperation::Stat { path } = &request.operation {
            if let StorageResponse::Stat(stat) = &response {
                if let (true, Some(id)) = (
                    path == &root(b"dir")?,
                    *self.reused_directory.lock().unwrap(),
                ) {
                    let mut stat = stat.clone();
                    stat.object_id = id;
                    return Ok(StorageResponse::Stat(stat));
                }
                if let Some((_, (uid, gid))) = self.force_shadow_owners.iter().find(|(name, _)| {
                    path.anchor() == StorageAnchor::Root && name.as_slice() == path.as_bytes()
                }) {
                    let mut stat = stat.clone();
                    stat.uid = *uid;
                    stat.gid = *gid;
                    return Ok(StorageResponse::Stat(stat));
                }
            }
        }
        Ok(response)
    }
    fn close_run(&mut self) -> Result<()> {
        self.inner.close_run()
    }
    fn flush(&mut self, request: &FlushRequest) -> Result<DurabilityReceipt> {
        self.inner.flush(request)
    }
}

/// Records every path the engine asks the base about, so a test can assert on
/// which paths reached the base at all -- the anchor guard in
/// `shadow_parent_mode` is a claim about exactly that. `force_directory_mode`
/// additionally reports an unmasked `st_mode` for directories, the way a `Base`
/// that does not mask its own stat would; `LocalStorage` masks in its own
/// `metadata()` helper (`mode: meta.mode() & 0o7777`), so there is no other way
/// to exercise the engine's own mask.
struct WatchedBase {
    inner: StorageBase,
    stats: BaseStats,
    force_directory_mode: Option<u32>,
    fail_directory_stat: BaseFailure,
    /// Report this uid/gid for every base object.
    ///
    /// A base owned by another user is the ordinary case for an overlay and the
    /// one CI cannot construct: creating a root-owned file needs root. Reporting
    /// the ownership is enough for everything decided *before* the chown --
    /// which is where the sentinel refusal lives -- and the chown itself is
    /// driven separately by `MetadataFailure`.
    force_owner: Option<(u32, u32)>,
    /// Report this uid/gid for these base paths only, overriding `force_owner`.
    ///
    /// The blanket switch above cannot express the property Axis 5 actually
    /// delivers: ownership carry is decided **per object**, so demonstrating it
    /// needs two targets with *opposite* answers reached through one engine,
    /// one backend and one base. A whole-fixture owner gives every object the
    /// same answer, which two fixtures can only put side by side, never in one
    /// run.
    force_owners: Vec<(Vec<u8>, (u32, u32))>,
}
impl Base for WatchedBase {
    fn stat(&mut self, path: &StoragePath) -> Result<BlobStat> {
        count_base_request();
        self.stats.lock().unwrap().push(path.clone());
        let mut stat = self.inner.stat(path)?;
        // Path-specific first, so a fixture can carve one object out of a
        // blanket owner, or name owners for some objects and leave the rest as
        // the real filesystem reports them.
        if let Some((_, (uid, gid))) = self
            .force_owners
            .iter()
            .find(|(name, _)| name.as_slice() == path.as_bytes())
        {
            stat.uid = *uid;
            stat.gid = *gid;
        } else if let Some((uid, gid)) = self.force_owner {
            stat.uid = uid;
            stat.gid = gid;
        }
        if stat.kind == ObjectKind::Directory {
            // Switchable so a test can let `resolve` run against a healthy base
            // and fail only the stat `shadow_parent_mode` makes during `prepare`.
            if let Some(kind) = *self.fail_directory_stat.lock().unwrap() {
                return Err(UmbraError::new(kind, "test-base", "injected base failure"));
            }
            if let Some(mode) = self.force_directory_mode {
                stat.mode = mode;
            }
        }
        Ok(stat)
    }
    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        count_base_request();
        self.inner.read_link(path)
    }
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        count_base_request();
        self.inner.read_at(path, offset, out)
    }
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage> {
        count_base_request();
        self.inner.list(path, cursor, limit)
    }
    fn physical_path(&self, path: &StoragePath) -> Result<PhysicalPath> {
        count_base_request();
        self.inner.physical_path(path)
    }
}

/// Optional fixture wiring. Defaults reproduce `Fixture::new` exactly.
#[derive(Default)]
struct Setup<'a> {
    /// Durability-receipt corruption variant for `BadReceipt`.
    mismatch: Option<u8>,
    /// `chmod` applied to base paths once they are populated and before the base
    /// is frozen. `create_dir_all` goes through `mkdir(2)` and so cannot express
    /// a mode the umask would strip; `set_permissions` is `chmod(2)` and can.
    base_modes: &'a [(&'a [u8], u32)],
    /// Capture requested `CreateOptions`.
    creates: Option<Creates>,
    /// Capture `Unlink` requests and the context they carried.
    unlinks: Option<Unlinks>,
    /// Capture the paths the base is asked about.
    base_stats: Option<BaseStats>,
    reused_directory: Arc<Mutex<Option<ObjectId>>>,
    /// Report this unmasked `st_mode` for every base directory.
    force_directory_mode: Option<u32>,
    /// Handle the test flips to make base directory stats fail.
    fail_directory_stat: Option<BaseFailure>,
    /// Handle the test flips to make shadow directory removals fail.
    fail_remove_directory: Option<RemoveDirectoryFailure>,
    /// Handle the test flips to make selected shadow unlinks fail.
    fail_unlink: Option<UnlinkFailure>,
    /// Capture the `SetMetadata` requests the engine issues.
    metadata: Option<Metadata>,
    /// Handle the test flips to make shadow `SetMetadata` fail.
    fail_metadata: Option<MetadataFailure>,
    /// Advertise the shadow backend's capabilities without ownership fidelity.
    drop_ownership_fidelity: bool,
    /// Advertise `timestamp-fidelity-v1` and serve the times in the double; see
    /// [`Recorder::timestamp_fidelity`].
    timestamp_fidelity: bool,
    /// Report this uid/gid for every base object.
    force_owner: Option<(u32, u32)>,
    /// Report this uid/gid for these base paths only, overriding `force_owner`.
    force_owners: &'a [(&'a [u8], (u32, u32))],
    /// Override the shadow backend's parent-identity advertisement (see
    /// `Recorder::force_parent_identity`).
    force_parent_identity: Option<bool>,
    /// Report this uid/gid for these *shadow* paths (see
    /// `Recorder::force_shadow_owners`); `b""` is the shadow root.
    force_shadow_owners: &'a [(&'a [u8], (u32, u32))],
}

impl Fixture {
    fn new(files: &[(&[u8], &[u8])]) -> Self {
        Self::build(files, Setup::default())
    }
    fn with_bad_receipt(files: &[(&[u8], &[u8])], mismatch: Option<u8>) -> Self {
        Self::build(
            files,
            Setup {
                mismatch,
                ..Setup::default()
            },
        )
    }
    fn with_base_modes(files: &[(&[u8], &[u8])], base_modes: &[(&[u8], u32)]) -> Self {
        Self::build(
            files,
            Setup {
                base_modes,
                ..Setup::default()
            },
        )
    }
    fn build(files: &[(&[u8], &[u8])], setup: Setup) -> Self {
        let mismatch = setup.mismatch;
        let base_dir = tempfile::tempdir().unwrap();
        let shadow_dir = tempfile::tempdir().unwrap();
        let (mut base, base_binding, base_lease) = open_storage(&base_dir);
        let base_root = native(base_binding.root.physical_path.as_ref().unwrap());
        for (name, content) in files {
            let file = base_root.join(std::ffi::OsStr::from_bytes(name));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        // After the tree exists and before the base is frozen. `chmod(2)` is not
        // umask-filtered, so this is the only way to give a base directory a mode
        // `create_dir_all` could not have produced.
        for (name, mode) in setup.base_modes {
            let path = base_root.join(std::ffi::OsStr::from_bytes(name));
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).unwrap();
            assert_eq!(
                mode_of(&path),
                *mode,
                "base fixture mode was not applied verbatim"
            );
        }
        base.release_writer(&base_lease).unwrap();
        let base = StorageBase::new(
            Box::new(base),
            base_binding.clone(),
            context(base_binding.run_id, None),
        )
        .unwrap();
        let (shadow, binding, lease) = open_storage(&shadow_dir);
        let shadow_root = native(binding.root.physical_path.as_ref().unwrap());
        let control = native(binding.control.physical_path.as_ref().unwrap());
        let log = Arc::new(Mutex::new(Log::default()));
        let journal = MemoryJournal {
            log: log.clone(),
            run: binding.run_id,
            epoch: lease.epoch,
        };
        let config = SessionConfig {
            context: context(binding.run_id, Some(lease.epoch)),
            recovery: recovery(binding.run_id),
            binding,
            lease,
        };
        let storage: Box<dyn Storage> = match (
            mismatch,
            setup
                .creates
                .clone()
                .or_else(|| setup.unlinks.clone().map(|_| Creates::default()))
                .or_else(|| {
                    setup
                        .fail_remove_directory
                        .clone()
                        .map(|_| Creates::default())
                })
                .or_else(|| setup.fail_unlink.clone().map(|_| Creates::default()))
                .or_else(|| setup.metadata.clone().map(|_| Creates::default()))
                .or_else(|| setup.fail_metadata.clone().map(|_| Creates::default()))
                .or_else(|| setup.drop_ownership_fidelity.then(Creates::default))
                .or_else(|| setup.timestamp_fidelity.then(Creates::default))
                .or_else(|| setup.force_parent_identity.map(|_| Creates::default()))
                .or_else(|| (!setup.force_shadow_owners.is_empty()).then(Creates::default)),
        ) {
            (Some(mismatch), creates) => {
                // `BadReceipt` does not record, so a caller asking for both would
                // get a silently empty recorder and a vacuously passing
                // assertion. No test needs either combination; say so loudly
                // rather than let a future one pass for the wrong reason. The
                // binding covers `unlinks`, `fail_remove_directory` and
                // `fail_unlink` as well, because a recorder is built for any of
                // the four.
                debug_assert!(
                    creates.is_none(),
                    "Setup::creates, Setup::unlinks, Setup::fail_remove_directory and Setup::fail_unlink are ignored when a bad receipt is requested"
                );
                Box::new(BadReceipt {
                    inner: shadow,
                    mismatch,
                })
            }
            (None, Some(creates)) => Box::new(Recorder {
                inner: shadow,
                reused_directory: setup.reused_directory,
                creates,
                unlinks: setup.unlinks.unwrap_or_default(),
                metadata: setup.metadata.unwrap_or_default(),
                fail_remove_directory: setup.fail_remove_directory.unwrap_or_default(),
                fail_unlink: setup.fail_unlink.unwrap_or_default(),
                fail_metadata: setup.fail_metadata.unwrap_or_default(),
                drop_ownership_fidelity: setup.drop_ownership_fidelity,
                timestamp_fidelity: setup.timestamp_fidelity,
                force_parent_identity: setup.force_parent_identity,
                force_shadow_owners: setup
                    .force_shadow_owners
                    .iter()
                    .map(|(name, owner)| (name.to_vec(), *owner))
                    .collect(),
            }),
            (None, None) => Box::new(shadow),
        };
        let base: Box<dyn Base> = match (
            setup.base_stats,
            setup.force_directory_mode,
            setup.fail_directory_stat,
            setup.force_owner,
            setup.force_owners.is_empty(),
        ) {
            (None, None, None, None, true) => Box::new(base),
            (stats, force_directory_mode, fail_directory_stat, force_owner, _) => {
                Box::new(WatchedBase {
                    inner: base,
                    stats: stats.unwrap_or_default(),
                    force_directory_mode,
                    fail_directory_stat: fail_directory_stat.unwrap_or_default(),
                    force_owner,
                    force_owners: setup
                        .force_owners
                        .iter()
                        .map(|(name, owner)| (name.to_vec(), *owner))
                        .collect(),
                })
            }
        };
        let mut overlay = Overlay::new(storage, Box::new(journal));
        overlay.bind(config, base).unwrap();
        overlay.set_local_descriptors(true);
        let process = ProcessContext {
            task: TaskId(TaskIdentity {
                native_id: 1,
                generation: 1,
            }),
            parent: None,
            architecture: Architecture::Aarch64,
            abi: "test".into(),
            exec_generation: 0,
            root: bytes(b"/"),
            cwd: bytes(b"/"),
            fds: BTreeMap::new(),
        };
        Self {
            overlay,
            process,
            base_root,
            shadow_root,
            control,
            log,
            _dirs: [base_dir, shadow_dir],
        }
    }
    /// Record the kernel refusal of a transaction whose action is an
    /// `Emulate`, bypassing `observe_result`.
    ///
    /// `resolve` answers `Emulate(Success)` for `Symlink` and `Mkdir` (the
    /// `Symlink | Mkdir | Unlink` arm), and `observe_result` rejects any outcome
    /// that differs from the one an emulation reported. So a *refused* one of
    /// those cannot be driven through the public sequence at all -- which is the
    /// honest form of the reachability caveat the tests using this carry: no
    /// supervisor produces this sequence today, and the property under test is
    /// the engine's own abort rule at those branches.
    ///
    /// Writing the outcome directly is what keeps those tests discriminating. An
    /// abort with no corroborated outcome poisons regardless of what `rollback`
    /// holds, so without this the reconciling cases could not be driven at all and
    /// the poisoning ones -- the three
    /// `a_symlink_rollback_that_cannot_unlink_…_poisons` siblings, whose subject
    /// is a removal that *failed* -- would pass for the wrong reason.
    ///
    /// It is **not** a drop-in for `observe_result`: only the outcome field is
    /// written. The real call also appends a
    /// `JournalPayload::ObservedResult` record for a mutating plan, so a test
    /// that used this and then asserted on journal *shape* would see one record
    /// fewer than production and would be asserting a sequence the engine never
    /// emits. Nothing does that today. Most callers assert on `poisoned`, error
    /// kinds and the shadow tree;
    /// `an_uncorroborated_unlink_abort_poisons_and_still_destroys_nothing` also
    /// reads `f.log`, but for record *content* only -- that an `Abort` naming
    /// `KernelRefused` is present, and that no `Commit` is -- and a missing
    /// `ObservedResult` can falsify neither. Extend this helper to `record(..)`
    /// before adding the first assertion on journal shape rather than
    /// discovering the gap from a confusing diff.
    fn observe_emulated_refusal(&mut self, errno: Errno) {
        self.overlay.pending.as_mut().unwrap().outcome = Some(OperationOutcome::Failure(errno));
    }
    fn prepare(&mut self, op: &FsOp) -> PreparedAction {
        let action = self.overlay.resolve(&self.process, op).unwrap();
        self.overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap()
    }
    fn complete(&mut self, prepared: PreparedAction) {
        self.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success { return_value: 0 },
            )
            .unwrap();
        self.overlay.commit(prepared.operation_id).unwrap();
    }
    fn run(&mut self, op: &FsOp) {
        let prepared = self.prepare(op);
        if let ResolvedAction::Rewrite(rewrite) = &prepared.action {
            match &rewrite.operation {
                FsOp::Open { flags, .. } => {
                    let path = native(&rewrite.paths[0].path.0);
                    fs::OpenOptions::new()
                        .read(flags.read)
                        .write(flags.write)
                        .append(flags.append)
                        .truncate(flags.truncate)
                        .create(flags.create)
                        .create_new(flags.exclusive)
                        .open(path)
                        .unwrap();
                }
                FsOp::Rename { .. } => {
                    fs::rename(
                        native(&rewrite.paths[0].path.0),
                        native(&rewrite.paths[1].path.0),
                    )
                    .unwrap();
                }
                FsOp::Stat { .. } => {
                    fs::metadata(native(&rewrite.paths[0].path.0)).unwrap();
                }
                _ => panic!("unexpected rewrite"),
            }
        }
        self.complete(prepared);
    }
    /// A program maps this unchanged file, shared.
    fn lend(&mut self, fd: TracedFd) -> FdState {
        let views = self.shadow_root.with_file_name("views");
        self.overlay.set_mapped_views(views);
        let lent = self.overlay.lend_mapping(&self.process, fd, true);
        let Ok(Ok(Lent::File(file))) = lent else {
            panic!("{lent:?}")
        };
        assert!(file.object.is_some() && !file.write);
        self.process.fds[&fd].clone()
    }
    fn read(&mut self, name: &[u8]) -> Result<Vec<u8>> {
        let mut buffer = vec![0; 128];
        let count = self.overlay.read_at(&root(name)?, 0, &mut buffer)?;
        buffer.truncate(count);
        Ok(buffer)
    }
}
fn positioned_fixture() -> Fixture {
    let mut f = Fixture::new(&[(b"seed", b"original")]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    let object = f
        .overlay
        .lookup(&root(b"seed").unwrap())
        .unwrap()
        .0
        .object_id;
    f.process.fds.insert(
        TracedFd(4096),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/seed")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 1,
        },
    );
    f
}

/// `O_RDONLY|O_APPEND` writes nothing, so a shared mapping of the host's file does
/// not stand in its way. An open that can write still ends the run.
#[test]
fn routed_append_open_without_write_access_leaves_a_shared_mapping() {
    let mut f = positioned_fixture();
    f.lend(TracedFd(4096));
    let open = |flags| FsOp::Open {
        dir: DirRef::Cwd,
        path: bytes(b"seed"),
        flags,
        mode: 0,
    };
    let read = OpenFlags {
        read: true,
        append: true,
        ..Default::default()
    };
    let write = OpenFlags {
        write: true,
        ..read
    };
    let request = |f: &mut Fixture| {
        f.overlay
            .set_routed_request(RoutedRequest {
                descriptor: Some(Ok(TracedFd(4097))),
                ..Default::default()
            })
            .unwrap()
    };
    request(&mut f);
    let refused = f.overlay.resolve(&f.process, &open(write)).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
    assert_eq!(refused.context, "shadow of shared mapped file");

    request(&mut f);
    let action = f.overlay.resolve(&f.process, &open(read)).unwrap();
    let ResolvedAction::Emulate(answer) = &action else {
        panic!("{action:?}")
    };
    assert_eq!(
        answer.outcome,
        OperationOutcome::Success { return_value: 4097 }
    );
    let id = OperationId(Uuid::new_v4());
    f.overlay.prepare(id, &action).unwrap();
    assert_eq!(fs::read_dir(&f.shadow_root).unwrap().count(), 0);
}

// Replace the selected name only after resolution has accepted an unrelated file.
fn mapped_prepare_swap(op: FsOp, replaced: &str) {
    let mut f = positioned_fixture();
    let state = f.lend(TracedFd(4096));
    for name in ["src", "dst"] {
        fs::write(f.base_root.join(name), b"unmapped").unwrap();
    }
    if matches!(op, FsOp::Rename { .. }) {
        // Routed rename of unrelated files normally returns ENOTSUP at
        // resolve. Exercise the common prepare path with a rewrite-capable
        // binding and the same mapped identity already registered.
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
    } else {
        f.overlay
            .set_routed_request(RoutedRequest {
                descriptor: Some(Ok(TracedFd(4097))),
                ..Default::default()
            })
            .unwrap();
    }
    let action = f.overlay.resolve(&f.process, &op).unwrap();
    fs::hard_link(f.base_root.join("seed"), f.base_root.join("new")).unwrap();
    fs::rename(f.base_root.join("new"), f.base_root.join(replaced)).unwrap();
    let refusal = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap_err();
    assert_eq!(refusal.kind, ErrorKind::UnsupportedCapability);
    assert!(refusal.context.contains("programs map that one"));
    assert!(f.overlay.pending.is_none() && !f.overlay.poisoned);
    assert!(f.log.lock().unwrap().records.is_empty());
    assert_eq!(fs::read_dir(&f.shadow_root).unwrap().count(), 0);
    // Rebind the same backends with the still-empty recovery inventory.
    let config = f.overlay.config.take().unwrap();
    let base = f.overlay.base.take().unwrap();
    let (storage, journal) = f.overlay.into_backends();
    let mut reopened = Overlay::new(storage, journal);
    reopened.bind(config, base).unwrap();
    assert!(!reopened.poisoned);
    assert_eq!(
        reopened
            .lookup(&root(replaced.as_bytes()).unwrap())
            .unwrap()
            .0
            .object_id,
        state.object
    );
}

/// The report of a mapped host file. A failed call leaves nothing mapped. A private mapping
/// must be made again exactly if the run changed the file since the loan.
#[test]
fn mapped_report() {
    let fd = TracedFd(4096);
    let mut f = positioned_fixture();
    let object = f.process.fds[&fd].object;
    f.lend(fd);
    assert!(f.overlay.maps_host(&object), "during the loan");
    assert!(!f.overlay.mapping_reported(&f.process, fd, false).unwrap());
    assert!(!f.overlay.maps_host(&object), "after a call that failed");

    let private = |f: &mut Fixture| {
        let lent = f.overlay.lend_mapping(&f.process, fd, false);
        let Ok(Ok(Lent::File(file))) = lent else {
            panic!("{lent:?}")
        };
        file.object.is_some()
    };
    assert!(private(&mut f) && !f.overlay.maps_host(&object));
    assert!(!f.overlay.mapping_reported(&f.process, fd, true).unwrap());

    f.lend(fd);
    assert!(!f.overlay.mapping_reported(&f.process, fd, true).unwrap());
    assert!(f.overlay.maps_host(&object), "a shared mapping that worked");

    // Lent before the run's first change, and reported after it.
    assert!(private(&mut f));
    let (path, stat) = (
        root(b"seed").unwrap(),
        f.overlay.lookup(&root(b"seed").unwrap()),
    );
    f.overlay.check_mapped(&path, &stat.unwrap().0).unwrap_err();
    let (_, view) = f.overlay.mapping_to_move().unwrap().unwrap();
    fs::write(native(&view), b"run").unwrap();
    f.overlay.mapping_moved().unwrap();
    assert!(f.overlay.mapping_reported(&f.process, fd, true).unwrap());
    assert!(!private(&mut f), "the second loan is the view");
    assert!(!f.overlay.mapping_reported(&f.process, fd, true).unwrap());
}

/// The name of a file went, or shows another file, after the program opened it. A private
/// loan and the report of one name the operation, and why Umbra cannot find the file.
#[test]
fn mapped_lost_name() {
    let fd = TracedFd(4096);
    let mut wrong = Vec::new();
    for (replaced, happened) in [(false, "removed while open"), (true, "replaced while open")] {
        let mut f = positioned_fixture();
        f.lend(fd);
        f.overlay.mapping_reported(&f.process, fd, false).unwrap();
        let lent = f.overlay.lend_mapping(&f.process, fd, false).unwrap();
        assert!(matches!(lent, Ok(Lent::File(_))));
        let host = f.base_root.join("seed");
        fs::rename(&host, f.base_root.join("moved")).unwrap();
        if replaced {
            fs::write(&host, b"another file").unwrap();
        }
        let report = f.overlay.mapping_reported(&f.process, fd, true);
        let report = report.expect_err("the report").context;
        let Ok(Ok(Lent::Refused { reason, .. })) = f.overlay.lend_mapping(&f.process, fd, false)
        else {
            panic!("a loan without the file")
        };
        for text in [report, reason.context] {
            let parts = ["mmap of a routed file", happened, "only by its name"];
            if !parts.iter().all(|part| text.contains(part)) {
                wrong.push(text);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn mapped_prepare_open_source() {
    mapped_prepare_swap(
        open(
            b"/src",
            OpenFlags {
                write: true,
                ..Default::default()
            },
        ),
        "src",
    );
}
#[test]
fn mapped_prepare_rename_source() {
    mapped_prepare_swap(rename(b"/src", b"/dst"), "src");
}
#[test]
fn mapped_prepare_rename_destination() {
    mapped_prepare_swap(rename(b"/src", b"/dst"), "dst");
}

#[test]
fn revision_stale_binding() {
    let fd = TracedFd(4096);
    for op in [
        FsOp::Seek {
            fd,
            delta: 0,
            whence: 2,
        },
        FsOp::Read {
            fd,
            length: 1,
            offset: Some(0),
        },
    ] {
        let mut f = positioned_fixture();
        let path = root(b"seed").unwrap();
        f.overlay.copy_up(&path, None, None).unwrap();
        // Hold both old objects, so the file system cannot recycle either ID.
        let _base = fs::File::open(f.base_root.join("seed")).unwrap();
        let _copy = fs::File::open(f.shadow_root.join("seed")).unwrap();
        f.overlay
            .set_routed_request(RoutedRequest::default())
            .unwrap();
        let unlink = f.prepare(&unlink(b"/seed"));
        f.complete(unlink);
        assert!(f.overlay.routed_copies.is_empty());
        for replaced in [false, true] {
            if replaced {
                fs::write(f.shadow_root.join("seed"), b"replacement").unwrap();
            }
            f.overlay
                .set_routed_request(RoutedRequest {
                    read_buffer: Some(Ok(IoBuffer {
                        address: 1024,
                        length: 1,
                    })),
                    ..Default::default()
                })
                .unwrap();
            let result = f.overlay.resolve(&f.process, &op);
            eprintln!("routed: {op:?} replaced={replaced} {result:?}");
            let refusal = result.unwrap_err();
            assert!(refusal.context.contains(if replaced {
                "replaced while open"
            } else {
                "removed while open"
            }));
        }
    }
}

/// Errno 14 after a prepared answer is admitted for a sequential read only in a
/// run whose platform reports where its copy ended.
#[test]
fn routed_read_copy_fault() {
    let mut admitted = vec![];
    for routed in [true, false] {
        let mut f = positioned_fixture();
        f.overlay.set_routed_chdir(routed);
        f.overlay
            .set_routed_request(RoutedRequest {
                read_buffer: Some(Ok(IoBuffer {
                    address: 1024,
                    length: 1,
                })),
                ..Default::default()
            })
            .unwrap();
        let id = f
            .prepare(&FsOp::Read {
                fd: TracedFd(4096),
                length: 1,
                offset: None,
            })
            .operation_id;
        for errno in [9, 14] {
            let failure = OperationOutcome::Failure(Errno(errno));
            if f.overlay.observe_result(id, &failure).is_ok() {
                admitted.push((routed, errno));
                f.overlay
                    .abort(id, &AbortReason::KernelRefused(Errno(errno)))
                    .unwrap();
                assert!(f.overlay.pending.is_none());
            }
        }
    }
    assert_eq!(admitted, [(true, 14)]);
    println!("routed: routed_read_copy_fault verified");
}

#[test]
fn positional_copy_fault_releases_prepared_read() {
    let mut f = positioned_fixture();
    let op = FsOp::Read {
        fd: TracedFd(4096),
        length: 1,
        offset: Some(0),
    };
    for fault in [true, false] {
        f.overlay
            .set_routed_request(RoutedRequest {
                read_buffer: Some(Ok(IoBuffer {
                    address: 1024,
                    length: 1,
                })),
                ..Default::default()
            })
            .unwrap();
        let prepared = f.prepare(&op);
        let id = prepared.operation_id;
        if fault {
            assert!(f
                .overlay
                .observe_result(id, &OperationOutcome::Failure(Errno(9)))
                .is_err());
            f.overlay
                .observe_result(id, &OperationOutcome::Failure(Errno(14)))
                .unwrap();
            f.overlay
                .abort(id, &AbortReason::KernelRefused(Errno(14)))
                .unwrap();
        } else {
            let ResolvedAction::Emulate(answer) = prepared.action else {
                panic!("expected positional data")
            };
            assert_eq!(answer.memory_writes[0].bytes, b"o");
            f.overlay.observe_result(id, &answer.outcome).unwrap();
            f.overlay.commit(id).unwrap();
        }
        assert!(f.overlay.pending.is_none());
    }
}

fn open(path: &[u8], flags: OpenFlags) -> FsOp {
    FsOp::Open {
        dir: DirRef::Cwd,
        path: bytes(path),
        flags,
        mode: 0o640,
    }
}
fn stat(path: &[u8]) -> FsOp {
    FsOp::Stat {
        dir: DirRef::Cwd,
        path: bytes(path),
        follow: true,
    }
}
fn unlink(path: &[u8]) -> FsOp {
    FsOp::Unlink {
        dir: DirRef::Cwd,
        path: bytes(path),
        directory: false,
    }
}
fn rmdir(path: &[u8]) -> FsOp {
    FsOp::Unlink {
        dir: DirRef::Cwd,
        path: bytes(path),
        directory: true,
    }
}
fn rename(from: &[u8], to: &[u8]) -> FsOp {
    FsOp::Rename {
        from_dir: DirRef::Cwd,
        from: bytes(from),
        to_dir: DirRef::Cwd,
        to: bytes(to),
    }
}

#[test]
fn read_and_stat_prefer_shadow_and_copy_up_never_changes_base() {
    let mut f = Fixture::new(&[(b"nested/file", b"base bytes")]);
    assert_eq!(f.read(b"nested/file").unwrap(), b"base bytes");
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &stat(b"nested/file"))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        native(&plan.paths[0].path.0),
        f.base_root.join("nested/file")
    );
    f.run(&open(
        b"nested/file",
        OpenFlags {
            read: true,
            write: true,
            ..Default::default()
        },
    ));
    assert_eq!(
        fs::read(f.shadow_root.join("nested/file")).unwrap(),
        b"base bytes"
    );
    fs::write(f.shadow_root.join("nested/file"), b"shadow").unwrap();
    assert_eq!(f.read(b"nested/file").unwrap(), b"shadow");
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &stat(b"nested/file"))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        native(&plan.paths[0].path.0),
        f.shadow_root.join("nested/file")
    );
    f.run(&open(
        b"nested/file",
        OpenFlags {
            write: true,
            truncate: true,
            ..Default::default()
        },
    ));
    assert!(f.read(b"nested/file").unwrap().is_empty());
    assert_eq!(
        fs::read(f.base_root.join("nested/file")).unwrap(),
        b"base bytes"
    );
}

#[test]
fn create_parents_exclusive_and_no_mutation_during_resolve() {
    let mut f = Fixture::new(&[]);
    let op = open(
        b"new/deep/file",
        OpenFlags {
            write: true,
            create: true,
            exclusive: true,
            ..Default::default()
        },
    );
    f.overlay.resolve(&f.process, &op).unwrap();
    assert!(!f.shadow_root.join("new").exists());
    assert!(f.log.lock().unwrap().records.is_empty());
    f.run(&op);
    assert!(f.shadow_root.join("new/deep/file").is_file());
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(Errno(17))
    );
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &open(
                    b"missing",
                    OpenFlags {
                        write: true,
                        ..Default::default()
                    }
                )
            )
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

#[test]
fn routed_writer_creation_retirement() {
    fn open_file(f: &mut Fixture, name: &[u8], fd: i32) -> FdState {
        f.overlay
            .set_routed_request(RoutedRequest {
                descriptor: Some(Ok(TracedFd(fd))),
                ..Default::default()
            })
            .unwrap();
        let prepared = f.prepare(&open(
            name,
            OpenFlags {
                write: true,
                create: true,
                ..Default::default()
            },
        ));
        let (_, state) = f.overlay.routed_descriptor().unwrap().unwrap();
        f.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success {
                    return_value: fd as u64,
                },
            )
            .unwrap();
        f.overlay.commit(prepared.operation_id).unwrap();
        state
    }
    let mut f = Fixture::new(&[]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    let first = open_file(&mut f, b"old", 4096);
    let held = f.overlay.lock_origin(&first);
    let peer = open_file(&mut f, b"old", 4097);
    assert_eq!(held, f.overlay.lock_origin(&peer));
    f.run(&unlink(b"old"));
    let mut replacement = open_file(&mut f, b"new", 4098);
    // Force server ID reuse at the lock binding boundary, independent of
    // whether the fixture filesystem actually recycles its inode numbers.
    replacement.object = first.object;
    let fresh = f.overlay.lock_origin(&replacement);
    eprintln!("routed: retired {held:?}, fresh {fresh:?}");
    assert_ne!(held, fresh);
}

#[test]
fn base_and_shadow_unlinks_are_journaled_and_recreation_clears_whiteout() {
    let mut f = Fixture::new(&[(b"a", b"base"), (b"b", b"also base")]);
    fs::write(f.shadow_root.join("b"), b"shadow").unwrap();
    for name in [b"a", b"b"] {
        f.run(&unlink(name));
        assert_eq!(f.read(name).unwrap_err().kind, ErrorKind::NotFound);
        // The base object is still on the host, so a non-mutating resolve of the
        // whiteouted path must deny with ENOENT rather than raise a bare NotFound
        // the supervisor would resume into a host-visible read (#49).
        assert_eq!(
            f.overlay.resolve(&f.process, &stat(name)).unwrap(),
            ResolvedAction::Deny(Errno::ENOENT)
        );
        assert!(!f
            .shadow_root
            .join(std::ffi::OsStr::from_bytes(name))
            .exists());
        let marker = Overlay::marker(&root(name).unwrap()).unwrap();
        assert!(f
            .control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
            .is_file());
    }
    let records = f.log.lock().unwrap().records.clone();
    assert_eq!(records.len(), 6);
    assert!(
        matches!(&records[0].payload, JournalPayload::Prepare { intent: JournalIntent::Unlink { path, .. } } if path.as_bytes() == b"/a")
    );
    assert!(matches!(records[2].payload, JournalPayload::Commit));
    f.run(&open(
        b"a",
        OpenFlags {
            write: true,
            create: true,
            exclusive: true,
            ..Default::default()
        },
    ));
    assert!(f.read(b"a").unwrap().is_empty());
    assert!(!f.overlay.whiteouted(&root(b"a").unwrap()).unwrap());
    assert_eq!(fs::read(f.base_root.join("a")).unwrap(), b"base");
}

#[test]
fn whiteout_hidden_resolves_to_enoent_while_truly_absent_stays_not_found() {
    let mut f = Fixture::new(&[(b"gone", b"base"), (b"dir/child", b"base")]);
    // A whiteouted final component: the base object is still on the host, so a
    // non-mutating resolve must deny with ENOENT rather than raise a bare
    // NotFound the supervisor would resume into a host-visible read (#49).
    f.run(&unlink(b"gone"));
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"gone")).unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    // A name never in base or shadow is truly absent. The base *is* the host, so
    // its NotFound equals what the tracee's own syscall would see; it is left to
    // resume as passthrough, unchanged. This is the discriminator: the same op
    // shape yields Deny for a whiteout and NotFound for a true absence.
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"never"))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    // A whiteouted *ancestor directory* hides everything beneath it. Path
    // resolution fails at the ancestor's own lookup, before the final-component
    // lookup runs, so a fix confined to the final lookup would leak this. Write
    // the directory marker the way the engine stores one (`rmdir` writes one
    // since #77; hand-writing it keeps this independent of the `FsOp::Unlink`
    // arm, and of that arm's own emptiness gate), then confirm the child
    // beneath it also denies with ENOENT.
    let marker = Overlay::marker(&root(b"dir").unwrap()).unwrap();
    let marker_path = f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()));
    fs::create_dir_all(marker_path.parent().unwrap()).unwrap();
    fs::write(&marker_path, b"").unwrap();
    assert!(f.overlay.whiteouted(&root(b"dir").unwrap()).unwrap());
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"dir/child")).unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
}

#[test]
fn merged_pages_sort_deduplicate_hide_whiteouts_and_keep_snapshot_continuation() {
    let mut f = Fixture::new(&[(b"dir/a", b"a"), (b"dir/c", b"base c"), (b"dir/z", b"z")]);
    fs::create_dir(f.shadow_root.join("dir")).unwrap();
    fs::write(f.shadow_root.join("dir/c"), b"shadow c").unwrap();
    fs::write(f.shadow_root.join("dir/b"), b"b").unwrap();
    f.run(&unlink(b"dir/z"));
    let first = f.overlay.list(&root(b"dir").unwrap(), None, 1).unwrap();
    assert_eq!(first.entries[0].name.as_bytes(), b"a");
    let cursor = first.next.unwrap();
    f.run(&unlink(b"dir/b"));
    let next = f
        .overlay
        .list(&root(b"dir").unwrap(), Some(&cursor), 10)
        .unwrap();
    assert_eq!(
        next.entries
            .iter()
            .map(|e| e.name.as_bytes())
            .collect::<Vec<_>>(),
        vec![b"b", b"c"]
    );
    assert_eq!(next.entries[1].stat.len, 8);
    assert_eq!(
        f.overlay
            .list(&root(b"dir").unwrap(), Some(&cursor), 10)
            .unwrap(),
        next
    );
    assert_eq!(
        f.overlay
            .list(&root(b"").unwrap(), Some(&cursor), 1)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
    let fresh = f.overlay.list(&root(b"dir").unwrap(), None, 10).unwrap();
    assert_eq!(
        fresh
            .entries
            .iter()
            .map(|e| e.name.as_bytes())
            .collect::<Vec<_>>(),
        vec![b"a", b"c"]
    );
}

#[test]
fn rename_updates_source_and_destination_whiteouts_in_one_transaction() {
    let mut f = Fixture::new(&[(b"source", b"source bytes"), (b"dest", b"old destination")]);
    f.run(&unlink(b"dest"));
    let prepared = f.prepare(&rename(b"source", b"dest"));
    assert_eq!(f.read(b"source").unwrap_err().kind, ErrorKind::InvalidState);
    let ResolvedAction::Rewrite(plan) = &prepared.action else {
        panic!()
    };
    fs::rename(native(&plan.paths[0].path.0), native(&plan.paths[1].path.0)).unwrap();
    f.complete(prepared);
    assert_eq!(f.read(b"source").unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(f.read(b"dest").unwrap(), b"source bytes");
    assert!(!f.overlay.whiteouted(&root(b"dest").unwrap()).unwrap());
    assert_eq!(
        fs::read(f.base_root.join("source")).unwrap(),
        b"source bytes"
    );
    assert_eq!(
        fs::read(f.base_root.join("dest")).unwrap(),
        b"old destination"
    );
    let log = f.log.lock().unwrap();
    assert!(
        matches!(&log.records[3].payload, JournalPayload::Prepare { intent: JournalIntent::Rename { from, to, .. } } if from.as_bytes() == b"/source" && to.as_bytes() == b"/dest")
    );
    assert_eq!(log.records[3].operation_id, log.records[5].operation_id);
    drop(log);
    f.run(&rename(b"dest", b"dest"));
    assert_eq!(f.read(b"dest").unwrap(), b"source bytes");
}

#[test]
fn review_local_read_prepare_needs_no_more_stats() {
    let stats = BaseStats::default();
    let mut f = Fixture::build(
        &[(b"file", b"data")],
        Setup {
            base_stats: Some(stats.clone()),
            ..Setup::default()
        },
    );
    let action = f
        .overlay
        .resolve(
            &f.process,
            &open(
                b"file",
                OpenFlags {
                    read: true,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    assert!(!stats.lock().unwrap().is_empty());
    stats.lock().unwrap().clear();
    let prepared = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap();
    assert!(stats.lock().unwrap().is_empty());
    f.complete(prepared);
}

fn check_directory_reuse(rollback: bool) {
    let reuse = Arc::new(Mutex::new(None));
    let mut f = Fixture::build(
        &[(b"dir/file", b"data")],
        Setup {
            creates: Some(Default::default()),
            reused_directory: reuse.clone(),
            ..Setup::default()
        },
    );
    let path = root(b"dir").unwrap();
    let object = f.overlay.lookup(&path).unwrap().0.object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/dir")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    let prepared = f.prepare(&create_open(b"dir/created"));
    let retired = f.overlay.shadow_stat(&path).unwrap().unwrap().object_id;
    if rollback {
        f.overlay
            .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
            .unwrap();
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap();
    } else {
        f.complete(prepared);
        f.run(&unlink(b"dir/created"));
    }
    f.run(&unlink(b"dir/file"));
    f.run(&rmdir(b"dir"));
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"dir"),
        mode: 0o755,
    });
    *reuse.lock().unwrap() = Some(retired);
    assert_eq!(f.overlay.lookup(&path).unwrap().0.object_id, retired);
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(3)), &bytes(b"new"), false)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
}

#[test]
fn review_local_directory_reuse_after_removal() {
    check_directory_reuse(false);
}

#[test]
fn review_local_directory_reuse_after_rollback() {
    check_directory_reuse(true);
}

#[test]
fn routed_getcwd_moved_parent_long_prefix_controls() {
    let failure = BaseFailure::default();
    let stats = BaseStats::default();
    let mut f = Fixture::build(
        &[(b"existing/child/seed", b"base")],
        Setup {
            base_stats: Some(stats.clone()),
            fail_directory_stat: Some(failure.clone()),
            ..Default::default()
        },
    );
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.bind_routed_start(&bytes(b"/")).unwrap();
    let long = root(
        format!(
            "existing/child/{}",
            "missing/".repeat(130).trim_end_matches('/')
        )
        .as_bytes(),
    )
    .unwrap();
    stats.lock().unwrap().clear();
    let result = f.overlay.lookup(&long).unwrap_err();
    eprintln!(
        "routed: existing prefixes {:?} {result:?}",
        stats.lock().unwrap()
    );
    assert_eq!(result.kind, ErrorKind::NotFound);
    assert_eq!(
        *stats.lock().unwrap(),
        [
            root(b"existing").unwrap(),
            root(b"existing/child").unwrap(),
            root(b"existing/child/missing").unwrap()
        ]
    );
    stats.lock().unwrap().clear();
    *failure.lock().unwrap() = Some(ErrorKind::Denied);
    let denied = f.overlay.lookup(&long).unwrap_err();
    eprintln!("routed: inaccessible prefix {denied:?}");
    assert_eq!(denied.kind, ErrorKind::Denied);
    assert_eq!(*stats.lock().unwrap(), [root(b"existing").unwrap()]);
}

#[test]
fn routed_getcwd_moved_parent() {
    let mut f = Fixture::new(&[(b"old/leaf/file", b"seed")]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    let change = f.prepare(&FsOp::Chdir {
        dir: DirRef::Cwd,
        path: bytes(b"/old/leaf"),
    });
    f.complete(change);
    f.process.cwd = bytes(b"/old/leaf");
    fs::rename(f.base_root.join("old"), f.base_root.join("new")).unwrap();
    fs::create_dir_all(f.base_root.join("old/leaf")).unwrap();
    f.overlay
        .set_routed_request(RoutedRequest {
            read_buffer: Some(Ok(IoBuffer {
                address: 4096,
                length: 64,
            })),
            ..Default::default()
        })
        .unwrap();
    let answer = f.overlay.resolve(&f.process, &FsOp::GetCwd);
    eprintln!("routed: moved parent with replacement {answer:?}");
    let ResolvedAction::Emulate(answer) = answer.unwrap() else {
        panic!("no verified cwd");
    };
    assert_eq!(answer.memory_writes.len(), 1);
    assert_eq!(answer.memory_writes[0].bytes, b"/new/leaf\0");
    fs::write(f.base_root.join("old/leaf/file"), b"replacement").unwrap();
    let mut child = f.process.clone();
    child.task.0.native_id += 1;
    f.overlay
        .inherit_routed_directory(child.task, Some(f.process.task));
    for process in [&f.process, &child] {
        let path = f
            .overlay
            .resolve_path(process, DirRef::Cwd, &bytes(b"file"), false)
            .unwrap();
        let mut data = [0; 16];
        let count = f.overlay.read_at(&path, 0, &mut data).unwrap();
        eprintln!("routed: relative read {path:?} {:?}", &data[..count]);
        assert_eq!(&data[..count], b"seed");
    }
    f.process = child;
    f.overlay
        .set_routed_request(RoutedRequest {
            descriptor: Some(Ok(TracedFd(4096))),
            ..Default::default()
        })
        .unwrap();
    let prepared = f.prepare(&open(
        b"created",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    let ResolvedAction::Emulate(answer) = prepared.action else {
        panic!("expected routed open")
    };
    assert_eq!(
        answer.outcome,
        OperationOutcome::Success { return_value: 4096 }
    );
    f.overlay
        .observe_result(prepared.operation_id, &answer.outcome)
        .unwrap();
    f.overlay.commit(prepared.operation_id).unwrap();
    assert!(f.shadow_root.join("new/leaf/created").is_file());
    assert!(!f.shadow_root.join("old/leaf/created").exists());
    for name in ["new", "old"] {
        assert!(!f.base_root.join(name).join("leaf/created").exists());
    }
}

#[test]
fn routed_getcwd_moved_parent_remove_replacement() {
    remove_cwd_replacement("old", "new", "/new/leaf");
}

#[test]
fn routed_getcwd_moved_parent_whiteouted_leaf() {
    // Here the whiteout is in the very directory searched for the moved leaf.
    remove_cwd_replacement("old/leaf", "old/moved", "/old/moved");
}

fn remove_cwd_replacement(from: &str, to: &str, expected: &str) {
    let mut f = Fixture::new(&[(b"old/leaf/file", b"seed")]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.process.cwd = bytes(b"/old/leaf");
    f.overlay.bind_routed_start(&f.process.cwd).unwrap();
    f.overlay.inherit_routed_directory(f.process.task, None);
    let mut child = f.process.clone();
    child.task.0.native_id += 1;
    f.overlay
        .inherit_routed_directory(child.task, Some(f.process.task));

    fs::rename(f.base_root.join(from), f.base_root.join(to)).unwrap();
    fs::create_dir_all(f.base_root.join("old/leaf")).unwrap();
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&rmdir(b"/old/leaf"));
    assert!(f.overlay.whiteouted(&root(b"old/leaf").unwrap()).unwrap());

    for process in [&f.process, &child] {
        let answer = f.overlay.query_routed_cwd(
            process,
            RoutedRequest {
                read_buffer: Some(Ok(IoBuffer {
                    address: 4096,
                    length: 64,
                })),
                ..Default::default()
            },
        );
        eprintln!(
            "routed: {expected} after replacement removal {:?}: {answer:?}",
            process.task
        );
        let ResolvedAction::Emulate(answer) = answer.unwrap() else {
            panic!("the moved directory is still live");
        };
        assert_eq!(
            answer.memory_writes[0].bytes,
            format!("{expected}\0").as_bytes()
        );
        let path = f
            .overlay
            .resolve_path(process, DirRef::Cwd, &bytes(b"file"), false)
            .unwrap();
        let mut data = [0; 8];
        let count = f.overlay.read_at(&path, 0, &mut data).unwrap();
        eprintln!("routed: relative read {path:?} {:?}", &data[..count]);
        assert_eq!(
            path,
            root(format!("{}/file", &expected[1..]).as_bytes()).unwrap()
        );
        assert_eq!(&data[..count], b"seed");
    }
}

#[test]
fn routed_getcwd_moved_parent_deleted_recreated() {
    let mut f = Fixture::new(&[]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    fs::create_dir(f.base_root.join("gone")).unwrap();
    f.process.cwd = bytes(b"/gone");
    f.overlay.bind_routed_start(&f.process.cwd).unwrap();
    f.overlay.inherit_routed_directory(f.process.task, None);
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&rmdir(b"/gone"));
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"/gone"),
        mode: 0o755,
    });
    assert!(f.shadow_root.join("gone").is_dir());
    let result = f
        .overlay
        .resolve_path(&f.process, DirRef::Cwd, &bytes(b"created"), true);
    eprintln!("routed: deleted cwd relative target {result:?}");
    assert!(result.is_err());
}

#[test]
fn routed_getcwd_moved_parent_held_directory() {
    let mut f = Fixture::new(&[(b"dir/old", b"old")]);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    let object = f
        .overlay
        .lookup(&root(b"dir").unwrap())
        .unwrap()
        .0
        .object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/dir")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    fs::rename(f.base_root.join("dir"), f.base_root.join("held")).unwrap();
    fs::create_dir(f.base_root.join("dir")).unwrap();
    fs::write(f.base_root.join("dir/x"), b"replacement").unwrap();
    f.overlay
        .set_directory_encoder(Box::new(TestDirectoryEncoder))
        .unwrap();
    let result = f.overlay.resolve(
        &f.process,
        &FsOp::ReadDir {
            fd: TracedFd(3),
            max_bytes: 32,
        },
    );
    eprintln!("routed: held directory first refill {result:?}");
    assert_eq!(result.unwrap_err().kind, ErrorKind::StaleHandle);
}

fn spawn_view() -> Fixture {
    let mut f = Fixture::new(&[(b"dir/leaf/file", b"base")]);
    f.overlay.set_local_descriptors(false);
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.bind_routed_start(&f.process.cwd).unwrap();
    f.overlay.inherit_routed_directory(f.process.task, None);
    f.overlay.set_routed_chdir(true);
    f
}

fn start(f: &mut Fixture, path: &[u8]) -> crate::StartingDirectory {
    let crate::StartLookup::Found(start) = f
        .overlay
        .starting_directory(&f.process, &bytes(path), None)
        .unwrap()
    else {
        panic!("expected a directory")
    };
    start
}

#[test]
fn chdir_mode_matrix() {
    let mut f = spawn_view();
    f.overlay.set_routed_chdir(false);
    assert!(f
        .overlay
        .starting_directory(&f.process, &bytes(b"/dir"), None)
        .is_err());
    f.overlay.set_routed_chdir(true);
    assert!(start(&mut f, b"/dir").ancestors.is_some());
    f.overlay.set_local_descriptors(true);
    assert!(f
        .overlay
        .starting_directory(&f.process, &bytes(b"/dir"), None)
        .is_err());
}

#[test]
#[cfg(unix)]
fn chdir_proxy_refuses_unbound_relative_chain() {
    let f = spawn_view();
    let mut cursor = f.process;
    let (mut proxy, worker) = crate::provider::tests::connected(f.overlay);
    let crate::StartLookup::Found(first) = proxy
        .starting_directory(&cursor, &bytes(b"/dir"), None)
        .unwrap()
    else {
        panic!("expected /dir")
    };
    cursor.cwd = first.logical.clone();
    // /dir/leaf exists, but /leaf does not. A lost binding gives a false ENOENT.
    let result = proxy.starting_directory(&cursor, &bytes(b"leaf"), Some(&first));
    crate::provider::tests::shut_down(proxy, worker);
    assert_eq!(result.unwrap_err().kind, ErrorKind::UnsupportedCapability);
}

#[test]
fn chdir_neutral_target() {
    let mut f = spawn_view();
    let checked = start(&mut f, b"/dir/leaf");
    assert_eq!(checked.physical.0, bytes(b"/"));
    assert_eq!(
        checked.kernel_object,
        f.overlay
            .base()
            .stat(&root(b"").unwrap())
            .unwrap()
            .object_id
    );
    assert_ne!(checked.kernel_object, checked.object);
    assert_eq!(checked.logical, bytes(b"/dir/leaf"));
}

#[test]
fn chdir_routed_pin_changed() {
    let mut f = spawn_view();
    let checked = start(&mut f, b"/dir/leaf");
    fs::rename(f.base_root.join("dir/leaf"), f.base_root.join("dir/moved")).unwrap();
    fs::create_dir(f.base_root.join("dir/leaf")).unwrap();
    let mut child = f.process.task;
    child.0.native_id += 1;
    f.overlay.install_routed_directory(child, &checked).unwrap();
    let pin = f.overlay.working_directories[&child].clone();
    assert_eq!(
        f.overlay.verified_directory(&pin).unwrap(),
        Some(root(b"dir/moved").unwrap())
    );
}

#[test]
fn chdir_pin_deleted() {
    let mut f = spawn_view();
    fs::create_dir(f.base_root.join("empty")).unwrap();
    let checked = start(&mut f, b"/empty");
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&rmdir(b"/empty"));
    let mut child = f.process.task;
    child.0.native_id += 1;
    assert!(f.overlay.install_routed_directory(child, &checked).is_err());
    assert!(!f.overlay.working_directories.contains_key(&child));
}

#[test]
fn chdir_ancestor_replaced() {
    let mut f = spawn_view();
    let checked = start(&mut f, b"/dir/leaf");
    fs::create_dir(f.base_root.join("other")).unwrap();
    fs::rename(f.base_root.join("dir"), f.base_root.join("other/old")).unwrap();
    fs::create_dir(f.base_root.join("dir")).unwrap();
    fs::rename(
        f.base_root.join("other/old/leaf"),
        f.base_root.join("dir/leaf"),
    )
    .unwrap();
    assert_eq!(
        f.overlay
            .install_routed_directory(f.process.task, &checked)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
}

#[test]
fn chdir_copied_origin() {
    let mut f = spawn_view();
    let before = start(&mut f, b"/dir");
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"/dir/made"),
        mode: 0o755,
    });
    assert_eq!(start(&mut f, b"/dir"), before);
    fs::rename(f.base_root.join("dir"), f.base_root.join("old")).unwrap();
    fs::create_dir(f.base_root.join("dir")).unwrap();
    assert_eq!(
        f.overlay
            .starting_directory(&f.process, &bytes(b"/dir"), None)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
    // Without a recorded origin even a searchable store copy cannot authorize a start.
    f.overlay.local_directory_origins.clear();
    assert_eq!(
        f.overlay
            .starting_directory(&f.process, &bytes(b"/dir"), None)
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability
    );
}

#[test]
fn chdir_routed_search_parent() {
    let mut f = spawn_view();
    let checked = start(&mut f, b"/dir");
    f.overlay
        .install_routed_directory(f.process.task, &checked)
        .unwrap();
    f.process.cwd = checked.logical;
    fs::rename(f.base_root.join("dir"), f.base_root.join("moved")).unwrap();
    fs::create_dir(f.base_root.join("dir")).unwrap();
    assert_eq!(start(&mut f, b"leaf").logical, bytes(b"/moved/leaf"));
}

#[test]
fn chdir_component_access() {
    let mut f = spawn_view();
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"/closed"),
        mode: 0o600,
    });
    let answer = f
        .overlay
        .starting_directory(&f.process, &bytes(b"/closed/../dir"), None);
    if rustix::process::geteuid().is_root() {
        assert_eq!(answer.unwrap_err().kind, ErrorKind::UnsupportedCapability);
    } else {
        assert_eq!(answer.unwrap(), crate::StartLookup::Denied);
    }
}

#[test]
fn chdir_origin_and_pending_operation() {
    let mut f = Fixture::new(&[(b"dir/file", b"data")]);
    let name = bytes(b"/dir");
    let binding = |f: &mut Fixture| {
        let crate::StartLookup::Found(d) = f
            .overlay
            .starting_directory(&f.process, &name, None)
            .unwrap()
        else {
            panic!("directory unavailable")
        };
        d
    };
    let base = binding(&mut f);
    let prepared = f.prepare(&create_open(b"dir/created"));
    let failure = f
        .overlay
        .starting_directory(&f.process, &name, None)
        .unwrap_err();
    assert_eq!(failure.kind, ErrorKind::InvalidState);
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    // Aborting the file leaves the materialized ancestor in place.
    let shadow = f
        .overlay
        .shadow_stat(&root(b"dir").unwrap())
        .unwrap()
        .unwrap()
        .object_id;
    assert_eq!(
        binding(&mut f),
        crate::StartingDirectory {
            object: shadow,
            ..base.clone()
        }
    );
    assert_eq!(
        f.overlay
            .starting_directory(&f.process, &bytes(b"/dir/created"), None)
            .unwrap(),
        crate::StartLookup::Missing
    );
    f.run(&symlink(b"alias", b"dir"));
    let warm = binding(&mut f);
    assert_eq!(
        f.overlay
            .starting_directory(&f.process, &bytes(b"/alias"), None)
            .unwrap(),
        crate::StartLookup::Found(warm.clone())
    );
    assert_eq!(warm.kernel_object, base.object);
    assert_eq!(warm.physical, base.physical);
    assert_ne!(warm.object, base.object);
    fs::rename(f.base_root.join("dir"), f.base_root.join("moved")).unwrap();
    fs::create_dir(f.base_root.join("dir")).unwrap();
    let replaced = binding(&mut f);
    assert_eq!(replaced.kernel_object, shadow);
    fs::remove_dir(f.base_root.join("dir")).unwrap();
    fs::rename(f.base_root.join("moved"), f.base_root.join("dir")).unwrap();
    assert_eq!(binding(&mut f), warm);
    f.overlay.local_directory_origins.clear();
    let lost = binding(&mut f);
    assert_eq!(lost.kernel_object, warm.object);
    assert_ne!(lost.physical, base.physical);
}

#[test]
fn local_directory_record_survives_parent_materialization() {
    let mut f = Fixture::new(&[(b"dir/file", b"data")]);
    record_directory(&mut f);
    f.overlay.parents(&root(b"dir/created").unwrap()).unwrap();
    check_directory_record(&mut f);
}

#[test]
fn review_local_directory_materialized_through_another_spelling() {
    let mut f = Fixture::new(&[(b"dir/file", b"data")]);
    record_directory(&mut f);
    let alternate = f.base_root.join("DIR");
    let child = if alternate.try_exists().unwrap() {
        use std::os::unix::fs::MetadataExt;
        let a = fs::metadata(f.base_root.join("dir")).unwrap();
        let b = fs::metadata(alternate).unwrap();
        assert_eq!((a.dev(), a.ino()), (b.dev(), b.ino()));
        b"DIR/created"
    } else {
        // On a case-sensitive volume the two names are distinct.
        b"dir/created"
    };
    f.run(&create_open(child));
    check_directory_record(&mut f);
}

fn record_directory(f: &mut Fixture) {
    let path = root(b"dir").unwrap();
    let object = f.overlay.lookup(&path).unwrap().0.object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/dir")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
}

fn check_directory_record(f: &mut Fixture) {
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(3)), &bytes(b"file"), false)
            .unwrap()
            .as_bytes(),
        b"dir/file"
    );
    f.process.fds.get_mut(&TracedFd(3)).unwrap().object = ObjectId(Uuid::new_v4());
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(3)), &bytes(b"file"), false)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
}

#[test]
fn resolver_anchors_cwd_dirfd_and_refuses_escape_and_stale_descriptors() {
    let mut f = Fixture::new(&[(b"jail/dir/file", b"data")]);
    f.process.root = bytes(b"/jail");
    f.process.cwd = bytes(b"/jail/dir");
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(b"../dir/./file"), false)
            .unwrap()
            .as_bytes(),
        b"jail/dir/file"
    );
    assert_eq!(
        f.overlay
            .resolve_path(
                &f.process,
                DirRef::Fd(TracedFd(99)),
                &bytes(b"/dir/file"),
                false
            )
            .unwrap()
            .as_bytes(),
        b"jail/dir/file"
    );
    for path in [b"../../outside".as_slice(), b"/../outside"] {
        assert_eq!(
            f.overlay
                .resolve_path(&f.process, DirRef::Cwd, &bytes(path), false)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidPath
        );
    }
    let object = f
        .overlay
        .lookup(&root(b"jail/dir").unwrap())
        .unwrap()
        .0
        .object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/jail/dir")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(3)), &bytes(b"file"), false)
            .unwrap()
            .as_bytes(),
        b"jail/dir/file"
    );
    f.process.fds.get_mut(&TracedFd(3)).unwrap().object = ObjectId(Uuid::new_v4());
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(3)), &bytes(b"file"), false)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
}

#[test]
fn non_utf8_paths_preserve_raw_bytes_in_resolution_and_journal() {
    let mut f = Fixture::new(&[]);
    let raw = b"raw-\xff";
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(raw), true)
            .unwrap()
            .as_bytes(),
        raw
    );
    // Some APFS configurations reject these bytes. Preserve the native failure;
    // always exercise the byte resolver and marker encoding on every platform.
    let native_path = f.shadow_root.join(std::ffi::OsStr::from_bytes(raw));
    let marker = Overlay::marker(&root(raw).unwrap()).unwrap();
    assert!(marker.as_bytes().ends_with(b"7261772dff/.wh"));
    if fs::write(&native_path, b"raw").is_err() {
        return;
    }
    assert_eq!(f.read(raw).unwrap(), b"raw");
    assert_eq!(
        f.overlay
            .list(&root(b"").unwrap(), None, 10)
            .unwrap()
            .entries[0]
            .name
            .as_bytes(),
        raw
    );
    f.run(&unlink(raw));
    assert!(matches!(&f.log.lock().unwrap().records[0].payload,
        JournalPayload::Prepare { intent: JournalIntent::Unlink { path, .. } } if path.as_bytes() == b"/raw-\xff"));
    assert_eq!(
        f.overlay.whiteout_inventory().unwrap(),
        vec![bytes(b"/raw-\xff")]
    );
}

#[test]
fn journal_failures_block_mutation_or_require_recovery_without_false_success() {
    let mut f = Fixture::new(&[(b"file", b"base")]);
    f.log.lock().unwrap().fail_prepare = true;
    let action = f.overlay.resolve(&f.process, &unlink(b"file")).unwrap();
    assert_eq!(
        f.overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap_err()
            .kind,
        ErrorKind::Io
    );
    assert!(!f.control.join("whiteouts").exists());
    assert_eq!(f.read(b"file").unwrap_err().kind, ErrorKind::InvalidState);
    let mut f = Fixture::new(&[(b"file", b"base")]);
    let prepared = f.prepare(&unlink(b"file"));
    f.overlay
        .observe_result(
            prepared.operation_id,
            &OperationOutcome::Success { return_value: 0 },
        )
        .unwrap();
    f.log.lock().unwrap().fail_commit = true;
    assert_eq!(
        f.overlay.commit(prepared.operation_id).unwrap_err().kind,
        ErrorKind::Io
    );
    assert_eq!(f.read(b"file").unwrap_err().kind, ErrorKind::InvalidState);
}

#[test]
fn rejects_unchecked_physical_symlinks_and_trailing_file_slash() {
    let mut f = Fixture::new(&[(b"dir/file", b"safe")]);
    std::os::unix::fs::symlink(f.base_root.join("dir"), f.shadow_root.join("link")).unwrap();
    for path in [b"link/file".as_slice(), b"link/../new", b"dir/file/"] {
        assert!(f.overlay.resolve(&f.process, &stat(path)).is_err());
    }
    assert_eq!(
        f.overlay
            .read_at(
                &StoragePath::new(StorageAnchor::Control, b"secret".to_vec()).unwrap(),
                0,
                &mut [0]
            )
            .unwrap_err()
            .kind,
        ErrorKind::Denied
    );
}

#[test]
fn transaction_order_and_checkpoint_whiteouts_are_authoritative() {
    let mut f = Fixture::new(&[(b"file", b"base")]);
    let prepared = f.prepare(&unlink(b"file"));
    assert_eq!(
        f.overlay.commit(prepared.operation_id).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    f.complete(prepared);
    let checkpoint = f
        .overlay
        .checkpoint(&CheckpointRequest {
            id: CheckpointId(Uuid::new_v4()),
            fingerprints: JournalFingerprints {
                base: "base".into(),
                toolchain: "test".into(),
                agent_provider_id: "test".into(),
                agent_version: "1".into(),
                supervisor_version: "1".into(),
            },
            state: JournalLogicalState {
                format_version: 1,
                entries: vec![],
                whiteouts: vec![bytes(b"/forged")],
                agent_session_id: "test".into(),
                agent_state_paths: vec![],
                metadata: vec![],
            },
        })
        .unwrap();
    assert_eq!(checkpoint.state.whiteouts, vec![bytes(b"/file")]);
    assert!(!checkpoint.clean);
}

struct TestDirectoryEncoder;
impl DirectoryEncoder for TestDirectoryEncoder {
    fn encode(
        &mut self,
        _: &ProcessContext,
        _: &FsOp,
        entries: &[DirectoryEntry],
    ) -> Result<EncodedDirectory> {
        // Test-only byte encoding at a synthetic tracee buffer. Production adapters
        // supply native dirent layout and the address from the stopped syscall.
        let data = entries
            .first()
            .map_or(vec![], |entry| entry.name.as_bytes().to_vec());
        Ok(EncodedDirectory {
            consumed: usize::from(!entries.is_empty()),
            result: EmulatedResult {
                outcome: OperationOutcome::Success {
                    return_value: data.len() as u64,
                },
                memory_writes: if data.is_empty() {
                    vec![]
                } else {
                    vec![MemoryWrite {
                        address: 0x1000,
                        bytes: data,
                    }]
                },
            },
        })
    }
}

#[test]
fn readdir_uses_injected_encoding_and_advances_only_after_commit() {
    let mut f = Fixture::new(&[(b"a", b"a"), (b"c", b"c")]);
    fs::write(f.shadow_root.join("b"), b"b").unwrap();
    let object = f.overlay.lookup(&root(b"").unwrap()).unwrap().0.object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    f.overlay
        .set_directory_encoder(Box::new(TestDirectoryEncoder))
        .unwrap();
    let op = FsOp::ReadDir {
        fd: TracedFd(3),
        max_bytes: 32,
    };
    let first = f.overlay.resolve(&f.process, &op).unwrap();
    assert_eq!(f.overlay.resolve(&f.process, &op).unwrap(), first);
    for name in [b"a".as_slice(), b"b", b"c", b""] {
        let prepared = f.prepare(&op);
        let ResolvedAction::Emulate(encoded) = &prepared.action else {
            panic!()
        };
        assert_eq!(
            encoded
                .memory_writes
                .first()
                .map_or(b"".as_slice(), |w| w.bytes.as_slice()),
            name
        );
        f.overlay
            .observe_result(prepared.operation_id, &encoded.outcome)
            .unwrap();
        f.overlay.commit(prepared.operation_id).unwrap();
        if name == b"a" {
            f.run(&unlink(b"b"));
        }
    }
}

/// An encoder that refuses, with or without an errno, so the engine's handling
/// of each can be pinned.
struct RefusingDirectoryEncoder(Option<Errno>);
impl DirectoryEncoder for RefusingDirectoryEncoder {
    fn encode(
        &mut self,
        _: &ProcessContext,
        _: &FsOp,
        _: &[DirectoryEntry],
    ) -> Result<EncodedDirectory> {
        let e = error(ErrorKind::InvalidInput, "test encoder refusal");
        Err(match self.0 {
            Some(errno) => e.with_errno(errno),
            None => e,
        })
    }
}

/// **The tracee's output bound is answered, and the descriptor is decided before
/// it** — both measured against the kernel's own precedence.
///
/// Three review rounds hardened one of a `getattrlistbulk`'s two tracee-supplied
/// inputs and never enumerated the other. `max_bytes` reached an errno-less
/// `Err` here, which ends the run, and it did so *ahead* of the descriptor
/// check, so a stale descriptor with a zero-length buffer never got as far as
/// `EBADF`. Measured on this host: the kernel answers `EBADF` for an unbound
/// descriptor with a zero buffer and `EINVAL` for a valid one, i.e. it decides
/// the descriptor first. Both orders are now the kernel's.
///
/// The upper bound is unrepresentable rather than untested — `directory_bytes`
/// clamps x3 to `MAX_IO_BYTES` before the operation exists — so what is asserted
/// is the zero case, which is the reachable one.
#[test]
fn a_directory_read_decides_the_descriptor_before_the_output_bound_and_answers_both() {
    let mut f = Fixture::new(&[(b"a", b"a")]);
    let object = f.overlay.lookup(&root(b"").unwrap()).unwrap().0.object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    f.overlay
        .set_directory_encoder(Box::new(TestDirectoryEncoder))
        .unwrap();
    // A descriptor umbra never issued, with the worst possible bound: the
    // descriptor wins, exactly as it does for `fstat`, `fchdir` and `close`.
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &FsOp::ReadDir {
                    fd: TracedFd(9),
                    max_bytes: 0
                }
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(9))
    );
    // A descriptor umbra did issue, same bound: `EINVAL`, answered to the
    // program rather than raised at it.
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &FsOp::ReadDir {
                    fd: TracedFd(3),
                    max_bytes: 0
                }
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(22))
    );
}

/// **An encoder refusal carrying an errno becomes a `Deny`; one without stays
/// fatal.** The errno is the marker that says whose fault it was.
///
/// This is the seam that makes `dirents::encode`'s `ERANGE` reach a program at
/// all: the supervisor's `resolve` arm is `Err(e) => return Err(e)`, so it does
/// **not** unwrap errnos from a resolution failure, and an errno attached to an
/// encoder error is inert unless this engine turns it into a `Deny` first. A
/// too-small output buffer is the tracee's own argument and is answered; an
/// encoder contradicting itself is not, and still stops the run.
///
/// Neither path may leave a `Plan` behind — the dangling-`Prepare` rule the
/// routed-open refusals state — so the absence of one is asserted rather than
/// assumed.
#[test]
fn an_encoder_refusal_is_answered_when_it_carries_an_errno_and_fatal_when_it_does_not() {
    for (errno, expected) in [
        (Some(Errno(34)), Some(ResolvedAction::Deny(Errno(34)))),
        (None, None),
    ] {
        let mut f = Fixture::new(&[(b"a", b"a")]);
        let object = f.overlay.lookup(&root(b"").unwrap()).unwrap().0.object_id;
        f.process.fds.insert(
            TracedFd(3),
            FdState {
                filesystem: None,
                object,
                logical_path: Some(bytes(b"/")),
                directory: true,
                flags: OpenFlags::default(),
                offset: 0,
            },
        );
        f.overlay
            .set_directory_encoder(Box::new(RefusingDirectoryEncoder(errno)))
            .unwrap();
        let resolved = f.overlay.resolve(
            &f.process,
            &FsOp::ReadDir {
                fd: TracedFd(3),
                max_bytes: 4096,
            },
        );
        match expected {
            Some(action) => assert_eq!(resolved.unwrap(), action),
            None => assert!(resolved.is_err(), "an errno-less refusal must stay fatal"),
        }
        assert!(
            f.overlay.planned.is_none(),
            "a refused directory read must leave no plan to journal"
        );
    }
}

#[test]
fn copy_up_spans_multiple_bounded_io_chunks_and_creates_directories() {
    let data: Vec<_> = (0..MAX_IO_BYTES + 31).map(|n| (n % 251) as u8).collect();
    let mut f = Fixture::new(&[(b"large", &data)]);
    f.run(&open(
        b"large",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    ));
    assert_eq!(fs::read(f.shadow_root.join("large")).unwrap(), data);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"new/deep/dir"),
        mode: 0o750,
    });
    assert!(f.shadow_root.join("new/deep/dir").is_dir());
    assert!(!f.base_root.join("new").exists());
}

#[test]
fn same_path_base_rename_is_a_noop_and_a_cancelled_mutation_abort_does_not_claim_rollback() {
    // The abort here is `Cancelled`: the caller abandoned the transaction, which
    // is an interception failure and still poisons. A kernel-returned errno is
    // the other mode and does *not* behave this way -- see
    // `a_kernel_rejected_write_open_reconciles_and_the_session_keeps_serving_reads`.
    // The observed `Failure` below is only what puts the transaction in an
    // abortable state; it is not what decides the outcome.
    let mut f = Fixture::new(&[(b"base", b"unchanged")]);
    f.run(&rename(b"base", b"base"));
    assert!(!f.shadow_root.join("base").exists());
    assert_eq!(f.read(b"base").unwrap(), b"unchanged");
    let prepared = f.prepare(&open(
        b"base",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    ));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(Errno(13)))
        .unwrap();
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::Cancelled)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState
    );
    assert_eq!(fs::read(f.shadow_root.join("base")).unwrap(), b"unchanged");
    assert_eq!(f.read(b"base").unwrap_err().kind, ErrorKind::InvalidState);
}

#[test]
fn standard_namespace_trait_object_uses_the_same_bound_engine() {
    let mut f = Fixture::new(&[(b"base", b"bytes")]);
    let config = f.overlay.config.take().unwrap();
    let base = f.overlay.base.take().unwrap();
    let (storage, journal) = f.overlay.into_backends();
    let mut namespace = crate::standard_namespace(storage, journal);
    namespace.bind(config, base).unwrap();
    let mut out = [0; 5];
    assert_eq!(
        namespace
            .read_at(&root(b"base").unwrap(), 0, &mut out)
            .unwrap(),
        5
    );
    assert_eq!(&out, b"bytes");
    let action = namespace.resolve(&f.process, &unlink(b"base")).unwrap();
    let id = OperationId(Uuid::new_v4());
    namespace.prepare(id, &action).unwrap();
    namespace
        .observe_result(id, &OperationOutcome::Success { return_value: 0 })
        .unwrap();
    namespace.commit(id).unwrap();
    assert_eq!(
        namespace
            .read_at(&root(b"base").unwrap(), 0, &mut out)
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

fn symlink(name: &[u8], target: &[u8]) -> FsOp {
    FsOp::Symlink {
        target: bytes(target),
        link_dir: DirRef::Cwd,
        link_name: bytes(name),
    }
}

#[test]
fn symlink_create_has_safe_placeholder_identity_metadata_and_journal_order() {
    let mut f = Fixture::new(&[]);
    let op = symlink(b"a/link", b"/b//./file");
    let action = f.overlay.resolve(&f.process, &op).unwrap();
    assert!(!f.shadow_root.join("a").exists());
    assert!(!f.control.join("symlinks").exists());
    let id = OperationId(Uuid::new_v4());
    let prepared = f.overlay.prepare(id, &action).unwrap();
    let placeholder = f.shadow_root.join("a/link");
    assert!(fs::symlink_metadata(&placeholder).unwrap().is_file());
    assert!(fs::read_link(&placeholder).is_err());
    assert!(fs::metadata(placeholder.join("escape")).is_err());
    assert_eq!(
        fs::read(f.control.join(format!("symlinks/targets/{}", id.0))).unwrap(),
        b"/b//./file"
    );
    f.complete(prepared);
    let stat = f.overlay.stat(&root(b"a/link").unwrap(), false).unwrap();
    assert_eq!(stat.object_id, ObjectId(id.0));
    assert_eq!(stat.kind, ObjectKind::LogicalSymlink);
    assert_eq!(stat.len, 10);
    assert_eq!(
        f.overlay.read_link(&root(b"a/link").unwrap()).unwrap(),
        bytes(b"/b//./file")
    );
    let page = f.overlay.list(&root(b"a").unwrap(), None, 10).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].stat, stat);
    let page = f.overlay.list(&root(b"").unwrap(), None, 10).unwrap();
    assert_eq!(
        page.entries
            .iter()
            .map(|e| e.name.as_bytes())
            .collect::<Vec<_>>(),
        vec![b"a"]
    );
    let log = f.log.lock().unwrap();
    assert_eq!(log.records.len(), 3);
    assert!(matches!(&log.records[0].payload,
        JournalPayload::Prepare { intent: JournalIntent::Symlink { object, path, target } }
        if *object == ObjectId(id.0) && path.as_bytes() == b"/a/link" && target.as_bytes() == b"/b//./file"));
    assert!(matches!(
        log.records[1].payload,
        JournalPayload::ObservedResult { .. }
    ));
    assert!(matches!(log.records[2].payload, JournalPayload::Commit));
}

#[test]
fn readlink_non_utf8_is_verbatim_and_native_buffer_truncates_without_nul() {
    let mut f = Fixture::new(&[]);
    let target = b"\xff/bad//.././tail";
    f.run(&symlink(b"dir/link", target));
    assert_eq!(
        f.overlay
            .read_link(&root(b"dir/link").unwrap())
            .unwrap()
            .as_bytes(),
        target
    );
    let stat = f.overlay.stat(&root(b"dir").unwrap(), true).unwrap();
    f.process.fds.insert(
        TracedFd(9),
        FdState {
            filesystem: None,
            object: stat.object_id,
            logical_path: Some(bytes(b"/dir")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    for (dir, path, capacity) in [
        (DirRef::Cwd, b"/dir/link".as_slice(), 100),
        (DirRef::Fd(TracedFd(9)), b"link".as_slice(), 4),
    ] {
        f.overlay.set_readlink_buffer(0x1000, capacity).unwrap();
        let op = FsOp::ReadLink {
            dir,
            path: bytes(path),
        };
        let prepared = f.prepare(&op);
        let ResolvedAction::Emulate(result) = &prepared.action else {
            panic!("readlink must emulate")
        };
        let expected = &target[..target.len().min(capacity as usize)];
        assert_eq!(
            result.memory_writes,
            vec![MemoryWrite {
                address: 0x1000,
                bytes: expected.to_vec()
            }]
        );
        assert_eq!(
            result.outcome,
            OperationOutcome::Success {
                return_value: expected.len() as u64
            }
        );
        f.overlay
            .observe_result(prepared.operation_id, &result.outcome)
            .unwrap();
        f.overlay.commit(prepared.operation_id).unwrap();
        assert_eq!(
            f.overlay.resolve(&f.process, &op).unwrap_err().kind,
            ErrorKind::UnsupportedCapability
        );
    }
    assert!(f.overlay.set_readlink_buffer(0, 0).is_ok());
    assert!(f.overlay.set_readlink_buffer(u64::MAX, 2).is_err());
    assert_eq!(
        f.overlay
            .read_link(&root(b"dir").unwrap())
            .unwrap_err()
            .kind,
        ErrorKind::InvalidInput
    );
}

#[test]
fn symlink_traversal_opens_logical_target_and_copy_up_never_opens_placeholder() {
    let mut f = Fixture::new(&[(b"b/file", b"base")]);
    f.run(&symlink(b"a/link", b"/b/file"));
    let prepared = f.prepare(&open(
        b"/a/link",
        OpenFlags {
            read: true,
            ..OpenFlags::default()
        },
    ));
    let ResolvedAction::Rewrite(rewrite) = &prepared.action else {
        panic!("open rewrite")
    };
    assert_eq!(native(&rewrite.paths[0].path.0), f.base_root.join("b/file"));
    assert_eq!(fs::read(native(&rewrite.paths[0].path.0)).unwrap(), b"base");
    f.complete(prepared);
    f.run(&open(
        b"a/link",
        OpenFlags {
            write: true,
            truncate: true,
            ..OpenFlags::default()
        },
    ));
    assert_eq!(f.read(b"a/link").unwrap(), b"");
    assert_eq!(fs::read(f.base_root.join("b/file")).unwrap(), b"base");
    assert!(f.shadow_root.join("b/file").is_file());
    assert_eq!(
        f.overlay.read_link(&root(b"a/link").unwrap()).unwrap(),
        bytes(b"/b/file")
    );
    f.run(&symlink(b"alias", b"b"));
    assert_eq!(
        f.overlay
            .list(&root(b"alias").unwrap(), None, 10)
            .unwrap()
            .entries[0]
            .name
            .as_bytes(),
        b"file"
    );
    f.run(&rename(b"alias/file", b"alias/moved"));
    f.run(&unlink(b"alias/moved"));
    assert_eq!(f.read(b"b/moved").unwrap_err().kind, ErrorKind::NotFound);
}

#[test]
fn symlink_parent_escape_is_rejected_before_prepare_including_process_root() {
    let mut f = Fixture::new(&[(b"jail/a/file", b"safe")]);
    f.run(&symlink(b"jail/a/link", b"../../../outside"));
    f.process.root = bytes(b"/jail");
    f.process.cwd = bytes(b"/jail");
    let direct = f
        .overlay
        .resolve(&f.process, &stat(b"../outside"))
        .unwrap_err();
    let count = f.log.lock().unwrap().records.len();
    for op in [
        stat(b"a/link"),
        open(
            b"a/link",
            OpenFlags {
                create: true,
                write: true,
                ..OpenFlags::default()
            },
        ),
        unlink(b"a/link/child"),
        rename(b"a/link/child", b"safe"),
    ] {
        let err = f.overlay.resolve(&f.process, &op).unwrap_err();
        assert_eq!(err.kind, direct.kind);
        assert_eq!(err.context, direct.context);
    }
    assert_eq!(f.log.lock().unwrap().records.len(), count);
    assert!(!f.shadow_root.join("outside").exists());
    assert!(!f.shadow_root.parent().unwrap().join("outside").exists());
}

/// **The expansion bound is answered to the tracee as `ELOOP` rather than
/// raised, on the operands that resolve through `hidden_or`** (#177 item (a)),
/// which is the disposition [#167] already gave the `O_NOFOLLOW` symlink leaf
/// and deliberately left alone here. The `rename` destination operand reached
/// `resolve_path_follow` through a bare `?` and no translator, so that one ended
/// the run until #180 rewired it through `hidden_or`; the case below,
/// `a_rename_destination_over_the_expansion_bound_is_answered_eloop`, is what
/// witnesses it.
///
/// Both halves of that are required and neither is sufficient alone. `walk`
/// attaches the errno at the refusal; `hidden_or` turns an errno-carrying
/// `SymlinkLoop` into a `Deny`. The kind on its own is inert -- the supervisor
/// does not unwrap errnos from a `resolve` failure, so nothing downstream would
/// answer a program -- and an errno with no translator never leaves `resolve`
/// as anything but an `Err`.
///
/// **The two dispositions are asserted through two different entry points, and
/// that is the shape of the case rather than an accident of it.** `resolve` is
/// where a `Deny` can exist, so the answer is asserted there. `read_at` returns
/// `Result<usize>` and resolves through `typed_path`, which returns
/// `Result<StoragePath>`; neither type has anywhere to put a `Deny`, so the
/// raise is still the only outcome available to it -- which is why the chain
/// assertions further down are kept exactly as they were. Asserting only the
/// `Deny` would pass against a refusal that softened everywhere instead of
/// being translated at the one site that can answer; asserting only the raise
/// is what this case did before the fix.
///
/// `a/../file` is asserted on the `resolve` side only: `FsOp` operands are
/// `BytePath`, which carries `..`, while `read_at` takes a `StoragePath`, whose
/// constructor rejects parent components outright and so would refuse that name
/// before resolution ever began.
#[test]
fn symlink_loop_and_long_chain_are_answered_eloop_within_a_bounded_expansion() {
    let mut f = Fixture::new(&[(b"file", b"safe")]);
    f.run(&symlink(b"a", b"b"));
    f.run(&symlink(b"b", b"a"));
    for path in [b"a".as_slice(), b"a/../file"] {
        // 62 is `ELOOP` on Darwin. The value is read off the error instead of
        // being written here, which is what keeps the one platform number at
        // the one refusal site.
        assert_eq!(
            f.overlay.resolve(&f.process, &stat(path)).unwrap(),
            ResolvedAction::Deny(Errno(62)),
            "the expansion bound must be answered to the tracee"
        );
    }
    // The raise itself is unchanged, and it carries the errno the translator
    // reads. The kind is still asserted alongside the errno so it stays
    // non-vacuous: a caller can tell loop exhaustion from a containment
    // failure, which stays `InvalidPath`.
    let err = f.read(b"a").unwrap_err();
    assert_eq!(err.kind, ErrorKind::SymlinkLoop);
    assert_eq!(err.context, "symlink expansion limit exceeded");
    assert_eq!(
        err.errno,
        Some(Errno(62)),
        "the distinct kind must carry the errno that makes it answerable"
    );
    for n in (0..=MAX_SYMLINK_EXPANSIONS).rev() {
        let target = if n == MAX_SYMLINK_EXPANSIONS {
            "file".to_string()
        } else {
            format!("link{}", n + 1)
        };
        f.run(&symlink(format!("link{n}").as_bytes(), target.as_bytes()));
    }
    assert_eq!(f.read(b"link1").unwrap(), b"safe");
    // The chain's own *answer*, not only its raise. Asserting the raise alone
    // let this half pass with the translation reverted, so the case name was
    // broader than what it checked (a review finding, measured rather than
    // argued). Both assertions stay: `resolve` is the only entry point where a
    // `Deny` can exist, and `read_at` is the one that still has nowhere to put
    // one, so they witness the two dispositions separately.
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"link0")).unwrap(),
        ResolvedAction::Deny(Errno(62)),
        "a long chain over the bound must be answered to the tracee too"
    );
    assert_eq!(
        f.read(b"link0").unwrap_err().context,
        "symlink expansion limit exceeded"
    );
}

/// **A `rename` DESTINATION operand over the expansion bound is answered to the
/// tracee as `ELOOP` too** (#180). This is the sibling the case above names and
/// deliberately left out: `FsOp::Rename`'s destination reached
/// `resolve_path_follow` through a bare `?` and no translator, so the bound
/// ended the run for a rename after every operand that routes through
/// `hidden_or` had started answering it.
///
/// **This case cannot be satisfied by a harness-side map.** It reads
/// `ResolvedAction` straight off `Overlay::resolve`, and the only code in the
/// tree that turns an errno-carrying `SymlinkLoop` into a `Deny` is
/// `Overlay::hidden_or`. Nothing stands between the assertion and the engine:
/// the one `SymlinkLoop => Errno(62)` map in the tree lives in
/// `umbra-platform-macos`'s own test fixtures, which is exactly why that
/// crate's `symlink_cycle` kept passing with #179's production half reverted.
///
/// **The loop sits on a non-final component on purpose.** A rename destination
/// resolves with `follow_final: false`, and `walk` expands a `LogicalSymlink`
/// only when `follow_final || !queue.is_empty()`, so a bare `to` of `a` would
/// never expand and the case would assert nothing. `a/dest` is what puts the
/// loop on the traversal.
///
/// The source is an ordinary base file because the arm reads `existing` and
/// refuses a non-file before it resolves the destination at all; a loop-free
/// source is what leaves the destination as the thing under test.
#[test]
fn a_rename_destination_over_the_expansion_bound_is_answered_eloop() {
    let mut f = Fixture::new(&[(b"source", b"moved")]);
    f.run(&symlink(b"a", b"b"));
    f.run(&symlink(b"b", b"a"));
    assert_eq!(
        f.overlay
            .resolve(&f.process, &rename(b"source", b"a/dest"))
            .unwrap(),
        ResolvedAction::Deny(Errno(62)),
        "the rename destination's expansion bound must be answered to the tracee"
    );
}

#[test]
fn absolute_symlink_targets_start_at_logical_process_root() {
    let mut f = Fixture::new(&[(b"jail/x/y", b"inside"), (b"x/y", b"outside")]);
    f.run(&symlink(b"jail/a/b/link", b"/x/y"));
    f.process.root = bytes(b"/jail");
    f.process.cwd = bytes(b"/jail/a/b");
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(b"link"), false)
            .unwrap(),
        root(b"jail/x/y").unwrap()
    );
    let action = f
        .overlay
        .resolve(
            &f.process,
            &open(
                b"link",
                OpenFlags {
                    read: true,
                    ..OpenFlags::default()
                },
            ),
        )
        .unwrap();
    let ResolvedAction::Rewrite(rewrite) = action else {
        panic!("open rewrite")
    };
    assert_eq!(
        fs::read(native(&rewrite.paths[0].path.0)).unwrap(),
        b"inside"
    );
}

#[test]
fn relative_symlink_targets_start_at_link_parent_and_expand_before_dotdot() {
    let mut f = Fixture::new(&[
        (b"a/c", b"relative"),
        (b"x/y/file", b"nested"),
        (b"x/file", b"parent"),
    ]);
    f.run(&symlink(b"a/b/link", b"../c"));
    assert_eq!(f.read(b"a/b/link").unwrap(), b"relative");
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(b"/a/b/link"), false)
            .unwrap(),
        root(b"a/c").unwrap()
    );
    f.run(&symlink(b"dir", b"x/y"));
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(b"dir/../file"), false)
            .unwrap(),
        root(b"x/file").unwrap()
    );
    assert!(f.overlay.resolve(&f.process, &stat(b"a/b/link/")).is_err());
}

#[test]
fn symlink_rename_unlink_exclusive_and_nofollow_act_on_link_identity() {
    let mut f = Fixture::new(&[(b"file", b"preserved")]);
    f.run(&symlink(b"link", b"file"));
    let id = f
        .overlay
        .stat(&root(b"link").unwrap(), false)
        .unwrap()
        .object_id;
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &open(
                    b"link",
                    OpenFlags {
                        read: true,
                        no_follow: true,
                        ..OpenFlags::default()
                    }
                )
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(62)),
    );
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &open(
                    b"link",
                    OpenFlags {
                        create: true,
                        exclusive: true,
                        ..OpenFlags::default()
                    }
                )
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(17))
    );
    f.run(&rename(b"link", b"moved"));
    assert_eq!(
        f.overlay
            .stat(&root(b"moved").unwrap(), false)
            .unwrap()
            .object_id,
        id
    );
    assert_eq!(f.read(b"moved").unwrap(), b"preserved");
    f.run(&symlink(b"dest", b"absent"));
    f.run(&rename(b"moved", b"dest"));
    assert_eq!(
        f.overlay.read_link(&root(b"dest").unwrap()).unwrap(),
        bytes(b"file")
    );
    f.run(&unlink(b"dest"));
    assert_eq!(f.read(b"file").unwrap(), b"preserved");
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        0
    );
    f.run(&symlink(b"dest", b"missing"));
    assert_eq!(f.read(b"dest").unwrap_err().kind, ErrorKind::NotFound);
    f.run(&open(
        b"dest",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("missing").is_file());
    assert_eq!(
        f.overlay.read_link(&root(b"dest").unwrap()).unwrap(),
        bytes(b"missing")
    );
}

#[test]
fn symlink_prepare_failure_leaves_no_placeholder_or_metadata() {
    let mut f = Fixture::new(&[]);
    f.log.lock().unwrap().fail_prepare = true;
    let action = f
        .overlay
        .resolve(&f.process, &symlink(b"link", b"target"))
        .unwrap();
    assert!(f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .is_err());
    assert!(!f.shadow_root.join("link").exists());
    assert!(!f.control.join("symlinks").exists());
}

#[test]
fn native_lstat_receives_logical_metadata_and_never_rewrites_to_placeholder() {
    struct Encoder;
    impl StatEncoder for Encoder {
        fn encode(
            &mut self,
            _: &ProcessContext,
            _: &FsOp,
            stat: &BlobStat,
        ) -> Result<EmulatedResult> {
            assert_eq!(stat.kind, ObjectKind::LogicalSymlink);
            assert_eq!(stat.len, 4);
            assert_eq!(stat.mode, 0o777);
            Ok(EmulatedResult {
                outcome: OperationOutcome::Success { return_value: 0 },
                memory_writes: vec![MemoryWrite {
                    address: 0x2000,
                    bytes: stat.len.to_le_bytes().to_vec(),
                }],
            })
        }
    }
    let mut f = Fixture::new(&[(b"file", b"target")]);
    f.run(&symlink(b"link", b"file"));
    let op = FsOp::Stat {
        dir: DirRef::Cwd,
        path: bytes(b"link"),
        follow: false,
    };
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap_err().kind,
        ErrorKind::UnsupportedCapability
    );
    f.overlay.set_stat_encoder(Box::new(Encoder)).unwrap();
    let prepared = f.prepare(&op);
    assert!(matches!(prepared.action, ResolvedAction::Emulate(_)));
    f.complete(prepared);
    f.run(&stat(b"link"));
    assert_eq!(
        f.overlay.stat(&root(b"link").unwrap(), true).unwrap().kind,
        ObjectKind::File
    );
}

#[test]
fn immutable_base_symlinks_resolve_and_copy_up_preserves_identity_and_target() {
    let mut base = Fixture::new(&[]);
    base.run(&open(
        b"file",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    fs::write(base.shadow_root.join("file"), b"base bytes").unwrap();
    base.run(&symlink(b"link", b"file"));
    let id = base
        .overlay
        .stat(&root(b"link").unwrap(), false)
        .unwrap()
        .object_id;
    let config = base.overlay.config().unwrap().clone();
    let (storage, _) = base.overlay.into_backends();
    let mut reader = config.context;
    reader.writer_epoch = None;
    let mut f = Fixture::new(&[]);
    f.overlay.base = Some(Box::new(
        StorageBase::new(storage, config.binding, reader).unwrap(),
    ));
    assert_eq!(f.read(b"link").unwrap(), b"base bytes");
    assert_eq!(
        f.overlay.read_link(&root(b"link").unwrap()).unwrap(),
        bytes(b"file")
    );
    assert_eq!(
        f.overlay
            .list(&root(b"").unwrap(), None, 10)
            .unwrap()
            .entries[1]
            .stat
            .kind,
        ObjectKind::LogicalSymlink
    );
    f.run(&rename(b"link", b"moved"));
    assert_eq!(
        f.overlay
            .stat(&root(b"moved").unwrap(), false)
            .unwrap()
            .object_id,
        id
    );
    assert_eq!(
        f.overlay.read_link(&root(b"moved").unwrap()).unwrap(),
        bytes(b"file")
    );
    assert_eq!(f.read(b"link").unwrap_err().kind, ErrorKind::NotFound);
    assert!(base.shadow_root.join("link").exists());
    f.run(&unlink(b"moved"));
    assert_eq!(f.read(b"file").unwrap(), b"base bytes");
}

#[test]
fn missing_control_target_fails_before_rewrite_and_failed_readlink_consumes_buffer() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    f.overlay.set_readlink_buffer(0x1000, 4).unwrap();
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"missing"),
    };
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap_err().kind,
        ErrorKind::NotFound
    );
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"link"),
    };
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap_err().kind,
        ErrorKind::UnsupportedCapability
    );
    let id = f
        .overlay
        .stat(&root(b"link").unwrap(), false)
        .unwrap()
        .object_id;
    fs::remove_file(f.control.join(format!("symlinks/targets/{}", id.0))).unwrap();
    let count = f.log.lock().unwrap().records.len();
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"link"))
            .unwrap_err()
            .kind,
        ErrorKind::CorruptJournal
    );
    assert_eq!(f.log.lock().unwrap().records.len(), count);
}

#[test]
fn symlink_cwd_and_dirfd_anchors_are_resolved_before_identity_checks() {
    let mut f = Fixture::new(&[(b"dir/file", b"anchored")]);
    f.run(&symlink(b"alias", b"dir"));
    let object = f
        .overlay
        .stat(&root(b"dir").unwrap(), true)
        .unwrap()
        .object_id;
    f.process.fds.insert(
        TracedFd(7),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/alias")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    f.process.cwd = bytes(b"/alias");
    for dir in [DirRef::Cwd, DirRef::Fd(TracedFd(7))] {
        assert_eq!(
            f.overlay
                .resolve_path(&f.process, dir, &bytes(b"file"), false)
                .unwrap(),
            root(b"dir/file").unwrap()
        );
    }
    f.process.fds.get_mut(&TracedFd(7)).unwrap().object = ObjectId(Uuid::new_v4());
    assert_eq!(
        f.overlay
            .resolve_path(&f.process, DirRef::Fd(TracedFd(7)), &bytes(b"file"), false)
            .unwrap_err()
            .kind,
        ErrorKind::StaleHandle
    );
}

#[test]
fn failed_completion_cleanup_is_terminal_and_is_not_repeated() {
    let mut f = Fixture::new(&[]);
    let run_id = f.overlay.config().unwrap().binding.run_id;
    f.log.lock().unwrap().fail_close = true;
    let e = f
        .overlay
        .finish_run(&FinishRunRequest {
            run_id,
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 1,
        })
        .unwrap_err();
    assert!(e.context.contains("journal close after durable completion"));
    assert!(f.overlay.poisoned);
    assert!(f.overlay.config.is_none());
    assert!(f.overlay.base.is_none());
    assert!(f.overlay.renew_writer().is_err());
    f.overlay
        .fail_run(&FailedRunRequest {
            run_id,
            reason: e.to_string(),
            tree_terminated: true,
        })
        .unwrap();
    assert_eq!(f.log.lock().unwrap().closes, 1);
}

#[test]
fn invalid_completion_receipts_never_publish_completion_or_release_authority() {
    for mismatch in 0..3 {
        let mut f = Fixture::with_bad_receipt(&[], Some(mismatch));
        let run_id = f.overlay.config().unwrap().binding.run_id;
        let e = f
            .overlay
            .finish_run(&FinishRunRequest {
                run_id,
                root_status: Some(ExitStatus::Code(0)),
                processes_exited: 1,
            })
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ProtocolMismatch);
        assert!(f.overlay.completed_run.is_none());
        assert!(f.overlay.config.is_some());
        assert!(f.log.lock().unwrap().records.iter().all(|r| !matches!(
            r.payload,
            JournalPayload::Lifecycle(JournalLifecycle::RunCompleted { .. })
        )));
        assert_eq!(f.log.lock().unwrap().closes, 0);
        // Pre-completion failure still permits the ordinary failure cleanup.
        f.overlay
            .fail_run(&FailedRunRequest {
                run_id,
                reason: e.to_string(),
                tree_terminated: true,
            })
            .unwrap();
        assert_eq!(f.log.lock().unwrap().closes, 1);
    }
}

#[test]
fn renewal_failure_latches_and_a_poisoned_session_cannot_renew() {
    let mut f = Fixture::new(&[]);
    let lease = f.overlay.config().unwrap().lease.clone();
    f.overlay.storage.release_writer(&lease).unwrap();
    assert!(f.overlay.renew_writer().is_err());
    assert!(f.overlay.poisoned);
    assert_eq!(
        f.overlay.renew_writer().unwrap_err().kind,
        ErrorKind::InvalidState
    );
}

fn access(path: &[u8], mode: AccessMode, follow: bool) -> FsOp {
    FsOp::Access {
        dir: DirRef::Cwd,
        path: bytes(path),
        mode,
        flags: AccessFlags {
            effective_ids: false,
            follow,
        },
    }
}
fn chown(path: &[u8], uid: Option<u32>, gid: Option<u32>, follow: bool) -> FsOp {
    FsOp::Fchownat {
        dir: DirRef::Cwd,
        path: bytes(path),
        uid,
        gid,
        flags: ChownFlags { follow },
    }
}
const READ: AccessMode = AccessMode {
    read: true,
    write: false,
    execute: false,
};

#[test]
fn access_probes_the_namespace_without_materialising_or_journaling() {
    let mut f = Fixture::new(&[(b"nested/file", b"base bytes")]);
    // A base-only object is probed against the immutable base's own physical
    // path: read-through, not copy-up.
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &access(b"nested/file", READ, true))
        .unwrap()
    else {
        panic!("access rewrite")
    };
    assert_eq!(
        native(&plan.paths[0].path.0),
        f.base_root.join("nested/file")
    );
    let prepared = f.prepare(&access(b"nested/file", READ, true));
    assert!(!f.shadow_root.join("nested/file").exists());
    f.complete(prepared);
    // A probe is not a mutation, so nothing reached the journal at all.
    assert!(f.log.lock().unwrap().records.is_empty());
    // W_OK is still a probe. Asking whether the object could be written must
    // not copy it up on the strength of the question.
    let write_probe = access(
        b"nested/file",
        AccessMode {
            read: false,
            write: true,
            execute: false,
        },
        true,
    );
    let prepared = f.prepare(&write_probe);
    f.complete(prepared);
    assert!(!f.shadow_root.join("nested/file").exists());
    assert!(f.log.lock().unwrap().records.is_empty());
    // Once the object is in the shadow the probe follows it there.
    f.run(&open(
        b"nested/file",
        OpenFlags {
            read: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &access(b"nested/file", READ, true))
        .unwrap()
    else {
        panic!("access rewrite")
    };
    assert_eq!(
        native(&plan.paths[0].path.0),
        f.shadow_root.join("nested/file")
    );
    // A truly-absent target resolves to NotFound: the base is the host, so the
    // supervisor resumes the tracee's own unrewritten faccessat and the kernel's
    // ENOENT equals the namespace's answer. This is the passthrough #49 must not
    // disturb.
    assert_eq!(
        f.overlay
            .resolve(&f.process, &access(b"nested/missing", READ, true))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    // A whiteout-hidden target resolves to Deny(ENOENT) instead, so the supervisor
    // emulates the errno rather than resuming a faccessat that would see the
    // still-present base file (#49).
    f.run(&unlink(b"nested/file"));
    assert_eq!(
        f.overlay
            .resolve(&f.process, &access(b"nested/file", READ, true))
            .unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    // A bare existence probe (F_OK, all-false) of a directory still resolves.
    assert!(matches!(
        f.overlay
            .resolve(&f.process, &access(b"nested", AccessMode::default(), true))
            .unwrap(),
        ResolvedAction::Rewrite(_)
    ));
}

#[test]
fn access_follows_a_logical_symlink_and_never_probes_its_placeholder() {
    let mut f = Fixture::new(&[(b"b/file", b"base")]);
    f.run(&symlink(b"a/link", b"/b/file"));
    // Following resolves to the target's physical path, not the link's.
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &access(b"a/link", READ, true))
        .unwrap()
    else {
        panic!("access rewrite")
    };
    assert_eq!(native(&plan.paths[0].path.0), f.base_root.join("b/file"));
    // Not following must not reach the placeholder: it is a regular file whose
    // own mode is not the 0o777 the overlay reports for every logical symlink.
    let placeholder = f.shadow_root.join("a/link");
    assert!(fs::symlink_metadata(&placeholder).unwrap().is_file());
    for mode in [
        AccessMode::default(),
        READ,
        AccessMode {
            read: true,
            write: true,
            execute: true,
        },
    ] {
        assert_eq!(
            f.overlay
                .resolve(&f.process, &access(b"a/link", mode, false))
                .unwrap(),
            ResolvedAction::Emulate(EmulatedResult {
                outcome: OperationOutcome::Success { return_value: 0 },
                memory_writes: vec![],
            }),
            "mode {mode:?}"
        );
    }
    // A dangling logical symlink still answers ENOENT when followed.
    f.run(&symlink(b"a/dangling", b"/b/absent"));
    assert_eq!(
        f.overlay
            .resolve(&f.process, &access(b"a/dangling", READ, true))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

#[test]
fn fchownat_follows_a_logical_symlink_to_the_object_it_owns() {
    // `follow_final`'s `_ => false` default is nofollow, which is wrong for
    // fchownat: POSIX follows unless AT_SYMLINK_NOFOLLOW is set. Losing the
    // arm that says so would silently chown the link placeholder instead of its
    // target, so pin the resolved path rather than trusting the comment.
    let mut f = Fixture::new(&[(b"b/file", b"base")]);
    f.run(&symlink(b"a/link", b"/b/file"));
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &chown(b"a/link", Some(501), Some(20), true))
        .unwrap()
    else {
        panic!("fchownat rewrite")
    };
    // The target's path, not the link's. Both are under the shadow root because
    // a mutation always rewrites there, so the file name is what discriminates.
    assert_eq!(native(&plan.paths[0].path.0), f.shadow_root.join("b/file"));
    // lchown acts on the link itself, which is the placeholder.
    let ResolvedAction::Rewrite(plan) = f
        .overlay
        .resolve(&f.process, &chown(b"a/link", Some(501), Some(20), false))
        .unwrap()
    else {
        panic!("fchownat rewrite")
    };
    assert_eq!(native(&plan.paths[0].path.0), f.shadow_root.join("a/link"));
}

#[test]
fn fchownat_journals_a_chown_intent_against_a_copied_up_object() {
    let mut f = Fixture::new(&[(b"nested/file", b"base bytes")]);
    // The journaled object is the one the namespace already knows about, so
    // read its identity before the transaction opens.
    let object = f
        .overlay
        .stat(&root(b"nested/file").unwrap(), true)
        .unwrap();
    // Ownership is applied by the kernel against the rewritten path, so the
    // rewrite must name the shadow even though the object is base-only.
    let action = f
        .overlay
        .resolve(
            &f.process,
            &chown(b"nested/file", Some(501), Some(20), true),
        )
        .unwrap();
    let ResolvedAction::Rewrite(plan) = &action else {
        panic!("fchownat rewrite")
    };
    assert_eq!(
        native(&plan.paths[0].path.0),
        f.shadow_root.join("nested/file")
    );
    assert!(!f.shadow_root.join("nested/file").exists());
    let id = OperationId(Uuid::new_v4());
    let prepared = f.overlay.prepare(id, &action).unwrap();
    // Copy-up ran before the kernel could touch the immutable base.
    assert_eq!(
        fs::read(f.shadow_root.join("nested/file")).unwrap(),
        b"base bytes"
    );
    f.complete(prepared);
    assert_eq!(
        fs::read(f.base_root.join("nested/file")).unwrap(),
        b"base bytes"
    );
    let log = f.log.lock().unwrap().records.clone();
    assert_eq!(log.len(), 3);
    // `object` is the pre-copy-up identity, so on its own the record would name
    // something the kernel never touched. The path locates the shadow object
    // that was actually chowned, and copy_up records that the materialisation
    // happened at all, so a reader can tell a pre-copy-up crash from a later one.
    let shadow_id = f
        .overlay
        .stat(&root(b"nested/file").unwrap(), true)
        .unwrap()
        .object_id;
    assert_ne!(
        shadow_id, object.object_id,
        "copy-up must give the shadow object its own identity, or this test proves nothing"
    );
    assert!(matches!(&log[0].payload,
        JournalPayload::Prepare { intent: JournalIntent::Chown { object: o, path, uid, gid, copy_up } }
        if *o == object.object_id
            && path.as_bytes() == b"/nested/file"
            && *uid == Some(501)
            && *gid == Some(20)
            && *copy_up));
    assert!(matches!(
        log[1].payload,
        JournalPayload::ObservedResult { .. }
    ));
    assert!(matches!(log[2].payload, JournalPayload::Commit));
}

#[test]
fn fchownat_carries_the_unchanged_id_sentinel_and_link_identity_into_the_journal() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"/target"));
    // lchown acts on the link itself. The placeholder carries the logical
    // symlink's own uid/gid, so the shadow already holds a chownable object
    // and copy-up is a no-op rather than a second placeholder.
    let object = f.overlay.stat(&root(b"link").unwrap(), false).unwrap();
    assert_eq!(object.kind, ObjectKind::LogicalSymlink);
    let prepared = f.prepare(&chown(b"link", None, None, false));
    let ResolvedAction::Rewrite(plan) = &prepared.action else {
        panic!("fchownat rewrite")
    };
    assert_eq!(native(&plan.paths[0].path.0), f.shadow_root.join("link"));
    f.complete(prepared);
    assert_eq!(
        f.overlay.read_link(&root(b"link").unwrap()).unwrap(),
        bytes(b"/target")
    );
    // The sentinel survives as `None`: a no-op request is journaled as a no-op,
    // never as a change to ID 4294967295.
    let log = f.log.lock().unwrap().records.clone();
    assert!(matches!(&log[3].payload,
        JournalPayload::Prepare {
            intent: JournalIntent::Chown { object: o, path, uid: None, gid: None, copy_up: false }
        }
        if *o == object.object_id && path.as_bytes() == b"/link"));
    drop(log);
    // An absent target is ENOENT before anything is journaled or copied up.
    let before = f.log.lock().unwrap().records.len();
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"absent", Some(0), None, true))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(f.log.lock().unwrap().records.len(), before);
}

#[test]
fn a_base_only_directory_chown_is_refused_before_anything_is_journaled() {
    // prepare appends and flushes the Chown intent before the copy-up that
    // would fail here, so refusing at resolve is what keeps the journal free of
    // an ownership change that never happened. `chown -R` over a base tree
    // reaches this on its first directory.
    //
    // What this pins is the *session*, not the run. Fchownat is Materialise, so
    // the supervisor has no non-mutating NotFound resume to fall back on: the
    // refusal below propagates and ends the run rather than reaching the tracee
    // as an errno. The session staying usable is what keeps the journal
    // reconcilable, not what keeps the tracee running.
    let mut f = Fixture::new(&[(b"dir/file", b"base")]);
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"dir", Some(0), Some(0), true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability
    );
    // Nothing durable, and nothing to reconcile: no intent, no Commit, no Abort.
    assert!(f.log.lock().unwrap().records.is_empty());
    assert!(!f.shadow_root.join("dir").exists());
    // The overlay session is usable afterwards rather than poisoned, which is
    // the whole point of refusing before prepare. The run still ends; see above.
    assert!(!f.overlay.poisoned);
    assert!(matches!(
        f.overlay.resolve(&f.process, &stat(b"dir/file")).unwrap(),
        ResolvedAction::Rewrite(_)
    ));
    // A directory already in the shadow needs no copy-up, so it still chowns.
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"made"),
        mode: 0o750,
    });
    let prepared = f.prepare(&chown(b"made", Some(501), Some(20), true));
    assert!(matches!(prepared.action, ResolvedAction::Rewrite(_)));
    f.complete(prepared);
    // Assert on the chown's own record. Taking the first Prepare here would pick
    // up the mkdir's Create and pass whether or not the chown journaled anything.
    let intents: Vec<_> = f
        .log
        .lock()
        .unwrap()
        .records
        .iter()
        .filter_map(|r| match &r.payload {
            JournalPayload::Prepare { intent } => Some(intent.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(intents.len(), 2, "one Create for the mkdir, one Chown");
    assert!(matches!(
        &intents[0],
        JournalIntent::Create {
            directory: true,
            ..
        }
    ));
    assert!(matches!(&intents[1],
        JournalIntent::Chown { path, uid: Some(501), gid: Some(20), copy_up: false, .. }
        if path.as_bytes() == b"/made"));
}

#[test]
fn an_unchanged_id_chown_of_a_base_object_is_refused_rather_than_silently_re_owning_it() {
    // The kernel sets only the IDs the tracee supplied. Were this allowed on a
    // shadow object that does not wear the base's ownership, a POSIX no-op
    // chown(-1, -1) would silently move the object to our identity, which is the
    // opposite of what the sentinel asks for.
    //
    // #60 lifted the half of this that was a missing mechanism: copy-up now
    // carries the base's uid/gid onto the shadow, so the sentinel is honourable
    // wherever the carry holds. What remains is privilege, per object -- and
    // this test is the case where it does not hold. `force_owner` is what makes
    // it that case: a base object owned by a uid umbra cannot take ownership of
    // is the ordinary situation for an overlay and the one CI cannot construct
    // for real, because creating a root-owned file needs root. Every assertion
    // below is the one this test has always made; only the fixture now names the
    // condition the refusal still depends on. The lifted half is pinned by
    // `an_unchanged_id_chown_is_admitted_once_copy_up_can_carry_the_base_owner`.
    let mut f = Fixture::build(
        &[(b"file", b"base bytes")],
        Setup {
            force_owner: Some((4242, 4242)),
            ..Setup::default()
        },
    );
    for (uid, gid) in [(None, None), (Some(501), None), (None, Some(20))] {
        assert_eq!(
            f.overlay
                .resolve(&f.process, &chown(b"file", uid, gid, true))
                .unwrap_err()
                .kind,
            ErrorKind::UnsupportedCapability,
            "uid {uid:?} gid {gid:?}"
        );
    }
    // Refused before anything durable or material happened.
    assert!(f.log.lock().unwrap().records.is_empty());
    assert!(!f.shadow_root.join("file").exists());
    assert!(!f.overlay.poisoned);
    // Setting both IDs inherits nothing from the copy, so it is still allowed.
    let prepared = f.prepare(&chown(b"file", Some(501), Some(20), true));
    f.complete(prepared);
    assert!(f.shadow_root.join("file").is_file());
    // And once the object is in the shadow, copy_up is a no-op, so the sentinel
    // is safe again: the ID left alone is the shadow object's own.
    let prepared = f.prepare(&chown(b"file", None, None, true));
    assert!(matches!(prepared.action, ResolvedAction::Rewrite(_)));
    f.complete(prepared);
}

#[test]
fn chowning_a_base_only_logical_symlink_copies_it_up_and_keeps_its_identity() {
    // copy_up's LogicalSymlink branch runs only for a base-only object, and it
    // re-creates the placeholder through create_symlink(.., stat.object_id),
    // deliberately preserving the base identity. So copy_up: true with an
    // *unchanged* object id is reachable — the one case where the journal
    // record's object still names the object the kernel chowns.
    let mut base = Fixture::new(&[]);
    base.run(&open(
        b"file",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    fs::write(base.shadow_root.join("file"), b"base bytes").unwrap();
    base.run(&symlink(b"link", b"file"));
    let id = base
        .overlay
        .stat(&root(b"link").unwrap(), false)
        .unwrap()
        .object_id;
    let config = base.overlay.config().unwrap().clone();
    let (storage, _) = base.overlay.into_backends();
    let mut reader = config.context;
    reader.writer_epoch = None;
    let mut f = Fixture::new(&[]);
    f.overlay.base = Some(Box::new(
        StorageBase::new(storage, config.binding, reader).unwrap(),
    ));
    // The link exists only in the base, so nothing is in the shadow yet.
    assert!(!f.shadow_root.join("link").exists());
    assert_eq!(
        f.overlay
            .stat(&root(b"link").unwrap(), false)
            .unwrap()
            .object_id,
        id
    );
    // lchown with both IDs set: allowed, and it enters the symlink copy-up.
    let prepared = f.prepare(&chown(b"link", Some(501), Some(20), false));
    assert!(fs::symlink_metadata(f.shadow_root.join("link"))
        .unwrap()
        .is_file());
    f.complete(prepared);
    // Identity and target both survive the materialisation.
    assert_eq!(
        f.overlay
            .stat(&root(b"link").unwrap(), false)
            .unwrap()
            .object_id,
        id
    );
    assert_eq!(
        f.overlay.read_link(&root(b"link").unwrap()).unwrap(),
        bytes(b"file")
    );
    let log = f.log.lock().unwrap().records.clone();
    assert!(matches!(&log[0].payload,
        JournalPayload::Prepare {
            intent: JournalIntent::Chown { object: o, path, copy_up: true, .. }
        }
        if *o == id && path.as_bytes() == b"/link"));
}

// Errnos the kernel routinely hands back on a Materialise operation. Named so
// the abort-contract tests read as the failures they model; test-local because
// nothing in the crate API spells them.
const EPERM: Errno = Errno(1);
const EACCES: Errno = Errno(13);
const ENOSPC: Errno = Errno(28);

// Case (a): a kernel-returned errno on a metadata mutation.
#[test]
fn a_kernel_rejected_chown_reconciles_and_leaves_the_session_usable() {
    // EPERM is the ordinary answer when an unprivileged tracee chowns to
    // another uid. Fchownat is a Materialise operation, so before #53 that
    // routine failure took the poisoning mutation abort path and ended the run
    // instead of handing the tracee its errno. `KernelRefused` names the
    // observed fact, so the abort reconciles: it returns Ok, the session stays
    // usable, and the supervisor goes on to resume the tracee.
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
        .unwrap();
    assert!(!f.overlay.poisoned);
    let payloads = f.log.lock().unwrap().records.clone();
    assert!(matches!(
        &payloads[0].payload,
        JournalPayload::Prepare {
            intent: JournalIntent::Chown { .. }
        }
    ));
    assert!(matches!(
        payloads[1].payload,
        JournalPayload::ObservedResult { .. }
    ));
    // Reconciling does not make the transaction vanish: the Abort record is
    // still written, and now names the kernel's own verdict.
    assert!(matches!(
        &payloads[2].payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "a failed chown must not commit"
    );
    // The copy-up is not rolled back, and abort does not claim it was: the
    // shadow object stays, carrying the base's bytes. `file` is at the root, so
    // `copy_up` materialised no ancestors here; under a not-yet-shadowed base
    // directory it would also have materialised one, and that one now carries the
    // base directory's own group and other bits rather than a conjured `0o755`
    // (#56 is fixed --
    // `a_kernel_refused_op_under_a_restricted_base_directory_reconciles_and_keeps_the_mode`
    // covers exactly this shape). Copy-up is uncounted by choice, not because it
    // changes nothing -- see `copy_up` and `Pending.rollback`.
    assert_eq!(fs::read(f.shadow_root.join("file")).unwrap(), b"base bytes");
    assert_eq!(fs::read(f.base_root.join("file")).unwrap(), b"base bytes");
    // The run continues: a reconciled session still serves reads and still
    // accepts the next transaction.
    assert_eq!(f.read(b"file").unwrap(), b"base bytes");
    let retried = f.prepare(&chown(b"file", Some(0), Some(0), true));
    f.complete(retried);
}

// Case (b): a kernel-returned errno on the rename/whiteout path.
#[test]
fn a_kernel_rejected_rename_reconciles_without_applying_commit_time_whiteouts() {
    // A rename across paths is the widest Materialise plan: it carries both
    // source/destination whiteouts and, when the destination is a logical
    // symlink, a retired symlink index. Those are applied in `commit`, never in
    // `abort`, so reconciling a refused rename must leave the namespace exactly
    // as it was -- no whiteout set, no index retired.
    let mut f = Fixture::new(&[(b"source", b"base bytes")]);
    f.run(&symlink(b"target", b"elsewhere"));
    let indexes = f.control.join("symlinks/objects");
    let count = |dir: &PathBuf| fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(
        count(&indexes),
        1,
        "the destination symlink has an index to retire"
    );
    // Everything the setup symlink journaled is already behind us; only the
    // refused rename's own records are inspected below.
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&rename(b"source", b"target"));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EACCES))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
        .unwrap();
    assert!(!f.overlay.poisoned);
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(matches!(
        &payloads[0].payload,
        JournalPayload::Prepare {
            intent: JournalIntent::Rename { .. }
        }
    ));
    assert!(matches!(
        payloads[1].payload,
        JournalPayload::ObservedResult { .. }
    ));
    assert!(matches!(
        &payloads[2].payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "the refused rename must not commit"
    );
    // No whiteout marker was written at all: the source is still visible and
    // the control tree has no whiteout namespace.
    assert!(!f.control.join("whiteouts").exists());
    assert_eq!(f.read(b"source").unwrap(), b"base bytes");
    // The destination index was not retired, so the destination is still the
    // logical symlink it was before the refused rename.
    assert_eq!(count(&indexes), 1);
    assert_eq!(
        f.overlay.read_link(&root(b"target").unwrap()).unwrap(),
        bytes(b"elsewhere")
    );
}

// Case (c): a kernel-returned errno on the data path.
#[test]
fn a_kernel_rejected_write_open_reconciles_and_the_session_keeps_serving_reads() {
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    // `FsOp::Write` on *this* descriptor still cannot reach `prepare`, and the
    // reason changed with userspace routing: `resolve` no longer refuses
    // descriptor-addressed data operations outright, it refuses a descriptor it
    // never issued. `f.process` binds no descriptor 3, so the answer is `EBADF`
    // as a denial -- which `prepare` never sees, because the supervisor answers a
    // denial before minting an operation.
    //
    // The assertion is kept rather than dropped because what it guards is
    // unchanged: this case is about a *kernel-returned errno* reconciling, and it
    // needs the data-path operation that reaches `prepare` to be the write-mode
    // `Open` below, not the `Write`. A routed write that does reach `prepare`
    // needs a descriptor the engine issued, which needs a routed `Open`, which
    // needs a backend with no kernel path -- so it is covered end to end rather
    // than here, by `userspace_run.rs`'s
    // `a_routed_run_creates_writes_reopens_reads_and_compares_end_to_end` and
    // `a_routed_transfer_past_the_backend_bound_is_short_rather_than_fatal`.
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &FsOp::Write {
                    fd: TracedFd(3),
                    length: 4,
                    offset: None,
                },
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(9))
    );
    let prepared = f.prepare(&open(
        b"file",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    ));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    let payloads = f.log.lock().unwrap().records.clone();
    assert!(matches!(
        &payloads.last().unwrap().payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert_eq!(f.read(b"file").unwrap(), b"base bytes");
    assert_eq!(fs::read(f.base_root.join("file")).unwrap(), b"base bytes");
}

// The two branches of `prepare`'s mutating `Open` arm. Nothing else in the suite
// distinguishes them -- the case (c) test above deliberately opens an *existing*
// file, so it exercises copy-up only -- and a change that erased the distinction
// would otherwise be invisible to CI. The boundary that used to run between them
// has moved: both reconcile now, and the poison line runs between a creation
// `abort` can unlink and one it cannot, pinned by the base-absent-parent sibling
// below.
#[test]
fn a_refused_copy_up_open_reconciles() {
    // The base already holds the object, so `prepare` duplicated it into the
    // shadow instead of creating it, and the transaction is reconcilable. A
    // root-level path, so no ancestors were materialised either.
    let mut f = Fixture::new(&[(b"existing", b"base bytes")]);
    let prepared = f.prepare(&open(
        b"existing",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    ));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert_eq!(f.read(b"existing").unwrap(), b"base bytes");
    // The copy the shadow now holds is not rolled back and must not be: it
    // duplicates what the base already exposes, so nothing about the content
    // view turns on whether it is there.
    assert_eq!(
        fs::read(f.shadow_root.join("existing")).unwrap(),
        b"base bytes"
    );
}

// The creating side, which is what #55 changes. `prepare` materialises an object
// that did not logically exist; `abort` unlinks it and reconciles, so the tracee
// gets its errno and the namespace is left exactly as it was found.
#[test]
fn a_refused_creating_open_rolls_back_the_object_and_reconciles() {
    let mut f = Fixture::new(&[]);
    assert_eq!(f.read(b"fresh").unwrap_err().kind, ErrorKind::NotFound);
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&create_open(b"fresh"));
    assert!(
        f.shadow_root.join("fresh").exists(),
        "prepare materialised the object, so the rollback below is not vacuous"
    );
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // Filesystem-level, not merely the engine's view of it: a "rollback" that
    // only cleared in-memory state would satisfy every other assertion here.
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "abort unlinked what prepare created"
    );
    // The divergence is *absent*, not merely refused. A session that reconciled
    // without rolling back would report the path present and empty.
    assert_eq!(f.read(b"fresh").unwrap_err().kind, ErrorKind::NotFound);
    // The Abort record is still written for every mutating abort (#53); the
    // rollback runs after it, and no Commit is forged to describe it.
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(matches!(
        &payloads.last().unwrap().payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "a refused open must not commit"
    );
    // The load-bearing one. Before the rollback this path answered every later
    // `O_CREAT|O_EXCL` with `AlreadyExists` forever, which wedges the lock-file
    // and atomic-temp-file idioms permanently after a single transient ENOSPC.
    // It now resolves, and the whole retry runs to completion.
    assert!(matches!(
        f.overlay
            .resolve(&f.process, &exclusive_open(b"fresh"))
            .unwrap(),
        ResolvedAction::Rewrite(_)
    ));
    f.run(&exclusive_open(b"fresh"));
    assert_eq!(f.read(b"fresh").unwrap(), b"");
}

// The rollback's storage requests belong to the transaction, not to the run.
// `context()` seeds each request's operation ID from the live `Pending`, falling
// back to the run-level context when there is none, so clearing `self.pending`
// before the unlink loop would silently charge the undo of a journaled `Prepare`
// to the session -- the one storage request whose attribution a backend log most
// needs to be right.
#[test]
fn the_rollbacks_unlink_is_attributed_to_the_transaction_it_undoes() {
    let unlinks = Unlinks::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            unlinks: Some(unlinks.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&create_open(b"fresh"));
    unlinks.lock().unwrap().clear();
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    let unlinks = unlinks.lock().unwrap();
    let (path, context) = match unlinks.as_slice() {
        [one] => one,
        other => panic!("the rollback issues exactly one unlink, got {other:?}"),
    };
    assert_eq!(path, &root(b"fresh").unwrap());
    // Derived, not equal: `context()` gives every request inside one transaction
    // its own identity so a backend cannot bind two different requests to one
    // idempotency key. What must hold is that the *seed* was the transaction's
    // ID rather than the run-level one.
    assert_ne!(context.operation_id, prepared.operation_id);
    assert!(
        (1..=64).any(
            |serial| prepared.operation_id.derive(f.overlay.session, serial)
                == context.operation_id
        ),
        "the unlink must derive from the aborted transaction's operation ID"
    );
}

// The benign-ancestor half at the `create` site. The reconciled-rename test below
// pins this at the `parents` site, but this is where a rollback entry and a
// surviving benign ancestor actually coexist: `dir` is base-only, so `parents`
// materialises a shadow of a directory the run already exposes and does not
// report it, while the file underneath it goes on the rollback list and is
// unlinked. This is the pin that keeps #64's directory rollback from
// over-reaching into "remove every ancestor prepare touched".
#[test]
fn a_refused_creating_open_under_a_base_only_parent_rolls_back_only_the_object() {
    // `0o555` on the base directory, so the widening is observable: without it
    // the shadow would come back `0o555` too, and against a default `0o755` base
    // the assertion below would hold whether or not the widening happened.
    let mut f = Fixture::with_base_modes(&[(b"dir/other", b"other")], &[(b"dir", 0o555)]);
    assert!(!f.shadow_root.join("dir").exists());
    let prepared = f.prepare(&create_open(b"dir/fresh"));
    assert!(f.shadow_root.join("dir/fresh").exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // The object is gone; the ancestor stays. Removing the ancestor is possible
    // since #64 -- `LocalStorage` answers `RemoveDirectory` now -- and is still
    // not wanted: it shadows a directory the run already exposed, so `parents`
    // does not report it and it never reaches the rollback list. That this
    // survives a build that *can* remove it is what makes the assertion mean
    // something it did not mean before.
    assert!(!f.shadow_root.join("dir/fresh").exists());
    assert!(f.shadow_root.join("dir").is_dir());
    assert_eq!(f.read(b"dir/fresh").unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(f.read(b"dir/other").unwrap(), b"other");
    // What the ancestor does leave behind, so the narrowed claim in `parents` is
    // pinned rather than asserted only in prose: a shadow directory now outranks
    // the base one in `lookup`, and it carries #56's widened owner bits, so a
    // `0o555` base directory reads back `0o755` after a syscall the tracee was
    // told had failed. This is the commit path's pre-existing divergence,
    // inherited rather than introduced -- `copy_up` leaves the same thing behind
    // on the same walk -- but it survives a *reconciled abort*, which is what this
    // pins. `& !umask()` because `mkdir(2)` masks what `LocalStorage` requests.
    assert_eq!(mode_of(&shadow(&f, b"dir")), 0o755 & !umask());
    // And the base is never modified to make any of it work.
    assert_eq!(mode_of(&f.base_root.join("dir")), 0o555);
    // The retry is not wedged: the path is creatable again.
    f.run(&exclusive_open(b"dir/fresh"));
    assert_eq!(f.read(b"dir/fresh").unwrap(), b"");
}

// The sibling that used to carry the poison half at this site, flipped by
// [#64](https://github.com/invakid404/umbra/issues/64). `newdir` exists in
// neither the shadow nor the base, so `parents` still materialises a directory
// shadowing nothing -- the materialisation is unchanged and is still the case
// under test. What changed is its undo: `LocalStorage` answers `RemoveDirectory`
// now, so the ancestor goes on `rollback` rather than latching the since-retired
// `Pending.created`, and the refusal reconciles. The poison half did not disappear
// with it; it moved to the siblings whose subject is an undo that *failed* --
// `a_refused_rename_whose_destination_parent_rollback_fails_poisons` here, and the
// three `a_symlink_rollback_that_cannot_unlink_…_poisons` at the symlink arm.
// [#69](https://github.com/invakid404/umbra/issues/69) retired the latch
// mechanism entirely, so that is now the only surviving one.
#[test]
fn a_refused_creating_open_under_a_base_absent_parent_rolls_back_the_object_and_its_ancestor() {
    let mut f = Fixture::new(&[]);
    assert_eq!(
        f.read(b"newdir/fresh").unwrap_err().kind,
        ErrorKind::NotFound
    );
    let prepared = f.prepare(&create_open(b"newdir/fresh"));
    assert!(
        f.shadow_root.join("newdir").is_dir(),
        "prepare materialised a directory that shadows nothing"
    );
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // The *ancestor* is the assertion that earns the rename: a build that
    // unlinked the file and left the phantom directory standing would pass on
    // `newdir/fresh` alone, and would have left exactly the divergence the gate
    // exists to prevent.
    assert!(!f.shadow_root.join("newdir/fresh").exists());
    assert!(
        !f.shadow_root.join("newdir").exists(),
        "the ancestor materialised over nothing must be gone too"
    );
    assert_eq!(
        f.read(b"newdir/fresh").unwrap_err().kind,
        ErrorKind::NotFound
    );
    // The retry is not wedged, one level deeper than the root-level case above:
    // the `O_CREAT|O_EXCL` lock-file idiom works after the refusal instead of
    // answering `AlreadyExists` forever.
    f.run(&exclusive_open(b"newdir/fresh"));
    assert_eq!(f.read(b"newdir/fresh").unwrap(), b"");
}

// The multi-level case, and the only place the reverse-insertion claim in
// `Pending.rollback` is observable: with one ancestor, "leaf before parents" and
// "any order" are the same walk. `a`, `a/b` and `a/b/c` are all materialised over
// nothing, so the list is `[(a,Dir), (a/b,Dir), (a/b/c,Dir), (a/b/c/fresh,File)]`
// and only the reverse walk gives each `rmdir` an empty directory -- forward
// order would meet `ENOTEMPTY` at `a` and poison.
#[test]
fn a_refused_creating_open_rolls_back_a_whole_materialised_ancestor_cascade() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"a/b/c/fresh"));
    assert!(f.shadow_root.join("a/b/c/fresh").exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // Every level, not just the deepest: a rollback that stopped at `a/b/c`
    // would leave two phantom directories and still satisfy an assertion about
    // the leaf alone.
    for level in ["a/b/c/fresh", "a/b/c", "a/b", "a"] {
        assert!(
            !f.shadow_root.join(level).exists(),
            "{level} survived the rollback"
        );
    }
    assert_eq!(
        f.read(b"a/b/c/fresh").unwrap_err().kind,
        ErrorKind::NotFound
    );
    f.run(&exclusive_open(b"a/b/c/fresh"));
    assert_eq!(f.read(b"a/b/c/fresh").unwrap(), b"");
}

// The flip of `a_refused_symlink_creation_still_poisons`, which this replaces.
// That test pinned the last op whose `prepare` the engine refused to undo: the
// placeholder is a file `Unlink` could always have removed, but `create_symlink`
// also writes two Control blobs, and the backing index is keyed on the
// placeholder's backend `ObjectId`, so dropping the placeholder alone would
// strand it. [#69](https://github.com/invakid404/umbra/issues/69) makes that one
// entry -- `RollbackEntry::Symlink`, three recorded paths removed index-first --
// and the refusal reconciles.
//
// The poison half did not disappear with the latch, and this test is not where it
// went: it moved to the three
// `a_symlink_rollback_that_cannot_unlink_…_poisons` siblings below, one per
// removal, which is the same shape #55 and #64 gave their own flipped tests.
//
// Honest about reachability, on the same terms as
// `a_refused_mkdir_rolls_back_the_directory_it_created` below and for the same
// reason. `resolve` answers `Emulate` for `FsOp::Symlink`, so the supervisor
// never produces this sequence and `observe_emulated_refusal` fabricates it. The
// caveat has changed sign rather than gone: it used to excuse a poison the
// corroboration conjunct would have produced anyway, and that argument died with
// the latch. It now says only that the arm is wired ahead of a non-emulated
// `symlinkat`, and `Overlay::abort` is a namespace API this suite calls directly,
// so the rule is pinned at the layer that owns it.
#[test]
fn a_refused_symlink_creation_rolls_back_the_placeholder_and_both_control_blobs() {
    let mut f = Fixture::new(&[]);
    assert_eq!(f.read(b"link").unwrap_err().kind, ErrorKind::NotFound);
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    let id = prepared.operation_id;
    assert!(
        fs::symlink_metadata(f.shadow_root.join("link"))
            .unwrap()
            .is_file(),
        "prepare wrote the placeholder, so the rollback below is not vacuous"
    );
    assert!(f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // Filesystem-level, and all three objects: a build that unlinked the
    // placeholder alone would satisfy the `read` below and still leave a backing
    // index pointing at a backend object ID that no longer exists.
    assert!(
        !f.shadow_root.join("link").exists(),
        "abort unlinked the placeholder"
    );
    assert!(
        !f.control
            .join(format!("symlinks/targets/{}", id.0))
            .exists(),
        "the Control target blob is gone too"
    );
    // By count rather than by name: the index is keyed on the *backend* object ID
    // the shadow assigned the placeholder, which this test never sees -- and that
    // opacity is precisely why the entry has to carry the path.
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        0,
        "the backing index is gone, not stranded"
    );
    assert_eq!(f.read(b"link").unwrap_err().kind, ErrorKind::NotFound);
    // The load-bearing one, the same as at the creating-`Open` site: before the
    // rollback this path answered every later `O_CREAT|O_EXCL` with
    // `AlreadyExists` forever.
    f.run(&exclusive_open(b"link"));
    assert_eq!(f.read(b"link").unwrap(), b"");
}

// The four-objects case, and the replacement for
// `a_latched_transaction_undoes_nothing_it_created`, whose own prose named the
// four: "a symlink's placeholder, its materialised ancestor, its Control target
// blob and its backing index are four objects that would each have to survive a
// partial undo." Three of them were what the issue counted; the fourth is the
// finding. `create_symlink` reaches `create` -> `parents` for the placeholder, so
// `symlink("newdir/link", …)` materialises `newdir/` over nothing, and a build
// that undid only the three named pieces would leave a phantom directory standing
// after a reconciled abort -- precisely the divergence
// [#64](https://github.com/invakid404/umbra/issues/64) closed for the
// creating-`Open` arm, reintroduced here.
//
// The ancestor is not folded into `RollbackEntry::Symlink`. It is an ordinary
// `Directory` entry the arm queues *before* its own, so the reverse walk unwinds
// it leaf-first like every other materialised ancestor -- which is also what makes
// the `remove_directory` meet an empty directory here, the three `unlink`s having
// run first.
#[test]
fn a_refused_symlink_creation_rolls_back_its_materialised_ancestor_too() {
    let mut f = Fixture::new(&[]);
    assert_eq!(
        f.read(b"newdir/link").unwrap_err().kind,
        ErrorKind::NotFound
    );
    let prepared = f.prepare(&symlink(b"newdir/link", b"/target"));
    let id = prepared.operation_id;
    assert!(
        f.shadow_root.join("newdir").is_dir(),
        "prepare materialised a directory that shadows nothing"
    );
    assert!(f.shadow_root.join("newdir/link").exists());
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // The *ancestor* is the assertion that earns this test: a build that removed
    // the placeholder and both blobs and left `newdir/` standing would pass every
    // other assertion here and would have left exactly the divergence the gate
    // exists to prevent.
    assert!(!f.shadow_root.join("newdir/link").exists());
    assert!(
        !f.shadow_root.join("newdir").exists(),
        "the ancestor materialised for the placeholder must be gone too"
    );
    assert!(!f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        0,
        "the backing index is gone, not stranded"
    );
    assert_eq!(
        f.read(b"newdir/link").unwrap_err().kind,
        ErrorKind::NotFound
    );
    // The retry is not wedged, one level deeper than the root-level case above.
    f.run(&exclusive_open(b"newdir/link"));
    assert_eq!(f.read(b"newdir/link").unwrap(), b"");
}

// The symlink undo's own failure path, in three siblings -- one per removal. This
// is #55's rollback-fails-poison rule and #64's `remove_directory` analogue
// extended to the three `unlink`s of `RollbackEntry::Symlink`, and it is where the
// poison half of `a_refused_symlink_creation_still_poisons` went.
//
// Each asserts the backend's own kind, deliberately not `InvalidState`. This is
// the one `abort` path whose error is the storage backend's rather than the
// engine's, and the engine must not classify it: the same refusal is `Io` from
// `LocalStorage`, `InvalidState` from `umbra-storage-tar` and the kernel's errno
// from the NFS backends. A sibling asserting `InvalidState` out of habit would be
// asserting the engine had classified something it must pass through.
//
// Together they also pin the *order*, which is otherwise unobservable: what is
// still standing after each failure is a function of how far the loop got. Step 1
// is the one step that is forced -- the index's name is derived from the
// placeholder's backend object ID -- so it goes first, and the residue tables
// below are the visible consequence.

// Step 1. Nothing has been removed yet, so all three objects are still standing:
// an intact, self-consistent logical symlink.
#[test]
fn a_symlink_rollback_that_cannot_unlink_the_backing_index_poisons() {
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    let id = prepared.operation_id;
    f.observe_emulated_refusal(ENOSPC);
    // Flipped after `prepare`, so the materialisation ran against a healthy
    // backend and only the undo is refused. By prefix because the index's name is
    // the backend object ID this test never sees.
    *failure.lock().unwrap() = Some((
        ErrorKind::Io,
        StorageAnchor::Control,
        b"symlinks/objects/".to_vec(),
    ));
    assert_eq!(
        f.overlay
            .abort(id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap_err()
            .kind,
        ErrorKind::Io,
        "a failed rollback reports the backend's error, not the engine's"
    );
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        1
    );
    assert!(f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    assert!(
        f.shadow_root.join("link").exists(),
        "index-first means a step-1 failure removes nothing"
    );
}

// Step 2. The ordering claim, stated as a residue: the index is already gone, so a
// partial undo never strands it. What is left is a placeholder and an orphan blob,
// and nothing points at either.
#[test]
fn a_symlink_rollback_that_cannot_unlink_the_target_blob_poisons() {
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    let id = prepared.operation_id;
    f.observe_emulated_refusal(ENOSPC);
    *failure.lock().unwrap() = Some((
        ErrorKind::Io,
        StorageAnchor::Control,
        b"symlinks/targets/".to_vec(),
    ));
    assert_eq!(
        f.overlay
            .abort(id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap_err()
            .kind,
        ErrorKind::Io
    );
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        0,
        "the index went first, so a failure here cannot strand it"
    );
    assert!(f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    assert!(f.shadow_root.join("link").exists());
}

// Step 3, and the one of the three that can plausibly fail on an otherwise
// healthy backend: the placeholder is Root-anchored, inside the tracee-visible
// shadow tree and subject to its directory permissions. Ordering it last is the
// residue-quality tiebreak `RollbackEntry::Symlink` describes -- both control
// blobs are already gone, so the residue is a phantom empty file with nothing
// dangling behind it.
#[test]
fn a_symlink_rollback_that_cannot_unlink_the_placeholder_poisons() {
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    let id = prepared.operation_id;
    f.observe_emulated_refusal(ENOSPC);
    *failure.lock().unwrap() = Some((ErrorKind::Io, StorageAnchor::Root, b"link".to_vec()));
    assert_eq!(
        f.overlay
            .abort(id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap_err()
            .kind,
        ErrorKind::Io
    );
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        0
    );
    assert!(!f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    assert!(
        f.shadow_root.join("link").exists(),
        "the phantom path is the residue, and nothing dangles behind it"
    );
}

// The success path, where the order buys nothing and is unobservable in the tree:
// all three removals succeed and every assertion about what is left would hold
// under either order. So it is pinned against the recorder instead. The siblings
// above observe the order through failure injection; this one observes it
// directly, and is what a reordering of `RollbackEntry::Symlink`'s fields would
// have to flip.
#[test]
fn the_symlink_undo_unlinks_the_index_before_the_blob_and_the_placeholder() {
    let unlinks = Unlinks::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            unlinks: Some(unlinks.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    let id = prepared.operation_id;
    // Cleared after `prepare`, so only the undo's requests are under assertion.
    unlinks.lock().unwrap().clear();
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    let unlinks = unlinks.lock().unwrap();
    let paths: Vec<_> = unlinks.iter().map(|(path, _)| path.clone()).collect();
    let [index, blob, placeholder] = paths.as_slice() else {
        panic!("the symlink undo issues exactly three unlinks, got {paths:?}")
    };
    // The index by prefix -- its name is the backend object ID the test never
    // sees, which is the whole reason the entry has to carry the path.
    assert_eq!(index.anchor(), StorageAnchor::Control);
    assert!(index.as_bytes().starts_with(b"symlinks/objects/"));
    assert_eq!(
        blob,
        &StoragePath::new(
            StorageAnchor::Control,
            format!("symlinks/targets/{}", id.0).into_bytes()
        )
        .unwrap()
    );
    assert_eq!(placeholder, &root(b"link").unwrap());
}

// The newly wired `FsOp::Mkdir` arm, which latched unconditionally until #64 on
// the premise that `LocalStorage` could not remove a directory. Both the
// directory the op names and the ancestor `parents` materialised under it are
// removable now, so the arm records an undo instead.
//
// Honest about reachability: `resolve` answers `Emulate` for `Mkdir`, so the
// supervisor's `syscall_exit` never drives a `KernelRefused` abort here -- see
// `observe_emulated_refusal`, which is why the outcome is seeded rather than
// observed. `Overlay::abort` is a namespace API this suite calls directly, so
// the engine's rule is pinned at the layer that owns it, and the arm is not
// dead-and-unpinned against the day a non-emulated `mkdir` reaches it.
#[test]
fn a_refused_mkdir_rolls_back_the_directory_it_created() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"/newdir/made"),
        mode: 0o755,
    });
    assert!(f.shadow_root.join("newdir/made").is_dir());
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(!f.shadow_root.join("newdir/made").exists());
    assert!(
        !f.shadow_root.join("newdir").exists(),
        "the ancestor materialised under it goes back too"
    );
    assert_eq!(
        f.read(b"newdir/made").unwrap_err().kind,
        ErrorKind::NotFound
    );
}

// The `FsOp::Unlink` destroy-gap (#66), from both directions. `prepare` used to
// call `remove_symlink_index` and `storage.unlink` inline, which made an
// `Unlink` the one `Whiteout`-class transaction carrying an effect outside
// `commit`: an abort of it -- reconciling or poisoning -- arrived after the
// shadow object was already gone, and shadow-only bytes have no second copy
// anywhere in the run. Nor was an abort the reachable path: the supervisor
// refuses an `Emulate` only after `prepare` has run, so an intercepted
// `unlink(2)` abandoned the run into recovery, taking any shadow object its
// target had with it. The destruction is a `Pending.destroy` plan now,
// performed in `commit` beside the whiteout it belongs to.
//
// Honest about reachability, in the same idiom as the `Mkdir` arm above:
// `resolve` answers `Emulate` for `Unlink`, so the supervisor's `syscall_exit`
// never drives a `KernelRefused` abort here -- see `observe_emulated_refusal`,
// which is why the outcome is seeded rather than observed, and why
// `kernel_refusal.rs` carries no sibling for any of this. `Overlay::abort` and
// `Overlay::commit` are namespace APIs this suite calls directly, so the rule is
// pinned at the layer that owns it. None of these assert on journal *shape*,
// which the seeding helper cannot reproduce.
#[test]
fn a_refused_unlink_leaves_the_shadow_object_and_its_bytes_standing() {
    let mut f = Fixture::new(&[]);
    // Shadow-only, created in-run: its bytes exist nowhere else. A copied-up base
    // file would have left the base as a second copy and made the assertion below
    // pass for a reason that has nothing to do with the gap.
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    fs::write(f.shadow_root.join("fresh"), b"shadow only").unwrap();
    let prepared = f.prepare(&unlink(b"fresh"));
    assert!(f.shadow_root.join("fresh").exists());
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // Asserted at the filesystem, not at the engine's view of it: the object is
    // there and so are its bytes. Before the destruction moved into `commit`
    // this read failed outright.
    assert_eq!(
        fs::read(f.shadow_root.join("fresh")).unwrap(),
        b"shadow only"
    );
    assert_eq!(f.read(b"fresh").unwrap(), b"shadow only");
    assert!(
        !f.control.join("whiteouts").exists(),
        "the whiteout is a commit-time plan a reconciled abort never applied"
    );
}

#[test]
fn a_refused_unlink_of_a_logical_symlink_leaves_the_link_readable() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"/target"));
    let indexes = f.control.join("symlinks/objects");
    let count = |dir: &PathBuf| fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(count(&indexes), 1, "the link has a backing index to lose");
    let prepared = f.prepare(&unlink(b"link"));
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    // The index is the half a fix that deferred only the object unlink would
    // miss: without it the placeholder reads back as an ordinary empty `0o444`
    // file rather than as a logical symlink.
    assert_eq!(count(&indexes), 1);
    assert!(f.shadow_root.join("link").exists());
    assert_eq!(
        f.overlay.read_link(&root(b"link").unwrap()).unwrap(),
        bytes(b"/target")
    );
}

// The invariant `Pending.unreconcilable` was specified for and then not shipped:
// no `prepare` arm performs an irreversible effect, so no arm would have set it,
// and a flag no arm sets is the dead latch #69 removed. This is the compiler
// behind that sentence, and it deliberately spans both sides of the transaction
// so it cannot pass by the work having been deleted rather than deferred.
#[test]
fn an_unlink_prepare_destroys_nothing_before_commit() {
    let unlinks = Unlinks::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            unlinks: Some(unlinks.clone()),
            ..Setup::default()
        },
    );
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    // Cleared after the setup, so only the unlink transaction's own requests are
    // under assertion.
    unlinks.lock().unwrap().clear();
    let prepared = f.prepare(&unlink(b"fresh"));
    assert!(
        unlinks.lock().unwrap().is_empty(),
        "prepare records a plan; it performs no destruction"
    );
    assert!(f.shadow_root.join("fresh").exists());
    f.complete(prepared);
    assert_eq!(
        unlinks.lock().unwrap().len(),
        1,
        "commit is where the destruction happens"
    );
    assert!(!f.shadow_root.join("fresh").exists());
}

// The anti-regression for the happy path: deferring is not forgetting. If the
// plan ever stopped being consumed, every assertion here flips.
#[test]
fn the_unlink_commit_still_removes_the_object_the_index_and_sets_the_whiteout() {
    let mut f = Fixture::new(&[]);
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    f.run(&unlink(b"fresh"));
    assert!(!f.shadow_root.join("fresh").exists());
    let marker = Overlay::marker(&root(b"fresh").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    assert_eq!(f.read(b"fresh").unwrap_err().kind, ErrorKind::NotFound);

    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"/target"));
    let indexes = f.control.join("symlinks/objects");
    let count = |dir: &PathBuf| fs::read_dir(dir).map(|d| d.count()).unwrap_or(0);
    assert_eq!(count(&indexes), 1);
    f.run(&unlink(b"link"));
    assert!(!f.shadow_root.join("link").exists());
    assert_eq!(count(&indexes), 0, "the index goes with the placeholder");
    let marker = Overlay::marker(&root(b"link").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    assert_eq!(
        f.overlay
            .read_link(&root(b"link").unwrap())
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

// Reconciling leaves no half-state behind: no stale `destroy`, no stale whiteout
// plan, no consumed operation slot. The retry is the proof, in the idiom case (a)
// ends on.
#[test]
fn a_reconciled_unlink_leaves_the_session_usable_and_the_retried_unlink_commits() {
    let mut f = Fixture::new(&[]);
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    fs::write(f.shadow_root.join("fresh"), b"shadow only").unwrap();
    let prepared = f.prepare(&unlink(b"fresh"));
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert_eq!(f.read(b"fresh").unwrap(), b"shadow only");
    let retried = f.prepare(&unlink(b"fresh"));
    f.complete(retried);
    assert!(!f.shadow_root.join("fresh").exists());
    assert_eq!(f.read(b"fresh").unwrap_err().kind, ErrorKind::NotFound);
}

// The poison mirror. Moving the removal into `commit` does not make the
// transaction infallible -- it makes it atomic in the direction that matters. A
// commit-time destruction that fails still poisons, and the residue is the one
// recovery can act on: the object is still standing.
#[test]
fn an_unlink_commit_that_cannot_unlink_the_object_poisons_with_the_backends_own_kind() {
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    fs::write(f.shadow_root.join("fresh"), b"shadow only").unwrap();
    let prepared = f.prepare(&unlink(b"fresh"));
    let id = prepared.operation_id;
    f.overlay
        .observe_result(id, &OperationOutcome::Success { return_value: 0 })
        .unwrap();
    // Flipped after `prepare` -- which destroys nothing now -- so only the
    // commit-time removal is refused.
    *failure.lock().unwrap() = Some((ErrorKind::Io, StorageAnchor::Root, b"fresh".to_vec()));
    assert_eq!(
        f.overlay.commit(id).unwrap_err().kind,
        ErrorKind::Io,
        "a failed destruction reports the backend's error, not the engine's"
    );
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read(f.shadow_root.join("fresh")).unwrap(),
        b"shadow only",
        "the object the destruction could not remove is what recovery finds"
    );
    // The marker went first and is inert while the object stands: a shadow
    // object outranks its own whiteout, so the residue is the pre-transaction
    // view rather than a base object resurfacing at a path claimed deleted.
    let marker = Overlay::marker(&root(b"fresh").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
}

// #69's ordering rule, transcribed into `commit` and pinned there: the index name
// is derived from a live `shadow_stat` of the placeholder, so an index-first
// failure strands nothing. The sibling in spirit of
// `a_symlink_rollback_that_cannot_unlink_the_placeholder_poisons`, one phase over.
#[test]
fn an_unlink_commit_that_cannot_remove_the_symlink_index_poisons_before_the_placeholder_goes() {
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    f.run(&symlink(b"link", b"/target"));
    let prepared = f.prepare(&unlink(b"link"));
    let id = prepared.operation_id;
    f.overlay
        .observe_result(id, &OperationOutcome::Success { return_value: 0 })
        .unwrap();
    // By prefix because the index's name is the backend object ID this test never
    // sees -- the same handle the rollback siblings use.
    *failure.lock().unwrap() = Some((
        ErrorKind::Io,
        StorageAnchor::Control,
        b"symlinks/objects/".to_vec(),
    ));
    assert_eq!(f.overlay.commit(id).unwrap_err().kind, ErrorKind::Io);
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        1
    );
    assert!(
        f.shadow_root.join("link").exists(),
        "index-first means a failure there removes nothing, so the residue is a \
         live logical symlink rather than an index nothing can re-derive"
    );
}

// The other half of the gate, and the arm an `Unlink` actually takes today:
// `resolve` answers `Emulate(Success)` for it, `observe_result` refuses any
// outcome differing from the emulated one, so a real session's abort can only be
// uncorroborated. Before this change that arm destroyed first and poisoned
// second; this is the test that would have failed.
#[test]
fn an_uncorroborated_unlink_abort_poisons_and_still_destroys_nothing() {
    let mut f = Fixture::new(&[]);
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    fs::write(f.shadow_root.join("fresh"), b"shadow only").unwrap();
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&unlink(b"fresh"));
    f.observe_emulated_refusal(EPERM);
    let failure = f
        .overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap_err();
    assert_eq!(failure.kind, ErrorKind::InvalidState);
    assert_eq!(failure.context, "aborted effects require reconciliation");
    assert!(f.overlay.poisoned);
    assert_eq!(
        fs::read(f.shadow_root.join("fresh")).unwrap(),
        b"shadow only",
        "poisoning is not a licence to have destroyed something first"
    );
    assert!(!f.control.join("whiteouts").exists());
    // #53's guarantee: every mutating abort journals its reason, poison arm
    // included. Asserted by presence rather than by position -- the seeded
    // outcome appends no `ObservedResult`, so this suite's records are one
    // shorter here than production's.
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(payloads.iter().any(
        |r| matches!(&r.payload, JournalPayload::Abort { reason } if reason.contains("KernelRefused"))
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "a poisoned unlink must not commit"
    );
}

// The residue-ordering claim of the arm, pinned against the recorder in the idiom
// `the_symlink_undo_unlinks_the_index_before_the_blob_and_the_placeholder`
// established. It needs the refusal as a stop rather than reading a successful
// run: the marker is a `Create` and the destruction an `Unlink`, so the two logs
// share no clock and a run in which both succeed is identical under either order.
// `Recorder` records the request and refuses it before delegating, and the
// closure returns at that point, so the creates below are exactly the ones that
// ran before the removal was attempted.
#[test]
fn the_unlink_commit_writes_the_whiteout_marker_before_it_removes_the_object() {
    let creates = Creates::default();
    let unlinks = Unlinks::default();
    let failure = UnlinkFailure::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            creates: Some(creates.clone()),
            unlinks: Some(unlinks.clone()),
            fail_unlink: Some(failure.clone()),
            ..Setup::default()
        },
    );
    f.run(&open(
        b"fresh",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    ));
    creates.lock().unwrap().clear();
    unlinks.lock().unwrap().clear();
    let prepared = f.prepare(&unlink(b"fresh"));
    let id = prepared.operation_id;
    f.overlay
        .observe_result(id, &OperationOutcome::Success { return_value: 0 })
        .unwrap();
    *failure.lock().unwrap() = Some((ErrorKind::Io, StorageAnchor::Root, b"fresh".to_vec()));
    assert_eq!(f.overlay.commit(id).unwrap_err().kind, ErrorKind::Io);
    let unlinks = unlinks.lock().unwrap();
    let paths: Vec<_> = unlinks.iter().map(|(path, _)| path.clone()).collect();
    assert_eq!(
        paths.as_slice(),
        [root(b"fresh").unwrap()],
        "the destruction was attempted, and it is the only unlink the commit issues"
    );
    let marker = Overlay::marker(&root(b"fresh").unwrap()).unwrap();
    assert!(
        creates
            .lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path == &marker),
        "the marker was already written when the removal was attempted; under the \
         other order the removal would have been refused first and this create \
         would never have run"
    );
}

// `Pending.rollback` is per transaction, not per session, and that is the property
// that survives the retirement of `Pending.created` -- which this test used to
// pin, as `the_creation_latch_is_per_transaction_not_per_session`. A stale entry
// would be worse than a stale latch: the second transaction's reconciled abort
// would issue a removal against the *first* transaction's path, undoing a
// committed object to reconcile an uncommitted one.
//
// The supervisor's `Journaling` double flattens this to a session constant and
// says so; nothing else in either suite drives two transactions through the gate,
// so it is pinned here. The first transaction is a symlink because its undo is the
// widest -- three `unlink`s -- so a leaked entry would be loudest there.
#[test]
fn the_rollback_list_is_per_transaction_not_per_session() {
    let unlinks = Unlinks::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            unlinks: Some(unlinks.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&symlink(b"link", b"/target"));
    unlinks.lock().unwrap().clear();
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert_eq!(
        unlinks.lock().unwrap().len(),
        3,
        "the symlink undo is three unlinks"
    );

    // A second transaction at a different path, through the same session. Its
    // rollback list is its own: one object, one unlink.
    let prepared = f.prepare(&create_open(b"fresh"));
    // Cleared after the prepare, so only the second undo's requests are under
    // assertion — the first transaction's three are dropped here too.
    unlinks.lock().unwrap().clear();
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    let unlinks = unlinks.lock().unwrap();
    let paths: Vec<_> = unlinks.iter().map(|(path, _)| path.clone()).collect();
    assert_eq!(
        paths,
        vec![root(b"fresh").unwrap()],
        "the second transaction removes its own object and nothing else"
    );
    assert!(!f.shadow_root.join("fresh").exists());
}

// The same boundary on the rename plan, which materialises through `parents`
// rather than `create`. Case (b) above renames onto an existing root-level path;
// this one has to create a destination parent directory that shadows nothing.
// That used to be the load-bearing pin for the un-rollbackable half at the
// `parents` site -- `fresh/` has no base counterpart, so #55's narrowing left it
// exactly where #53 put it -- and #64 removes it: the ancestor is `rmdir`-able,
// so the arm records it and the refusal reconciles. Its assertions now match its
// reconciling neighbour below, which is the point: the two halves of the
// `parents` site answer the same way once the undo exists, and the difference
// that remains is only which ancestors survive.
#[test]
fn a_refused_rename_that_created_destination_parents_rolls_them_back() {
    let mut f = Fixture::new(&[(b"source", b"base bytes")]);
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&rename(b"source", b"fresh/target"));
    assert!(
        f.shadow_root.join("fresh").is_dir(),
        "prepare created the destination parent"
    );
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EACCES))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "the phantom destination parent is gone"
    );
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(matches!(
        &payloads.last().unwrap().payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "the refused rename must not commit"
    );
    // Commit-time effects stay unapplied, exactly as in the neighbour: no
    // whiteout was written at all, so the source is still visible.
    assert!(!f.control.join("whiteouts").exists());
    assert_eq!(f.read(b"source").unwrap(), b"base bytes");
    assert_eq!(
        f.read(b"fresh/target").unwrap_err().kind,
        ErrorKind::NotFound
    );
}

// The poison half's second surviving mechanism at this site, and the one that
// replaces "a directory cannot be removed": a removal that *failed*. This is
// #55's rollback-fails-poison rule extended to directories, and the reason the
// flipped test above could not simply drop its poison assertions.
//
// The asserted kind is the backend's own -- `Io` here, from the injected
// failure -- and deliberately not `InvalidState`. This is the one `abort` path
// whose error is the storage backend's rather than the engine's, and the engine
// must not match on it: the same refusal is `Io` with `ENOTEMPTY` from
// `LocalStorage`, `InvalidState` from `umbra-storage-tar` and the kernel's errno
// from the NFS backends. A sibling that asserted `InvalidState` out of habit
// would be asserting the engine had classified something it must pass through.
#[test]
fn a_refused_rename_whose_destination_parent_rollback_fails_poisons() {
    let failure = RemoveDirectoryFailure::default();
    let mut f = Fixture::build(
        &[(b"source", b"base bytes")],
        Setup {
            fail_remove_directory: Some(failure.clone()),
            ..Setup::default()
        },
    );
    let prepared = f.prepare(&rename(b"source", b"fresh/target"));
    assert!(f.shadow_root.join("fresh").is_dir());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EACCES))
        .unwrap();
    // Flipped after `prepare`, so the materialisation ran against a healthy
    // backend and only the undo is refused.
    *failure.lock().unwrap() = Some(ErrorKind::Io);
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
            .unwrap_err()
            .kind,
        ErrorKind::Io,
        "a failed rollback reports the backend's error, not the engine's"
    );
    assert!(f.overlay.poisoned);
    // The directory the engine could not remove is still there, which is exactly
    // why the run had to end: reporting a reconciliation it did not perform would
    // leave a phantom path answering `AlreadyExists` forever.
    assert!(f.shadow_root.join("fresh").is_dir());
}

// Its complement, and what #55 newly delivers at the `parents` site: a
// destination parent the base holds but the shadow has not copied up yet. The
// predicate used to be shadow-shaped, so this poisoned; it is logical now, the
// materialised ancestor shadows a directory the run already exposes, and the
// refusal reconciles. Matches the assertions of the reconciled-rename test in
// case (b) above, because the same commit-only effects must stay unapplied.
#[test]
fn a_refused_rename_onto_a_base_only_destination_parent_reconciles() {
    let mut f = Fixture::new(&[(b"source", b"base bytes"), (b"dir/other", b"other")]);
    assert!(
        !f.shadow_root.join("dir").exists(),
        "the destination parent is base-only, which is the case under test"
    );
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&rename(b"source", b"dir/target"));
    assert!(
        f.shadow_root.join("dir").is_dir(),
        "prepare materialised a shadow of the base directory"
    );
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EACCES))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
        .unwrap();
    assert!(!f.overlay.poisoned);
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(matches!(
        &payloads.last().unwrap().payload,
        JournalPayload::Abort { reason } if reason.contains("KernelRefused")
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "the refused rename must not commit"
    );
    // Commit-time effects stay unapplied: no whiteout was written at all, so the
    // source is still visible and the control tree has no whiteout namespace.
    assert!(!f.control.join("whiteouts").exists());
    assert_eq!(f.read(b"source").unwrap(), b"base bytes");
    assert_eq!(f.read(b"dir/target").unwrap_err().kind, ErrorKind::NotFound);
    // Nothing was rolled back either, and nothing should have been: the shadow
    // directory is a faithful stand-in for the base directory it shadows (#56),
    // publishing no path the run did not already expose.
    assert!(f.shadow_root.join("dir").is_dir());
    assert_eq!(f.read(b"dir/other").unwrap(), b"other");
}

// Case (d), the guard: every abort that is *not* a corroborated kernel refusal
// still poisons a mutating transaction. This is what keeps the two modes
// structurally distinct rather than collapsing into one always-reconcile path.
#[test]
fn a_genuine_mid_transaction_abort_still_poisons_a_mutation() {
    for reason in [
        AbortReason::Cancelled,
        AbortReason::RecoveryRequired("interception lost".into()),
        AbortReason::Failed(error(ErrorKind::Io, "supervisor gave up")),
    ] {
        let mut f = Fixture::new(&[(b"file", b"base bytes")]);
        let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
        f.overlay
            .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
            .unwrap();
        assert_eq!(
            f.overlay
                .abort(prepared.operation_id, &reason)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidState,
            "{reason:?} is an interception failure, not an observed kernel verdict"
        );
        assert!(f.overlay.poisoned, "{reason:?} must poison");
    }
}

// The same guard on a transaction that actually *has* a rollback entry, which
// the loop above cannot reach: `chown` prepares through `copy_up` alone, so its
// `Pending.rollback` is empty and an unlink loop that ran unconditionally would
// still pass it. A creating `Open` is the branch where the two interact.
//
// The ordering is the invariant: the rollback runs only *after* the corroboration
// gate has been cleared, never before it. An uncorroborated abort means the
// interception broke down and the kernel's real verdict is unknown -- the
// rewritten `open` may well have succeeded, and the tracee may be holding a live
// fd to that very object. Unlinking there would destroy data on the strength of a
// verdict nobody observed, so the object must still be standing afterwards.
#[test]
fn an_uncorroborated_abort_does_not_roll_back_what_prepare_created() {
    for reason in [
        AbortReason::Cancelled,
        AbortReason::RecoveryRequired("interception lost".into()),
        AbortReason::Failed(error(ErrorKind::Io, "supervisor gave up")),
    ] {
        let mut f = Fixture::new(&[]);
        let prepared = f.prepare(&create_open(b"fresh"));
        assert!(f.shadow_root.join("fresh").exists());
        // Observed, so the *only* thing separating this from the reconciling
        // test is the reason itself.
        f.overlay
            .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
            .unwrap();
        assert_eq!(
            f.overlay
                .abort(prepared.operation_id, &reason)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidState,
            "{reason:?} is an interception failure, not an observed kernel verdict"
        );
        assert!(f.overlay.poisoned, "{reason:?} must poison");
        assert!(
            f.shadow_root.join("fresh").exists(),
            "{reason:?} must not unlink: the kernel's verdict was never established"
        );
    }
}

// The uncorroborated-abort property with a genuinely multi-part rollback list,
// which is what the deleted `a_latched_transaction_undoes_nothing_it_created`
// said it could not construct. That test drove this exact shape -- a symlink
// under an absent parent -- to show that a transaction poisoning at the latch
// undid nothing on the way out, and had to note that a latched transaction's
// `rollback` was always empty, so the "consumes nothing" half was vacuous there.
// After [#69](https://github.com/invakid404/umbra/issues/69) there is no latch,
// the same shape records *four* objects, and the early return reached through the
// gate's surviving conjunct makes the assertion mean what it always claimed to.
//
// The claimed errno is one the session never observed, which is an interception
// inconsistency rather than a refused syscall: the abort must poison **and
// consume nothing**, because the early return sits above the rollback loop.
#[test]
fn an_uncorroborated_abort_of_a_symlink_undoes_none_of_the_four_objects() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&symlink(b"newdir/link", b"/target"));
    let id = prepared.operation_id;
    assert!(f.shadow_root.join("newdir/link").exists());
    // Observed, so the *only* thing separating this from the reconciling sibling
    // above is that the claimed errno is not the one the session saw.
    f.observe_emulated_refusal(ENOSPC);
    assert_eq!(
        f.overlay
            .abort(id, &AbortReason::KernelRefused(EACCES))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState,
        "the claimed errno is not the one the session observed"
    );
    assert!(f.overlay.poisoned);
    // All four objects `prepare` wrote: the placeholder, the ancestor `parents`
    // materialised for it, the Control target blob, and the backing index. A
    // poisoned run is left exactly as it was, not partly undone. The index is
    // asserted by count rather than by name because it is keyed on the *backend*
    // object ID the shadow assigned the placeholder, which this test never sees.
    assert!(
        f.shadow_root.join("newdir/link").exists(),
        "a poisoned run is left exactly as it was, not partly undone"
    );
    assert!(f.shadow_root.join("newdir").is_dir());
    assert!(f
        .control
        .join(format!("symlinks/targets/{}", id.0))
        .exists());
    assert_eq!(
        fs::read_dir(f.control.join("symlinks/objects"))
            .unwrap()
            .count(),
        1,
        "the backing index survives too, or a partial undo stranded it"
    );
}

// The rollback's own failure path, which is the one `abort` return whose error
// kind is the storage backend's rather than `InvalidState`. Revoking write on the
// shadow root makes the `unlink(2)` fail after `prepare` has already created the
// object; the session must poison rather than report a reconciliation it did not
// perform, and the object it could not remove must still be there.
//
// Mode-based injection because `Setup` has no storage-failure hook -- it injects
// base-stat and journal failures only. A uid that ignores the mode makes the
// `unwrap_err` below panic, so under root this fails loudly rather than passing
// vacuously.
#[test]
fn a_rollback_that_cannot_unlink_poisons_instead_of_claiming_success() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    let object = f.shadow_root.join("fresh");
    assert!(object.exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    // r-x: the directory is still searchable, so the object is still reachable
    // and `stat`-able; only the unlink is refused.
    let restore = fs::metadata(&f.shadow_root).unwrap().permissions();
    fs::set_permissions(&f.shadow_root, fs::Permissions::from_mode(0o500)).unwrap();
    let aborted = f
        .overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC));
    // Before the unwrap, not after: a uid that ignores the mode makes this an
    // `Ok` and the unwrap below a panic, and an unrestored `0o500` would then
    // defeat `TempDir::drop` and leak the directory.
    fs::set_permissions(&f.shadow_root, restore).unwrap();
    let failure = aborted.unwrap_err();
    assert_ne!(
        failure.kind,
        ErrorKind::NotFound,
        "the unlink failed for want of permission, not because the object was gone"
    );
    assert!(
        f.overlay.poisoned,
        "a rollback that did not happen must not leave the session usable"
    );
    assert!(
        object.exists(),
        "the object the rollback could not remove is still standing, which is why \
         the session had to poison"
    );
}

#[test]
fn an_uncorroborated_kernel_refusal_claim_poisons_instead_of_reconciling() {
    // The reason is a claim by the caller; the observed outcome is this
    // session's own record. A claim with no observed verdict behind it, or one
    // naming an errno the session never saw, is an interception inconsistency,
    // so it fails closed onto the poison path.
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState,
        "no result was ever observed for this transaction"
    );
    assert!(f.overlay.poisoned);

    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState,
        "the claimed errno is not the one the session observed"
    );
    assert!(f.overlay.poisoned);

    // An observed *success* is not a refusal either, whatever the caller claims.
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
    f.overlay
        .observe_result(
            prepared.operation_id,
            &OperationOutcome::Success { return_value: 0 },
        )
        .unwrap();
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState
    );
    assert!(f.overlay.poisoned);
}

#[test]
fn a_non_mutating_abort_stays_infallible_under_every_reason() {
    // ReadThrough operations have no effects to reconcile, so abort has always
    // returned Ok for them regardless of reason. `KernelRefused` joins that set
    // without disturbing it -- including when nothing was observed, because the
    // corroboration check only gates the mutation path.
    for reason in [
        AbortReason::Cancelled,
        AbortReason::RecoveryRequired("gone".into()),
        AbortReason::Failed(error(ErrorKind::Io, "gone")),
        AbortReason::KernelRefused(EPERM),
    ] {
        let mut f = Fixture::new(&[(b"file", b"base bytes")]);
        let prepared = f.prepare(&stat(b"file"));
        f.overlay.abort(prepared.operation_id, &reason).unwrap();
        assert!(!f.overlay.poisoned, "{reason:?} must not poison a lookup");
    }
}

// ---------------------------------------------------------------------------
// #56: the mode `parents` gives a shadow ancestor it has to materialise.
//
// Until #56 that mode was a hardcoded `0o755`, so a base directory at `0700` was
// answered as `0755` from the moment anything under it was touched -- on the
// success path and on #53's reconciled-abort path alike. It now carries the mode
// of the base directory it shadows.

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}
/// The process umask, measured rather than assumed.
///
/// `LocalStorage` materialises a directory with `DirBuilder::mode`, and
/// `mkdir(2)` masks that with the umask, so the mode on disk is not the mode the
/// engine asked for: under the usual `umask 022` a requested `0o777` lands as
/// exactly the `0o755` the defect produced. Hard-coding `0o022` here would make
/// these tests fail under a different umask for a reason that has nothing to do
/// with #56, so measure it. The umask-free assertion is the *requested* mode,
/// through `Recorder`; these on-disk checks only confirm the real effect.
fn umask() -> u32 {
    let dir = tempfile::tempdir().unwrap();
    let probe = dir.path().join("probe");
    fs::DirBuilder::new().mode(0o777).create(&probe).unwrap();
    0o777 & !mode_of(&probe)
}
/// The mode `parents` asked for when it created the shadow directory at `path`.
fn requested_directory_mode(creates: &Creates, path: &[u8]) -> Option<u32> {
    creates
        .lock()
        .unwrap()
        .iter()
        .find(|(p, options)| {
            p.anchor() == StorageAnchor::Root
                && p.as_bytes() == path
                && options.kind == CreateKind::Directory
        })
        .map(|(_, options)| options.mode)
}
fn shadow(f: &Fixture, path: &[u8]) -> PathBuf {
    f.shadow_root.join(std::ffi::OsStr::from_bytes(path))
}
fn write_open(path: &[u8]) -> FsOp {
    open(
        path,
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    )
}
fn create_open(path: &[u8]) -> FsOp {
    open(
        path,
        OpenFlags {
            write: true,
            create: true,
            ..OpenFlags::default()
        },
    )
}
fn exclusive_open(path: &[u8]) -> FsOp {
    open(
        path,
        OpenFlags {
            write: true,
            create: true,
            exclusive: true,
            ..OpenFlags::default()
        },
    )
}

// Case (a).
#[test]
fn copy_up_carries_the_base_directory_mode_onto_a_new_shadow_ancestor() {
    // `0o777` is deliberately not asserted on disk: `umask 022` turns it into
    // `0o755`, which is the value the defect produced, so an on-disk assertion on
    // it could never tell the fix from the bug. It is covered through the
    // requested mode, which no umask touches.
    //
    // The rows are chosen along two axes, because the first table was chosen along
    // one and missed a whole defect class. `0o700`/`0o750`/`0o777` carry
    // owner-write and are umask-safe; `0o555`/`0o500`/`0o511` are the read-only
    // base directories umbra exists to overlay, and their expected result is *not*
    // the base mode -- see `shadow_parent_mode` and the `| 0o700` widening.
    for (mode, expected) in [
        (0o700u32, 0o700u32),
        (0o750, 0o750),
        (0o777, 0o777),
        // Owner bits widened; group and other preserved exactly.
        (0o555, 0o755),
        (0o500, 0o700),
        (0o511, 0o711),
    ] {
        let creates = Creates::default();
        let mut f = Fixture::build(
            &[(b"d/f", b"base bytes")],
            Setup {
                base_modes: &[(b"d", mode)],
                creates: Some(creates.clone()),
                ..Setup::default()
            },
        );
        assert!(!shadow(&f, b"d").exists(), "no shadow ancestor yet");
        f.run(&write_open(b"d/f"));
        assert_eq!(
            requested_directory_mode(&creates, b"d"),
            Some(expected),
            "shadow ancestor takes the base's group/other bits with owner bits widened"
        );
        assert_eq!(
            expected & 0o077,
            mode & 0o077,
            "widening must never touch group or other bits"
        );
        assert_eq!(mode_of(&shadow(&f, b"d")), expected & !umask());
        // The base is untouched, as always.
        assert_eq!(mode_of(&f.base_root.join("d")), mode);
    }
}

// Case (j): a base directory with no owner-write must not produce a shadow
// ancestor umbra cannot write into.
#[test]
fn a_read_only_base_directory_still_yields_a_writable_shadow_ancestor() {
    // The canonical overlay base: the Nix store is `r-xr-xr-x`, the Go module
    // cache is `0o555`, `chmod -w` source trees are the same shape. Making a
    // read-only tree writable is the whole point of an overlay.
    //
    // umbra *owns* the shadow, so only the owner bits of the shadow apply to it.
    // Copying `0o555` verbatim gives a shadow directory the engine cannot create
    // inside; the next `create` fails EACCES, and `parents` runs inside `prepare`,
    // whose closure sets `poisoned` on any error. The session would be dead, with
    // no reconcile path -- for an operation POSIX itself allows, since writing
    // `d/f` needs write on the *file*, not on `d`.
    for mode in [0o555u32, 0o500, 0o511] {
        let mut f = Fixture::with_base_modes(&[(b"d/f", b"base bytes")], &[(b"d", mode)]);
        let action = f.overlay.resolve(&f.process, &write_open(b"d/f")).unwrap();
        let prepared = f
            .overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap_or_else(|e| panic!("prepare under a {mode:o} base directory failed: {e:?}"));
        assert!(
            !f.overlay.poisoned,
            "a {mode:o} base directory must not poison the run"
        );
        f.complete(prepared);
        assert!(!f.overlay.poisoned);
        // The run still serves reads, and the copy-up really happened.
        assert_eq!(f.read(b"d/f").unwrap(), b"base bytes");
        assert_eq!(fs::read(shadow(&f, b"d/f")).unwrap(), b"base bytes");
        // The base is never modified to make this work.
        assert_eq!(mode_of(&f.base_root.join("d")), mode);
    }

    // The same through a chain and through Mkdir, which materialise ancestors by
    // other routes than copy-up.
    let mut f = Fixture::with_base_modes(
        &[(b"a/b/c/f", b"base bytes")],
        &[(b"a/b/c", 0o555), (b"a/b", 0o555), (b"a", 0o555)],
    );
    f.run(&write_open(b"a/b/c/f"));
    assert!(!f.overlay.poisoned, "a read-only chain must not poison");
    assert_eq!(f.read(b"a/b/c/f").unwrap(), b"base bytes");

    let mut f = Fixture::with_base_modes(&[(b"d/keep", b"base bytes")], &[(b"d", 0o555)]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"d/made"),
        mode: 0o755,
    });
    assert!(
        !f.overlay.poisoned,
        "mkdir under a read-only base must not poison"
    );
    assert!(shadow(&f, b"d/made").is_dir());

    // Owner-*execute* is as load-bearing as owner-write: without it the engine
    // cannot resolve a name inside the ancestor it just made. A base directory
    // with no owner-x cannot be used on disk -- the test process owns it and
    // could not traverse it either -- so report the mode through the base instead
    // of setting it, which is what `force_directory_mode` is for. `0o055` is also
    // the shape where the base is *less* permissive to its owner than to others.
    for (reported, expected) in [(0o444u32, 0o744u32), (0o055, 0o755)] {
        let creates = Creates::default();
        let mut f = Fixture::build(
            &[(b"d/f", b"base bytes")],
            Setup {
                creates: Some(creates.clone()),
                force_directory_mode: Some(reported),
                ..Setup::default()
            },
        );
        f.run(&write_open(b"d/f"));
        assert!(!f.overlay.poisoned);
        assert_eq!(
            requested_directory_mode(&creates, b"d"),
            Some(expected),
            "owner bits must be widened to rwx, not merely to rw"
        );
        assert_eq!(
            expected & 0o077,
            reported & 0o077,
            "widening must never touch group or other bits"
        );
        assert_eq!(f.read(b"d/f").unwrap(), b"base bytes");
    }
}

// Case (b).
#[test]
fn every_shadow_ancestor_in_a_chain_carries_its_own_base_directory_mode() {
    // The case a `parents(path, mode: u32)` signature structurally cannot serve:
    // one call materialises three ancestors that need three different modes, so
    // the mode has to be re-resolved per ancestor rather than handed in.
    let creates = Creates::default();
    let levels: [(&[u8], u32); 3] = [(b"a", 0o700), (b"a/b", 0o750), (b"a/b/c", 0o755)];
    let mut f = Fixture::build(
        &[(b"a/b/c/f", b"base bytes")],
        // Deepest first: each chmod still leaves owner rwx, so the walk can reach
        // the level below it.
        Setup {
            base_modes: &[(b"a/b/c", 0o755), (b"a/b", 0o750), (b"a", 0o700)],
            creates: Some(creates.clone()),
            ..Setup::default()
        },
    );
    f.run(&write_open(b"a/b/c/f"));
    for (path, mode) in levels {
        assert_eq!(
            requested_directory_mode(&creates, path),
            Some(mode),
            "each ancestor takes its own base counterpart's mode, not the chain's deepest or shallowest"
        );
        assert_eq!(mode_of(&shadow(&f, path)), mode & !umask());
    }
}

// Cases (c) and (d1).
#[test]
fn shadow_ancestors_keep_the_default_mode_when_the_base_holds_no_counterpart() {
    // (c) A base directory left at whatever `create_dir_all` produced is answered
    // with exactly that, so the ordinary case is unchanged. Comparing shadow
    // against base rather than against a literal keeps this umask-independent.
    let mut f = Fixture::new(&[(b"d/f", b"base bytes")]);
    f.run(&write_open(b"d/f"));
    assert_eq!(
        mode_of(&shadow(&f, b"d")),
        mode_of(&f.base_root.join("d")),
        "a default-mode base directory is still answered with its own mode"
    );

    // (d1) A path with no base counterpart at any level. The base answers
    // NotFound for `x` and for `x/y`, and that must not escape `parents`: the
    // ancestors are created at the default mode and the run continues.
    let creates = Creates::default();
    let mut f = Fixture::build(
        &[],
        Setup {
            creates: Some(creates.clone()),
            ..Setup::default()
        },
    );
    f.run(&create_open(b"x/y/z"));
    assert_eq!(requested_directory_mode(&creates, b"x"), Some(0o755));
    assert_eq!(requested_directory_mode(&creates, b"x/y"), Some(0o755));
    assert_eq!(fs::read(shadow(&f, b"x/y/z")).unwrap(), b"");
    // #54's shape is untouched: a truly-absent non-mutating resolve is still a
    // bare NotFound the supervisor may resume, never Deny(ENOENT).
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"never"))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

// Case (d2).
#[test]
fn a_kernel_refused_op_under_a_restricted_base_directory_reconciles_and_keeps_the_mode() {
    // #53/#59: a kernel refusal on a Materialise op reconciles instead of
    // poisoning, and that depends on `parents`'s bool -- and so on what reaches
    // `Pending.rollback` -- being what it always was. #56 changed the mode and nothing else, so the
    // refusal must still reconcile, and the ancestor `copy_up` materialised on
    // the way must carry the base's `0700` even though the tracee was told its
    // syscall failed.
    let mut f = Fixture::with_base_modes(&[(b"d/file", b"base bytes")], &[(b"d", 0o700)]);
    let prepared = f.prepare(&chown(b"d/file", Some(0), Some(0), true));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
        .unwrap();
    assert!(
        !f.overlay.poisoned,
        "a kernel-refused chown under a materialised ancestor must still reconcile"
    );
    assert_eq!(mode_of(&shadow(&f, b"d")), 0o700 & !umask());
    // The session is still usable, which is the whole point of reconciling.
    assert_eq!(f.read(b"d/file").unwrap(), b"base bytes");
}

// Case (e).
#[test]
fn a_whiteouted_base_directory_does_not_lend_its_mode_to_its_replacement() {
    let creates = Creates::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes"), (b"e/f", b"base bytes")],
        Setup {
            base_modes: &[(b"d", 0o700), (b"e", 0o700)],
            creates: Some(creates.clone()),
            ..Setup::default()
        },
    );
    // `rmdir` whiteouts a directory since #77, but the markers stay
    // hand-written here on purpose: the subject is `parents` and
    // `shadow_parent_mode`, and writing them the way the engine stores them --
    // as `whiteout_hidden_resolves_to_enoent_while_truly_absent_stays_not_found`
    // does -- keeps this independent of the `FsOp::Unlink` arm, so a change
    // there cannot make this pass or fail for an unrelated reason.
    for name in [&b"d"[..], b"e"] {
        let marker = Overlay::marker(&root(name).unwrap()).unwrap();
        let path = f
            .control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"").unwrap();
    }
    // Reachable, not hypothetical: `walk` swallows a whiteouted ancestor's
    // NotFound under `create_parents`, and `absent(lookup(path))` swallows the
    // final component's, so the create goes through and `parents` materialises a
    // shadow `d` over the grave of the base's `d`. That is a new directory, not
    // the deleted one, so it must not wear the dead one's `0700`.
    f.run(&create_open(b"d/new"));
    assert_eq!(
        requested_directory_mode(&creates, b"d"),
        Some(0o755),
        "a whiteouted base directory is logically deleted; its mode must not be inherited"
    );

    // Latch-pollution guard (#49/#54). `shadow_parent_mode` probes the marker
    // directly rather than calling `whiteouted`, which sets `self.whiteout_hit`
    // -- the latch `hidden_or` consumes to turn a later NotFound into
    // Deny(ENOENT). `parents` is driven here directly and not through `f.run`
    // because `resolve` clears that latch on entry: going through an operation
    // would clear whatever `parents` had set during the preceding prepare/commit
    // and could not discriminate. That reset is also why the end-to-end
    // assertion below holds either way -- this direct one is the discriminating
    // check.
    f.overlay.whiteout_hit = false;
    assert_eq!(
        f.overlay.parents(&root(b"e/new").unwrap()).unwrap(),
        vec![root(b"e").unwrap()],
        "the shadow ancestor was missing, so parents reports having created it"
    );
    assert!(
        !f.overlay.whiteout_hit,
        "parents must not latch whiteout_hit: hidden_or would turn an unrelated later NotFound into Deny(ENOENT)"
    );
    assert_eq!(requested_directory_mode(&creates, b"e"), Some(0o755));
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"never"))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

// Case (f).
#[test]
fn control_anchored_shadow_ancestors_never_consult_the_base() {
    // `write_control` (symlink target and index blobs) and `set_whiteout`
    // (whiteout markers) drive `parents` over Control-anchored paths. `Base` is
    // Root-anchored only -- `lookup` calls anything else Denied -- so those
    // ancestors must never reach it. Without the anchor guard this fires on every
    // FsOp::Symlink and every FsOp::Unlink.
    let stats = BaseStats::default();
    let mut f = Fixture::build(
        &[(b"gone", b"base bytes")],
        Setup {
            base_stats: Some(stats.clone()),
            ..Setup::default()
        },
    );
    f.run(&symlink(b"a/link", b"/gone"));
    f.run(&unlink(b"gone"));
    let asked = stats.lock().unwrap().clone();
    let control: Vec<_> = asked
        .iter()
        .filter(|p| p.anchor() != StorageAnchor::Root)
        .map(|p| String::from_utf8_lossy(p.as_bytes()).into_owned())
        .collect();
    assert!(
        control.is_empty(),
        "the base was consulted for control paths: {control:?}"
    );
    assert!(
        !asked.is_empty(),
        "the base is still consulted for root paths, so this is not vacuous"
    );
}

// The two shapes under (a) that no operation can drive end to end, plus the mask.
// Also the row-by-row pin on the creation verdict `parents` folds into
// `Pending.rollback` (#55): the mode rounds a missing answer *down* to the
// default, the verdict rounds the same non-answer *up* to "a logical creation, so
// record an undo for it", and only a corroborated live base directory answers
// benign.
#[test]
fn a_non_directory_or_absent_base_ancestor_falls_back_instead_of_inheriting() {
    let mut f = Fixture::with_base_modes(&[(b"d/f", b"base bytes")], &[(b"d", 0o700)]);
    // `walk` rejects a non-directory ancestor before `parents` ever runs, so
    // these are exercised directly. The guards are still load-bearing: a `Base`
    // whose tree disagrees with the walk's view must never put a file's mode on a
    // directory, and must never propagate its own error out of `parents`.
    let mut whiteout = WhiteoutScan::Unscanned;
    assert_eq!(
        f.overlay
            .shadow_parent_mode(&root(b"d").unwrap(), &mut whiteout)
            .unwrap(),
        ShadowAncestor {
            mode: 0o700,
            shadows_base_directory: true,
            base_identity: Some(
                f.overlay
                    .base()
                    .stat(&root(b"d").unwrap())
                    .unwrap()
                    .object_id
            ),
        },
        "a live base directory is the one arm that is not a logical creation"
    );
    let mut whiteout = WhiteoutScan::Unscanned;
    assert_eq!(
        f.overlay
            .shadow_parent_mode(&root(b"d/f").unwrap(), &mut whiteout)
            .unwrap(),
        ShadowAncestor {
            mode: 0o755,
            shadows_base_directory: false,
            base_identity: None,
        },
        "a file's mode must not be adopted for a directory, nor its existence \
         read as a directory this shadows"
    );
    let mut whiteout = WhiteoutScan::Unscanned;
    assert_eq!(
        f.overlay
            .shadow_parent_mode(&root(b"nowhere").unwrap(), &mut whiteout)
            .unwrap(),
        ShadowAncestor {
            mode: 0o755,
            shadows_base_directory: false,
            base_identity: None,
        },
        "an absent base ancestor falls back rather than propagating NotFound"
    );
    // The remaining row of the verdict table, reached by handing the walk a scan
    // that has already found a marker above this ancestor. The base directory is
    // there and legible; it is *logically deleted*, so the shadow materialised
    // over its grave is a different directory and wears neither its mode nor its
    // existence.
    let mut whiteout = WhiteoutScan::Hidden;
    assert_eq!(
        f.overlay
            .shadow_parent_mode(&root(b"d").unwrap(), &mut whiteout)
            .unwrap(),
        ShadowAncestor {
            mode: 0o755,
            shadows_base_directory: false,
            base_identity: None,
        },
        "a whiteouted base directory is not something a shadow can be said to shadow"
    );

    // `& 0o7777`: `LocalStorage` masks its own stat (in its `metadata()`
    // helper), so only a
    // base that reports a raw `st_mode` can exercise the engine's mask. Without
    // it the mode carries S_IFDIR, `LocalStorage` rejects the create outright
    // (`mode & !0o7777 != 0`), and a fidelity bug becomes a failed run.
    let creates = Creates::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes")],
        Setup {
            base_modes: &[(b"d", 0o700)],
            creates: Some(creates.clone()),
            force_directory_mode: Some(0o040700),
            ..Setup::default()
        },
    );
    f.run(&write_open(b"d/f"));
    assert_eq!(requested_directory_mode(&creates, b"d"), Some(0o700));
}

// Case (h): the whiteouted ancestor is already in the shadow.
#[test]
fn a_whiteouted_ancestor_already_in_the_shadow_still_blocks_inheritance() {
    // `parents` skips ancestors that already exist in the shadow, so those never
    // reach `shadow_parent_mode` and a scan that only looked at the ancestors it
    // was handed would never see a marker above them. The shape is not
    // hypothetical: `prepare`'s `FsOp::Mkdir` arm deliberately keeps an existing
    // directory whiteout as an opaque-base marker, so after whiteout-then-recreate
    // the shadow directory `a` and `a`'s marker coexist. Everything the base holds
    // under `a` is logically deleted, and none of it may lend its mode.
    let creates = Creates::default();
    let mut f = Fixture::build(
        &[(b"a/b/c/f", b"base bytes")],
        Setup {
            base_modes: &[(b"a/b/c", 0o777), (b"a/b", 0o700), (b"a", 0o750)],
            creates: Some(creates.clone()),
            ..Setup::default()
        },
    );
    let marker = Overlay::marker(&root(b"a").unwrap()).unwrap();
    let path = f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"").unwrap();
    // Recreate `a` in the shadow. The marker survives, which is the point.
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"a"),
        mode: 0o755,
    });
    assert!(path.exists(), "mkdir must keep the opaque-base marker");
    assert!(shadow(&f, b"a").is_dir());
    creates.lock().unwrap().clear();

    // `a` is now skipped by `parents` -- present in the shadow -- so `a/b` is the
    // first ancestor `shadow_parent_mode` is asked about, and the marker that
    // hides it sits above it.
    f.run(&create_open(b"a/b/c/f"));
    for name in [&b"a/b"[..], b"a/b/c"] {
        assert_eq!(
            requested_directory_mode(&creates, name),
            Some(0o755),
            "an ancestor under a whiteouted prefix must not inherit the dead base mode"
        );
    }
    // The `0o777` level is the one that shows why this is not cosmetic: inherited,
    // it would be a world-writable shadow directory taken from a directory the
    // tracee deleted. `LocalStorage` masks it to `0o755` via umask, so the
    // requested mode above is the assertion that sees it; a backend honouring
    // `CreateOptions.mode` as written would materialise it.
    assert!(
        !creates
            .lock()
            .unwrap()
            .iter()
            .any(|(_, o)| o.kind == CreateKind::Directory && o.mode == 0o777),
        "no shadow directory may be requested world-writable from a dead base"
    );
    // Still non-latching (#49/#54), and the run is still usable.
    f.overlay.whiteout_hit = false;
    f.overlay.parents(&root(b"a/b/c/other").unwrap()).unwrap();
    assert!(!f.overlay.whiteout_hit, "the prefix scan must not latch");
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"never"))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

// Case (i): the blanket base-error swallow.
#[test]
fn a_failing_base_stat_falls_back_to_the_default_mode_instead_of_poisoning() {
    // `shadow_parent_mode` swallows *every* base-stat error, not just NotFound.
    // Deliberate: `parents` runs inside `prepare` and `commit`, so a base that
    // fails there would turn a create that succeeds today into a poisoned run and
    // take #53/#59's kernel-refusal reconciliation with it -- on a path that
    // never consulted the base at all before #56. The cost of swallowing is one
    // directory's mode fidelity, degrading to exactly the pre-#56 value and never
    // to a wrong non-default one. This pins the non-NotFound half of that arm,
    // which nothing else exercises.
    let creates = Creates::default();
    let failure = BaseFailure::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes")],
        Setup {
            base_modes: &[(b"d", 0o700)],
            creates: Some(creates.clone()),
            fail_directory_stat: Some(failure.clone()),
            ..Setup::default()
        },
    );
    // Resolve against a healthy base, then fail only the stat `parents` makes.
    let action = f.overlay.resolve(&f.process, &write_open(b"d/f")).unwrap();
    *failure.lock().unwrap() = Some(ErrorKind::Io);
    let prepared = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .expect("a failing base stat must not fail prepare");
    assert_eq!(
        requested_directory_mode(&creates, b"d"),
        Some(0o755),
        "an unreadable base ancestor falls back to the default, not to an error"
    );
    assert!(!f.overlay.poisoned);
    // The transaction still completes and the session stays usable.
    f.complete(prepared);
    assert!(!f.overlay.poisoned);
    *failure.lock().unwrap() = None;
    assert_eq!(f.read(b"d/f").unwrap(), b"base bytes");
}

// The other half of case (i). The swallow still applies to the *mode* only:
// `shadow_parent_mode` rounds an illegible base down to the default mode so
// `prepare` cannot fail, and still reports `shadows_base_directory = false` for
// the same non-answer, so `d` is treated as materialised over nothing.
//
// What that verdict *costs* is what [#64](https://github.com/invakid404/umbra/issues/64)
// changed, and the change is a retirement rather than a reversal. The row read
// "fail closed" because a directory could not be removed, so the engine had to
// guess what the base held and had to guess the expensive way: a wrong guess
// towards "benign" publishes a phantom path that answers `AlreadyExists`
// forever. With the removal available the guess is unnecessary under *both*
// readings -- if the base does hold a directory at `d` the shadow was a benign
// uncopied shadow and removing it is harmless; if it holds nothing the shadow
// was a phantom and removing it is required -- so the evidence row stops having
// a consequence instead of acquiring the opposite one. #64's body does not name
// this test; it flips all the same.
//
// The companion `a_failing_base_stat_falls_back_to_the_default_mode_instead_of_poisoning`
// above is untouched: the mode half of the swallow is exactly as it was, and
// what collapses is only the swallow-for-mode / fail-closed-for-creation
// asymmetry the pair used to document.
#[test]
fn a_creating_open_under_an_illegible_base_ancestor_is_rolled_back_rather_than_guessed() {
    let failure = BaseFailure::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes")],
        Setup {
            fail_directory_stat: Some(failure.clone()),
            ..Setup::default()
        },
    );
    // Resolve against a healthy base, then fail only the stat `parents` makes,
    // exactly as the mode half above does.
    let action = f
        .overlay
        .resolve(&f.process, &create_open(b"d/fresh"))
        .unwrap();
    *failure.lock().unwrap() = Some(ErrorKind::Io);
    let prepared = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .expect("a failing base stat must not fail prepare");
    assert!(!f.overlay.poisoned);
    assert!(f.shadow_root.join("d").is_dir());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(
        !f.shadow_root.join("d").exists(),
        "an ancestor materialised on evidence that never arrived is removed, not kept"
    );
    // The base is untouched by any of it, so the reading under which `d` was a
    // benign shadow loses nothing: with the injection cleared, `d/f` reads back.
    *failure.lock().unwrap() = None;
    assert_eq!(f.read(b"d/f").unwrap(), b"base bytes");
}

// `FsOp::Unlink { directory: true }` (#77). The arm refused with "rmdir awaits
// backend directory removal support" until here, on a premise that had been
// false since #64 gave `LocalStorage` its `RemoveDirectory` arm --
// `Overlay::abort` has been calling `storage.remove_directory` on the reconcile
// path throughout, pinned by
// `a_refused_mkdir_rolls_back_the_directory_it_created`. Like file unlink,
// directory unlink uses `Dispatch::Whiteout` (#66). At `prepare`, the engine
// records `Pending.destroy`. `commit` uses the `Destroy` variant to choose
// `unlink` or `remove_directory` without a second `stat` for that choice.
// An abort destroys nothing because nothing was created.
//
// At `resolve`, a directory must be empty in the merged view. At `commit`, the
// routed overlay also checks the directory’s identity before hiding the name.
// If it cannot verify the target, commit fails. Only after recording `Commit`
// does it mark matching working-directory pins deleted.
//
// Three tests cover the emptiness check, and which one owns which
// direction matters: `a_base_directory_whose_children_were_all_unlinked_rmdirs_as_empty`
// and `an_opaque_base_directory_rmdirs_on_its_shadow_contents_alone` are the two
// cases that point opposite ways, and both falsify a predicate that consults the
// base listing separately -- but both assert *success*, so neither can catch a
// predicate that is too permissive. `a_rmdir_counts_base_and_shadow_children_alike`
// is the one that asserts refusals, and it is what falsifies a shadow-half-only
// check.
//
// Honest about reachability, in the idiom the `Mkdir` and file-`Unlink` blocks
// above already carry: `resolve` answers `Emulate` for `Unlink`, so the
// supervisor refuses it at entry and `kernel_refusal.rs` can carry no sibling
// for any of this. `Overlay::abort` and `Overlay::commit` are namespace APIs
// this suite calls directly. The refusals seed the outcome through
// `observe_emulated_refusal`, so none of these assert on journal *shape*.
//
// The gate's refusal is an `Err(Denied)`, not an `Emulate(Failure(ENOTEMPTY))`:
// the supervisor refuses an `Emulate` only after `prepare` has journaled, and
// the engine has no view of the tracee ABI in which `ENOTEMPTY` is 39 on Linux
// and 66 on macOS/BSD. See the arm's own comment.

// Case 1. The whole plan end to end on the simplest shape: a directory this run
// created, with nothing in the base behind it.
#[test]
fn an_empty_shadow_only_directory_rmdir_removes_it_and_leaves_a_marker() {
    let mut f = Fixture::new(&[]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"fresh"),
        mode: 0o755,
    });
    assert!(f.shadow_root.join("fresh").is_dir());
    f.run(&rmdir(b"fresh"));
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "commit performs the remove_directory the plan recorded"
    );
    let marker = Overlay::marker(&root(b"fresh").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"fresh")).unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    assert!(f
        .overlay
        .list(&root(b"").unwrap(), None, 10)
        .unwrap()
        .entries
        .is_empty());
}

// Case 2. Nothing of this directory was ever in the shadow, so `commit`'s
// `shadow_stat` re-probe skips the destroy entirely and the marker is the whole
// effect. The base directory is immutable and must come through untouched.
#[test]
fn an_empty_base_only_directory_rmdir_marks_it_and_destroys_nothing() {
    let mut f = Fixture::new(&[]);
    // An *empty* base directory: the fixture's file list can only make
    // directories as a side effect of the files under them.
    fs::create_dir(f.base_root.join("empty")).unwrap();
    f.run(&rmdir(b"empty"));
    assert!(
        f.base_root.join("empty").is_dir(),
        "the base is immutable; hiding it is the whole of the effect"
    );
    assert!(!f.shadow_root.join("empty").exists());
    let marker = Overlay::marker(&root(b"empty").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    // #49: the base object is still on the host, so a NotFound the supervisor
    // would resume as passthrough must not escape -- it denies with ENOENT.
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"empty")).unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
}

// Case 2b, and one of the two tests that decide the gate's predicate. The base
// listing still reports both children; the merged view does not, because every
// name carries a whiteout. A predicate that consults the base list separately
// refuses here -- and `rm d/* && rmdir d` is the single most common real
// sequence there is.
//
// It does **not** discriminate against a shadow-half-only predicate, and saying
// so is the point rather than an omission. `d`'s children are base-only, so a
// shadow-only check sees no shadow directory at all, calls that empty, agrees
// with the assertion below and permits the rmdir. No test that asserts success
// can falsify a predicate whose error is being too *permissive*. That direction
// needs a refusal to assert against while an un-unlinked child is still there,
// which is what `a_rmdir_counts_base_and_shadow_children_alike` owns.
#[test]
fn a_base_directory_whose_children_were_all_unlinked_rmdirs_as_empty() {
    let mut f = Fixture::new(&[(b"d/a", b"a bytes"), (b"d/b", b"b bytes")]);
    f.run(&unlink(b"d/a"));
    f.run(&unlink(b"d/b"));
    assert!(
        f.overlay
            .list(&root(b"d").unwrap(), None, 10)
            .unwrap()
            .entries
            .is_empty(),
        "the merged view is what the tracee can observe, and it is empty"
    );
    assert!(
        f.base_root.join("d/a").is_file() && f.base_root.join("d/b").is_file(),
        "the base still holds both, which is exactly why a base-shaped check fails"
    );
    f.run(&rmdir(b"d"));
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    assert!(f.base_root.join("d").is_dir());
    assert!(f
        .overlay
        .list(&root(b"").unwrap(), None, 10)
        .unwrap()
        .entries
        .is_empty());
}

// Case 3b, the other deciding test, and it points the opposite way: the base
// directory is *non-empty and unmarked* underneath, and the rmdir must still
// succeed, because the marker left standing by the earlier rmdir makes the
// directory opaque and `merged` skips the base enumeration outright. A predicate
// that consulted the base would refuse a directory the tracee has just observed
// as empty.
#[test]
fn an_opaque_base_directory_rmdirs_on_its_shadow_contents_alone() {
    let mut f = Fixture::new(&[(b"d/f", b"base bytes")]);
    f.run(&unlink(b"d/f"));
    f.run(&rmdir(b"d"));
    // Written *after* the marker, so it carries no whiteout of its own and
    // `Base::list` reports it. That is what makes this decisive: a predicate
    // that consulted the base listing separately sees a non-empty directory and
    // refuses. The merged view hides it either way -- the opaque-base gate skips
    // the base enumeration outright, and `whiteouted`'s prefix scan would filter
    // the name under the surviving marker regardless.
    fs::write(f.base_root.join("d/late"), b"late bytes").unwrap();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"d"),
        mode: 0o755,
    });
    assert!(f.shadow_root.join("d").is_dir());
    assert!(
        f.overlay
            .list(&root(b"d").unwrap(), None, 10)
            .unwrap()
            .entries
            .is_empty(),
        "the recreated directory is opaque: the base half is not enumerated at all"
    );
    // `set_whiteout` is idempotent, so re-marking the already-opaque directory
    // is a no-op rather than a double create.
    f.run(&rmdir(b"d"));
    assert!(!f.shadow_root.join("d").exists());
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .is_file());
    assert!(f.base_root.join("d/late").is_file());
}

// Cases 3 and 4. One visible child is enough to refuse, wherever it lives, and
// the refusal is a gate rather than a latch: remove the child and the retried
// rmdir commits.
#[test]
fn a_rmdir_counts_base_and_shadow_children_alike() {
    let mut f = Fixture::new(&[(b"baseonly/child", b"base"), (b"both/child", b"base")]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"shadowonly"),
        mode: 0o755,
    });
    f.run(&create_open(b"shadowonly/child"));
    // A base child copied into the shadow: visible through both halves at once,
    // and the merged view must not double-count or miss it.
    f.run(&open(
        b"both/child",
        OpenFlags {
            read: true,
            write: true,
            ..Default::default()
        },
    ));
    assert!(f.shadow_root.join("both/child").is_file());
    for name in [&b"baseonly"[..], b"shadowonly", b"both"] {
        let failure = f.overlay.resolve(&f.process, &rmdir(name)).unwrap_err();
        assert_eq!(failure.kind, ErrorKind::Denied);
        assert_eq!(failure.context, "rmdir target is not empty");
        let child = [name, b"/child"].concat();
        f.run(&unlink(&child));
        f.run(&rmdir(name));
        let marker = Overlay::marker(&root(name).unwrap()).unwrap();
        assert!(f
            .control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
            .is_file());
        assert!(!f
            .shadow_root
            .join(std::ffi::OsStr::from_bytes(name))
            .exists());
    }
    assert!(f
        .overlay
        .list(&root(b"").unwrap(), None, 10)
        .unwrap()
        .entries
        .is_empty());
}

// Why the gate is at `resolve` and not at `prepare`, in the shape
// `a_base_only_directory_chown_is_refused_before_anything_is_journaled`
// established for `FsOp::Fchownat`. `prepare` appends and flushes the Unlink
// intent before the arm bodies run, and any error after that poisons -- so a
// prepare-time refusal would leave a durable record of an rmdir that never
// happened, with neither Commit nor Abort, for what is an ordinary POSIX
// outcome. Refusing at `resolve` costs the run nothing at all.
#[test]
fn a_non_empty_rmdir_is_refused_before_anything_is_journaled() {
    let mut f = Fixture::new(&[]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"d"),
        mode: 0o755,
    });
    f.run(&create_open(b"d/child"));
    let before = f.log.lock().unwrap().records.len();
    let failure = f.overlay.resolve(&f.process, &rmdir(b"d")).unwrap_err();
    assert_eq!(failure.kind, ErrorKind::Denied);
    assert_eq!(failure.context, "rmdir target is not empty");
    assert_eq!(
        f.log.lock().unwrap().records.len(),
        before,
        "a refusal at resolve journals nothing"
    );
    assert!(!f.overlay.poisoned);
    assert!(f.overlay.pending.is_none());
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(!f
        .control
        .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
        .exists());
    assert!(f.shadow_root.join("d").is_dir());
    // The session is still usable, which is the whole of the improvement over
    // the refusal this replaced: that one ended the run.
    assert_eq!(f.read(b"d/child").unwrap(), b"");
    f.run(&unlink(b"d/child"));
    f.run(&rmdir(b"d"));
    assert!(!f.shadow_root.join("d").exists());
}

// The end-to-end pin the "Keep an existing directory whiteout as an opaque-base
// marker" comment in `prepare`'s `FsOp::Mkdir` arm has never had. The marker
// that survives the recreation is load-bearing in both directions: `lookup`
// consults the shadow first, so the recreated directory outranks it and is
// visible; `merged` consults it, so the base children stay hidden.
#[test]
fn rmdir_then_mkdir_keeps_the_marker_so_base_contents_stay_hidden() {
    let mut f = Fixture::new(&[(b"d/old", b"base bytes")]);
    f.run(&unlink(b"d/old"));
    f.run(&rmdir(b"d"));
    // As in `an_opaque_base_directory_rmdirs_on_its_shadow_contents_alone`: an
    // unmarked base child, so the hiding below is the surviving marker's doing
    // and not a per-name whiteout the unlink above left behind.
    fs::write(f.base_root.join("d/hidden"), b"still on the host").unwrap();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"d"),
        mode: 0o755,
    });
    f.run(&create_open(b"d/new"));
    assert_eq!(
        f.overlay
            .list(&root(b"d").unwrap(), None, 10)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.name.as_bytes().to_vec())
            .collect::<Vec<_>>(),
        vec![b"new".to_vec()],
        "the recreated directory shows its own contents, not the base's"
    );
    assert_eq!(
        f.overlay.resolve(&f.process, &stat(b"d/hidden")).unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(
        f.control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
            .is_file(),
        "the mkdir arm keeps the marker; consuming it would expose the base"
    );
    // The directory itself is reachable, so the marker hides the base without
    // hiding the recreation.
    assert_eq!(f.read(b"d/new").unwrap(), b"");
    assert_eq!(
        fs::read(f.base_root.join("d/hidden")).unwrap(),
        b"still on the host"
    );
}

// `merged`'s per-name whiteout filter, from the parent's side: the rmdir'd name
// leaves the listing its parent answers, and its unrelated sibling does not.
#[test]
fn a_rmdir_removes_the_name_from_its_parents_merged_listing() {
    let mut f = Fixture::new(&[(b"p/keep", b"base bytes")]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"p/gone"),
        mode: 0o755,
    });
    let names = |f: &mut Fixture| {
        f.overlay
            .list(&root(b"p").unwrap(), None, 10)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.name.as_bytes().to_vec())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&mut f), vec![b"gone".to_vec(), b"keep".to_vec()]);
    f.run(&rmdir(b"p/gone"));
    assert_eq!(names(&mut f), vec![b"keep".to_vec()]);
}

// The poison mirror, directory-shaped. Sibling of
// `an_unlink_prepare_destroys_nothing_before_commit`: the destruction is a plan,
// and the phase that performs it is `commit`.
#[test]
fn an_rmdir_prepare_destroys_nothing_before_commit() {
    let mut f = Fixture::new(&[]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"fresh"),
        mode: 0o755,
    });
    let prepared = f.prepare(&rmdir(b"fresh"));
    assert!(
        f.shadow_root.join("fresh").is_dir(),
        "prepare records a plan; it performs no destruction"
    );
    assert!(
        !f.control.join("whiteouts").exists(),
        "the marker is a commit-time effect too"
    );
    f.complete(prepared);
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "commit is where the destruction happens"
    );
}

// Sibling of `a_refused_unlink_leaves_the_shadow_object_and_its_bytes_standing`,
// and the reason the destruction had to be a plan: `Overlay::abort`'s gate is
// corroboration alone, unchanged by this work, and a reconciled abort of an
// rmdir must leave the directory and everything it was hiding exactly as it
// found them. Both shapes are driven, because they lose different things: a
// shadow-only directory has no second copy anywhere in the run, and a base
// directory's children would be hidden by a marker that should never have been
// written.
#[test]
fn a_refused_rmdir_leaves_the_directory_and_its_contents_standing() {
    let mut f = Fixture::new(&[(b"d/a", b"base bytes")]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"fresh"),
        mode: 0o755,
    });
    let prepared = f.prepare(&rmdir(b"fresh"));
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(f.shadow_root.join("fresh").is_dir());
    assert!(
        !f.control.join("whiteouts").exists(),
        "the whiteout is a commit-time plan a reconciled abort never applied"
    );
    // The base-backed half. `d` is empty in the merged view only because its one
    // child is whiteouted, so the child's bytes are what a premature destroy or
    // a prematurely written marker would take with it.
    f.run(&unlink(b"d/a"));
    let prepared = f.prepare(&rmdir(b"d"));
    f.observe_emulated_refusal(ENOSPC);
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(f.base_root.join("d").is_dir());
    assert_eq!(fs::read(f.base_root.join("d/a")).unwrap(), b"base bytes");
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(
        !f.control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
            .exists(),
        "no marker on the directory: an aborted rmdir hides nothing"
    );
    // And the tracee's view is what it was: the directory is still listable, and
    // `fresh` is still named by the root.
    assert!(f
        .overlay
        .list(&root(b"d").unwrap(), None, 10)
        .unwrap()
        .entries
        .is_empty());
    assert_eq!(
        f.overlay
            .list(&root(b"").unwrap(), None, 10)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.name.as_bytes().to_vec())
            .collect::<Vec<_>>(),
        vec![b"d".to_vec(), b"fresh".to_vec()]
    );
}

// The arm a real session's rmdir abort would take, and the corroboration gate
// holding: `resolve` answers `Emulate(Success)`, `observe_result` refuses any
// differing outcome, so the claimed errno cannot match the observed one and the
// abort poisons. Sibling of
// `an_uncorroborated_unlink_abort_poisons_and_still_destroys_nothing` -- and
// poisoning is still not a licence to have destroyed something first.
#[test]
fn an_uncorroborated_rmdir_abort_poisons_and_still_destroys_nothing() {
    let mut f = Fixture::new(&[]);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"fresh"),
        mode: 0o755,
    });
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&rmdir(b"fresh"));
    f.observe_emulated_refusal(EPERM);
    let failure = f
        .overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap_err();
    assert_eq!(failure.kind, ErrorKind::InvalidState);
    assert_eq!(failure.context, "aborted effects require reconciliation");
    assert!(f.overlay.poisoned);
    assert!(f.shadow_root.join("fresh").is_dir());
    assert!(!f.control.join("whiteouts").exists());
    // #53: every mutating abort journals its reason, poison arm included.
    // Asserted by presence, not position -- the seeded outcome appends no
    // `ObservedResult`, so these records are one shorter than production's.
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(payloads.iter().any(
        |r| matches!(&r.payload, JournalPayload::Abort { reason } if reason.contains("KernelRefused"))
    ));
    assert!(
        !payloads
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "a poisoned rmdir must not commit"
    );
}

// The `Destroy::Directory` arm's own failure, and the marker-before-destroy
// ordering it inherits. Sibling of
// `an_unlink_commit_that_cannot_unlink_the_object_poisons_with_the_backends_own_kind`,
// with `fail_remove_directory` flipped after `prepare` for the same reason.
//
// The residue is where the file argument stops transferring, and this asserts
// the difference rather than the likeness. For a file, marker-first leaves the
// pre-transaction view: the shadow object outranks its own whiteout in `lookup`,
// and a file has no contents for the marker to suppress. For a directory the
// marker also makes `merged` skip the base half, so what recovery finds is "the
// directory is still there, but its base children are hidden" -- not the
// pre-transaction view. The order is still right: reversing it would let a
// *successful* destroy followed by a failed `set_whiteout` expose the entire
// base directory at a path the tracee was told it had removed, and lying to a
// live tracee beats an imperfect residue in an already-poisoned session whose
// only reader is recovery.
#[test]
fn an_rmdir_commit_that_cannot_remove_the_directory_poisons_with_the_backends_own_kind() {
    let failure = RemoveDirectoryFailure::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes")],
        Setup {
            fail_remove_directory: Some(failure.clone()),
            ..Setup::default()
        },
    );
    f.run(&unlink(b"d/f"));
    // A shadow `d` over the base `d`, so there is something for the destroy to
    // fail on and base children for the marker to hide.
    f.run(&create_open(b"d/tmp"));
    f.run(&unlink(b"d/tmp"));
    assert!(f.shadow_root.join("d").is_dir());
    let prepared = f.prepare(&rmdir(b"d"));
    let id = prepared.operation_id;
    f.overlay
        .observe_result(id, &OperationOutcome::Success { return_value: 0 })
        .unwrap();
    // Flipped after `prepare` -- which destroys nothing now -- so only the
    // commit-time removal is refused.
    *failure.lock().unwrap() = Some(ErrorKind::Io);
    assert_eq!(
        f.overlay.commit(id).unwrap_err().kind,
        ErrorKind::Io,
        "a failed destruction reports the backend's error, not the engine's"
    );
    assert!(f.overlay.poisoned);
    assert!(
        f.shadow_root.join("d").is_dir(),
        "the directory the destruction could not remove is what recovery finds"
    );
    let marker = Overlay::marker(&root(b"d").unwrap()).unwrap();
    assert!(
        f.control
            .join(std::ffi::OsStr::from_bytes(marker.as_bytes()))
            .is_file(),
        "the marker went first, and for a directory that means the base children \
         are hidden while the directory itself still stands"
    );
    assert!(f.base_root.join("d/f").is_file());
}

// ---------------------------------------------------------------------------
// Ownership fidelity on materialised shadow objects
// ([#60](https://github.com/invakid404/umbra/issues/60),
// [#61](https://github.com/invakid404/umbra/issues/61)).
//
// `CreateOptions` carries a mode and no uid/gid, so the engine emits a
// `SetMetadata` after each of its two `create` sites and the shadow object takes
// the ownership of the base object it shadows. Where there is no base
// counterpart there is no carry; where privilege refuses, the object keeps
// umbra's ownership and the run continues.
//
// Why these assert on the emitted `SetMetadata` rather than on `st_uid`: CI runs
// as one user, so the base tree is already owned by the test process and a
// *successful* carry leaves the shadow object's uid exactly where a *missing*
// carry would have left it. The request is the only thing that distinguishes
// them. `Metadata` says the same thing at more length.
// ---------------------------------------------------------------------------

/// The carry requests for `path`, in order.
fn carried(metadata: &Metadata, path: &[u8]) -> Vec<MetadataUpdate> {
    metadata
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p.anchor() == StorageAnchor::Root && p.as_bytes() == path)
        .map(|(_, update)| update.clone())
        .collect()
}
/// Every path a carry was requested for, in order.
fn carried_paths(metadata: &Metadata) -> Vec<String> {
    metadata
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| String::from_utf8_lossy(p.as_bytes()).into_owned())
        .collect()
}
/// The uid/gid the base reports for `name`, which is what a carry must name.
fn base_owner(f: &mut Fixture, name: &[u8]) -> (u32, u32) {
    let stat = f.overlay.base().stat(&root(name).unwrap()).unwrap();
    (stat.uid, stat.gid)
}
fn with_metadata(files: &[(&[u8], &[u8])], metadata: &Metadata) -> Fixture {
    Fixture::build(
        files,
        Setup {
            metadata: Some(metadata.clone()),
            ..Setup::default()
        },
    )
}
/// A fixture whose shadow backend both records `SetMetadata` and stands in for
/// one that applies timestamps. See [`Recorder::timestamp_fidelity`].
fn with_times(files: &[(&[u8], &[u8])], metadata: &Metadata) -> Fixture {
    Fixture::build(
        files,
        Setup {
            metadata: Some(metadata.clone()),
            timestamp_fidelity: true,
            ..Setup::default()
        },
    )
}

// (a) `parents()` -- #60. Directory targets.

// δ step 3, the negative half: an ancestor with no base counterpart is a *new*
// directory, not a shadow of anything, so there is nothing whose ownership it
// could take and umbra's is simply correct.
#[test]
fn a_shadow_only_ancestor_takes_no_base_ownership() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"elsewhere", b"base bytes")], &metadata);
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"fresh/deep/dir"),
        mode: 0o750,
    });
    assert!(f.shadow_root.join("fresh/deep/dir").is_dir());
    assert!(!f.base_root.join("fresh").exists());
    assert!(
        carried_paths(&metadata).is_empty(),
        "no ancestor here shadows a base directory, so nothing may be chowned: {:?}",
        carried_paths(&metadata)
    );
}

// δ step 1, at `parents`. The one arm the base corroborates is the one arm that
// carries, and it carries the base directory's own uid/gid -- not a constant,
// and not the object's.
#[test]
fn a_base_only_ancestor_carries_the_base_directorys_ownership() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"d/f", b"base bytes")], &metadata);
    let owner = base_owner(&mut f, b"d");
    f.run(&open(
        b"d/new",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("d/new").is_file());
    assert_eq!(
        carried(&metadata, b"d"),
        vec![MetadataUpdate {
            mode: None,
            uid: Some(owner.0),
            gid: Some(owner.1),
            accessed_nanos: None,
            modified_nanos: None,
        }],
        "the materialised ancestor takes the base directory's ownership, and \
         names only ownership -- the mode was already settled by `create`"
    );
    assert_eq!(
        carried_paths(&metadata),
        vec!["d".to_owned()],
        "the created object itself is not a shadow of a base object and must not \
         be carried onto"
    );
}

// The existing-shadow branch must not grow a side effect. Re-chowning an
// ancestor the run has already materialised would overwrite ownership the tracee
// may have set on it deliberately.
#[test]
fn an_ancestor_already_in_the_shadow_is_not_re_owned() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"d/f", b"base bytes")], &metadata);
    let creating = |name: &[u8]| {
        open(
            name,
            OpenFlags {
                create: true,
                write: true,
                ..OpenFlags::default()
            },
        )
    };
    f.run(&creating(b"d/one"));
    assert_eq!(carried_paths(&metadata), vec!["d".to_owned()]);
    f.run(&creating(b"d/two"));
    assert_eq!(
        carried_paths(&metadata),
        vec!["d".to_owned()],
        "the second walk skips the ancestor it found in the shadow, so it must \
         not chown it a second time"
    );
}

// The grave case. `shadow_parent_mode` already refuses to let the shadow wear a
// whiteouted base directory's *mode*, on the grounds that the directory over its
// grave is a different directory; its ownership follows the same rule, and for
// the same reason.
#[test]
fn an_ancestor_over_a_whiteouted_base_directory_carries_no_ownership() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"d/f", b"base bytes")], &metadata);
    f.run(&unlink(b"d/f"));
    f.run(&rmdir(b"d"));
    metadata.lock().unwrap().clear();
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"d/fresh"),
        mode: 0o750,
    });
    assert!(f.shadow_root.join("d/fresh").is_dir());
    assert!(
        carried_paths(&metadata).is_empty(),
        "a directory materialised over a whiteouted base directory is a new \
         directory and must no more wear the dead one's uid than its mode: {:?}",
        carried_paths(&metadata)
    );
}

// Axis 6, pinned. The constant is *more* load-bearing after a carry, not less:
// once the ancestor wears the base's uid, umbra is no longer its owner, so the
// `other` bits would govern umbra's own writes into it. A `0o555` base directory
// carried without the widening leaves the next `create` inside it with `r-x`.
//
// Also pins that this PR neither widens nor narrows the mode divergence #56
// documented: the ancestor still reads back `0o755` against the usual umask,
// exactly as it did before ownership carry existed.
#[test]
fn shadow_owner_bits_survive_the_ownership_carry() {
    let metadata = Metadata::default();
    let creates = Creates::default();
    let mut f = Fixture::build(
        &[(b"d/f", b"base bytes")],
        Setup {
            base_modes: &[(b"d", 0o555)],
            creates: Some(creates.clone()),
            metadata: Some(metadata.clone()),
            ..Setup::default()
        },
    );
    let owner = base_owner(&mut f, b"d");
    f.run(&open(
        b"d/new",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    let requested = creates
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p.as_bytes() == b"d")
        .map(|(_, options)| options.mode)
        .expect("the ancestor was created");
    assert_eq!(
        requested,
        0o555 | SHADOW_OWNER_BITS,
        "the widening is what lets umbra create inside the ancestor it carried"
    );
    assert_eq!(
        carried(&metadata, b"d"),
        vec![MetadataUpdate {
            mode: None,
            uid: Some(owner.0),
            gid: Some(owner.1),
            accessed_nanos: None,
            modified_nanos: None,
        }]
    );
    // The chown ran after the create, and a successful `chown(2)` clears only
    // setuid/setgid -- the owner permission bits survive it.
    assert_eq!(mode_of(&f.shadow_root.join("d")), 0o755 & !umask());
    assert!(
        f.shadow_root.join("d/new").is_file(),
        "the create inside the carried ancestor is the thing the widening exists \
         to keep working"
    );
}

// (b) `copy_up()` -- #61. File targets.

// The #61 fidelity test and, simultaneously, the regression test for a latent
// `EACCES` that predates it: `copy_up` created the shadow at the base's mode
// verbatim, and both syscall backends reopen the object *write-only* to copy the
// content into it. Opening your own `0o444` file `O_WRONLY` is `EACCES`, so
// copy-up of a read-only base file with content has been failing here all along.
// `| SHADOW_OWNER_BITS` at the `create` is what fixes it, and this test cannot
// pass without it.
#[test]
fn copy_up_of_a_read_only_base_file_carries_content_and_base_ownership() {
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"ro", b"base bytes")],
        Setup {
            base_modes: &[(b"ro", 0o444)],
            metadata: Some(metadata.clone()),
            ..Setup::default()
        },
    );
    let owner = base_owner(&mut f, b"ro");
    f.run(&open(
        b"ro",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert_eq!(
        fs::read(f.shadow_root.join("ro")).unwrap(),
        b"base bytes",
        "the content copy is what the missing owner-write bit used to refuse"
    );
    assert_eq!(
        carried(&metadata, b"ro"),
        vec![MetadataUpdate {
            mode: None,
            uid: Some(owner.0),
            gid: Some(owner.1),
            accessed_nanos: None,
            modified_nanos: None,
        }]
    );
    assert_eq!(fs::read(f.base_root.join("ro")).unwrap(), b"base bytes");
}

#[test]
fn copy_up_of_a_private_base_file_carries_ownership_and_keeps_its_mode() {
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"private", b"base bytes")],
        Setup {
            base_modes: &[(b"private", 0o600)],
            metadata: Some(metadata.clone()),
            ..Setup::default()
        },
    );
    let owner = base_owner(&mut f, b"private");
    f.run(&open(
        b"private",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert_eq!(
        fs::read(f.shadow_root.join("private")).unwrap(),
        b"base bytes"
    );
    // `0o600 | 0o700` is `0o700`: the widening adds nothing a `0o600` base had
    // not already granted its owner except execute, and the umask does not touch
    // owner bits.
    assert_eq!(mode_of(&f.shadow_root.join("private")), 0o700 & !umask());
    assert_eq!(carried(&metadata, b"private").len(), 1);
    assert_eq!(carried(&metadata, b"private")[0].uid, Some(owner.0));
    assert_eq!(carried(&metadata, b"private")[0].gid, Some(owner.1));
}

#[test]
fn copy_up_of_an_executable_base_file_keeps_its_execute_bits_through_the_carry() {
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"tool", b"base bytes")],
        Setup {
            base_modes: &[(b"tool", 0o755)],
            metadata: Some(metadata.clone()),
            ..Setup::default()
        },
    );
    let owner = base_owner(&mut f, b"tool");
    f.run(&open(
        b"tool",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    // The chown runs after the create and after the writes. An unprivileged
    // `chown(2)` clears setuid/setgid and nothing else, so the execute bits the
    // base granted are still there.
    assert_eq!(mode_of(&f.shadow_root.join("tool")), 0o755 & !umask());
    assert_eq!(carried(&metadata, b"tool").len(), 1);
    assert_eq!(carried(&metadata, b"tool")[0].uid, Some(owner.0));
    assert_eq!(carried(&metadata, b"tool")[0].gid, Some(owner.1));
}

// `copy_up`'s early return for an object already in the shadow must not grow a
// side effect: the object is not a shadow of a base object any more, and
// chowning it would overwrite whatever the run has since made of it.
#[test]
fn copy_up_of_an_already_shadowed_file_emits_no_set_metadata() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[], &metadata);
    f.run(&open(
        b"made",
        OpenFlags {
            create: true,
            write: true,
            ..OpenFlags::default()
        },
    ));
    metadata.lock().unwrap().clear();
    let prepared = f.prepare(&chown(b"made", Some(501), Some(20), true));
    f.complete(prepared);
    assert!(
        carried_paths(&metadata).is_empty(),
        "copy-up returned early, so nothing was materialised and nothing may be \
         carried: {:?}",
        carried_paths(&metadata)
    );
}

// `copy_up` routes a logical symlink to `create_symlink`, which is a different
// contract: the placeholder carries a `0o444` mode and `logical_stat`
// substitutes `0o777`, none of which this change may perturb. The placeholder is
// not a copy of the base object, so it takes none of its ownership either.
#[test]
fn copy_up_of_a_logical_symlink_carries_no_ownership() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"target", b"base bytes")], &metadata);
    f.run(&symlink(b"link", b"target"));
    let prepared = f.prepare(&chown(b"link", Some(501), Some(20), false));
    f.complete(prepared);
    assert!(
        carried_paths(&metadata).is_empty(),
        "the symlink placeholder is not a copy of anything: {:?}",
        carried_paths(&metadata)
    );
}

// The guardrail's regression test. A carry failure that is *not* `Denied` is an
// ordinary `prepare` error, handled by the machinery that already handles a
// `create` failure -- `Pending.rollback` and `Pending.destroy` are not widened
// for it, and `copy_up` still records nothing on either.
#[test]
fn a_failed_ownership_carry_propagates_without_touching_rollback_or_destroy() {
    let failure = MetadataFailure::default();
    let mut f = Fixture::build(
        &[(b"file", b"base bytes")],
        Setup {
            fail_metadata: Some(failure.clone()),
            ..Setup::default()
        },
    );
    *failure.lock().unwrap() = Some(ErrorKind::Io);
    let action = f
        .overlay
        .resolve(
            &f.process,
            &open(
                b"file",
                OpenFlags {
                    write: true,
                    ..OpenFlags::default()
                },
            ),
        )
        .unwrap();
    let id = OperationId(Uuid::new_v4());
    assert_eq!(
        f.overlay.prepare(id, &action).unwrap_err().kind,
        ErrorKind::Io,
        "anything but `Denied` propagates, exactly as a `create` failure does"
    );
    let pending = f.overlay.pending.as_ref().expect("the transaction is open");
    assert!(
        pending.rollback.is_empty(),
        "copy-up records no undo, and a failed carry inside it adds none"
    );
    assert!(
        pending.destroy.is_none(),
        "#66's destroy plan is for `Unlink` and must not have grown a second writer"
    );
}

// (c) Privilege -- Axis 5.

// Pick (ii): fall back to umbra's uid. Fail-closed was rejected outright,
// because `parents` and `copy_up` run inside `prepare` where a failure poisons
// the run -- so refusing a base object umbra cannot chown to would not degrade
// the session, it would end it, for the overlay's primary use case.
//
// Driven by injection rather than by root: `ErrorKind::Denied` is what
// `umbra-storage-local` maps a cross-uid `EPERM` to, so this is the engine
// meeting exactly the value the kernel would have produced.
#[test]
fn an_ownership_carry_the_backend_denies_falls_back_to_umbras_uid() {
    let failure = MetadataFailure::default();
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"d/file", b"base bytes")],
        Setup {
            metadata: Some(metadata.clone()),
            fail_metadata: Some(failure.clone()),
            ..Setup::default()
        },
    );
    *failure.lock().unwrap() = Some(ErrorKind::Denied);
    f.run(&open(
        b"d/file",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    // The operation succeeded: both the ancestor and the object were carried
    // onto, both were refused, and neither refusal reached the tracee.
    assert_eq!(
        carried_paths(&metadata),
        vec!["d".to_owned(), "d/file".to_owned()]
    );
    assert!(!f.overlay.poisoned);
    assert!(f.shadow_root.join("d").is_dir());
    assert_eq!(
        fs::read(f.shadow_root.join("d/file")).unwrap(),
        b"base bytes"
    );
}

// The lifted half of #60, and the pair to
// `an_unchanged_id_chown_of_a_base_object_is_refused_rather_than_silently_re_owning_it`.
// Without this the PR would change ownership bits and unblock nothing.
#[test]
fn an_unchanged_id_chown_is_admitted_once_copy_up_can_carry_the_base_owner() {
    let metadata = Metadata::default();
    let mut f = with_metadata(&[(b"file", b"base bytes")], &metadata);
    let owner = base_owner(&mut f, b"file");
    for (uid, gid) in [(None, None), (Some(owner.0), None), (None, Some(owner.1))] {
        let action = f
            .overlay
            .resolve(&f.process, &chown(b"file", uid, gid, true))
            .unwrap_or_else(|e| panic!("uid {uid:?} gid {gid:?} was refused: {e:?}"));
        assert!(matches!(action, ResolvedAction::Rewrite(_)));
        let prepared = f
            .overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap();
        f.complete(prepared);
    }
    assert!(f.shadow_root.join("file").is_file());
    assert_eq!(
        carried(&metadata, b"file").len(),
        1,
        "the first chown copied the object up and carried its ownership; the two \
         after it found it in the shadow and carried nothing"
    );
    assert!(!f.overlay.poisoned);
}

// Axis 5 narrowed to per object rather than per run, which is what privilege to
// chown actually is: umbra may own one base file and not the one beside it. Both
// targets are in the same run, against the same backend, and get opposite
// answers.
#[test]
fn the_sentinel_refusal_tracks_ownership_carry_per_object_not_per_run() {
    // Both targets live in one base, reached through one engine, one backend and
    // one shadow, and get *opposite* answers. Two fixtures could only put the
    // two answers side by side; "per object, not per run" is the claim that one
    // run gives different answers for different objects, so it needs one run.
    // `force_owners` carves `theirs` out and leaves `ours` as the filesystem
    // reports it -- which is umbra's own identity, since CI creates the fixture.
    let mut f = Fixture::build(
        &[(b"ours", b"base bytes"), (b"theirs", b"base bytes")],
        Setup {
            force_owners: &[(b"theirs", (4242, 4242))],
            ..Setup::default()
        },
    );
    assert!(
        f.overlay
            .resolve(&f.process, &chown(b"ours", None, None, true))
            .is_ok(),
        "the base object umbra already owns carries, so the sentinel is honourable"
    );
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"theirs", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "the carry cannot be guaranteed for this object, so the refusal stands \
         -- in the same run that just admitted the one beside it"
    );
    // And the order is not what decides it: ask again, reversed.
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"theirs", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability
    );
    assert!(f
        .overlay
        .resolve(&f.process, &chown(b"ours", None, None, true))
        .is_ok());
    assert!(!f.overlay.poisoned);
}

// The capability gate's safety test, and the reason this change is safe to land:
// against a backend that has not qualified ownership carry, no `SetMetadata` is
// emitted at all and the engine behaves exactly as it did before the carry
// existed -- including the sentinel refusal, which has no carry to be lifted by.
#[test]
fn a_backend_without_ownership_fidelity_emits_no_set_metadata_at_all() {
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"d/file", b"base bytes"), (b"d/untouched", b"base bytes")],
        Setup {
            metadata: Some(metadata.clone()),
            drop_ownership_fidelity: true,
            ..Setup::default()
        },
    );
    assert!(!f.overlay.ownership_fidelity());
    f.run(&open(
        b"d/file",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert_eq!(
        fs::read(f.shadow_root.join("d/file")).unwrap(),
        b"base bytes"
    );
    assert!(
        carried_paths(&metadata).is_empty(),
        "the gate is what makes the degraded mode a true no-op: {:?}",
        carried_paths(&metadata)
    );
    // Asked about the object still only in the base: the refusal is about what
    // copy-up would produce, and `d/file` has already been copied up above.
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"d/untouched", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "with nothing to carry the ownership, the sentinel refusal is unchanged"
    );
}

// #84 Case A: where the shadow parent already exists and the backend advertises
// `storage-parent-identity-v1`, the sentinel is admitted against the parent's
// *observed* identity rather than the shadow root's. A base object whose owner
// matches the identity a `create` under that materialised parent will produce is
// a true no-op to carry, so the "unchanged" chown is honourable -- and today,
// with only the shadow-root answer, it is refused.
#[test]
fn an_unchanged_id_chown_is_admitted_against_a_materialised_parent_the_shadow_object_will_inherit()
{
    let mut f = Fixture::build(
        &[(b"d/anchor", b"x"), (b"d/file", b"base bytes")],
        Setup {
            // The base target wears (4242, 4242), and the materialised shadow
            // parent `d` is made to report the same -- the identity a child
            // `create` under it will inherit on a parent-identity backend.
            force_owners: &[(b"d/file", (4242, 4242))],
            force_shadow_owners: &[(b"d", (4242, 4242))],
            force_parent_identity: Some(true),
            ..Setup::default()
        },
    );
    // Copy a sibling up so the shadow parent `d` exists at resolve time; without
    // this the lookup falls back to the shadow root (that is the next test).
    f.run(&open(
        b"d/anchor",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("d").is_dir());
    // Today's whole answer -- the shadow root -- would refuse: umbra is not uid
    // 4242, so the base target does not match it.
    assert_ne!(f.overlay.shadow_identity().unwrap(), (4242, 4242));
    // But the object will be created under `d`, which wears (4242, 4242), so the
    // carry is a genuine no-op and the sentinel is honourable.
    let action = f
        .overlay
        .resolve(&f.process, &chown(b"d/file", None, None, true))
        .expect("the sentinel is admitted against the materialised parent");
    assert!(matches!(action, ResolvedAction::Rewrite(_)));
    assert!(!f.overlay.poisoned);
}

// #84's load-bearing soundness test, the fail-open guard from audit section A.3.
// At resolve time the shadow parent usually does not exist yet, and predicting
// its post-carry identity from the *base* parent would admit the sentinel in
// exactly the case where the carry is then `Denied` and swallowed -- silently
// re-owning the file. `identity_at` reads the *shadow* parent, so an absent one
// falls back to the shadow root: today's exact, conservative answer.
#[test]
fn the_parent_lookup_falls_back_to_the_shadow_root_when_the_parent_is_not_materialised() {
    let mut f = Fixture::build(
        &[(b"d/file", b"base bytes")],
        Setup {
            // The A.3 trap made concrete: base dir `d` and base file `d/file`
            // share an owner umbra is not. Reading the *base* parent would see
            // (4242,4242) == (4242,4242) and admit; the shadow parent does not
            // exist, so `parents` would create it as umbra, the carry would be
            // `Denied` and swallowed, and the "unchanged" chown would have
            // changed the owner. Reading the absent *shadow* parent refuses.
            force_owners: &[(b"d", (4242, 4242)), (b"d/file", (4242, 4242))],
            force_parent_identity: Some(true),
            ..Setup::default()
        },
    );
    // The base parent and the base target match -- the condition a base-parent
    // read would (wrongly) admit on.
    assert_eq!(base_owner(&mut f, b"d"), (4242, 4242));
    assert_eq!(base_owner(&mut f, b"d/file"), (4242, 4242));
    // And the shadow parent is genuinely absent, so this is Case B.
    assert!(
        !f.shadow_root.join("d").exists(),
        "the shadow parent must not be materialised for this to test the fallback"
    );
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"d/file", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "the fallback answer is the shadow root, which umbra owns and (4242,4242) does not match"
    );
    // Refused before anything durable or material happened -- exactly the
    // regression this guard forbids.
    assert!(f.log.lock().unwrap().records.is_empty());
    assert!(!f.shadow_root.join("d/file").exists());
    assert!(!f.overlay.poisoned);
}

// The nfs / nfs-userspace disposition (audit C-ii (a)): a backend that does not
// advertise the name is read the old way. The same materialised-parent situation
// the Case-A test *admits* is refused here, because the lookup is gated on the
// advertisement and falls back to the shadow root without it.
#[test]
fn a_backend_that_does_not_advertise_parent_identity_keeps_the_shadow_root_answer() {
    let mut f = Fixture::build(
        &[(b"d/anchor", b"x"), (b"d/file", b"base bytes")],
        Setup {
            force_owners: &[(b"d/file", (4242, 4242))],
            force_shadow_owners: &[(b"d", (4242, 4242))],
            // The one difference from the Case-A test: the backend stays silent.
            force_parent_identity: Some(false),
            ..Setup::default()
        },
    );
    f.run(&open(
        b"d/anchor",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("d").is_dir());
    assert!(!f.overlay.parent_identity_backend());
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"d/file", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "with the name unadvertised the answer is byte-identical to before #84"
    );
    assert!(!f.overlay.poisoned);
}

// The gate order: `ownership_will_carry` checks ownership fidelity *first*, so
// the parent-identity lookup never runs against a backend that has not qualified
// the carry. Even with the name advertised and a materialised parent that would
// admit, the missing carry mechanism refuses.
#[test]
fn the_parent_identity_name_is_ignored_without_ownership_fidelity() {
    let mut f = Fixture::build(
        &[(b"d/anchor", b"x"), (b"d/file", b"base bytes")],
        Setup {
            force_owners: &[(b"d/file", (4242, 4242))],
            force_shadow_owners: &[(b"d", (4242, 4242))],
            force_parent_identity: Some(true),
            drop_ownership_fidelity: true,
            ..Setup::default()
        },
    );
    f.run(&open(
        b"d/anchor",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("d").is_dir());
    assert!(
        f.overlay.parent_identity_backend(),
        "the name is advertised, so this is genuinely testing that it is ignored"
    );
    assert!(
        !f.overlay.ownership_fidelity(),
        "but ownership fidelity is not, and it is the first gate"
    );
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"d/file", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "no carry mechanism means no admission, whatever the parent identity is"
    );
    assert!(!f.overlay.poisoned);
}

// Section B, the setgid gid-leak corner turned into an honest refusal. A base
// object matching the shadow *root* (so today's answer admits it) is created
// under a parent that will hand it a *different gid* -- a setgid, or on macOS
// any, parent. The created object would then wear the parent's gid, not the
// base's, and the "unchanged" chown would silently change it. Case A reads the
// parent and refuses. Case B (parent not yet materialised) keeps today's
// exposure: this fix reduces the corner, it does not eliminate it.
#[test]
fn a_setgid_parent_that_will_hand_down_its_gid_refuses_the_unchanged_id_sentinel() {
    let mut f = Fixture::build(
        &[(b"d/anchor", b"x"), (b"d/file", b"base bytes")],
        Setup {
            // The shadow root is made to report (7777, 20), so `shadow_identity`
            // -- the Case-B fallback and today's whole answer -- is (7777, 20),
            // and the base target wears exactly that: today's shadow-root
            // predicate admits. The shadow parent `d` reports the same uid but
            // gid 4242, modelling a setgid (or BSD) parent that hands a new
            // child gid 4242 -- a real supplementary group CI cannot portably
            // construct. Case A reads `d` and sees the mismatch.
            force_shadow_owners: &[(b"", (7777, 20)), (b"d", (7777, 4242))],
            force_owners: &[(b"d/file", (7777, 20))],
            force_parent_identity: Some(true),
            ..Setup::default()
        },
    );
    f.run(&open(
        b"d/anchor",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert!(f.shadow_root.join("d").is_dir());
    // Today's fallback answer would admit: the base target wears exactly the
    // shadow root's (forced) identity.
    assert_eq!(
        f.overlay.shadow_identity().unwrap(),
        base_owner(&mut f, b"d/file"),
        "the base target matches the shadow root, so the old shadow-root predicate admits"
    );
    // But the shadow parent will hand the child gid 4242, so the carry is not a
    // no-op and the sentinel is refused honestly instead of leaking the gid.
    assert_eq!(
        f.overlay
            .resolve(&f.process, &chown(b"d/file", None, None, true))
            .unwrap_err()
            .kind,
        ErrorKind::UnsupportedCapability,
        "the object would inherit the parent's gid, not the base's, so 'unchanged' cannot hold"
    );
    assert!(!f.overlay.poisoned);
}

// A store that declines the metadata update is a *refusal to carry*, not a
// failure of the operation that needed it. `Denied` is the privilege shape;
// `UnsupportedCapability` is the store's own, and it is the same class of answer
// arriving under a different kind -- an NFS export that does not honour SETATTR
// owner attributes replies `NFS4ERR_NOTSUPP`, and a mounted export that cannot
// chown answers `ENOTSUP`. Before this was handled, such a store poisoned the
// run on the first materialised object, because `copy_up` and `parents` run
// inside `prepare`.
#[test]
fn an_ownership_carry_the_store_says_it_cannot_do_is_not_fatal_either() {
    let failure = MetadataFailure::default();
    let metadata = Metadata::default();
    let mut f = Fixture::build(
        &[(b"d/file", b"base bytes")],
        Setup {
            metadata: Some(metadata.clone()),
            fail_metadata: Some(failure.clone()),
            ..Setup::default()
        },
    );
    *failure.lock().unwrap() = Some(ErrorKind::UnsupportedCapability);
    f.run(&open(
        b"d/file",
        OpenFlags {
            write: true,
            ..OpenFlags::default()
        },
    ));
    assert_eq!(
        carried_paths(&metadata),
        vec!["d".to_owned(), "d/file".to_owned()],
        "both the ancestor and the object were carried onto, and both refused"
    );
    assert!(
        !f.overlay.poisoned,
        "a declined carry must not poison the run"
    );
    assert!(f.shadow_root.join("d").is_dir());
    assert_eq!(
        fs::read(f.shadow_root.join("d/file")).unwrap(),
        b"base bytes"
    );
}

// The one kind that stays fatal, and the reason it does: `NotImplemented` names
// a deferred or unbound code path rather than a store declining a supported
// request, so swallowing it would hide the wiring gap it exists to report.
#[test]
fn an_unimplemented_ownership_carry_still_propagates() {
    let failure = MetadataFailure::default();
    let mut f = Fixture::build(
        &[(b"file", b"base bytes")],
        Setup {
            fail_metadata: Some(failure.clone()),
            ..Setup::default()
        },
    );
    *failure.lock().unwrap() = Some(ErrorKind::NotImplemented);
    let action = f
        .overlay
        .resolve(
            &f.process,
            &open(
                b"file",
                OpenFlags {
                    write: true,
                    ..OpenFlags::default()
                },
            ),
        )
        .unwrap();
    assert_eq!(
        f.overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap_err()
            .kind,
        ErrorKind::NotImplemented
    );
}

// ---------------------------------------------------------------------------
// #65: what a reopen makes of a journal that is not pristine.
//
// `Fixture` cannot reach any of this. Its `MemoryJournal::open` always answers
// the pristine `recovery()` at the top of this file, which is precisely why
// nothing observed `bind`'s old blanket refusal and why nothing would observe
// the classification that replaced it either. So the inventory is substituted at
// the same seam `MemoryJournal` already occupies, and the honest statement of
// what these tests prove is: *given* the recovery state a crashed run leaves,
// this is what `bind` does with it.
//
// That used to be the whole story, because nothing reopened a run at all. It is
// not any more: `Supervisor::resume` and `umbra-cli resume` exist, and
// `umbra-supervisor/tests/reopen.rs` drives a real crashed run back through the
// provider transport end to end. These stay as the unit-level half, where every
// intent and every stage can be enumerated cheaply; that suite is the half that
// proves the composition around them. What produces
// that state is pinned separately, in `umbra-journal-file`'s own units and — for
// the abort ordering, which is the half #65 actually changes — by
// `a_crash_during_rollback_leaves_no_abort_record_and_a_reopen_poisons` below,
// which drives a real engine over `LocalStorage` and reduces the log it wrote.

/// A reopened session and the verdict `bind` returned for it.
///
/// The `TempDir`s ride along because dropping them unlinks the trees a bound
/// session still points at, and a bound-but-poisoned session is exactly what
/// these tests go on to interrogate.
struct Reopened {
    overlay: Overlay,
    bound: Result<()>,
    process: ProcessContext,
    /// The reopened session's own journal, empty at `bind` -- `bind` never calls
    /// `Journal::open`, it takes the inventory through `SessionConfig::recovery`.
    /// What lands here is only what the reopened session goes on to write.
    log: Arc<Mutex<Log>>,
    _dirs: [TempDir; 2],
}

/// Build the two `LocalStorage` trees a run uses and hand `bind` a recovery
/// inventory the caller shapes.
fn reopen(inventory: impl FnOnce(&mut RecoveryState)) -> Reopened {
    let base_dir = tempfile::tempdir().unwrap();
    let shadow_dir = tempfile::tempdir().unwrap();
    let (mut base, base_binding, base_lease) = open_storage(&base_dir);
    base.release_writer(&base_lease).unwrap();
    let base = StorageBase::new(
        Box::new(base),
        base_binding.clone(),
        context(base_binding.run_id, None),
    )
    .unwrap();
    let (shadow, binding, lease) = open_storage(&shadow_dir);
    let log = Arc::new(Mutex::new(Log::default()));
    let journal = MemoryJournal {
        log: log.clone(),
        run: binding.run_id,
        epoch: lease.epoch,
    };
    let mut state = recovery(binding.run_id);
    inventory(&mut state);
    let config = SessionConfig {
        context: context(binding.run_id, Some(lease.epoch)),
        recovery: state,
        binding,
        lease,
    };
    let mut overlay = Overlay::new(Box::new(shadow), Box::new(journal));
    let bound = overlay.bind(config, Box::new(base));
    Reopened {
        overlay,
        bound,
        process: ProcessContext {
            task: TaskId(TaskIdentity {
                native_id: 1,
                generation: 1,
            }),
            parent: None,
            architecture: Architecture::Aarch64,
            abi: "test".into(),
            exec_generation: 0,
            root: bytes(b"/"),
            cwd: bytes(b"/"),
            fds: BTreeMap::new(),
        },
        log,
        _dirs: [base_dir, shadow_dir],
    }
}

/// One prepared operation with no terminal record behind it -- what
/// `apply_recovery` leaves in `RecoveryState.pending` for a transaction whose
/// session died between `Prepare` and `Commit`/`Abort`.
fn unfinished(intent: JournalIntent) -> JournalPendingOperation {
    JournalPendingOperation {
        operation_id: OperationId(Uuid::new_v4()),
        writer_epoch: LeaseEpoch(1),
        prepared_at: Sequence(1),
        intent,
        observed_result: None,
    }
}

/// Reduce a `MemoryJournal` log to its **pending inventory**, the way
/// `umbra-journal-file`'s `apply_recovery` reduces a replayed one: a `Prepare`
/// opens an entry, either terminal record closes it, an `ObservedResult`
/// annotates it.
///
/// **This is one of `apply_recovery`'s two outputs, not both.** That function's
/// signature is `(&mut BTreeMap<_, JournalPendingOperation>, &mut bool,
/// &JournalRecord)`: besides the pending map it latches `recovery_required` on a
/// `JournalLifecycle::RecoveryRequired` record, which is the signal `Overlay::abort`
/// writes on its uncorroborated path and which no amount of looking at the
/// pending map can reconstruct -- the same session writes the terminal record
/// that empties it. This helper deliberately returns only the map, and the tests
/// that need the latch read it from the records themselves and set
/// `RecoveryState::recovery_required` explicitly (see
/// `an_uncorroborated_abort_over_a_creation_makes_the_next_reopen_poison`). Do
/// not read a `recovery_required: false` beside a call to this as though this had
/// answered for it.
///
/// A restatement rather than a call, and deliberately: `umbra-overlay` does not
/// depend on `umbra-journal-file`, and the original is pinned against real bytes
/// by that crate's own units (`a_prepare_with_no_terminal_record_survives_the_reopen`
/// and its siblings). What this buys is the join the two crates cannot make
/// themselves -- a log a real engine wrote, reduced, and put back in front of
/// `bind`.
fn inventory(records: &[JournalRecord]) -> Vec<JournalPendingOperation> {
    let mut pending: Vec<JournalPendingOperation> = vec![];
    for record in records {
        match &record.payload {
            JournalPayload::Prepare { intent } => pending.push(JournalPendingOperation {
                operation_id: record.operation_id,
                writer_epoch: record.writer_epoch,
                prepared_at: record.sequence,
                intent: intent.clone(),
                observed_result: None,
            }),
            JournalPayload::ObservedResult { outcome } => {
                if let Some(entry) = pending
                    .iter_mut()
                    .find(|e| e.operation_id == record.operation_id)
                {
                    entry.observed_result = Some(outcome.clone());
                }
            }
            JournalPayload::Commit | JournalPayload::Abort { .. } => {
                pending.retain(|e| e.operation_id != record.operation_id)
            }
            JournalPayload::Lifecycle(_) | JournalPayload::Custody(_) => {}
        }
    }
    pending
}

/// A prepared operation whose kernel verdict came back a *failure* -- the only
/// stage at which a transaction can be discarded by a reopen.
///
/// `unfinished` alone is not that: an entry with no observed result is one whose
/// `prepare` may not have finished, because `observe_result` refuses a poisoned
/// session and `prepare` poisons on any error in its closure. So a durable
/// `ObservedResult` is what proves `prepare` returned, and a *failure* is what
/// proves `commit` never ran. See `reconcilable_on_reopen`.
fn refused(intent: JournalIntent) -> JournalPendingOperation {
    JournalPendingOperation {
        observed_result: Some(OperationOutcome::Failure(EPERM)),
        ..unfinished(intent)
    }
}

fn create_intent(directory: bool) -> JournalIntent {
    JournalIntent::Create {
        object: ObjectId(Uuid::new_v4()),
        path: bytes(b"/fresh"),
        directory,
        mode: 0o644,
    }
}

/// The poison verdict's shape, asserted once so every case below states only
/// which intent it is about: `bind` *succeeds*, the session is poisoned, and
/// every operation refuses through `idle()`.
///
/// Succeeding is the point of the widening and not an incidental choice.
/// `poisoned` already means "requires recovery", so the run is as finished as a
/// refused `bind` would have left it -- but the caller holds a bound session
/// whose recovery state it can read, instead of an error and no handle.
#[track_caller]
fn assert_poisoned_open(mut reopened: Reopened, what: &str) {
    reopened
        .bound
        .unwrap_or_else(|e| panic!("{what}: bind must succeed and poison, not refuse: {e:?}"));
    assert!(
        reopened.overlay.poisoned,
        "{what}: an unfinished creation must poison the reopened session"
    );
    assert_eq!(
        reopened
            .overlay
            .resolve(&reopened.process, &open(b"any", OpenFlags::default()))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState,
        "{what}: a poisoned session must refuse every operation"
    );
}

// The two intents a creating `FsOp::Open` and an `FsOp::Mkdir` journal. Both
// materialise the object and every ancestor `parents` made over nothing, and
// both record the undo only in memory.
#[test]
fn a_reopen_that_finds_an_unfinished_file_creation_binds_poisoned() {
    assert_poisoned_open(
        reopen(|r| r.pending = vec![unfinished(create_intent(false))]),
        "Create{directory:false}",
    );
}

#[test]
fn a_reopen_that_finds_an_unfinished_directory_creation_binds_poisoned() {
    assert_poisoned_open(
        reopen(|r| r.pending = vec![unfinished(create_intent(true))]),
        "Create{directory:true}",
    );
}

// The arm that could not be reconciled from durable state even in principle:
// the backing index is keyed by the *backend* object ID the shadow assigned the
// placeholder, and no intent carries it. See `RollbackEntry::Symlink`.
#[test]
fn a_reopen_that_finds_an_unfinished_symlink_binds_poisoned() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::Symlink {
                object: ObjectId(Uuid::new_v4()),
                path: bytes(b"/link"),
                target: bytes(b"/target"),
            })]
        }),
        "Symlink",
    );
}

// A cross-path rename may have materialised the destination's ancestors.
#[test]
fn a_reopen_that_finds_an_unfinished_rename_binds_poisoned() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::Rename {
                object: ObjectId(Uuid::new_v4()),
                from: bytes(b"/source"),
                to: bytes(b"/fresh/target"),
            })]
        }),
        "Rename{from != to}",
    );
}

// The same-path rename creates nothing -- `prepare` guards the whole arm on
// `destination != plan.path` -- and is poisoned anyway. Proving the guard took
// the no-op branch would mean re-deriving the plan against a tree this session
// has not looked at, and being wrong publishes a phantom path that answers
// `AlreadyExists` forever. This test exists so that the fail-closed choice is a
// pinned decision rather than an accident of how the arm happens to be written.
#[test]
fn a_reopen_that_finds_an_unfinished_self_rename_binds_poisoned_anyway() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::Rename {
                object: ObjectId(Uuid::new_v4()),
                from: bytes(b"/same"),
                to: bytes(b"/same"),
            })]
        }),
        "Rename{from == to}",
    );
}

// Link is foreign to this engine. A routed fchmod can leave a Chmod intent
// without a terminal record. Neither tells recovery what reached the store.
#[test]
fn a_reopen_with_an_unfinished_link_or_chmod_binds_poisoned() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::Link {
                object: ObjectId(Uuid::new_v4()),
                existing: bytes(b"/existing"),
                new_path: bytes(b"/new"),
            })]
        }),
        "Link",
    );
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::Chmod {
                object: ObjectId(Uuid::new_v4()),
                mode: 0o600,
            })]
        }),
        "Chmod",
    );
}

// The reconcilable half, and the only thing the widening lets a run survive
// that it could not before. Every one of these `prepare` arms creates nothing:
// `Unlink` records a plan and performs nothing (#66), and the other four reach
// `copy_up`, which deliberately keeps its object and its ancestors off
// `Pending.rollback`.
//
// That is only the intent half of the test, and the entries here carry the other
// half: `refused(..)`, a durable `Failure` outcome. It proves `prepare` returned
// -- `observe_result` goes through `pending_for`, which refuses a poisoned
// session, and `prepare` poisons on any error in its closure -- and it proves
// `commit` never ran, because `commit`'s own precondition is an observed
// *success*. Both windows are therefore closed by evidence in the inventory.
//
// An earlier version of this comment argued the second point from the effects'
// provenance instead: that `whiteouts`, `retired_index` and `destroy` could not
// have landed because `commit` is their only consumer. That is true of a
// reconciled *abort*, which never takes the commit path at all, and false here:
// `commit` applies every effect it has *before* it writes its terminal record,
// so a missing `Commit` means it may not have finished rather than never
// started. See `reconcilable_on_reopen`.
#[test]
fn a_reopen_that_finds_only_non_creating_intents_binds_clean() {
    let object = ObjectId(Uuid::new_v4());
    for (what, intent) in [
        (
            "Unlink",
            JournalIntent::Unlink {
                object,
                path: bytes(b"/gone"),
                directory: false,
            },
        ),
        (
            "Chown",
            JournalIntent::Chown {
                object,
                path: bytes(b"/owned"),
                uid: Some(0),
                gid: Some(0),
                copy_up: true,
            },
        ),
        (
            "CopyUp",
            JournalIntent::CopyUp {
                object,
                path: bytes(b"/shadowed"),
            },
        ),
        ("Truncate", JournalIntent::Truncate { object, length: 0 }),
        (
            "Write",
            JournalIntent::Write {
                object,
                offset: None,
                length: 4,
            },
        ),
    ] {
        let mut reopened = reopen(|r| {
            // A *refused* syscall: `prepare` completed and `commit` can never
            // have run, which is the one stage at which the intent decides.
            r.pending = vec![refused(intent)];
            r.last_valid_sequence = Sequence(2);
            r.clean = false;
        });
        reopened
            .bound
            .unwrap_or_else(|e| panic!("{what}: must reopen, not refuse: {e:?}"));
        assert!(
            !reopened.overlay.poisoned,
            "{what}: nothing this arm's prepare did needs an undo"
        );
        // Usable, not merely bound: the refusal that comes back is the tree's
        // answer about a path that does not exist, not `idle()`'s about a
        // session that cannot serve.
        assert_eq!(
            reopened
                .overlay
                .resolve(&reopened.process, &open(b"any", OpenFlags::default()))
                .unwrap_err()
                .kind,
            ErrorKind::NotFound,
            "{what}: the session must still serve"
        );
    }
}

// One unreconcilable transaction condemns the session even where every other one
// is fine. The ordering is deliberate: the creating intent is second, so a
// classifier that stopped at the first entry would fail this.
//
// The first entry is a *refused* copy-up rather than an unobserved one, so it is
// genuinely reconcilable on its own and the poison can only be coming from the
// second. An unobserved entry would poison by itself and the test would pass
// without discriminating anything.
#[test]
fn a_reopen_poisons_when_any_pending_intent_implies_a_creation() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![
                refused(JournalIntent::CopyUp {
                    object: ObjectId(Uuid::new_v4()),
                    path: bytes(b"/shadowed"),
                }),
                refused(create_intent(false)),
            ];
            r.clean = false;
        }),
        "CopyUp then Create",
    );
}

// `last_valid_sequence` had to go with the `pending` predicate rather than
// stay: it is non-zero for *every* run that journaled anything at all, cleanly
// finished ones included, so leaving it would have made the widening vacuous --
// no reopen carrying pending work could ever have got past it to be classified.
// This is the E6 case: an empty inventory now asserts that every transaction
// reached a terminal record its own effects had already reached the store to
// earn -- a `Commit` after `commit`'s flush, or an `Abort` after a completed
// unwind and `abort`'s flush of the removals it recorded. That is what the
// reordering plus the flush buy; neither alone would do it.
#[test]
fn a_reopen_of_a_journal_that_recorded_work_and_finished_it_binds_clean() {
    let mut reopened = reopen(|r| {
        r.last_valid_sequence = Sequence(9);
        r.durable = None;
    });
    reopened.bound.unwrap();
    assert!(!reopened.overlay.poisoned);
    assert_eq!(
        reopened
            .overlay
            .resolve(&reopened.process, &open(b"any", OpenFlags::default()))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

// The two predicates that stay, and for reasons that were never the premise #65
// retired. A checkpoint belongs to checkpoint-based recovery, which is
// unimplemented -- `Supervisor::resume` reopens and classifies, and refuses a
// checkpoint for this same reason. A torn tail may have eaten the very terminal record the
// classification reads, and `open` has already physically truncated those bytes,
// so they cannot be re-examined -- "don't know", which poisoning would overstate
// because poisoning names a *specific* transaction as unreconciled.
#[test]
fn a_reopen_still_refuses_a_checkpoint_or_a_torn_tail() {
    let reopened = reopen(|r| {
        r.checkpoint = Some(Checkpoint {
            format_version: 1,
            id: CheckpointId(Uuid::new_v4()),
            run_id: r.run_id,
            writer_epoch: LeaseEpoch(1),
            last_committed: DurableSequence {
                run_id: r.run_id,
                writer_epoch: LeaseEpoch(1),
                sequence: Sequence(1),
            },
            fingerprints: JournalFingerprints {
                base: "test-base".into(),
                toolchain: "test".into(),
                agent_provider_id: "test".into(),
                agent_version: "test".into(),
                supervisor_version: "test".into(),
            },
            state: JournalLogicalState {
                format_version: 1,
                entries: vec![],
                whiteouts: vec![],
                agent_session_id: "test".into(),
                agent_state_paths: vec![],
                metadata: vec![],
            },
            clean: true,
        });
    });
    assert_eq!(
        reopened.bound.unwrap_err().kind,
        ErrorKind::UnsupportedCapability,
        "checkpoint-based recovery is not this issue's"
    );
    assert!(
        !reopened.overlay.poisoned,
        "a refusal leaves no session to poison"
    );

    let reopened = reopen(|r| {
        r.tail = JournalTailRecovery::IncompleteFinalFrame {
            valid_bytes: 128,
            discarded_bytes: 3,
            repaired: true,
        };
    });
    assert_eq!(
        reopened.bound.unwrap_err().kind,
        ErrorKind::UnsupportedCapability,
        "a torn tail may have eaten the terminal record the classification reads"
    );
}

// #65's single most valuable test, and the one that would have caught the old
// ordering. A real engine over `LocalStorage` drives a refused creating `Open`
// to an abort whose unlink is refused; the reduction of the log it wrote is then
// put back in front of `bind`.
//
// Under the retired ordering the `Abort` record went first, so this log would
// have carried one, `apply_recovery` would have dropped the operation from the
// inventory, and the reopen below would have found an *empty* `pending` --
// indistinguishable from a run that finished cleanly, over a shadow tree still
// holding the object the undo could not remove. That is exactly the "infer
// reconcilability from the absence of a record" that #65 forbids, and it is why
// the reordering rather than any new journal payload is the load-bearing half of
// this change.
//
// Mode-based injection, as in
// `a_rollback_that_cannot_unlink_poisons_instead_of_claiming_success`: a uid
// that ignores the mode makes the `unwrap_err` a panic, so under root this fails
// loudly rather than passing vacuously.
#[test]
fn a_crash_during_rollback_leaves_no_abort_record_and_a_reopen_poisons() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    let object = f.shadow_root.join("fresh");
    assert!(object.exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    let restore = fs::metadata(&f.shadow_root).unwrap().permissions();
    fs::set_permissions(&f.shadow_root, fs::Permissions::from_mode(0o500)).unwrap();
    let aborted = f
        .overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC));
    fs::set_permissions(&f.shadow_root, restore).unwrap();
    aborted.unwrap_err();
    assert!(f.overlay.poisoned);
    assert!(object.exists(), "the undo did not run to completion");

    let records = f.log.lock().unwrap().records.clone();
    assert!(
        matches!(&records[0].payload, JournalPayload::Prepare { intent }
            if matches!(intent, JournalIntent::Create { directory: false, .. })),
        "the creation's intent is durable, and was before the creation happened"
    );
    assert!(matches!(
        records[1].payload,
        JournalPayload::ObservedResult { .. }
    ));
    assert!(
        !records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Abort { .. })),
        "an undo that failed must not leave a record asserting it succeeded"
    );

    let pending = inventory(&records);
    assert_eq!(
        pending.len(),
        1,
        "the operation is still unfinished on disk"
    );
    let sequence = Sequence(records.len() as u64);
    assert_poisoned_open(
        reopen(move |r| {
            r.pending = pending;
            r.last_valid_sequence = sequence;
            r.clean = false;
        }),
        "reopen after a failed rollback",
    );
}

// The other half of the same ordering, and what makes the record an assertion
// rather than an announcement: an undo that *completes* writes its `Abort`, the
// reduction drops the operation, and the reopen is clean. Without this the test
// above would be satisfied by an engine that had simply stopped journaling
// aborts.
#[test]
fn a_completed_rollback_writes_its_abort_record_and_a_reopen_is_clean() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    assert!(f.shadow_root.join("fresh").exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
        .unwrap();
    assert!(!f.overlay.poisoned);
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "the undo ran to completion, which is half of what the record below \
         asserts; the flush is the other half"
    );

    let records = f.log.lock().unwrap().records.clone();
    assert!(
        matches!(&records.last().unwrap().payload,
            JournalPayload::Abort { reason } if reason.contains("KernelRefused")),
        "the record comes after the unwind, so it is still the last thing written"
    );
    let pending = inventory(&records);
    assert!(
        pending.is_empty(),
        "a terminal record ends the operation for a reopen"
    );
    let sequence = Sequence(records.len() as u64);
    let reopened = reopen(move |r| r.last_valid_sequence = sequence);
    reopened.bound.unwrap();
    assert!(!reopened.overlay.poisoned);
}

// The uncorroborated path never reaches an unwind, so its record keeps the place
// it has always had and #53's guarantee is unqualified there. Pinned because the
// reordering had to step around it, and a later simplification that folded the
// two record sites together would silently take this one with it.
#[test]
fn an_uncorroborated_abort_still_journals_its_reason_before_it_poisons() {
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let before = f.log.lock().unwrap().records.len();
    let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EACCES))
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState
    );
    assert!(f.overlay.poisoned);
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    assert!(
        matches!(&payloads.last().unwrap().payload,
            JournalPayload::Abort { reason } if reason.contains("KernelRefused")),
        "an abort that never reaches an unwind journals its reason unconditionally"
    );
}

// The crash-during-commit case. A `Commit` is durable, so the reduction drops
// the operation and the reopen is clean -- the `Commit` is honoured and no
// poison fires, even though the journal is anything but pristine.
#[test]
fn a_reopen_of_a_journal_whose_last_transaction_committed_binds_clean() {
    let mut f = Fixture::new(&[]);
    f.run(&create_open(b"fresh"));
    let records = f.log.lock().unwrap().records.clone();
    assert!(
        records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Commit)),
        "the transaction committed"
    );
    let pending = inventory(&records);
    assert!(pending.is_empty());
    let sequence = Sequence(records.len() as u64);
    assert_ne!(sequence, Sequence(0), "the journal is not pristine");
    let reopened = reopen(move |r| r.last_valid_sequence = sequence);
    reopened.bound.unwrap();
    assert!(!reopened.overlay.poisoned);
}

// S1: the `Abort` record now asserts that the undo reached the *store's*
// durability boundary, not merely that the unlinks returned. `record(.., true)`
// fsyncs the journal and says nothing about the shadow, so without a storage
// flush a crash between the last removal returning and the record reaching the
// platter would leave an empty recovery inventory -- a clean, unpoisoned
// reopen -- over a tree still holding the object.
//
// Driven through `BadReceipt` rather than a flush counter, because a corrupt
// receipt proves two things at once: that a flush was issued at all, and that
// its receipt is validated on the same three conditions `commit` validates.
// Variant 2 is `Durability::None`, the one the design argues about; 0 and 1 are
// run and epoch identity.
#[test]
fn an_abort_that_removed_something_refuses_an_invalid_durability_receipt() {
    for mismatch in 0..3 {
        let mut f = Fixture::with_bad_receipt(&[], Some(mismatch));
        let prepared = f.prepare(&create_open(b"fresh"));
        f.overlay
            .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
            .unwrap();
        assert_eq!(
            f.overlay
                .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
                .unwrap_err()
                .kind,
            ErrorKind::ProtocolMismatch,
            "mismatch {mismatch}: an undo whose durability cannot be certified \
             must not be reported as reconciled"
        );
        assert!(f.overlay.poisoned);
        // The record is the assertion, so it is withheld exactly as it is after
        // a failed unwind: a reopen finds `Prepare` with no terminal record and
        // poisons, which is the whole point of the ordering.
        assert!(
            !f.log
                .lock()
                .unwrap()
                .records
                .iter()
                .any(|r| matches!(r.payload, JournalPayload::Abort { .. })),
            "mismatch {mismatch}: no record may claim an undo that was not certified"
        );
    }
}

// The gate, and the reason the flush is affordable. An abort with an empty
// `rollback` removed nothing, so there is nothing to make durable and no flush
// is issued -- which the same corrupt receipt proves by *not* being consulted.
// This is #53's hot path: an ordinary `EPERM` on a chown must reach the tracee
// without paying for a barrier. The aborts that do pay are refused creating
// `Open`s, `Mkdir`s and `Symlink`s, and `commit` already pays a flush for those
// same transactions when they stand.
#[test]
fn an_abort_that_removed_nothing_pays_for_no_flush_and_still_reconciles() {
    for mismatch in 0..3 {
        let mut f = Fixture::with_bad_receipt(&[(b"file", b"base bytes")], Some(mismatch));
        let before = f.log.lock().unwrap().records.len();
        let prepared = f.prepare(&chown(b"file", Some(0), Some(0), true));
        f.overlay
            .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
            .unwrap();
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
            .unwrap_or_else(|e| {
                panic!("mismatch {mismatch}: a copy-up abort must not consult a receipt: {e:?}")
            });
        assert!(
            !f.overlay.poisoned,
            "mismatch {mismatch}: #53's hot path must stay usable"
        );
        let payloads = f.log.lock().unwrap().records[before..].to_vec();
        assert!(
            matches!(&payloads.last().unwrap().payload,
                JournalPayload::Abort { reason } if reason.contains("KernelRefused")),
            "mismatch {mismatch}: a reconciled abort still journals its reason"
        );
    }
}

// S3: a clean reopen has to inherit the log's extent, not restart the session's
// bookkeeping from zero.
//
// `finish_run` writes `Lifecycle(RunCompleted { through: self.last_committed })`,
// which is the repo's terminal "this run completed cleanly, through here"
// evidence. A reopen that left `last_committed` at zero would journal a durable
// claim to have finished through sequence 0 over a log holding N records -- a
// false statement made durable, which is exactly the class of defect the rest of
// this change exists to remove.
#[test]
fn a_clean_reopen_inherits_the_logs_extent_for_the_run_completion_record() {
    let reopened = reopen(|r| {
        r.pending = vec![refused(JournalIntent::CopyUp {
            object: ObjectId(Uuid::new_v4()),
            path: bytes(b"/shadowed"),
        })];
        r.last_valid_sequence = Sequence(9);
        r.clean = false;
    });
    reopened.bound.unwrap();
    assert!(!reopened.overlay.poisoned);
    assert_eq!(
        reopened.overlay.last_committed,
        Sequence(9),
        "the reopened session must not claim the log is empty"
    );
}

// The defect itself, driven rather than inspected: the durable record
// `finish_run` writes must name the sequence the reopened log actually reached.
// Without the seeding this journals `RunCompleted { through: Sequence(0) }` over
// a log holding four records, and that record is what the rest of the system
// reads as "this run completed cleanly, through here".
#[test]
fn a_run_finished_after_a_reopen_does_not_claim_it_completed_through_sequence_zero() {
    let mut reopened = reopen(|r| r.last_valid_sequence = Sequence(4));
    reopened.bound.unwrap();
    let run_id = reopened.overlay.config().unwrap().binding.run_id;
    reopened
        .overlay
        .finish_run(&FinishRunRequest {
            run_id,
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 1,
        })
        .unwrap();
    let through = reopened
        .log
        .lock()
        .unwrap()
        .records
        .iter()
        .find_map(|r| match r.payload {
            JournalPayload::Lifecycle(JournalLifecycle::RunCompleted { through }) => Some(through),
            _ => None,
        })
        .expect("finish_run journals a completion record");
    assert_eq!(
        through,
        Sequence(4),
        "the completion record must not claim the run finished through sequence 0"
    );
}

// Every operation ID the *inventory still carries* stays spent. `prepare` refuses
// a reused ID so that one ID cannot carry two `Prepare` records; a reopen that
// forgot the unfinished ones would let a caller spend one a second time, and
// `apply_recovery` inserts by operation ID, so the second `Prepare` would
// silently overwrite the first's intent rather than be caught.
//
// Scoped to the pending IDs deliberately, and the name says so: `apply_recovery`
// drops an operation on either terminal record, so a *committed* or *aborted* ID
// never reaches `bind` and stays re-spendable across a reopen. That gap is real
// and is recorded as a follow-up -- closing it needs `RecoveryState` to carry the
// spent IDs. This test does not cover it and must not be read as if it did.
#[test]
fn a_reopen_treats_unfinished_operation_ids_as_spent() {
    let spent = OperationId(Uuid::new_v4());
    let mut reopened = reopen(move |r| {
        r.pending = vec![JournalPendingOperation {
            operation_id: spent,
            writer_epoch: LeaseEpoch(1),
            prepared_at: Sequence(1),
            intent: JournalIntent::Unlink {
                object: ObjectId(Uuid::new_v4()),
                path: bytes(b"/gone"),
                directory: false,
            },
            // Refused, so the entry is reconcilable and this test is about the
            // ID rather than about the verdict.
            observed_result: Some(OperationOutcome::Failure(EPERM)),
        }];
        r.last_valid_sequence = Sequence(1);
        r.clean = false;
    });
    reopened.bound.unwrap();
    assert!(!reopened.overlay.poisoned, "an Unlink intent reconciles");
    let action = reopened
        .overlay
        .resolve(&reopened.process, &create_open(b"fresh"))
        .unwrap();
    assert_eq!(
        reopened.overlay.prepare(spent, &action).unwrap_err().kind,
        ErrorKind::InvalidState,
        "an ID that already carries a durable Prepare must not be spendable again"
    );
}

// S5: the one seam in `abort` whose *order* changed, pinned rather than left
// correct-by-inspection.
//
// On master the `Abort` record went first, so an append failure meant nothing had
// been undone yet. Now the unwind and the storage flush have both already run, so
// this is the single path where the undo is done and durable while the record
// asserting it is not. Two things must hold, and neither is obvious from reading:
// the session poisons (it must not report a reconciliation whose evidence it
// could not write), and the *next* reopen poisons too -- because a `Prepare` with
// no terminal record is indistinguishable from an undo that never ran, and
// fail-closed is the only honest reading of that.
//
// The residue is the price of the ordering and is deliberate: the object really
// is gone, so the reopen poisons over a tree that did not need repair. That is
// the safe direction, and it is the same direction every other "don't know" in
// this change takes.
#[test]
fn an_abort_whose_record_cannot_be_written_poisons_and_the_next_reopen_poisons_too() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    assert!(f.shadow_root.join("fresh").exists());
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    f.log.lock().unwrap().fail_abort = true;
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap_err()
            .kind,
        ErrorKind::Io,
        "the journal's own error reaches the caller"
    );
    assert!(
        f.overlay.poisoned,
        "a reconciliation whose evidence could not be written is not a reconciliation"
    );
    // The undo itself ran to completion before the record was attempted -- that
    // is the ordering under test.
    assert!(
        !f.shadow_root.join("fresh").exists(),
        "the unwind precedes the record, so it has already happened here"
    );

    let records = f.log.lock().unwrap().records.clone();
    assert!(
        !records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Abort { .. })),
        "the injected failure is what this test is about"
    );
    let pending = inventory(&records);
    assert_eq!(pending.len(), 1);
    let sequence = Sequence(records.len() as u64);
    assert_poisoned_open(
        reopen(move |r| {
            r.pending = pending;
            r.last_valid_sequence = sequence;
            r.clean = false;
        }),
        "reopen after an unwritable Abort record",
    );
}

// ---------------------------------------------------------------------------
// #65 waiver (viii): the uncorroborated abort's poison, made durable.
//
// The defect this closes needed no crash at all. The uncorroborated path writes
// a terminal `Abort` record and runs **no** unwind -- deliberately, because a
// session that cannot account for a transaction's effects must not undo them on
// a guess. But `apply_recovery` drops an operation from the inventory on either
// terminal record, so the `Prepare` intent never reached `replay_must_poison`,
// and a later reopen bound **clean and unpoisoned** over a shadow tree still
// holding the object and every ancestor `parents` materialised over nothing.
//
// That was the one path in this engine that answered "definitely not undone"
// with "proceed" -- worse than any crash window, because the abort runs to
// completion and the journal it leaves reads as finished. `abort` now journals
// `JournalLifecycle::RecoveryRequired` first, `apply_recovery` latches it, and
// `bind` poisons on it unconditionally.

// The regression test proper, and deliberately the shape of the probe that
// found this: drive the real engine, reduce the log it wrote, reopen.
#[test]
fn an_uncorroborated_abort_over_a_creation_makes_the_next_reopen_poison() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    let object = f.shadow_root.join("fresh");
    assert!(object.exists(), "prepare materialised the object");
    // No `observe_result` at all, so `pending.outcome` is `None` and the
    // corroboration gate cannot pass. This is the uncorroborated path.
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::Cancelled)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidState
    );
    assert!(f.overlay.poisoned);
    assert!(
        object.exists(),
        "no unwind runs on this path -- the creation was never undone, which is \
         exactly why the next reopen must not be told the transaction is settled"
    );

    let records = f.log.lock().unwrap().records.clone();
    assert!(
        records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Abort { .. })),
        "the Abort record still goes where it always did"
    );
    assert!(
        inventory(&records).is_empty(),
        "and it is still terminal to the reduction -- which is the whole problem, \
         and why the fix could not live in the inventory"
    );

    let recovery_required = records.iter().any(|r| {
        matches!(
            r.payload,
            JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired)
        )
    });
    assert!(recovery_required, "the poison is journaled");
    let sequence = Sequence(records.len() as u64);
    assert_poisoned_open(
        reopen(move |r| {
            r.recovery_required = recovery_required;
            r.last_valid_sequence = sequence;
            r.clean = false;
        }),
        "reopen after an uncorroborated abort",
    );
}

// The ordering, which is the safety property rather than a preference. A crash
// between the two records must leave the `Prepare` with no terminal record at
// all, so the classifier poisons on it -- so `RecoveryRequired` goes first. The
// reverse order would leave an `Abort` with no declaration behind it, which is
// precisely the hole being closed.
#[test]
fn the_recovery_required_record_precedes_the_abort_it_qualifies() {
    let mut f = Fixture::new(&[]);
    let prepared = f.prepare(&create_open(b"fresh"));
    let before = f.log.lock().unwrap().records.len();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::Cancelled)
        .unwrap_err();
    let payloads = f.log.lock().unwrap().records[before..].to_vec();
    let declared = payloads
        .iter()
        .position(|r| {
            matches!(
                r.payload,
                JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired)
            )
        })
        .expect("the poison is journaled");
    let terminal = payloads
        .iter()
        .position(|r| matches!(r.payload, JournalPayload::Abort { .. }))
        .expect("the Abort record is still written");
    assert!(
        declared < terminal,
        "a crash between the two must leave no terminal record, not no declaration"
    );
    // Both carry the transaction's own operation ID, so a reader can tell which
    // transaction the run was abandoned over. The terminal record's ID is the one
    // that has to be right for recovery: `apply_recovery` -- and the `inventory`
    // helper that restates it -- removes a pending entry only when the terminal
    // record's ID matches, so a wrong ID here would leave the `Prepare` standing
    // and everything above would still pass.
    assert_eq!(payloads[declared].operation_id, prepared.operation_id);
    assert_eq!(payloads[terminal].operation_id, prepared.operation_id);
}

// Honoured unconditionally, not re-derived per intent. The declaration was made
// by a session holding the transaction's actual state; everything a reopen has
// is the intent, and it does not even have that here, because the terminal
// record emptied the inventory. A reader with strictly less evidence must not
// overrule the writer.
#[test]
fn a_declared_recovery_requirement_poisons_even_with_an_empty_inventory() {
    assert_poisoned_open(
        reopen(|r| {
            r.recovery_required = true;
            r.last_valid_sequence = Sequence(4);
            r.clean = false;
        }),
        "declared, with nothing left in the inventory to infer from",
    );
}

// The trap, pinned from the other side: the declaration is an *additional*
// ground for poisoning, not a replacement for the classifier, and it must not
// swallow the ratified E5 behaviour. A journal with reconcilable intents and no
// declaration still binds clean and still serves, which is what `bind` widened
// for. `clean` is deliberately not the carrier -- it is already false for any
// nonempty `pending`, so poisoning on it would have regressed exactly this.
#[test]
fn an_undeclared_reopen_with_reconcilable_intents_still_binds_clean() {
    let mut reopened = reopen(|r| {
        r.pending = vec![refused(JournalIntent::Chown {
            object: ObjectId(Uuid::new_v4()),
            path: bytes(b"/owned"),
            uid: Some(0),
            gid: None,
            copy_up: true,
        })];
        r.recovery_required = false;
        r.last_valid_sequence = Sequence(3);
        // False, because a nonempty inventory is never clean -- and the session
        // binds anyway. This is the distinction the carrier exists to preserve.
        r.clean = false;
    });
    reopened.bound.unwrap();
    assert!(
        !reopened.overlay.poisoned,
        "an undeclared, reconcilable inventory is E5 and must still bind clean"
    );
    assert_eq!(
        reopened
            .overlay
            .resolve(&reopened.process, &open(b"any", OpenFlags::default()))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound,
        "and the session must still serve"
    );
}

// R3: the flush's *failure* path, as distinct from its receipt-validation path.
// Mismatch 3 refuses the call outright rather than corrupting its answer, which
// is the store that could not make the undo durable at all. The error is the
// backend's own kind here, where a rejected receipt is the engine's
// `ProtocolMismatch` -- the two halves of the rule the `unwound` comment states.
#[test]
fn an_abort_whose_storage_flush_fails_poisons_with_the_backends_own_kind() {
    let mut f = Fixture::with_bad_receipt(&[], Some(3));
    let prepared = f.prepare(&create_open(b"fresh"));
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(ENOSPC))
        .unwrap();
    assert_eq!(
        f.overlay
            .abort(prepared.operation_id, &AbortReason::KernelRefused(ENOSPC))
            .unwrap_err()
            .kind,
        ErrorKind::Io,
        "a failed flush reports the backend's error, not the engine's"
    );
    assert!(f.overlay.poisoned);
    assert!(
        !f.log
            .lock()
            .unwrap()
            .records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Abort { .. })),
        "an undo that could not be made durable is not one the record may assert"
    );
}

// CR1: the mirror image of the `prepare` hazard, at the other end of the
// transaction.
//
// `replay_must_poison` answers for what `prepare` materialised. It cannot answer
// for what `commit` may have applied, because `commit` performs every effect it
// has -- the retired symlink index, the whiteout markers, the `destroy` removal
// -- and writes its terminal record last. So `Prepare` with no `Commit` does not
// mean `commit` never ran; it means `commit` may not have finished, and for an
// `FsOp::Unlink` that is a marker on disk with the object still standing, or the
// object gone with no marker. The reconcilable verdict alone bound clean over
// either.
//
// `bind` therefore also poisons on an observed *success*, which is the exact
// precondition `commit` enforces before it touches anything -- so the conjunct
// reads "`commit` was reachable for this operation".
#[test]
fn a_reopen_poisons_a_reconcilable_intent_whose_kernel_outcome_was_a_success() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![JournalPendingOperation {
                observed_result: Some(OperationOutcome::Success { return_value: 0 }),
                ..unfinished(JournalIntent::Unlink {
                    object: ObjectId(Uuid::new_v4()),
                    path: bytes(b"/gone"),
                    directory: false,
                })
            }];
            r.last_valid_sequence = Sequence(2);
            r.clean = false;
        }),
        "Unlink whose commit may have started",
    );
}

// Broader than the minimum, deliberately, and pinned so the breadth is a decision
// rather than an accident. Today `Unlink` is the only reconcilable intent whose
// `prepare` arm populates `whiteouts`, `retired_index` or `destroy`, so keying on
// the intent would be exact -- and would be a restatement of which arm sets which
// field, which is the drift `replay_must_poison` is co-located with `prepare` to
// avoid, here with no compiler behind it. An arm that later gave `Chown` a
// whiteout would silently invalidate the narrow rule and leave this one correct.
#[test]
fn an_observed_success_poisons_every_reconcilable_intent_not_only_unlink() {
    let object = ObjectId(Uuid::new_v4());
    for (what, intent) in [
        (
            "Chown",
            JournalIntent::Chown {
                object,
                path: bytes(b"/owned"),
                uid: Some(0),
                gid: None,
                copy_up: true,
            },
        ),
        (
            "CopyUp",
            JournalIntent::CopyUp {
                object,
                path: bytes(b"/shadowed"),
            },
        ),
        ("Truncate", JournalIntent::Truncate { object, length: 0 }),
        (
            "Write",
            JournalIntent::Write {
                object,
                offset: None,
                length: 4,
            },
        ),
    ] {
        assert_poisoned_open(
            reopen(move |r| {
                r.pending = vec![JournalPendingOperation {
                    observed_result: Some(OperationOutcome::Success { return_value: 0 }),
                    ..unfinished(intent)
                }];
                r.clean = false;
            }),
            what,
        );
    }
}

// The complement, which is what keeps the conjunct `Some(Success)` rather than
// `Some(..)`. An observed *failure* never reaches `commit` -- it routes to
// `abort`, which the record ordering and the durable declaration already cover --
// so it must not poison here, and E5's ratified behaviour survives for it.
#[test]
fn a_reopen_of_a_reconcilable_intent_whose_outcome_was_a_failure_still_binds_clean() {
    let mut reopened = reopen(|r| {
        r.pending = vec![JournalPendingOperation {
            observed_result: Some(OperationOutcome::Failure(EPERM)),
            ..unfinished(JournalIntent::Unlink {
                object: ObjectId(Uuid::new_v4()),
                path: bytes(b"/gone"),
                directory: false,
            })
        }];
        r.last_valid_sequence = Sequence(2);
        r.clean = false;
    });
    reopened.bound.unwrap();
    assert!(
        !reopened.overlay.poisoned,
        "a refused syscall never reached commit, so nothing of it can be half-applied"
    );
    assert_eq!(
        reopened
            .overlay
            .resolve(&reopened.process, &open(b"any", OpenFlags::default()))
            .unwrap_err()
            .kind,
        ErrorKind::NotFound,
        "and the session must still serve"
    );
}

// CR3: the third fail-open of the same class, and the one that made the rule
// collapse. `replay_must_poison` calls `CopyUp`/`Chown` reconcilable because
// copy-up residue is the divergence a *committed* copy-up leaves anyway -- and
// that is true only once `copy_up` has run to the end. `copy_up` is `create`,
// then a `write_at` loop, then `carry_ownership`. Stop in the middle and the
// shadow holds a truncated or empty copy of a base file; `lookup` prefers the
// shadow, so a clean reopen serves wrong content at a path the run already
// exposed. Nothing a committed copy-up ever produces.
//
// An unobserved entry is exactly that window: `observe_result` goes through
// `pending_for`, which refuses a poisoned session, and `prepare` poisons on any
// error inside its closure -- so a durable `ObservedResult` proves `prepare`
// returned, and its absence proves nothing at all.
#[test]
fn a_reopen_poisons_a_copy_up_whose_prepare_may_not_have_finished() {
    assert_poisoned_open(
        reopen(|r| {
            r.pending = vec![unfinished(JournalIntent::CopyUp {
                object: ObjectId(Uuid::new_v4()),
                path: bytes(b"/shadowed"),
            })];
            r.last_valid_sequence = Sequence(1);
            r.clean = false;
        }),
        "CopyUp with no observed outcome",
    );
}

// The same window for every other reconcilable intent, because the hazard is the
// transaction's *stage* and not which intent happens to materialise. `Chown`
// reaches `copy_up` too, and `Unlink`/`Truncate`/`Write` are here so that the
// rule cannot later be narrowed back to "the two intents that call `copy_up`"
// without a test going red -- that narrowing would be a restatement of which arm
// calls what, with no compiler behind it.
#[test]
fn an_unobserved_outcome_poisons_every_reconcilable_intent() {
    let object = ObjectId(Uuid::new_v4());
    for (what, intent) in [
        (
            "Chown",
            JournalIntent::Chown {
                object,
                path: bytes(b"/owned"),
                uid: Some(0),
                gid: None,
                copy_up: true,
            },
        ),
        (
            "Unlink",
            JournalIntent::Unlink {
                object,
                path: bytes(b"/gone"),
                directory: false,
            },
        ),
        ("Truncate", JournalIntent::Truncate { object, length: 0 }),
        (
            "Write",
            JournalIntent::Write {
                object,
                offset: None,
                length: 4,
            },
        ),
    ] {
        assert_poisoned_open(
            reopen(move |r| {
                r.pending = vec![unfinished(intent)];
                r.clean = false;
            }),
            what,
        );
    }
}

// The rule, stated as a truth table over the one axis that decides it, so the
// three cases sit in one place and a future reader can check them against
// `reconcilable_on_reopen` without reassembling them from four tests.
//
// `Some(Failure)` is the only reconcilable stage: `prepare` completed, and
// `commit` can never have run because its own precondition is an observed
// success. That is the ordinary refused syscall #53 exists to let a run survive,
// and narrowing it further would poison every `EPERM` a reopened run inherited.
#[test]
fn only_a_refused_syscall_under_a_non_creating_intent_is_reconcilable() {
    let intent = || JournalIntent::CopyUp {
        object: ObjectId(Uuid::new_v4()),
        path: bytes(b"/shadowed"),
    };
    for (stage, outcome, poisons) in [
        ("prepare may not have finished", None, true),
        (
            "commit may have started",
            Some(OperationOutcome::Success { return_value: 0 }),
            true,
        ),
        (
            "refused: prepare finished, commit never ran",
            Some(OperationOutcome::Failure(EPERM)),
            false,
        ),
    ] {
        let reopened = reopen(|r| {
            r.pending = vec![JournalPendingOperation {
                observed_result: outcome,
                ..unfinished(intent())
            }];
            r.clean = false;
        });
        reopened
            .bound
            .unwrap_or_else(|e| panic!("{stage}: bind must succeed, not refuse: {e:?}"));
        assert_eq!(
            reopened.overlay.poisoned, poisons,
            "{stage}: a non-creating intent is reconcilable only at a refused stage"
        );
    }
}

// FU#2: the operation-ID uniqueness invariant, pinned at the log rather than at
// `bind`.
//
// `bind` seeds `used_operations` from the recovery *inventory*, which holds only
// operations with no terminal record -- so a committed or aborted ID is not
// re-refused across a reopen, and pretending otherwise is what the seeding
// comment was corrected for. The invariant that actually has to hold is one level
// down and is checkable directly: **no operation ID may carry two `Prepare`
// records.** `apply_recovery` inserts by operation ID, so a second `Prepare`
// under a spent ID would not be caught -- it would silently overwrite the first's
// intent, and a reopen would classify the wrong transaction.
//
// Within one session `prepare`'s `used_operations` check is what enforces it, and
// this test drives that: several real transactions, then a deliberate reuse that
// must be refused, then the log-level assertion. Removing the check in `prepare`
// makes the reuse succeed and the assertion fire, which is the mutation that
// proves this is not vacuous.
#[test]
fn no_operation_id_carries_two_prepare_records() {
    let mut f = Fixture::new(&[(b"base", b"bytes")]);
    f.run(&create_open(b"one"));
    f.run(&create_open(b"two"));
    f.run(&unlink(b"base"));
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"dir"),
        mode: 0o755,
    });

    let prepares: Vec<OperationId> = f
        .log
        .lock()
        .unwrap()
        .records
        .iter()
        .filter(|r| matches!(r.payload, JournalPayload::Prepare { .. }))
        .map(|r| r.operation_id)
        .collect();
    assert!(
        prepares.len() >= 4,
        "the fixture must actually have journaled several transactions"
    );

    // The reuse the invariant exists to stop, attempted through the public
    // sequence rather than asserted about in the abstract.
    let spent = prepares[0];
    let action = f
        .overlay
        .resolve(&f.process, &create_open(b"three"))
        .unwrap();
    assert_eq!(
        f.overlay.prepare(spent, &action).unwrap_err().kind,
        ErrorKind::InvalidState,
        "an ID that already carries a durable Prepare must not be spendable again"
    );

    let unique: BTreeSet<OperationId> = prepares.iter().copied().collect();
    assert_eq!(
        unique.len(),
        prepares.len(),
        "every Prepare in the log must carry a distinct operation ID; a duplicate \
         would be silently overwritten by apply_recovery's insert"
    );
}

// ---------------------------------------------------------------------------
// The capability path from a storage backend's per-run probe to this engine's
// live predicates.
//
// Round-2 scope review (N-S2) named this as the one consequence of the
// `Proxy`-capability fix that changes behaviour on a backend outside the routing
// slice, and observed it had no targeted test -- the `Proxy`'s own unit tests
// cover the adoption, and a green `local` matrix is evidence that nothing broke,
// not evidence of which branch is now taken. This pins the branch.
// ---------------------------------------------------------------------------

/// Where the workspace's provider executables are.
///
/// Locate the profile directory from either Cargo test artifact layout.
fn provider_binaries() -> PathBuf {
    if let Some(explicit) = std::env::var_os("UMBRA_BIN_DIR") {
        return PathBuf::from(explicit);
    }
    let executable = std::env::current_exe().expect("test binary has a path");
    let parent = executable.parent().expect("test binary has a parent");
    // Cargo 1.100 uses <profile>/build/<package>/<hash>/out for tests.
    // Older Cargo versions put them directly under <profile>/deps.
    let path = if parent.ends_with("deps") {
        parent.parent().expect("deps has a profile directory")
    } else if parent.ends_with("out")
        && parent
            .ancestors()
            .nth(3)
            .is_some_and(|p| p.ends_with("build"))
    {
        parent
            .ancestors()
            .nth(4)
            .expect("build has a profile directory")
    } else {
        parent
    };
    path.to_path_buf()
}

/// A `local` run reached through a real `Proxy` turns on this engine's
/// parent-identity branch, and only after its per-run probe has qualified.
///
/// The whole chain, each link asserted rather than assumed:
///
/// 1. `umbra-storage-local`'s **connect-time** answer does not carry
///    `STORAGE_PARENT_IDENTITY_V1`. It cannot: the name's own contract requires
///    qualification "against a live store, never from configuration alone", and
///    before a run is open there is no run to probe.
/// 2. `open_run` runs that probe and puts the verdict in the **binding**.
/// 3. The `Proxy` adopts the binding, so `capabilities()` now carries the name.
///    On master it kept the connect-time answer for the life of the proxy, which
///    made both backends' probe machinery dead code in production.
/// 4. `Overlay::parent_identity_backend()` reads `capabilities()` **live** and
///    follows -- so `identity_at` may now read a materialised shadow parent
///    rather than falling back to the shadow root.
///
/// Through the real provider process and the real IPC, because step 3 is the one
/// that changed and it exists only there: calling `LocalStorage` directly would
/// have passed before this change too.
///
/// **Steps 1-4 are reachable only where the backing filesystem hands a new
/// object its parent directory's group, so they are host-dependent and this
/// says so rather than assuming.** That is BSD semantics -- APFS and HFS+ do
/// it, and `PARENT_IDENTITY_MUST_QUALIFY_HERE` below is what makes it a hard
/// assertion on macOS. Linux does not: absent a setgid parent the kernel gives
/// a child the *process* gid, so `umbra-storage-local`'s probe measures `false`
/// by that rule alone -- `LocalStorage::capabilities` says so where it gates
/// `STORAGE_PARENT_IDENTITY_V1` on the live per-run probe.
/// There the positive half skips with a message. It is a live probe and never a
/// `cfg`, because the capability's contract forbids qualifying "from
/// configuration alone" and a `local` store may sit on a network mount whose
/// server assigns child identity on either OS.
///
/// The **degraded** half below -- a backend advertising nothing leaves the
/// branch off -- is platform-independent and runs unconditionally, before
/// anything that can skip. It is what keeps a passing run meaningful where the
/// positive half cannot execute.
#[test]
fn a_local_run_through_a_proxy_turns_on_the_parent_identity_branch() {
    // First, and on every host: the degraded mode is the no-op both predicates
    // document. This needs no provider and no probe, so it is deliberately
    // ahead of both early returns -- otherwise a Linux run, or a run whose
    // provider binary is not built, would assert nothing at all.
    let silent = Overlay::new(Box::new(SilentCapabilities), Box::new(unbound_journal()));
    assert!(!silent.parent_identity_backend());
    assert!(!silent.ownership_fidelity());

    let executable = provider_binaries().join("umbra-storage-local");
    if !executable.is_file() {
        // `cargo test --workspace --all-targets` builds it; a narrower
        // invocation may not. Skipping is honest; asserting would fail for the
        // wrong reason.
        eprintln!(
            "SKIP: {} is not built (build the workspace binaries, or set UMBRA_BIN_DIR)",
            executable.display()
        );
        return;
    }
    let store = tempfile::tempdir().unwrap();
    let root = BytePath::new(store.path().as_os_str().as_bytes().to_vec()).unwrap();
    let descriptor = umbra_core::provider::ProviderDescriptor {
        id: "local".to_owned(),
        role: "storage".to_owned(),
        protocol_version: umbra_core::provider::PROTOCOL_VERSION,
        executable: BytePath::new(executable.as_os_str().as_bytes().to_vec()).unwrap(),
        capabilities: Default::default(),
        options: umbra_core::provider::encode(&root).unwrap(),
    };
    let mut storage = umbra_storage::provider::Proxy::connect(&descriptor, 5_000)
        .expect("the local storage provider starts");

    // 1. Nothing is qualified before a run exists.
    assert!(
        !storage
            .capabilities()
            .features
            .contains(capabilities::STORAGE_PARENT_IDENTITY_V1),
        "the connect-time answer must not carry a name no probe has qualified"
    );

    // 2 and 3. The probe runs inside `open_run` and its verdict reaches the proxy.
    let run_id = RunId(Uuid::new_v4());
    let binding = storage
        .open_run(&OpenRunRequest {
            run_id,
            intent: OpenRunIntent::CreateNew,
            immutable_base: ImmutableBaseContract {
                identity: "parent-identity-branch".into(),
                fingerprint: vec![7],
            },
            policy: StoragePolicy {
                read_only: false,
                require_strict_remote_persistence: false,
                require_kernel_shadow: false,
                format_version: 1,
            },
        })
        .expect("open a fresh local run");
    let qualified = binding
        .capabilities
        .features
        .contains(capabilities::STORAGE_PARENT_IDENTITY_V1);
    assert!(
        qualified || !PARENT_IDENTITY_MUST_QUALIFY_HERE,
        "this host's local store did not qualify parent identity. On macOS the \
         backing filesystem is expected to hand a new object its parent's group \
         (BSD semantics; APFS and HFS+ both do), so this is a regression in the \
         probe or a store on an unusual filesystem -- not a host difference to \
         skip over: {:?}",
        binding.capabilities.features
    );
    if !qualified {
        // Reached on Linux, and on any host whose store sits where the kernel
        // or server assigns child identity instead. Not a failure and not a
        // silent pass: steps 3 and 4 below have nothing to observe, because the
        // name the proxy would adopt was never earned.
        eprintln!(
            "SKIP: this filesystem does not hand a child its parent's group, so the \
             parent-identity branch cannot be reached here"
        );
        return;
    }
    assert!(
        storage
            .capabilities()
            .features
            .contains(capabilities::STORAGE_PARENT_IDENTITY_V1),
        "the proxy did not adopt the opened run's answer"
    );

    // 4. And this engine follows it, live.
    let overlay = Overlay::new(Box::new(storage), Box::new(unbound_journal()));
    assert!(
        overlay.parent_identity_backend(),
        "the overlay must read the backend's current answer, not a cached one"
    );
}

/// Whether a store on *this* host must qualify parent identity for the positive
/// half above to be a hard assertion rather than a skip.
///
/// A `cfg` decides only whether the branch is **expected to be reachable**; it
/// never decides the capability, which `umbra-storage-local` measures per run
/// against the live store. macOS is `true` because APFS and HFS+ give a new
/// object its parent directory's gid. Linux is `false` because absent a setgid
/// parent the kernel gives it the process gid instead.
const PARENT_IDENTITY_MUST_QUALIFY_HERE: bool = cfg!(target_os = "macos");

/// A journal for an overlay that is never bound: both predicates above read
/// only `self.storage`, so nothing here is ever called.
fn unbound_journal() -> MemoryJournal {
    MemoryJournal {
        log: Arc::new(Mutex::new(Log::default())),
        run: RunId(Uuid::nil()),
        epoch: LeaseEpoch(1),
    }
}

#[test]
fn fix_537_storage_panic_does_not_skip_the_journal_provider() {
    let journal = unbound_journal();
    let log = journal.log.clone();
    let mut overlay = Overlay::new(Box::new(SilentCapabilities), Box::new(journal));
    let ceiling = std::time::Instant::now();
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        overlay.stop_providers(ceiling);
    }));
    assert!(stopped.is_err(), "the storage panic was hidden");
    assert_eq!(log.lock().unwrap().provider_stops, [ceiling]);
}

/// A backend that advertises no features at all, for the degraded-mode half of
/// the case above.
struct SilentCapabilities;
impl Storage for SilentCapabilities {
    fn stop_provider(&mut self, _: std::time::Instant) {
        std::panic::resume_unwind(Box::new("storage stop"));
    }
    fn capabilities(&self) -> StorageCapabilities {
        StorageCapabilities {
            features: Default::default(),
            durability: Durability::None,
            strict_remote_persistence: false,
            fencing: Fencing::ReadOnly,
            kernel_shadow: false,
            complete_emulation: false,
            hard_links: false,
            logical_symlinks: false,
            xattrs: false,
            atomic_replace: false,
            atomic_swap: false,
            max_io_bytes: 0,
            max_directory_entries: 0,
        }
    }
    fn open_run(&mut self, _: &OpenRunRequest) -> Result<RunBinding> {
        unreachable!("this double only answers capabilities")
    }
    fn acquire_writer(&mut self, _: &AcquireWriterRequest) -> Result<WriterLease> {
        unreachable!()
    }
    fn renew_writer(&mut self, _: &WriterLease) -> Result<WriterLease> {
        unreachable!()
    }
    fn release_writer(&mut self, _: &WriterLease) -> Result<()> {
        unreachable!()
    }
    fn execute(&mut self, _: &StorageRequest) -> Result<StorageResponse> {
        unreachable!()
    }
    fn flush(&mut self, _: &FlushRequest) -> Result<DurabilityReceipt> {
        unreachable!()
    }
    fn close_run(&mut self) -> Result<()> {
        unreachable!()
    }
}

// ---------------------------------------------------------------------------
// `FsOp::SetTimes` and `FsOp::Fstat` -- the two operations `touch` needs.
//
// The syscall decode that produces them is `umbra-platform-macos`'s and is
// pinned there. What is pinned here is what the engine does with them once they
// arrive, which is the half a decode test cannot reach.
// ---------------------------------------------------------------------------

/// The times a `touch` asks for reach the shadow object, and reach it through
/// the one storage request that can carry them.
///
/// `resolve` answers `Emulate`, so there is no kernel call behind this operation
/// on any backend: if `prepare` does not issue the `SetMetadata`, the tracee has
/// been told a successful `utimensat` that did nothing. That is the failure this
/// asserts against -- the recorder is the only umask- and
/// filesystem-independent view of it, the same reason the ownership-carry tests
/// read it rather than `st_uid`.
#[test]
fn a_set_times_on_a_base_file_copies_it_up_and_asks_storage_for_the_times() {
    let metadata = Metadata::default();
    let mut f = with_times(&[(b"d/seed.txt", b"seed\n")], &metadata);
    f.run(&FsOp::SetTimes {
        dir: DirRef::Cwd,
        path: bytes(b"d/seed.txt"),
        accessed_nanos: Some(1_111_111_111_222_333_444),
        modified_nanos: Some(1_555_555_555_666_777_888),
        follow: true,
    });
    // The copy-up happened and kept the bytes: a time change must not be a
    // truncation.
    assert_eq!(
        fs::read(f.shadow_root.join("d/seed.txt")).unwrap(),
        b"seed\n"
    );
    let requests = metadata.lock().unwrap().clone();
    let times: Vec<_> = requests
        .iter()
        .filter(|(_, update)| update.modified_nanos.is_some() || update.accessed_nanos.is_some())
        .collect();
    assert_eq!(
        times.len(),
        1,
        "exactly one SetMetadata may carry the times: {requests:?}"
    );
    let (path, update) = times[0];
    assert_eq!(path.as_bytes(), b"d/seed.txt");
    assert_eq!(update.accessed_nanos, Some(1_111_111_111_222_333_444));
    assert_eq!(update.modified_nanos, Some(1_555_555_555_666_777_888));
    // Nothing else is touched. A time change that also rewrote the mode or the
    // owner would be setting things the tracee did not ask about.
    assert_eq!((update.mode, update.uid, update.gid), (None, None, None));
    assert!(!f.overlay.poisoned);
}

/// A one-sided request stays one-sided.
///
/// `UTIME_OMIT` is how a caller spells "leave this one alone", and the decode
/// turns it into `None`. Substituting a value here -- the object's current time,
/// or the clock -- would be changing something the program asked not to change,
/// and `MetadataUpdate` has a `None` precisely so it does not have to be.
#[test]
fn a_one_sided_set_times_leaves_the_other_time_unnamed() {
    let metadata = Metadata::default();
    let mut f = with_times(&[(b"seed.txt", b"seed\n")], &metadata);
    f.run(&FsOp::SetTimes {
        dir: DirRef::Cwd,
        path: bytes(b"seed.txt"),
        accessed_nanos: None,
        modified_nanos: Some(1_555_555_555_666_777_888),
        follow: true,
    });
    let requests = metadata.lock().unwrap().clone();
    let (_, update) = requests
        .iter()
        .find(|(_, update)| update.modified_nanos.is_some())
        .expect("the modification time was requested");
    assert_eq!(update.accessed_nanos, None);
}

/// An absent target is `NotFound`, not a silently created one.
///
/// `touch` creates through `open(O_CREAT)` and only then sets times; a
/// `SetTimes` whose target does not exist is the program asking about something
/// that is not there, and POSIX's answer is `ENOENT`.
#[test]
fn a_set_times_on_an_absent_target_is_not_found() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let e = f
        .overlay
        .resolve(
            &f.process,
            &FsOp::SetTimes {
                dir: DirRef::Cwd,
                path: bytes(b"absent.txt"),
                accessed_nanos: Some(1),
                modified_nanos: Some(2),
                follow: true,
            },
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

/// A base-only *directory* is refused at `resolve`, before any journal record
/// exists.
///
/// The same discipline the `Fchownat` arm keeps and for the same reason:
/// `copy_up` rejects a base-only directory, and `prepare` appends and flushes
/// the intent before `copy_up` runs -- so reaching that failure would leave a
/// durable record of a time change that never happened, with the session
/// poisoned and neither `Commit` nor `Abort` written.
#[test]
fn a_set_times_on_a_base_only_directory_is_refused_before_anything_is_journalled() {
    let mut f = Fixture::new(&[(b"d/seed.txt", b"seed\n")]);
    let before = f.log.lock().unwrap().records.len();
    let e = f
        .overlay
        .resolve(
            &f.process,
            &FsOp::SetTimes {
                dir: DirRef::Cwd,
                path: bytes(b"d"),
                accessed_nanos: Some(1),
                modified_nanos: Some(2),
                follow: true,
            },
        )
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::UnsupportedCapability);
    assert_eq!(
        f.log.lock().unwrap().records.len(),
        before,
        "a refusal at resolve must journal nothing"
    );
    assert!(!f.overlay.poisoned);
}

/// `fstat` answers from the descriptor's logical object, and leaves the bytes to
/// the caller's ABI.
///
/// The two halves are asserted together because either alone would be a wrong
/// answer: `resolve` must report success with **no** memory write of its own --
/// the engine does not know what a `struct stat` looks like -- and it must leave
/// the metadata in `routed_stat` for the caller that does. A resolution that
/// reported success and left `routed_stat` empty would have the caller write
/// nothing into the tracee's buffer and report success anyway.
#[test]
fn an_fstat_on_a_bound_descriptor_answers_from_the_logical_object() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let fd = TracedFd(4096);
    let stat = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"seed.txt".to_vec()).unwrap())
        .unwrap()
        .0;
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object: stat.object_id,
            logical_path: Some(bytes(b"seed.txt")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
            offset: 0,
        },
    );
    let action = f.overlay.resolve(&f.process, &FsOp::Fstat { fd }).unwrap();
    assert_eq!(
        action,
        ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![],
        })
    );
    let answered = f.overlay.routed_stat().unwrap().expect("metadata resolved");
    assert_eq!(answered.kind, ObjectKind::File);
    assert_eq!(answered.len, 5);
    assert_eq!(answered.object_id, stat.object_id);
}

/// A write-only descriptor still answers, and that is deliberate.
///
/// POSIX's `fstat` reports on any open descriptor; only `read` requires the
/// descriptor to have been opened readable. Inheriting `resolve_routed_read`'s
/// access check here would refuse `touch`'s own descriptor, which is opened
/// `O_WRONLY|O_CREAT` -- the exact call this routing exists for.
#[test]
fn an_fstat_answers_on_a_descriptor_that_was_opened_write_only() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let fd = TracedFd(4096);
    let stat = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"seed.txt".to_vec()).unwrap())
        .unwrap()
        .0;
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object: stat.object_id,
            logical_path: Some(bytes(b"seed.txt")),
            directory: false,
            flags: OpenFlags {
                write: true,
                ..OpenFlags::default()
            },
            offset: 0,
        },
    );
    assert!(matches!(
        f.overlay.resolve(&f.process, &FsOp::Fstat { fd }).unwrap(),
        ResolvedAction::Emulate(_)
    ));
    assert!(f.overlay.routed_stat().unwrap().is_some());
}

/// A descriptor umbra never issued is `EBADF` to the tracee, not a dead run.
///
/// The same rule `resolve_routed_read` and `resolve_routed_close` keep, reached
/// through the same `routed_binding`: the number is not umbra's, and the kernel's
/// own answer for a number it does not own is the honest one. It must be a
/// `Deny` rather than an `Err` -- an `fstat` on a stale descriptor is an ordinary
/// program bug and must not stop the run.
#[test]
fn an_fstat_on_a_descriptor_umbra_never_issued_is_denied_rather_than_fatal() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    assert_eq!(
        f.overlay
            .resolve(&f.process, &FsOp::Fstat { fd: TracedFd(4096) })
            .unwrap(),
        ResolvedAction::Deny(Errno(9))
    );
    assert!(f.overlay.routed_stat().unwrap().is_none());
    assert!(!f.overlay.poisoned);
}

/// File type bits do not affect ownership or mapping checks. Special bits stop first.
#[test]
fn routed_fchmod_authority() {
    let mut f = Fixture::build(
        &[(b"file", b"seed")],
        Setup {
            force_owner: Some((u32::MAX, 20)),
            ..Setup::default()
        },
    );
    let op = bind_chmod(&mut f, 0o755);
    let action = f.overlay.resolve(&f.process, &op);
    eprintln!("routed: non-owner fchmod {action:?}");
    if action.is_err() {
        eprintln!("routed: routed_fchmod_authority base failure observed");
    }
    assert_eq!(action.unwrap(), ResolvedAction::Deny(Errno(1)));
    let FsOp::Fchmod { fd, .. } = op else {
        unreachable!()
    };
    let tagged = FsOp::Fchmod { fd, mode: 0o100755 };
    assert_eq!(
        f.overlay.resolve(&f.process, &tagged).unwrap(),
        ResolvedAction::Deny(Errno(1))
    );
    for bits in [0o4000, 0o2000, 0o1000, 0o7000] {
        let op = FsOp::Fchmod {
            fd,
            mode: 0o100755 | bits,
        };
        let err = f.overlay.resolve(&f.process, &op).unwrap_err();
        assert_eq!(err.kind, ErrorKind::UnsupportedCapability);
        assert!(err
            .to_string()
            .contains(&format!("fchmod special bits 0{bits:o}")));
    }
    assert!(f.log.lock().unwrap().records.is_empty());
    assert!(!f.shadow_root.join("file").exists());

    let mut mapped = positioned_fixture();
    let fd = TracedFd(4096);
    mapped.lend(fd);
    for mode in [0o755, 0o100755] {
        let err = mapped
            .overlay
            .resolve(&mapped.process, &FsOp::Fchmod { fd, mode })
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::UnsupportedCapability);
        assert_eq!(err.context, "shadow of shared mapped file");
    }
    assert!(mapped.log.lock().unwrap().records.is_empty());
    assert!(!mapped.shadow_root.join("seed").exists());
    eprintln!("routed: routed_fchmod_authority verified");
}

fn bind_chmod(f: &mut Fixture, mode: u32) -> FsOp {
    let fd = TracedFd(4096);
    let (stat, _) = f.overlay.lookup(&root(b"file").unwrap()).unwrap();
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object: stat.object_id,
            logical_path: Some(bytes(b"file")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 4,
        },
    );
    FsOp::Fchmod { fd, mode }
}

#[test]
fn routed_fchmod_incomplete_prepare() {
    for (request, expected) in [(0o755, 0o755), (0o100600, 0o600)] {
        let mut f = Fixture::new(&[(b"file", b"seed")]);
        f.run(&open(
            b"file",
            OpenFlags {
                write: true,
                ..Default::default()
            },
        ));
        let op = bind_chmod(&mut f, request);
        let action = f.overlay.resolve(&f.process, &op);
        eprintln!("routed: owner fchmod {action:?}");
        if action.is_err() {
            eprintln!("routed: routed_fchmod_incomplete_prepare base failure observed");
        }
        f.overlay
            .prepare(OperationId(Uuid::new_v4()), &action.unwrap())
            .unwrap();
        let pending = inventory(&f.log.lock().unwrap().records);
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            pending[0].intent,
            JournalIntent::Chmod { mode, .. } if mode == expected
        ));
        assert_poisoned_open(
            reopen(|r| {
                r.clean = false;
                r.pending = pending;
            }),
            "interrupted fchmod",
        );
    }
    eprintln!("routed: routed_fchmod_incomplete_prepare verified");
}

/// `routed_stat` describes the resolution that produced it and no other.
///
/// It is cleared at the head of every `resolve` beside `routed_descriptor`, so a
/// later operation cannot pick up an earlier `fstat`'s metadata. Without this a
/// caller reading it after the wrong operation would write a stale `struct stat`
/// into a tracee that asked about something else entirely.
#[test]
fn routed_stat_does_not_survive_into_the_next_resolution() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let fd = TracedFd(4096);
    let stat = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"seed.txt".to_vec()).unwrap())
        .unwrap()
        .0;
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object: stat.object_id,
            logical_path: Some(bytes(b"seed.txt")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
            offset: 0,
        },
    );
    f.overlay.resolve(&f.process, &FsOp::Fstat { fd }).unwrap();
    assert!(f.overlay.routed_stat().unwrap().is_some());
    f.overlay
        .resolve(
            &f.process,
            &FsOp::Stat {
                dir: DirRef::Cwd,
                path: bytes(b"seed.txt"),
                follow: true,
            },
        )
        .unwrap();
    assert!(
        f.overlay.routed_stat().unwrap().is_none(),
        "an unrelated resolution inherited the previous fstat's metadata"
    );
}

/// The `mkdir` homework, pinned rather than reasoned about.
///
/// The design gate carried one uncertainty to the implementer: adding bare
/// `mkdir`(136) to the stub list and the operand table is the whole fix on a
/// *rewrite-backed* registry, but under the userspace registry there is no
/// physical path to rewrite, so the overlay has to **emulate**. (The gate's
/// premise was itself half wrong: the operand row is inert for `Mkdir` on
/// *every* registry, because `path_operands` is read only on a rewrite.) The
/// answer is
/// that `resolve` has always answered `Emulate` for `Mkdir` unconditionally --
/// the `Symlink | Mkdir | Unlink` arm returns `success()`, which is
/// `ResolvedAction::Emulate`, and it is reached before the `routed()` guard that
/// refuses a rewrite has any say. So no overlay addition was needed, and this is
/// the test that says so rather than a comment claiming it.
#[test]
fn mkdir_resolves_to_an_emulated_answer_with_no_rewrite_to_depend_on() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let action = f
        .overlay
        .resolve(
            &f.process,
            &FsOp::Mkdir {
                dir: DirRef::Cwd,
                path: bytes(b"made"),
                mode: 0o777,
            },
        )
        .unwrap();
    assert_eq!(
        action,
        ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![],
        }),
        "a rewrite here would be unserviceable on a backend with no kernel path"
    );
}

/// A backend that cannot set times refuses **to the tracee**, at `resolve`,
/// with nothing journalled.
///
/// Three of the four storage backends refuse a timestamp `SetMetadata`
/// outright, and `LocalStorage` -- the one this fixture is built on -- is one of
/// them. Without the capability gate the refusal would arrive from inside
/// `prepare`, after the `SetTimes` intent had been appended and flushed: a
/// durable record of a change that never happened, a poisoned session and a
/// stopped run, where POSIX has an errno. This is the case that pins the gate,
/// and it reads the journal to pin the *placement* rather than only the answer.
#[test]
fn a_set_times_on_a_backend_without_timestamp_fidelity_denies_without_journalling() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    assert!(
        !f.overlay
            .storage_capabilities()
            .features
            .contains(capabilities::STORAGE_TIMESTAMP_FIDELITY_V1),
        "this fixture is only discriminating while its backend refuses timestamps"
    );
    let before = f.log.lock().unwrap().records.len();
    assert_eq!(
        f.overlay
            .resolve(
                &f.process,
                &FsOp::SetTimes {
                    dir: DirRef::Cwd,
                    path: bytes(b"seed.txt"),
                    accessed_nanos: Some(1),
                    modified_nanos: Some(2),
                    follow: true,
                },
            )
            .unwrap(),
        ResolvedAction::Deny(Errno(45)),
    );
    assert_eq!(
        f.log.lock().unwrap().records.len(),
        before,
        "a denial at resolve must journal nothing"
    );
    assert!(!f.overlay.poisoned);
}

#[test]
fn descriptor_flags_use_only_the_live_descriptor_table() {
    let mut f = Fixture::new(&[(b"seed.txt", b"seed\n")]);
    let fd = TracedFd(4096);
    let object = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"seed.txt".to_vec()).unwrap())
        .unwrap()
        .0
        .object_id;
    let op = FsOp::GetDescriptorFlags { fd };
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(Errno(9))
    );
    for close_on_exec in [false, true] {
        f.process.fds.insert(
            fd,
            FdState {
                filesystem: None,
                object,
                logical_path: None,
                directory: false,
                flags: OpenFlags {
                    close_on_exec,
                    ..Default::default()
                },
                offset: 73,
            },
        );
        assert_eq!(
            f.overlay.resolve(&f.process, &op).unwrap(),
            ResolvedAction::Emulate(EmulatedResult {
                outcome: OperationOutcome::Success {
                    return_value: u64::from(close_on_exec)
                },
                memory_writes: vec![]
            })
        );
        let prepared = f.prepare(&op);
        f.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success {
                    return_value: u64::from(close_on_exec),
                },
            )
            .unwrap();
        f.overlay.commit(prepared.operation_id).unwrap();
        assert!(
            f.log.lock().unwrap().records.is_empty(),
            "GETFD must not journal"
        );
        assert_eq!(f.process.fds[&fd].offset, 73);
    }
    f.process.fds.remove(&fd);
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(Errno(9))
    );
}

#[test]
fn f214_delayed_metadata_reply_keeps_binding_across_copyup() {
    let mut f = Fixture::new(&[(b"dir/seed.txt", b"base bytes")]);
    let path = StoragePath::new(StorageAnchor::Root, b"dir/seed.txt".to_vec()).unwrap();
    let original_object = f.overlay.lookup(&path).unwrap().0.object_id;
    let fd = TracedFd(4096);
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: Some(umbra_core::FilesystemBinding::overlay(
                f.overlay.config().unwrap().context.run_id,
            )),
            object: original_object,
            logical_path: Some(bytes(b"dir/seed.txt")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 0,
        },
    );
    let query = FsOp::FstatFs { fd };
    let token = umbra_core::FilesystemQueryToken {
        request: 1,
        task: f.process.task,
        thread: ThreadId(f.process.task.0),
        image_generation: f.process.exec_generation,
    };
    // The namespace has captured the descriptor response. Hold its
    // delivery while another operation changes the object's backing layer.
    let captured = f
        .overlay
        .filesystem_metadata(&f.process, &query, token.clone())
        .unwrap()
        .unwrap();
    let expected =
        umbra_core::FilesystemBinding::overlay(f.overlay.config().unwrap().context.run_id)
            .metadata()
            .unwrap();
    let (release, paused) = std::sync::mpsc::channel();
    let responder = std::thread::spawn(move || {
        paused
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        captured
    });
    assert!(!f.shadow_root.join("dir/seed.txt").exists());
    f.run(&open(
        b"dir/seed.txt",
        OpenFlags {
            read: true,
            write: true,
            ..Default::default()
        },
    ));
    assert_eq!(
        fs::read(f.shadow_root.join("dir/seed.txt")).unwrap(),
        b"base bytes"
    );
    assert_ne!(
        f.overlay.lookup(&path).unwrap().0.object_id,
        original_object,
        "the test must cross a real backing-object transition"
    );
    fs::write(f.shadow_root.join("dir/seed.txt"), b"updated shadow").unwrap();
    assert_eq!(f.read(b"dir/seed.txt").unwrap(), b"updated shadow");
    assert_eq!(
        fs::read(f.base_root.join("dir/seed.txt")).unwrap(),
        b"base bytes"
    );
    release.send(()).unwrap();
    let delayed = responder.join().unwrap();
    assert_eq!(delayed.token, token);
    assert_eq!(delayed.metadata, expected);
    let next_token = umbra_core::FilesystemQueryToken {
        request: 2,
        ..token
    };
    let current = f
        .overlay
        .filesystem_metadata(&f.process, &query, next_token.clone())
        .unwrap()
        .unwrap();
    assert_eq!(current.token, next_token);
    assert_eq!(current.metadata, expected);
}

#[test]
fn f214_descriptor_binding_survives_namespace_removal() {
    let mut f = Fixture::new(&[(b"dir/seed.txt", b"seed\n")]);
    let binding =
        umbra_core::FilesystemBinding::overlay(f.overlay.config().unwrap().context.run_id);
    let stat = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"dir/seed.txt".to_vec()).unwrap())
        .unwrap()
        .0;
    let fd = TracedFd(4096);
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: Some(binding.clone()),
            object: stat.object_id,
            logical_path: Some(bytes(b"dir/seed.txt")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 7,
        },
    );
    let token = umbra_core::FilesystemQueryToken {
        request: 1,
        task: f.process.task,
        thread: umbra_core::ThreadId(f.process.task.0),
        image_generation: f.process.exec_generation,
    };
    std::fs::remove_file(f.base_root.join("dir/seed.txt")).unwrap();
    std::fs::remove_dir(f.base_root.join("dir")).unwrap();
    let response = f
        .overlay
        .filesystem_metadata(&f.process, &FsOp::FstatFs { fd }, token.clone())
        .unwrap()
        .unwrap();
    assert_eq!(response.metadata, binding.metadata().unwrap());
    assert_eq!(response.token, token);
    assert_eq!(f.process.fds[&fd].offset, 7);
    assert!(!f.base_root.join("dir/seed.txt").exists());
    f.process.fds.get_mut(&fd).unwrap().filesystem = None;
    assert_eq!(
        f.overlay
            .filesystem_metadata(&f.process, &FsOp::FstatFs { fd }, token.clone())
            .unwrap(),
        Err(Errno(45))
    );
    f.process.fds.remove(&fd);
    assert_eq!(
        f.overlay
            .filesystem_metadata(&f.process, &FsOp::FstatFs { fd }, token)
            .unwrap(),
        Err(Errno(9))
    );
}

#[test]
fn f214_retained_binding_survives_external_namespace_rename() {
    let mut f = Fixture::new(&[(b"dir/seed.txt", b"seed\n")]);
    let binding =
        umbra_core::FilesystemBinding::overlay(f.overlay.config().unwrap().context.run_id);
    let stat = f
        .overlay
        .lookup(&StoragePath::new(StorageAnchor::Root, b"dir/seed.txt".to_vec()).unwrap())
        .unwrap()
        .0;
    let fd = TracedFd(4096);
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: Some(binding.clone()),
            object: stat.object_id,
            logical_path: Some(bytes(b"dir/seed.txt")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 7,
        },
    );
    let token = umbra_core::FilesystemQueryToken {
        request: 1,
        task: f.process.task,
        thread: umbra_core::ThreadId(f.process.task.0),
        image_generation: f.process.exec_generation,
    };
    // Mutate the backing namespace directly: this does not claim routed rename support.
    std::fs::rename(f.base_root.join("dir"), f.base_root.join("moved")).unwrap();
    let response = f
        .overlay
        .filesystem_metadata(&f.process, &FsOp::FstatFs { fd }, token.clone())
        .unwrap()
        .unwrap();
    assert_eq!(response.metadata, binding.metadata().unwrap());
    assert_eq!(response.token, token);
    assert_eq!(f.process.fds[&fd].offset, 7);
    assert!(!f.base_root.join("dir/seed.txt").exists());
    assert_eq!(
        fs::read(f.base_root.join("moved/seed.txt")).unwrap(),
        b"seed\n"
    );
}

#[test]
fn f214_resume_identity() {
    fn recreated_descriptor(
        overlay: &mut Overlay,
        process: &ProcessContext,
        token: umbra_core::FilesystemQueryToken,
    ) -> umbra_core::FilesystemMetadata {
        overlay.config.as_mut().unwrap().binding.root.physical_path = None;
        overlay
            .set_routed_request(RoutedRequest {
                descriptor: Some(Ok(TracedFd(4096))),
                ..Default::default()
            })
            .unwrap();
        let action = overlay
            .resolve(
                process,
                &open(
                    b"/",
                    OpenFlags {
                        read: true,
                        directory: true,
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
        let prepared = overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap();
        let (fd, state) = overlay
            .routed_descriptor()
            .unwrap()
            .expect("real routed open captured binding");
        overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success {
                    return_value: fd.0 as u64,
                },
            )
            .unwrap();
        overlay.commit(prepared.operation_id).unwrap();
        let mut recreated = process.clone();
        recreated.fds.insert(fd, state);
        overlay
            .filesystem_metadata(&recreated, &FsOp::FstatFs { fd }, token)
            .unwrap()
            .unwrap()
            .metadata
    }

    let mut f = Fixture::new(&[]);
    let run_id = f.overlay.config().unwrap().context.run_id;
    let token = umbra_core::FilesystemQueryToken {
        request: 1,
        task: f.process.task,
        thread: ThreadId(f.process.task.0),
        image_generation: 0,
    };
    let before = recreated_descriptor(&mut f.overlay, &f.process, token.clone());
    f.overlay
        .finish_run(&FinishRunRequest {
            run_id,
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 1,
        })
        .unwrap();
    let mut storage = LocalStorage::new(f._dirs[1].path()).unwrap();
    let binding = storage
        .open_run(&OpenRunRequest {
            run_id,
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
    let lease = storage
        .acquire_writer(&AcquireWriterRequest {
            run_id,
            writer_id: WriterId("reopened".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .unwrap();
    let mut empty_base = Fixture::new(&[]);
    let base = empty_base.overlay.base.take().unwrap();
    let journal = MemoryJournal {
        log: Arc::new(Mutex::new(Log::default())),
        run: run_id,
        epoch: lease.epoch,
    };
    let mut reopened = Overlay::new(Box::new(storage), Box::new(journal));
    reopened
        .bind(
            SessionConfig {
                context: context(run_id, Some(lease.epoch)),
                recovery: recovery(run_id),
                binding,
                lease,
            },
            base,
        )
        .unwrap();
    let after = recreated_descriptor(&mut reopened, &f.process, token);
    assert_eq!(before, after);
    assert_ne!(
        before.binding,
        umbra_core::FilesystemBinding::overlay(empty_base.overlay.config().unwrap().context.run_id)
    );
    reopened
        .finish_run(&FinishRunRequest {
            run_id,
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 1,
        })
        .unwrap();
}

#[test]
fn f311_real_pending_still_refuses() {
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let operation = chown(b"file", Some(0), Some(0), true);
    let action = f.overlay.resolve(&f.process, &operation).unwrap();
    let prepared = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap();
    let records = f.log.lock().unwrap().records.clone();
    let pending = f.overlay.pending.as_ref().unwrap().id;
    assert_eq!(pending, prepared.operation_id);
    assert_eq!(
        f.overlay.resolve(&f.process, &operation).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    let refusal = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap_err();
    assert_eq!(refusal.kind, ErrorKind::InvalidState);
    assert_eq!(refusal.context, "transaction pending or recovery required");
    assert_eq!(f.overlay.pending.as_ref().unwrap().id, pending);
    assert_eq!(f.log.lock().unwrap().records, records);
    f.overlay
        .observe_result(prepared.operation_id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    f.overlay
        .abort(prepared.operation_id, &AbortReason::KernelRefused(EPERM))
        .unwrap();
}

#[test]
fn f311_recovery_required_still_refuses() {
    let mut f = Fixture::new(&[(b"file", b"base bytes")]);
    let operation = chown(b"file", Some(0), Some(0), true);
    let action = f.overlay.resolve(&f.process, &operation).unwrap();
    let prepared = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap();
    assert!(f
        .overlay
        .abort(prepared.operation_id, &AbortReason::Cancelled)
        .is_err());
    let records = f.log.lock().unwrap().records.clone();
    assert!(f.overlay.poisoned);
    let refusal = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &action)
        .unwrap_err();
    assert_eq!(refusal.kind, ErrorKind::InvalidState);
    assert_eq!(refusal.context, "transaction pending or recovery required");
    assert_eq!(
        f.overlay.resolve(&f.process, &operation).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    assert!(f.overlay.poisoned);
    assert_eq!(f.log.lock().unwrap().records, records);
}

// Collision answers leave the existing object and journal unchanged.
fn assert_collision_denied(op: FsOp) {
    let mut f = Fixture::new(&[(b"existing", b"original")]);
    let before = f.log.lock().unwrap().records.len();
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(Errno(17))
    );
    assert_eq!(f.log.lock().unwrap().records.len(), before);
    assert_eq!(f.read(b"existing").unwrap(), b"original");
    assert!(!f.shadow_root.join("existing").exists());
    // Resolving an unrelated operation remains possible after the denial.
    f.overlay.resolve(&f.process, &stat(b"existing")).unwrap();
}

#[test]
fn collision_exclusive_create_answers_eexist() {
    assert_collision_denied(open(
        b"existing",
        OpenFlags {
            write: true,
            create: true,
            exclusive: true,
            ..Default::default()
        },
    ));
}

#[test]
fn collision_mkdir_answers_eexist() {
    assert_collision_denied(FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"existing"),
        mode: 0o755,
    });
}

#[test]
fn collision_symlink_answers_eexist() {
    assert_collision_denied(symlink(b"existing", b"target"));
}

#[test]
fn collision_root_exclusive_create_answers_eexist() {
    assert_collision_denied(open(
        b".",
        OpenFlags {
            write: true,
            create: true,
            exclusive: true,
            ..Default::default()
        },
    ));
}

#[test]
fn collision_root_mkdir_answers_eexist() {
    assert_collision_denied(FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"."),
        mode: 0o755,
    });
}

#[test]
fn collision_root_symlink_answers_eexist() {
    assert_collision_denied(symlink(b".", b"target"));
}

#[test]
fn collision_root_unlink_remains_denied() {
    let mut f = Fixture::new(&[]);
    assert_eq!(
        f.overlay
            .resolve(&f.process, &unlink(b"."))
            .unwrap_err()
            .kind,
        ErrorKind::Denied
    );
    assert!(f.log.lock().unwrap().records.is_empty());
}

#[test]
fn readlink_binding_consumed_before_idle_failure() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/link"),
    };
    f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
    f.overlay.poisoned = true;
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    f.overlay.poisoned = false;
    assert_eq!(
        f.overlay.resolve(&f.process, &op).unwrap_err().kind,
        ErrorKind::UnsupportedCapability
    );
    f.overlay.set_readlink_buffer(0x2000, 100).unwrap();
    let ResolvedAction::Emulate(result) = f.overlay.resolve(&f.process, &op).unwrap() else {
        panic!("expected emulation after rebinding");
    };
    assert_eq!(result.memory_writes[0].address, 0x2000);
    assert_eq!(result.memory_writes[0].bytes, b"target");
}

#[test]
fn readlink_setter_contract_clears_rejected_binding() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/link"),
    };
    for (address, length) in [(u64::MAX, 2), (0x1000, MAX_IO_BYTES as u32 + 1)] {
        f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
        assert_eq!(
            f.overlay
                .set_readlink_buffer(address, length)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidInput
        );
        assert_eq!(
            f.overlay.resolve(&f.process, &op).unwrap_err().kind,
            ErrorKind::UnsupportedCapability
        );
    }
    // The highest non-wrapping range remains accepted by the typed setter.
    f.overlay.set_readlink_buffer(u64::MAX - 1, 1).unwrap();
    let ResolvedAction::Emulate(result) = f.overlay.resolve(&f.process, &op).unwrap() else {
        panic!("expected emulation");
    };
    assert_eq!(result.memory_writes[0].address, u64::MAX - 1);
    assert_eq!(result.memory_writes[0].bytes, b"t");
}

#[test]
fn readlink_wrapping_range_target_precedence() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    let path = StoragePath::new(StorageAnchor::Root, b"link".to_vec()).unwrap();
    let (stat, shadow) = f.overlay.lookup(&path).unwrap();
    assert!(shadow);
    let target = symlink_target(stat.object_id).unwrap();
    let context = f.overlay.context().unwrap();
    f.overlay.storage.unlink(&context, &target).unwrap();
    // A wrapping range is delivered unbound. The target error must precede the
    // missing-buffer error, as it does for any other unbound request.
    let error = f
        .overlay
        .resolve(
            &f.process,
            &FsOp::ReadLink {
                dir: DirRef::Cwd,
                path: bytes(b"/link"),
            },
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::CorruptJournal);
}

#[test]
fn readlink_valid_wrapping_unbound_sequence() {
    let mut f = Fixture::new(&[(b"dir/file", b"base")]);
    f.run(&symlink(b"link", b"target"));
    let link = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/link"),
    };
    for first_path in [b"/link".as_slice(), b"/absent".as_slice()] {
        f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
        let first = f.overlay.resolve(
            &f.process,
            &FsOp::ReadLink {
                dir: DirRef::Cwd,
                path: bytes(first_path),
            },
        );
        if first_path == b"/link" {
            assert!(matches!(first.unwrap(), ResolvedAction::Emulate(_)));
        } else {
            assert_eq!(first.unwrap_err().kind, ErrorKind::NotFound);
        }
        // The supervisor omits binding for a wrapping-range request.
        for path in [b"/dir/file".as_slice(), b"/dir".as_slice()] {
            assert!(matches!(
                f.overlay
                    .resolve(
                        &f.process,
                        &FsOp::ReadLink {
                            dir: DirRef::Cwd,
                            path: bytes(path),
                        }
                    )
                    .unwrap(),
                ResolvedAction::Deny(Errno(22))
            ));
        }
        assert_eq!(
            f.overlay.resolve(&f.process, &link).unwrap_err().kind,
            ErrorKind::UnsupportedCapability
        );
        f.overlay.set_readlink_buffer(0x2000, 100).unwrap();
        let ResolvedAction::Emulate(result) = f.overlay.resolve(&f.process, &link).unwrap() else {
            panic!("expected rebound target");
        };
        assert_eq!(result.memory_writes[0].address, 0x2000);
        assert_eq!(result.memory_writes[0].bytes, b"target");
    }
}

#[test]
fn readlink_file_answers_einval() {
    let mut f = Fixture::new(&[(b"dir/file", b"base")]);
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/dir/file"),
    };
    f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
    assert!(matches!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(umbra_core::Errno(22))
    ));
}

#[test]
fn readlink_directory_answers_einval() {
    let mut f = Fixture::new(&[(b"dir/file", b"base")]);
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/dir"),
    };
    f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
    assert!(matches!(
        f.overlay.resolve(&f.process, &op).unwrap(),
        ResolvedAction::Deny(umbra_core::Errno(22))
    ));
}

#[test]
fn readlink_shadow_and_base_targets_truncate() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"shadow-link", b"target/value"));
    let mut base = Fixture::new(&[]);
    base.run(&symlink(b"base-link", b"target/value"));
    let config = base.overlay.config().unwrap().clone();
    let (storage, _) = base.overlay.into_backends();
    let mut reader = config.context;
    reader.writer_epoch = None;
    f.overlay.base = Some(Box::new(
        StorageBase::new(storage, config.binding, reader).unwrap(),
    ));
    for path in [b"/shadow-link".as_slice(), b"/base-link".as_slice()] {
        for capacity in [100, 4] {
            f.overlay.set_readlink_buffer(0x1000, capacity).unwrap();
            let op = FsOp::ReadLink {
                dir: DirRef::Cwd,
                path: bytes(path),
            };
            let action = f.overlay.resolve(&f.process, &op).unwrap();
            let ResolvedAction::Emulate(result) = action else {
                panic!("expected emulation")
            };
            let expected = &b"target/value"[..12.min(capacity as usize)];
            assert_eq!(
                result.outcome,
                OperationOutcome::Success {
                    return_value: expected.len() as u64
                }
            );
            assert_eq!(
                result.memory_writes,
                vec![MemoryWrite {
                    address: 0x1000,
                    bytes: expected.to_vec()
                }]
            );
        }
    }
}

#[test]
fn readlink_binding_is_consumed_by_other_operation() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
    let unrelated = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/link"),
    };
    // Unsupported descriptor operation returns before pathname dispatch.
    let _ = f.overlay.resolve(
        &f.process,
        &FsOp::ReadDir {
            fd: TracedFd(999),
            max_bytes: 100,
        },
    );
    assert_eq!(
        f.overlay.resolve(&f.process, &unrelated).unwrap_err().kind,
        ErrorKind::UnsupportedCapability
    );
}

#[test]
fn readlink_zero_capacity_writes_nothing() {
    let mut f = Fixture::new(&[]);
    f.run(&symlink(b"link", b"target"));
    f.overlay.set_readlink_buffer(0, 0).unwrap();
    let action = f
        .overlay
        .resolve(
            &f.process,
            &FsOp::ReadLink {
                dir: DirRef::Cwd,
                path: bytes(b"/link"),
            },
        )
        .unwrap();
    let ResolvedAction::Emulate(result) = action else {
        panic!("expected emulation")
    };
    assert_eq!(
        result.outcome,
        OperationOutcome::Success { return_value: 0 }
    );
    assert!(result.memory_writes.is_empty());
}

#[test]
fn readlink_answers_do_not_enter_journal() {
    let mut f = Fixture::new(&[(b"file", b"base")]);
    f.run(&symlink(b"link", b"file"));
    let before = f.log.lock().unwrap().records.len();
    let nonlink = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/file"),
    };
    assert!(matches!(
        f.overlay.resolve(&f.process, &nonlink).unwrap(),
        ResolvedAction::Deny(Errno(22))
    ));
    assert_eq!(f.log.lock().unwrap().records.len(), before);
    f.overlay.set_readlink_buffer(0x1000, 100).unwrap();
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: bytes(b"/link"),
    };
    let prepared = f.prepare(&op);
    let ResolvedAction::Emulate(result) = prepared.action else {
        panic!("expected emulation")
    };
    f.overlay
        .observe_result(prepared.operation_id, &result.outcome)
        .unwrap();
    f.overlay.commit(prepared.operation_id).unwrap();
    assert_eq!(f.log.lock().unwrap().records.len(), before);
}

/// A base program that the run removed is missing for the run. It is not a changed one.
#[test]
fn a_removed_base_program_is_removed() {
    let mut f = Fixture::new(&[(b"gone", b"original"), (b"kept", b"original")]);
    f.run(&unlink(b"gone"));
    let mut view = |name: &[u8]| f.overlay.base_script(&f.process, &bytes(name)).unwrap();
    assert_eq!(view(b"/gone"), ScriptView::Removed);
    assert_eq!(view(b"/kept"), ScriptView::Base);
    assert_eq!(view(b"/never"), ScriptView::Base);
}

/// An unchanged name that leads to no file is known. A name that the run changed from a
/// file to a folder is not.
#[test]
fn an_unchanged_folder_is_not_a_file() {
    let mut f = Fixture::new(&[(b"lib/file", b"original"), (b"was-file", b"original")]);
    let view =
        |f: &mut Fixture, name: &[u8]| f.overlay.base_script(&f.process, &bytes(name)).unwrap();
    let names: [&[u8]; 4] = [b"/", b"/lib", b"/lib/file/x", b"/lib/.."];
    for name in names {
        assert_eq!(view(&mut f, name), ScriptView::NotAFile, "{name:?}");
    }
    assert_eq!(view(&mut f, b"/lib/file"), ScriptView::Base);
    // The folder also has a file of the run. It is still the folder that the host has.
    fs::create_dir(f.shadow_root.join("lib")).unwrap();
    fs::write(f.shadow_root.join("lib/new"), b"created").unwrap();
    assert_eq!(view(&mut f, b"/lib"), ScriptView::NotAFile);
    fs::create_dir(f.shadow_root.join("was-file")).unwrap();
    assert_eq!(view(&mut f, b"/was-file"), ScriptView::Unverified);
}

#[test]
fn twinsign_base_script() {
    let mut f = Fixture::new(&[(b"base", b"original"), (b"edited", b"original")]);
    let base =
        |f: &mut Fixture, name: &[u8]| f.overlay.base_script(&f.process, &bytes(name)).unwrap();
    println!("twinsign: base, edit, whiteout, replacement, run-only file and link");
    assert_eq!(base(&mut f, b"/base"), ScriptView::Base);
    fs::write(f.shadow_root.join("edited"), b"edit").unwrap();
    assert_eq!(base(&mut f, b"/edited"), ScriptView::ShadowNonScript);
    f.run(&symlink(b"link", b"base"));
    assert_eq!(base(&mut f, b"/link"), ScriptView::ShadowNonScript);
    f.run(&symlink(b"nested", b"link"));
    assert_eq!(base(&mut f, b"/nested"), ScriptView::ShadowNonScript);
    f.run(&symlink(b"dangling", b"absent"));
    assert_eq!(base(&mut f, b"/dangling"), ScriptView::ShadowNonScript);
    f.run(&unlink(b"base"));
    assert_eq!(base(&mut f, b"/base"), ScriptView::Removed);
    assert_eq!(base(&mut f, b"/nested"), ScriptView::ShadowNonScript);
    f.run(&symlink(b"loop", b"loop"));
    assert_eq!(base(&mut f, b"/loop"), ScriptView::ShadowNonScript);
    f.run(&symlink(b"dir", b"/"));
    assert_eq!(base(&mut f, b"/dir"), ScriptView::ShadowNonScript);
    assert_eq!(
        base(&mut f, b"/dir/edited/child"),
        ScriptView::ShadowNonScript
    );
    fs::write(f.shadow_root.join("base"), b"replacement").unwrap();
    assert_eq!(base(&mut f, b"/base"), ScriptView::ShadowNonScript);
    fs::write(f.shadow_root.join("new"), b"created").unwrap();
    assert_eq!(base(&mut f, b"/new"), ScriptView::ShadowNonScript);
    assert_eq!(base(&mut f, b"/absent"), ScriptView::Base);
    fs::write(f.shadow_root.join("script"), b"#!/bin/sh\n").unwrap();
    assert_eq!(base(&mut f, b"/script"), ScriptView::Modified);
    f.run(&symlink(b"script-link", b"script"));
    assert_eq!(base(&mut f, b"/script-link"), ScriptView::Modified);

    assert_eq!(base(&mut f, b"/edited/child"), ScriptView::ShadowNonScript);
    assert_eq!(base(&mut f, b"/"), ScriptView::NotAFile);
    f.process.root = bytes(b"/other");
    assert_eq!(base(&mut f, b"/absent"), ScriptView::Unverified);
}

#[test]
fn twinsign_round3_non_files() {
    let mut f = Fixture::new(&[]);
    fs::create_dir(f.shadow_root.join("build")).unwrap();
    fs::write(f.shadow_root.join("item"), b"#!").unwrap();
    f.run(&symlink(b"dir", b"build"));
    f.run(&symlink(b"link", b"item"));
    let views = ["/build", "/item/child", "/dir", "/link/child"].map(|name| {
        f.overlay
            .base_script(&f.process, &bytes(name.as_bytes()))
            .unwrap()
    });
    assert_eq!(views, [ScriptView::ShadowNonScript; 4]);
}
thread_local! {
 static PACE: std::cell::RefCell<(&'static str,usize,usize)> = const { std::cell::RefCell::new(("",0,0)) };
}
struct PaceEncoder(Arc<Mutex<Vec<DirectoryEntry>>>);
impl DirectoryEncoder for PaceEncoder {
    fn dirent_refill(&self) -> Result<bool> {
        Ok(true)
    }
    fn encode(
        &mut self,
        c: &ProcessContext,
        op: &FsOp,
        entries: &[DirectoryEntry],
    ) -> Result<EncodedDirectory> {
        *self.0.lock().unwrap() = entries.to_vec();
        TestDirectoryEncoder.encode(c, op, entries)
    }
}
fn pace_case(mode: &'static str) -> usize {
    pace_mode(mode, true)
}
fn pace_mode(mode: &'static str, nfs: bool) -> usize {
    PACE.set(("", 0, 0));
    let base_stats = BaseStats::default();
    let mut f = Fixture::build(
        if mode == "view" {
            &[(b"a", b"base"), (b"b", b"base"), (b"gone", b"base")]
        } else {
            &[]
        },
        Setup {
            base_stats: Some(base_stats.clone()),
            creates: Some(Creates::default()),
            ..Setup::default()
        },
    );
    if mode == "view" {
        f.run(&unlink(b"gone"));
    }
    for name in ["a", "b"] {
        if mode == "view" && name == "a" {
            continue;
        }
        fs::create_dir(f.shadow_root.join(name)).unwrap();
    }
    if mode == "link" {
        f.run(&symlink(b"c", b"a"));
    } else {
        fs::write(f.shadow_root.join("c"), b"x").unwrap();
    }
    if mode != "physical" {
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = None;
    }
    if mode == "bulk" {
        fs::write(f.shadow_root.join("d"), b"x").unwrap();
    }
    f.overlay.set_routed_chdir(nfs);
    let object = f.overlay.lookup(&root(b"").unwrap()).unwrap().0.object_id;
    let mut expected = [b"a", b"b", b"c"].map(|n| f.overlay.lookup(&root(n).unwrap()).unwrap().0);
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    f.overlay
        .set_directory_encoder(Box::new(PaceEncoder(seen.clone())))
        .unwrap();
    let op = FsOp::ReadDir {
        fd: TracedFd(3),
        max_bytes: 32,
    };
    base_stats.lock().unwrap().clear();
    PACE.set((mode, 0, 0));
    if mode == "bulk" {
        // Leave the second dot and all children in the committed remainder.
        let first = f.prepare(&op);
        let ResolvedAction::Emulate(dot) = &first.action else {
            panic!()
        };
        assert_eq!(dot.memory_writes[0].bytes, b".");
        f.overlay
            .observe_result(first.operation_id, &dot.outcome)
            .unwrap();
        f.overlay.commit(first.operation_id).unwrap();
        let alias = TracedFd(4);
        let original = TracedFd(3);
        f.overlay
            .duplicate_listing(&f.process, original, alias)
            .unwrap();
        f.process
            .fds
            .insert(alias, f.process.fds[&original].clone());
        f.overlay.directory_encoder = Some(Box::new(BulkEncoder));
        let p = f.prepare(&FsOp::ReadDir {
            fd: alias,
            max_bytes: 4096,
        });
        let ResolvedAction::Emulate(answer) = &p.action else {
            panic!()
        };
        let mut records = answer.memory_writes[0].bytes.as_slice();
        f.overlay
            .observe_result(p.operation_id, &answer.outcome)
            .unwrap();
        f.overlay.commit(p.operation_id).unwrap();
        let mut counts = vec![];
        for name in b"abcd" {
            let fresh = f.overlay.stat(&root(&[*name]).unwrap(), false).unwrap();
            let word = |i: usize| u32::from_le_bytes(records[i..i + 4].try_into().unwrap());
            let dir = fresh.kind == ObjectKind::Directory;
            assert_eq!(word(16), u32::from(!dir));
            assert_eq!(word(36), if dir { 2 } else { 1 });
            assert_eq!(
                records[40..48],
                fresh.object_id.0.as_u128().to_le_bytes()[..8]
            );
            assert_eq!(records[24 + word(24) as usize], *name);
            if !dir {
                counts.push(word(48));
                if *name == b'd' {
                    assert_eq!(word(48) as u64, fresh.link_count);
                } else {
                    assert_ne!(fresh.link_count, 7);
                }
            }
            records = &records[word(0) as usize..];
        }
        assert!(records.is_empty());
        for fd in [original, alias] {
            let eof = f.prepare(&FsOp::ReadDir {
                fd,
                max_bytes: 4096,
            });
            let ResolvedAction::Emulate(end) = &eof.action else {
                panic!()
            };
            assert!(end.memory_writes.is_empty());
            f.complete(eof);
        }
        PACE.set(("", 0, 0));
        println!("routed: listed=7 bulk={} through alias", counts[0]);
        assert_eq!(counts[0], 7, "listed file link count");
        return 0;
    }
    if mode == "link" {
        assert_eq!(expected[2].kind, ObjectKind::LogicalSymlink);
    }
    if mode == "replaced" {
        expected[1] = expected[0].clone();
    }
    if mode == "gone" && !nfs {
        let err = f.overlay.resolve(&f.process, &op).err().unwrap();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert!(seen.lock().unwrap().is_empty());
        return PACE.with(|v| v.borrow().2);
    }
    if mode == "error" {
        let result = f.overlay.resolve(&f.process, &op);
        assert!(result.is_err(), "unexpected success: {mode}");
        let e = result.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(seen.lock().unwrap().is_empty());
        return 0;
    }
    let mut listed = Vec::new();
    let mut stats = 0;
    let mut names = vec![".", "..", "..", "a", "b", "c", ""];
    if mode == "gone" {
        names.insert(6, "z");
    }
    for (i, name) in names.iter().enumerate() {
        let p = f.prepare(&op);
        let ResolvedAction::Emulate(answer) = &p.action else {
            panic!()
        };
        assert_eq!(
            answer
                .memory_writes
                .first()
                .map_or(&[][..], |w| w.bytes.as_slice()),
            name.as_bytes()
        );
        let (_, lists, n) = PACE.with(|v| *v.borrow());
        assert_eq!(
            lists,
            if mode == "single" {
                1
            } else if mode == "view" {
                2
            } else {
                3
            }
        );
        if i == 0 {
            if mode == "view" {
                assert!(!base_stats.lock().unwrap().contains(&root(b"a").unwrap()));
            }
            let entries = seen.lock().unwrap();
            listed = entries[2..].to_vec();
            assert_eq!(entries.len(), names.len() - 2);
            if mode == "gone" {
                assert_eq!(entries[5].stat, expected[0]);
            }
            for (actual, want) in entries[2..].iter().zip(&expected) {
                assert_eq!(actual.stat.kind, want.kind);
                assert_eq!(actual.stat.object_id, want.object_id, "{mode}");
            }
            stats = n;
        }
        if mode == "cursor" {
            println!("routed: call={i} directory stats since first={}", n - stats);
            // The routed walk reuses root validation for the leading slash.
            assert_eq!(n - stats, (if nfs { 2 } else { 3 }) * i);
        } else {
            assert_eq!(stats, n);
        }
        if i == 1 {
            f.overlay
                .abort(p.operation_id, &AbortReason::Cancelled)
                .unwrap();
        } else {
            f.overlay
                .observe_result(p.operation_id, &answer.outcome)
                .unwrap();
            f.overlay.commit(p.operation_id).unwrap();
        }
    }
    PACE.set(("", 0, 0));
    if matches!(mode, "view" | "link" | "multi" | "replaced") {
        for entry in listed {
            let fresh = f
                .overlay
                .stat(&root(entry.name.as_bytes()).unwrap(), false)
                .unwrap();
            if mode == "replaced" && entry.name.as_bytes() == b"b" {
                assert_ne!(fresh.object_id, entry.stat.object_id);
            } else {
                assert_eq!(
                    (entry.stat.kind, entry.stat.object_id),
                    (fresh.kind, fresh.object_id)
                );
            }
        }
    }
    println!("routed: {mode} child directory stats {stats}");
    stats
}
#[test]
fn routed_refill_counts_child_stats() {
    assert_eq!([pace_case("single"), pace_case("multi")], [0, 0]);
}
#[test]
fn routed_refill_answers() {
    // A store directory over a hidden parent must not expose its base children.
    let mut f = Fixture::build(&[(b"dir/base", b"x")], Setup::default());
    fs::create_dir(f.shadow_root.join("dir")).unwrap();
    let path = root(b"dir").unwrap();
    f.overlay.set_whiteout(&path, true).unwrap();
    assert!(f.overlay.merged(&path, true).unwrap().is_empty());
    pace_case("bulk");
    assert_eq!(pace_case("physical"), 2);
    pace_case("single");
    pace_case("multi");
}
#[test]
fn routed_refill_replaced() {
    pace_case("replaced");
}
#[test]
fn routed_refill_removed() {
    pace_case("gone");
}
#[test]
fn routed_refill_repeated_file() {
    pace_case("duplicate");
}
#[test]
fn routed_refill_list_error() {
    pace_case("error");
}

#[test]
fn routed_refill_cursor() {
    pace_case("cursor");
}
#[test]
fn routed_refill_repeated_link() {
    pace_case("link");
}
#[test]
fn routed_refill_view() {
    pace_case("view");
}
#[test]
fn routed_refill_local_interposition() {
    for mode in ["single", "multi", "gone"] {
        assert_eq!(pace_mode(mode, false), 2);
    }
    pace_mode("cursor", false);
}

struct BulkEncoder;
impl DirectoryEncoder for BulkEncoder {
    fn encode(
        &mut self,
        _: &ProcessContext,
        op: &FsOp,
        entries: &[DirectoryEntry],
    ) -> Result<EncodedDirectory> {
        let FsOp::ReadDir { max_bytes, .. } = op else {
            panic!()
        };
        let (bytes, consumed) = umbra_platform::dirents::encode(entries, *max_bytes)?;

        Ok(EncodedDirectory {
            consumed,
            result: EmulatedResult {
                outcome: OperationOutcome::Success {
                    return_value: consumed as u64,
                },
                memory_writes: if bytes.is_empty() {
                    vec![]
                } else {
                    vec![MemoryWrite {
                        address: 4096,
                        bytes,
                    }]
                },
            },
        })
    }
}
thread_local! {static STORE_REQUESTS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};static BASE_REQUESTS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
fn count_base_request() {
    BASE_REQUESTS.with(|n| n.set(n.get() + 1));
}
fn take_requests() -> (usize, usize) {
    (
        STORE_REQUESTS.with(|n| n.replace(0)),
        BASE_REQUESTS.with(|n| n.replace(0)),
    )
}
fn descriptor_fixture(nfs: bool) -> Fixture {
    let mut f = Fixture::build(
        &[(b"a", b"a"), (b"b", b"b")],
        Setup {
            creates: Some(Creates::default()),
            base_stats: Some(BaseStats::default()),
            ..Setup::default()
        },
    );
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.set_routed_chdir(nfs);
    let object = f.overlay.lookup(&root(b"").unwrap()).unwrap().0.object_id;
    f.process.fds.insert(
        TracedFd(3),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/")),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    f
}
#[test]
fn routed_close_after_name_change() {
    let mut failures = 0;
    for (nfs, moved) in [(false, true), (true, false), (true, true)] {
        let mut f = descriptor_fixture(nfs);
        let fd = TracedFd(3);
        let op = FsOp::Close { fd };
        fs::create_dir(f.shadow_root.join("p")).unwrap();
        fs::write(f.shadow_root.join("p/f"), b"x").unwrap();
        f.process.fds.remove(&fd);
        take_requests();
        f.overlay
            .set_routed_request(RoutedRequest {
                descriptor: Some(Ok(fd)),
                ..Default::default()
            })
            .unwrap();
        let p = f.prepare(&open(
            b"p/f",
            OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
        ));
        let (_, st) = f.overlay.routed_descriptor().unwrap().unwrap();
        f.overlay
            .observe_result(
                p.operation_id,
                &OperationOutcome::Success { return_value: 3 },
            )
            .unwrap();
        f.overlay.commit(p.operation_id).unwrap();
        f.process.fds.insert(fd, st);
        let control = take_requests();
        assert!(control.0 > 0);
        if moved {
            fs::rename(f.shadow_root.join("p"), f.shadow_root.join("q")).unwrap();
        }
        take_requests();
        let a = f.overlay.resolve(&f.process, &op).unwrap();
        let success = matches!(&a,ResolvedAction::Emulate(e) if matches!(e.outcome,OperationOutcome::Success{return_value:0}));
        if success {
            let p = f.overlay.prepare(OperationId(Uuid::new_v4()), &a).unwrap();
            f.complete(p);
        }
        let count = take_requests();
        println!(
            "routed: nfs={nfs} moved={moved} open={control:?} close={count:?} success={success}"
        );
        if !nfs {
            assert!(matches!(a,ResolvedAction::Deny(e) if e==Errno::ENOENT));
            assert!(count.0 > 0);
        } else if !success || count != (0, 0) {
            failures += 1;
        }
        f.process.fds.get_mut(&fd).unwrap().logical_path = None;
        for _ in 0..2 {
            assert!(matches!(
                f.overlay.resolve(&f.process, &op).unwrap(),
                ResolvedAction::Deny(Errno(9))
            ));
            f.process.fds.remove(&fd);
        }
    }
    assert_eq!(failures, 0, "routed close repeated name work");
}
#[test]
fn routed_close_cursor() {
    let mut f = descriptor_fixture(true);
    f.overlay
        .set_directory_encoder(Box::new(TestDirectoryEncoder))
        .unwrap();
    let fd = TracedFd(3);
    let op = FsOp::Close { fd };
    fn next_name(f: &mut Fixture) -> Vec<u8> {
        let p = f.prepare(&FsOp::ReadDir {
            fd: TracedFd(3),
            max_bytes: 4096,
        });
        let ResolvedAction::Emulate(e) = &p.action else {
            panic!()
        };
        let name = e.memory_writes.first().map_or(vec![], |m| m.bytes.clone());
        f.overlay
            .observe_result(p.operation_id, &e.outcome)
            .unwrap();
        f.overlay.commit(p.operation_id).unwrap();
        name
    }
    for exhausted in [false, true] {
        assert_eq!(next_name(&mut f), b"a");
        if exhausted {
            assert_eq!(next_name(&mut f), b"b");
            assert!(next_name(&mut f).is_empty());
        }
        let p = f.prepare(&op);
        f.observe_emulated_refusal(Errno(14));
        f.overlay
            .abort(p.operation_id, &AbortReason::KernelRefused(Errno(14)))
            .unwrap();
        assert_eq!(
            next_name(&mut f),
            if exhausted { vec![] } else { b"b".to_vec() }
        );
        let p = f.prepare(&op);
        f.complete(p);
    }
    assert_eq!(next_name(&mut f), b"a");
    let p = f.prepare(&op);
    f.complete(p);
    assert_eq!(next_name(&mut f), b"a");
    println!("routed: partial exhausted abort reuse checked=1");
}

thread_local! { static DESCRIPTOR_WALKS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)}; }
pub(super) fn count_descriptor_walk() {
    DESCRIPTOR_WALKS.with(|n| n.set(n.get() + 1));
}
#[test]
fn routed_guard_work() {
    let mut f = descriptor_fixture(true);
    let fd = TracedFd(4);
    let object = f.overlay.lookup(&root(b"a").unwrap()).unwrap().0.object_id;
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/a")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 0,
        },
    );
    let mut failures = 0;
    for op in [
        FsOp::Read {
            fd,
            length: 1,
            offset: None,
        },
        FsOp::Fstat { fd },
        FsOp::Seek {
            fd,
            delta: 0,
            whence: 2,
        },
    ] {
        for i in 0..2 {
            take_requests();
            DESCRIPTOR_WALKS.with(|n| n.set(0));
            f.overlay
                .set_routed_request(RoutedRequest {
                    read_buffer: Some(Ok(IoBuffer {
                        address: 1024,
                        length: 1,
                    })),
                    ..Default::default()
                })
                .unwrap();
            let a = f.overlay.resolve(&f.process, &op).unwrap();
            assert!(matches!(a, ResolvedAction::Emulate(_)));
            let w = DESCRIPTOR_WALKS.with(|n| n.get());
            println!("routed: {op:?} pass={i} walk={w} all={:?}", take_requests());
            if i == 1 && w != 0 {
                failures += 1;
            }
        }
    }
    assert_eq!(failures, 0, "stable walks");
}
#[test]
fn routed_guard_names() {
    let mut f = descriptor_fixture(true);
    let fd = TracedFd(4);
    let object = f.overlay.lookup(&root(b"a").unwrap()).unwrap().0.object_id;
    f.process.fds.insert(
        fd,
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/a")),
            directory: false,
            flags: OpenFlags {
                read: true,
                ..Default::default()
            },
            offset: 0,
        },
    );
    let create = open(
        b"a",
        OpenFlags {
            write: true,
            create: true,
            ..Default::default()
        },
    );
    let mut failures = 0;
    for (i, change) in [
        None,
        Some(open(
            b"a",
            OpenFlags {
                write: true,
                ..Default::default()
            },
        )),
        Some(rename(b"a", b"z")),
        Some(rename(b"b", b"a")),
        Some(unlink(b"a")),
        Some(create),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(op) = change {
            if matches!(op, FsOp::Rename { .. } | FsOp::Open { .. }) {
                f.overlay
                    .config
                    .as_mut()
                    .unwrap()
                    .binding
                    .root
                    .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
            }
            f.run(&op);
            f.overlay
                .config
                .as_mut()
                .unwrap()
                .binding
                .root
                .physical_path = None;
        }
        let mut answers = vec![];
        let mut walks = vec![];
        for op in [
            FsOp::Fstat { fd },
            FsOp::Read {
                fd,
                length: 1,
                offset: None,
            },
            FsOp::Seek {
                fd,
                delta: 0,
                whence: 2,
            },
        ] {
            DESCRIPTOR_WALKS.with(|n| n.set(0));
            f.overlay
                .set_routed_request(RoutedRequest {
                    read_buffer: Some(Ok(IoBuffer {
                        address: 1024,
                        length: 1,
                    })),
                    ..Default::default()
                })
                .unwrap();
            let a = f.overlay.resolve(&f.process, &op);
            walks.push(DESCRIPTOR_WALKS.with(|n| n.get()));
            let expected = match (&op, i) {
                (_, 2 | 4) => Err(ErrorKind::NotFound),
                (FsOp::Seek { .. }, 0) => Ok(1),
                (FsOp::Seek { .. }, _) => Err(ErrorKind::UnsupportedCapability),
                (FsOp::Read { .. }, 0 | 1 | 3) => Ok(1),
                _ => Ok(0),
            };
            let answer = a
                .map(|action| {
                    let ResolvedAction::Emulate(e) = action else {
                        panic!("unexpected action {action:?}")
                    };
                    let OperationOutcome::Success { return_value } = e.outcome else {
                        panic!("expected success")
                    };
                    if matches!(op, FsOp::Fstat { .. }) {
                        assert_eq!(
                            f.overlay.routed_stat.as_ref().unwrap().len,
                            if i == 5 { 0 } else { 1 }
                        );
                    }
                    if matches!(op, FsOp::Read { .. }) {
                        let expected: &[u8] = match i {
                            3 => b"b",
                            5 => b"",
                            _ => b"a",
                        };
                        assert_eq!(
                            e.memory_writes
                                .first()
                                .map_or(&[][..], |m| m.bytes.as_slice()),
                            expected
                        );
                    }
                    return_value
                })
                .map_err(|e| e.kind);
            assert_eq!(answer, expected, "step {i} {op:?}");
            answers.push(answer);
        }
        println!("routed: step={i} answers={answers:?} walks={walks:?}");
        if walks != [1, 0, 0] {
            failures += 1;
        }
    }
    assert_eq!(failures, 0, "one walk after each change");
}
#[test]
fn routed_guard_target() {
    for nfs in [false, true] {
        let mut f = descriptor_fixture(nfs);
        let fd = TracedFd(4);
        let object = f.overlay.lookup(&root(b"a").unwrap()).unwrap().0.object_id;
        f.process.fds.insert(
            fd,
            FdState {
                filesystem: None,
                object,
                logical_path: Some(bytes(b"/a")),
                directory: false,
                flags: OpenFlags {
                    read: true,
                    ..Default::default()
                },
                offset: 0,
            },
        );
        for &expected in b"ab" {
            if expected == b'b' {
                f.run(&unlink(b"a"));
                f.run(&symlink(b"a", b"b"));
            }
            let mut counts = vec![];
            for _ in 0..2 {
                DESCRIPTOR_WALKS.with(|n| n.set(0));
                f.overlay
                    .set_routed_request(RoutedRequest {
                        read_buffer: Some(Ok(IoBuffer {
                            address: 1024,
                            length: 1,
                        })),
                        ..Default::default()
                    })
                    .unwrap();
                let a = f
                    .overlay
                    .resolve(
                        &f.process,
                        &FsOp::Read {
                            fd,
                            length: 1,
                            offset: None,
                        },
                    )
                    .unwrap();
                let ResolvedAction::Emulate(e) = a else {
                    panic!()
                };
                let got = &e.memory_writes[0].bytes;
                counts.push(DESCRIPTOR_WALKS.with(|n| n.get()));
                println!("routed: guard={nfs} expected={expected} got={got:?} counts={counts:?}");
                assert_eq!(got, &vec![expected]);
            }
            assert_eq!(counts, [1, usize::from(!nfs)]);
        }
    }
}

#[test]
fn routed_refill_changes() {
    for change in [
        "create", "remove", "rename", "link", "copy", "set", "clear", "abort",
    ] {
        let mut f = descriptor_fixture(true);
        let seen = Arc::new(Mutex::new(Vec::new()));
        f.overlay
            .set_directory_encoder(Box::new(PaceEncoder(seen.clone())))
            .unwrap();
        let path = root(b"a").unwrap();
        if change == "clear" {
            f.overlay.set_whiteout(&path, true).unwrap();
        }
        let page = |f: &mut Fixture| {
            DESCRIPTOR_WALKS.with(|n| n.set(0));
            let p = f.prepare(&FsOp::ReadDir {
                fd: TracedFd(3),
                max_bytes: 32,
            });
            assert_eq!(DESCRIPTOR_WALKS.with(|n| n.get()), 1);
            let ResolvedAction::Emulate(e) = &p.action else {
                panic!()
            };
            f.overlay
                .observe_result(p.operation_id, &e.outcome)
                .unwrap();
            f.overlay.commit(p.operation_id).unwrap();
            seen.lock()
                .unwrap()
                .iter()
                .map(|e| e.name.as_bytes().to_vec())
                .collect::<Vec<_>>()
        };
        let before = page(&mut f);
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
        let writable = |name: &[u8], create| {
            open(
                name,
                OpenFlags {
                    write: true,
                    create,
                    ..Default::default()
                },
            )
        };
        match change {
            "create" => f.run(&writable(b"c", true)),
            "remove" => f.run(&unlink(b"a")),
            "rename" => f.run(&rename(b"a", b"c")),
            "link" => f.run(&symlink(b"c", b"b")),
            "copy" => f.run(&writable(b"a", false)),
            "abort" => {
                let p = f.prepare(&writable(b"a", false));
                f.overlay
                    .observe_result(p.operation_id, &OperationOutcome::Failure(Errno(28)))
                    .unwrap();
                f.overlay
                    .abort(p.operation_id, &AbortReason::KernelRefused(Errno(28)))
                    .unwrap();
            }
            _ => f.overlay.set_whiteout(&path, change == "set").unwrap(),
        }
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = None;
        let after = page(&mut f);
        assert_eq!(after, before[1..]);
        let close = f.prepare(&FsOp::Close { fd: TracedFd(3) });
        f.complete(close);
        let fresh = page(&mut f);
        let names = fresh
            .iter()
            .map(|n| String::from_utf8_lossy(n))
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "routed: {change} walks=1 remaining={} fresh={names}",
            after.len()
        );
        assert_eq!(
            names,
            match change {
                "create" | "link" => ".,..,a,b,c",
                "remove" | "set" => ".,..,b",
                "rename" => ".,..,b,c",
                _ => ".,..,a,b",
            }
        );
    }
}
#[test]
fn routed_walk_work() {
    let mut f = Fixture::build(
        &[(b"a/b/c/d/f", b"x")],
        Setup {
            creates: Some(Creates::default()),
            base_stats: Some(BaseStats::default()),
            ..Setup::default()
        },
    );
    fs::create_dir_all(f.shadow_root.join("s/b/c/d/e")).unwrap();
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.set_routed_chdir(true);
    let mut counts = vec![];
    for name in [b"/a/b/c/d/f", b"/s/b/c/d/e", b"/a/b/c/d/f", b"/s/b/c/d/e"] {
        take_requests();
        let p = f
            .overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(name), false)
            .unwrap();
        counts.push(take_requests());
        assert_eq!(p, root(&name[1..]).unwrap());
    }
    println!("routed: depth five walk {counts:?}");
    assert_eq!(counts, [(11, 9), (6, 0), (11, 9), (6, 0)]);
}
#[test]
fn routed_walk_answers() {
    fn route(f: &mut Fixture) {
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = None;
        f.overlay.set_routed_chdir(true);
    }
    fn answer(f: &mut Fixture, name: &str) -> Result<(StoragePath, ObjectKind, bool)> {
        let p = f
            .overlay
            .resolve_path(&f.process, DirRef::Cwd, &bytes(name.as_bytes()), false)?;
        let (s, shadow) = f.overlay.lookup(&p)?;
        Ok((p, s.kind, shadow))
    }
    for depth in 1..=7 {
        let parent = "p/".repeat(depth - 1);
        let at = format!("{parent}link");
        let full = format!("/{at}");
        for (target, suffix, want) in [
            ("/dest", "/file", "dest/file"),
            ("/dest/file", "", "dest/file"),
            ("/missing", "", "missing"),
            (&*full, "", "loop"),
        ] {
            let mut f = Fixture::new(&[(b"dest/file", b"v")]);
            f.run(&symlink(at.as_bytes(), target.as_bytes()));
            route(&mut f);
            let result = answer(&mut f, &format!("{full}{suffix}"));
            match want {
                "missing" => assert_eq!(result.unwrap_err().kind, ErrorKind::NotFound),
                "loop" => assert_eq!(result.unwrap_err().kind, ErrorKind::SymlinkLoop),
                _ => assert_eq!(
                    result.unwrap(),
                    (root(want.as_bytes()).unwrap(), ObjectKind::File, false)
                ),
            }
        }
        let mut f = Fixture::new(&[(b"p/p/p/p/p/p/p", b"x")]);
        route(&mut f);
        let prefix = root(format!("{parent}p").as_bytes()).unwrap();
        f.overlay.set_whiteout(&prefix, true).unwrap();
        assert_eq!(
            f.overlay
                .resolve(&f.process, &stat(b"/p/p/p/p/p/p/p"))
                .unwrap(),
            ResolvedAction::Deny(Errno::ENOENT)
        );
        f.overlay.set_whiteout(&prefix, false).unwrap();
        assert!(!answer(&mut f, "/p/p/p/p/p/p/p").unwrap().2);
    }
    let mut f = Fixture::new(&[(b"mixed/dir/file", b"v")]);
    for name in [b"mixed/new".as_slice(), b"store/dir/new"] {
        f.run(&open(
            name,
            OpenFlags {
                create: true,
                write: true,
                ..Default::default()
            },
        ));
    }
    route(&mut f);
    assert_eq!(
        answer(&mut f, "/missing/child").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(answer(&mut f, "/store/dir/new").unwrap().2);
    f.process.cwd = bytes(b"/mixed/dir");
    assert_eq!(
        answer(&mut f, "./../dir/file").unwrap(),
        (root(b"mixed/dir/file").unwrap(), ObjectKind::File, false)
    );
    assert!(answer(&mut f, "../new").unwrap().2);
    assert_eq!(answer(&mut f, ".").unwrap().1, ObjectKind::Directory);
    println!("routed: link and hidden depths 1..7, missing, store, mixed, relative and cwd passed");
}

#[test]
fn routed_walk_anchors() {
    let mut f = Fixture::new(&[(b"mixed/dir/file", b"x")]);
    f.run(&symlink(b"mixed/alias", b"../mixed/dir"));
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.set_routed_chdir(true);
    f.overlay
        .set_routed_request(RoutedRequest::default())
        .unwrap();
    let change = f.prepare(&FsOp::Chdir {
        dir: DirRef::Cwd,
        path: bytes(b"/mixed/dir"),
    });
    f.complete(change);
    f.process.cwd = bytes(b"/mixed/dir");
    assert!(f.overlay.working_directories.contains_key(&f.process.task));
    let object = f
        .overlay
        .lookup(&root(b"mixed/dir").unwrap())
        .unwrap()
        .0
        .object_id;
    f.process.fds.insert(
        TracedFd(8),
        FdState {
            filesystem: None,
            object,
            logical_path: Some(f.process.cwd.clone()),
            directory: true,
            flags: OpenFlags::default(),
            offset: 0,
        },
    );
    for dir in [DirRef::Cwd, DirRef::Fd(TracedFd(8))] {
        assert_eq!(
            f.overlay
                .resolve_path(&f.process, dir, &bytes(b"../alias/file"), false)
                .unwrap(),
            root(b"mixed/dir/file").unwrap()
        );
        assert_eq!(
            f.overlay
                .resolve_path(&f.process, dir, &bytes(b"file/next"), false)
                .unwrap_err()
                .kind,
            ErrorKind::InvalidPath
        );
    }
    f.overlay
        .set_whiteout(&root(b"mixed/dir").unwrap(), true)
        .unwrap();
    assert_eq!(
        f.overlay
            .resolve(&f.process, &stat(b"/mixed/dir/file"))
            .unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    println!("routed: pinned cwd, fd, relative link, non-directory, mixed marker passed");
}

#[test]
fn routed_walk_base_links() {
    let mut base = Fixture::new(&[]);
    base.run(&open(
        b"dest/file",
        OpenFlags {
            create: true,
            write: true,
            ..Default::default()
        },
    ));
    for depth in 1..=7 {
        let parent = "p/".repeat(depth - 1);
        for (leaf, target) in [
            ("dir", "/dest"),
            ("file", "/dest/file"),
            ("dangling", "/missing"),
            ("loop", "loop"),
        ] {
            base.run(&symlink(
                format!("{parent}{leaf}").as_bytes(),
                target.as_bytes(),
            ));
        }
    }
    base.run(&symlink(b"dest/again", b"file"));
    let config = base.overlay.config().unwrap().clone();
    let (storage, _) = base.overlay.into_backends();
    let mut reader = config.context;
    reader.writer_epoch = None;
    let mut f = Fixture::build(
        &[],
        Setup {
            creates: Some(Creates::default()),
            ..Setup::default()
        },
    );
    f.overlay.base = Some(Box::new(
        StorageBase::new(storage, config.binding, reader).unwrap(),
    ));
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.set_routed_chdir(true);
    for depth in 1..=7 {
        let parent = "p/".repeat(depth - 1);
        for leaf in ["dir/file", "file", "dangling", "loop"] {
            let name = bytes(format!("/{parent}{leaf}").as_bytes());
            let got = f
                .overlay
                .resolve_path(&f.process, DirRef::Cwd, &name, false)
                .and_then(|p| f.overlay.lookup(&p).map(|(s, b)| (p, s.kind, b)));
            match leaf {
                "dangling" => assert_eq!(got.unwrap_err().kind, ErrorKind::NotFound),
                "loop" => assert_eq!(got.unwrap_err().kind, ErrorKind::SymlinkLoop),
                _ => assert_eq!(
                    got.unwrap(),
                    (root(b"dest/file").unwrap(), ObjectKind::File, false)
                ),
            }
        }
    }
    take_requests();
    let got = f
        .overlay
        .resolve_path(&f.process, DirRef::Cwd, &bytes(b"/dest/again"), false)
        .unwrap();
    assert_eq!(got, root(b"dest/file").unwrap());
    let n = take_requests().0;
    println!("routed: base links depths 1..7; relative target restart requests {n}");
    assert_eq!(n, 8);
}

thread_local! {
static COPY_WRITES: std::cell::RefCell<Vec<(u64,usize)>>=const{std::cell::RefCell::new(Vec::new())};
static COPY_FLUSHES:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};
static WIRE:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
#[test]
fn routed_copy_frame_bytes() {
    let data: Vec<_> = (0..16).flat_map(|i| vec![16 + i; 1048576]).collect();
    let mut f = Fixture::with_bad_receipt(&[(b"large", &data)], Some(10));
    WIRE.with(|n| n.set(0));
    f.run(&open(
        b"large",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    ));
    assert_eq!(fs::read(f.shadow_root.join("large")).unwrap(), data);
    let n = WIRE.with(|n| n.get());
    println!("routed: frame bytes {n}");
    assert!(n >= data.len() && n < 4 * data.len(), "{n} frame bytes");
}
#[test]
fn routed_copy_answers() {
    let data = vec![42; MAX_IO_BYTES + 31];
    // Zero progress, short write, no space, second write, stat, then journal failures.
    for (mode, len, records) in [
        (11, Some(0), 1),
        (12, Some(data.len()), 3),
        (13, Some(0), 1),
        (14, Some(MAX_IO_BYTES), 1),
        (15, None, 0),
        (16, None, 0),
        (17, None, 1),
        (18, Some(data.len()), 2),
        (19, Some(data.len()), 3),
    ] {
        let mut f = Fixture::with_bad_receipt(&[(b"large", &data)], Some(mode));
        COPY_WRITES.with(|w| w.borrow_mut().clear());
        COPY_FLUSHES.with(|n| n.set(0));
        let answer = (|| -> Result<()> {
            let action = f.overlay.resolve(
                &f.process,
                &open(
                    b"large",
                    OpenFlags {
                        write: true,
                        ..Default::default()
                    },
                ),
            )?;
            {
                let mut l = f.log.lock().unwrap();
                l.fail_prepare = mode == 16;
                l.fail_flush = mode == 17;
            }
            let id = OperationId(Uuid::new_v4());
            f.overlay.prepare(id, &action)?;
            f.overlay
                .observe_result(id, &OperationOutcome::Success { return_value: 0 })?;
            {
                let mut l = f.log.lock().unwrap();
                l.fail_commit = mode == 18;
                l.fail_flush = mode == 19;
            }
            f.overlay.commit(id)?;
            Ok(())
        })();
        let shadow = fs::read(f.shadow_root.join("large")).ok();
        let log = f.log.lock().unwrap();
        println!(
            "routed: mode {mode} answer {:?} bytes {:?} records {}",
            answer.as_ref().map_err(|e| &e.kind),
            shadow.as_ref().map(Vec::len),
            log.records.len()
        );
        assert_eq!(fs::read(f.base_root.join("large")).unwrap(), data);
        assert_eq!(shadow.as_deref(), len.map(|n| &data[..n]));
        let first = (0, MAX_IO_BYTES);
        let last = (MAX_IO_BYTES as u64, 31);
        let expected = match mode {
            11 | 13 => vec![first],
            12 => vec![first, (1024, MAX_IO_BYTES - 1024), last],
            14 | 18 | 19 => vec![first, last],
            _ => vec![],
        };
        COPY_WRITES.with(|w| assert_eq!(*w.borrow(), expected));
        assert_eq!(COPY_FLUSHES.with(|n| n.get()), usize::from(records >= 2));
        assert_eq!(log.records.len(), records);
        for (i, r) in log.records.iter().enumerate() {
            assert!(matches!(
                (i, &r.payload),
                (0, JournalPayload::Prepare { .. })
                    | (1, JournalPayload::ObservedResult { .. })
                    | (2, JournalPayload::Commit)
            ));
        }
        if mode == 12 {
            answer.unwrap();
            assert_eq!(shadow.unwrap(), data)
        } else {
            assert_eq!(answer.unwrap_err().kind, ErrorKind::Io);
        }
    }
}

#[test]
fn routed_base_read_work() {
    const FD: TracedFd = TracedFd(4);
    fn fixture() -> Fixture {
        let mut f = descriptor_fixture(true);
        fs::write(f.base_root.join("a"), b"abcdefghij").unwrap();
        let object = f.overlay.lookup(&root(b"a").unwrap()).unwrap().0.object_id;
        f.process.fds.insert(
            FD,
            FdState {
                filesystem: None,
                object,
                logical_path: Some(bytes(b"/a")),
                directory: false,
                flags: OpenFlags {
                    read: true,
                    ..Default::default()
                },
                offset: 0,
            },
        );
        f
    }
    fn finish(f: &mut Fixture, p: PreparedAction) {
        let ResolvedAction::Emulate(answer) = p.action else {
            panic!("expected emulation")
        };
        f.overlay
            .observe_result(p.operation_id, &answer.outcome)
            .unwrap();
        f.overlay.commit(p.operation_id).unwrap();
    }
    fn read(f: &mut Fixture, fd: TracedFd, offset: Option<u64>, expected: &[u8]) -> usize {
        read_len(f, fd, offset, 3, expected)
    }
    fn read_len(
        f: &mut Fixture,
        fd: TracedFd,
        offset: Option<u64>,
        length: u32,
        expected: &[u8],
    ) -> usize {
        f.overlay
            .set_routed_request(RoutedRequest {
                read_buffer: (length != 0).then_some(Ok(IoBuffer {
                    address: 1024,
                    length,
                })),
                ..Default::default()
            })
            .unwrap();
        take_requests();
        let p = f.prepare(&FsOp::Read {
            fd,
            length: length.into(),
            offset,
        });
        let ResolvedAction::Emulate(answer) = &p.action else {
            panic!("read denied")
        };
        assert_eq!(
            answer.outcome,
            OperationOutcome::Success {
                return_value: expected.len() as u64
            }
        );
        assert_eq!(
            answer
                .memory_writes
                .iter()
                .flat_map(|w| w.bytes.iter().copied())
                .collect::<Vec<_>>(),
            expected
        );
        finish(f, p);
        if offset.is_none() {
            f.process.fds.get_mut(&fd).unwrap().offset += expected.len() as u64;
        }
        take_requests().0
    }
    let mut failures = vec![];
    for (event, length) in [("empty file", 3), ("zero length", 0)] {
        let mut f = fixture();
        let expected = if length == 0 {
            &b"abc"[..]
        } else {
            fs::write(f.base_root.join("a"), b"").unwrap();
            &b""[..]
        };
        let cold = read_len(&mut f, FD, None, length, b"");
        let second = read(&mut f, FD, None, expected);
        println!("routed: {event} cold={cold} second={second}");
        // After setup, the full lookup checks the copy and the hiding marker.
        if cold == 0 || second != 2 {
            failures.push(event);
        }
    }
    for event in [
        "end",
        "seek",
        "pread",
        "second",
        "other process",
        "other resolution",
        "alias",
        "exec",
        "exit",
        "generation",
        "offset",
        "bad buffer",
        "invalid",
        "close",
        "name",
        "object",
        "pending",
        "write",
        "pending change",
        "root",
        "uncommitted",
        "copy",
        "truncate",
        "metadata",
        "remove",
        "rename",
        "abort copy",
        "wrap",
        "disabled",
    ] {
        let mut f = fixture();
        if event == "disabled" {
            f.overlay.set_routed_chdir(false);
        }
        let writer = TracedFd(5);
        if matches!(event, "write" | "pending change") {
            f.overlay
                .set_routed_request(RoutedRequest {
                    descriptor: Some(Ok(writer)),
                    ..Default::default()
                })
                .unwrap();
            let p = f.prepare(&write_open(b"/b"));
            let (_, state) = f.overlay.routed_descriptor().unwrap().unwrap();
            finish(&mut f, p);
            f.process.fds.insert(writer, state);
        }
        let cold = read(&mut f, FD, None, b"abc");
        assert!(cold > 0);
        let warm = read(&mut f, FD, None, b"def");
        println!("routed: {event} cold={cold} warm={warm}");
        if event == "disabled" {
            assert!(warm > 0);
            continue;
        }
        if warm != 0 {
            failures.push(event);
        }
        let mut next = &b"ghi"[..];
        match event {
            "write" | "pending change" => {
                f.overlay
                    .set_routed_request(RoutedRequest {
                        write_bytes: Some(Ok(vec![b'X'])),
                        ..Default::default()
                    })
                    .unwrap();
                let p = f.prepare(&FsOp::Write {
                    fd: writer,
                    length: 1,
                    offset: None,
                });
                if event == "pending change" {
                    let err = f
                        .overlay
                        .resolve(
                            &f.process,
                            &FsOp::Read {
                                fd: FD,
                                length: 3,
                                offset: None,
                            },
                        )
                        .unwrap_err();
                    assert_eq!(err.kind, ErrorKind::InvalidState);
                    assert!(err.context.contains("transaction pending"));
                }
                finish(&mut f, p);
                assert_eq!(f.read(b"b").unwrap(), b"X");
            }
            "root" => f.process.root = bytes(b"//"),
            "uncommitted" => {
                f.overlay
                    .set_routed_request(RoutedRequest {
                        read_buffer: Some(Ok(IoBuffer {
                            address: 1024,
                            length: 3,
                        })),
                        ..Default::default()
                    })
                    .unwrap();
                let action = f
                    .overlay
                    .resolve(
                        &f.process,
                        &FsOp::Read {
                            fd: FD,
                            length: 3,
                            offset: None,
                        },
                    )
                    .unwrap();
                assert!(matches!(action, ResolvedAction::Emulate(_)));
            }
            "end" => {
                fs::write(f.base_root.join("a"), b"abcdefGHIj").unwrap();
                for expected in [b"GHI".as_slice(), b"j", b""] {
                    if read(&mut f, FD, None, expected) != 0 {
                        failures.push(event);
                    }
                }
                assert_eq!(f.process.fds[&FD].offset, 10);
                continue;
            }
            "pread" => {
                assert!(read(&mut f, FD, Some(0), b"abc") > 0);
            }
            "second" => {
                let fd = TracedFd(5);
                f.process.fds.insert(fd, f.process.fds[&FD].clone());
                assert!(read(&mut f, fd, None, b"ghi") > 0);
            }
            "alias" => f.overlay.descriptor_alias_changed(),
            "other resolution" => {
                let mut other = f.process.clone();
                other.task.0.native_id += 1;
                let denied = f
                    .overlay
                    .resolve(
                        &other,
                        &FsOp::Read {
                            fd: TracedFd(99),
                            length: 1,
                            offset: None,
                        },
                    )
                    .unwrap();
                assert_eq!(denied, ResolvedAction::Deny(Errno(9)));
            }
            "other process" => {
                f.process.task.0.native_id += 1;
            }
            "exec" => {
                f.process.exec_generation += 1;
                f.overlay.inherit_listings(f.process.task, 0, &f.process);
            }
            "exit" => f.overlay.release_routed_directory(f.process.task),
            "generation" => f.overlay.name_generation += 1,
            "offset" => {
                f.process.fds.get_mut(&FD).unwrap().offset = 2;
                next = b"cde";
            }
            "name" => f.process.fds.get_mut(&FD).unwrap().logical_path = Some(bytes(b"//a")),
            "object" => {
                f.process.fds.get_mut(&FD).unwrap().object =
                    f.overlay.lookup(&root(b"b").unwrap()).unwrap().0.object_id
            }
            "bad buffer" | "invalid" => {
                let fd = if event == "invalid" { TracedFd(99) } else { FD };
                f.overlay
                    .set_routed_request(RoutedRequest {
                        read_buffer: Some(Err(Errno(14))),
                        ..Default::default()
                    })
                    .unwrap();
                assert_eq!(
                    f.overlay
                        .resolve(
                            &f.process,
                            &FsOp::Read {
                                fd,
                                length: 3,
                                offset: None
                            }
                        )
                        .unwrap(),
                    ResolvedAction::Deny(Errno(if fd == FD { 14 } else { 9 }))
                );
            }
            "seek" | "close" | "pending" => {
                let op = if event == "close" {
                    FsOp::Close { fd: FD }
                } else {
                    FsOp::Seek {
                        fd: FD,
                        delta: 6,
                        whence: 0,
                    }
                };
                f.overlay
                    .set_routed_request(RoutedRequest::default())
                    .unwrap();
                let p = f.prepare(&op);
                if event == "pending" {
                    assert_eq!(
                        f.overlay.resolve(&f.process, &stat(b"a")).unwrap_err().kind,
                        ErrorKind::InvalidState
                    );
                }
                finish(&mut f, p);
                if event == "close" {
                    f.process.fds.remove(&FD);
                    f.overlay
                        .set_routed_request(RoutedRequest {
                            descriptor: Some(Ok(FD)),
                            ..Default::default()
                        })
                        .unwrap();
                    let p = f.prepare(&open(
                        b"/a",
                        OpenFlags {
                            read: true,
                            ..Default::default()
                        },
                    ));
                    let (_, state) = f.overlay.routed_descriptor().unwrap().unwrap();
                    finish(&mut f, p);
                    f.process.fds.insert(FD, state);
                    next = b"abc";
                }
            }
            _ => {
                if event == "wrap" {
                    f.overlay.name_generation = u64::MAX;
                }
                let op = match event {
                    "remove" => unlink(b"b"),
                    "rename" => rename(b"b", b"z"),
                    "metadata" => FsOp::Fchmod {
                        fd: FD,
                        mode: 0o600,
                    },
                    _ => open(
                        if event == "copy" { b"a" } else { b"b" },
                        OpenFlags {
                            write: true,
                            truncate: event == "truncate",
                            ..Default::default()
                        },
                    ),
                };
                f.overlay
                    .config
                    .as_mut()
                    .unwrap()
                    .binding
                    .root
                    .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
                if event == "abort copy" {
                    let p = f.prepare(&op);
                    f.overlay
                        .observe_result(p.operation_id, &OperationOutcome::Failure(EACCES))
                        .unwrap();
                    f.overlay
                        .abort(p.operation_id, &AbortReason::KernelRefused(EACCES))
                        .unwrap();
                } else {
                    f.run(&op);
                }
                f.overlay
                    .config
                    .as_mut()
                    .unwrap()
                    .binding
                    .root
                    .physical_path = None;
                if event == "wrap" {
                    assert_eq!(f.overlay.name_generation, 0);
                }
                if event == "copy" {
                    fs::write(f.shadow_root.join("a"), b"abcdefXYZ").unwrap();
                    next = b"XYZ";
                }
            }
        }
        let after = read(&mut f, FD, None, next);
        println!("routed: {event} after={after}");
        assert!(after > 0, "{event}");
    }
    assert!(failures.is_empty(), "unexpected store work: {failures:?}");
}

thread_local! {static PREFIX_STATS:std::cell::RefCell<Option<Vec<StoragePath>>>=const{std::cell::RefCell::new(None)};}

fn prefix_request(f: &mut Fixture) {
    f.overlay
        .set_routed_request(RoutedRequest {
            descriptor: Some(Ok(TracedFd(8))),
            ..Default::default()
        })
        .unwrap();
}
fn prefix_work(f: &mut Fixture, op: &FsOp) -> (ResolvedAction, Vec<StoragePath>, usize) {
    prefix_request(f);
    PREFIX_STATS.replace(Some(vec![]));
    take_requests();
    let action = f.overlay.resolve(&f.process, op).unwrap();
    if let ResolvedAction::Emulate(answer) = &action {
        let id = OperationId(Uuid::new_v4());
        f.overlay.prepare(id, &action).unwrap();
        f.overlay.observe_result(id, &answer.outcome).unwrap();
        f.overlay.commit(id).unwrap();
    }
    let stats = PREFIX_STATS.take().unwrap();
    (action, stats, take_requests().1)
}
fn prefix_open(path: &[u8]) -> FsOp {
    open(
        path,
        OpenFlags {
            read: true,
            ..Default::default()
        },
    )
}
fn prefix_repeat(f: &mut Fixture, op: &FsOp) -> usize {
    let (a, cold, base) = prefix_work(f, op);
    let (b, warm, fresh) = prefix_work(f, op);
    assert!(matches!(a, ResolvedAction::Emulate(_)) && matches!(b, ResolvedAction::Emulate(_)));
    assert!(base > 0 && fresh > 0);
    let components =
        |stats: &[StoragePath]| stats.iter().filter(|p| !p.as_bytes().is_empty()).count();
    println!(
        "routed: cold={} warm={} base={base}/{fresh}",
        components(&cold),
        components(&warm)
    );
    assert!(components(&cold) > 0);
    components(&warm)
}
#[test]
fn routed_open_prefix_work() {
    let mut f = descriptor_fixture(true);
    for _ in 0..2 {
        let (a, stats, _) = prefix_work(&mut f, &prefix_open(b"/"));
        assert!(matches!(a, ResolvedAction::Emulate(_)));
        assert!(!stats.is_empty() && stats.iter().all(|p| p.as_bytes().is_empty()));
    }
    fs::create_dir(f.base_root.join("dir")).unwrap();
    fs::write(f.base_root.join("dir/file"), b"x").unwrap();
    prefix_request(&mut f);
    f.run(&symlink(b"link", b"dir"));
    let link = prefix_open(b"/link/file");
    let mut repeated = 0;
    for first in [true, false] {
        let (answer, stats, base) = prefix_work(&mut f, &link);
        assert!(matches!(answer, ResolvedAction::Emulate(_)) && base > 0);
        assert!(stats.contains(&root(b"link").unwrap()));
        let n = stats.iter().filter(|p| p.as_bytes() == b"dir/file").count();
        println!("routed: link first={first} target checks={n}");
        if first {
            assert!(n > 0);
        } else {
            repeated += n;
        }
    }
    let a = prefix_open(b"/a");
    repeated += prefix_repeat(&mut f, &a);
    for i in 0..2049 {
        let (answer, _, _) = prefix_work(&mut f, &prefix_open(format!("/missing{i}").as_bytes()));
        assert_eq!(answer, ResolvedAction::Deny(Errno::ENOENT));
    }
    repeated += prefix_repeat(&mut f, &a);
    assert_eq!(repeated, 0);
}
#[test]
fn routed_listing_prefix_work() {
    let mut f = descriptor_fixture(true);
    fs::create_dir(f.base_root.join("empty")).unwrap();
    let fd = TracedFd(3);
    let state = f.process.fds.get_mut(&fd).unwrap();
    state.logical_path = Some(bytes(b"/empty"));
    state.object = f
        .overlay
        .lookup(&root(b"empty").unwrap())
        .unwrap()
        .0
        .object_id;
    f.overlay
        .set_directory_encoder(Box::new(RefusingDirectoryEncoder(Some(Errno(34)))))
        .unwrap();
    let (answer, cold, _) = prefix_work(&mut f, &FsOp::ReadDir { fd, max_bytes: 1 });
    assert_eq!(answer, ResolvedAction::Deny(Errno(34)));
    assert!(cold.contains(&root(b"empty").unwrap()));
    f.overlay.directory_encoder = Some(Box::new(PaceEncoder(Default::default())));
    let op = FsOp::ReadDir { fd, max_bytes: 128 };
    let mut repeated = 0;
    for name in [".", "..", "", ""] {
        let (ResolvedAction::Emulate(answer), stats, base) = prefix_work(&mut f, &op) else {
            panic!()
        };
        assert_eq!(
            answer
                .memory_writes
                .first()
                .map_or(&[][..], |w| w.bytes.as_slice()),
            name.as_bytes()
        );
        assert!(base > 0);
        repeated += stats.iter().filter(|p| !p.as_bytes().is_empty()).count();
    }
    let mut f = descriptor_fixture(true);
    f.overlay
        .set_directory_encoder(Box::new(PaceEncoder(Default::default())))
        .unwrap();
    let marker = Overlay::marker(&root(b"a").unwrap()).unwrap();
    for first in [true, false] {
        f.overlay.directories.clear();
        let (_, stats, _) = prefix_work(&mut f, &op);
        let n = stats.iter().filter(|p| **p == marker).count();
        if first {
            assert!(n > 0);
        } else {
            repeated += n;
        }
    }
    println!("routed: repeated listing checks={repeated}");
    assert_eq!(repeated, 0);
}
#[test]
fn routed_prefix_modes() {
    for (physical, chdir) in [(true, false), (true, true), (false, false)] {
        let mut f = descriptor_fixture(chdir);
        if physical {
            f.overlay
                .config
                .as_mut()
                .unwrap()
                .binding
                .root
                .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
        }
        f.overlay
            .set_directory_encoder(Box::new(PaceEncoder(Default::default())))
            .unwrap();
        for op in [
            prefix_open(b"/a"),
            FsOp::ReadDir {
                fd: TracedFd(3),
                max_bytes: 128,
            },
        ] {
            let mut first = None;
            for _ in 0..2 {
                prefix_request(&mut f);
                take_requests();
                let a = f.overlay.resolve(&f.process, &op).unwrap();
                let work = take_requests();
                assert!(work.0 > 0);
                assert_eq!(first.get_or_insert((a.clone(), work)), &(a, work));
            }
        }
    }
}
#[test]
fn routed_prefix_invalidation() {
    let mut f = descriptor_fixture(true);
    let a = prefix_open(b"/a");
    let cold = |f: &mut Fixture| assert!(prefix_work(f, &a).1.contains(&root(b"a").unwrap()));
    cold(&mut f);
    f.overlay.config.as_mut().unwrap().lease.writer_id = WriterId("other".into());
    cold(&mut f);
    f.overlay.config.as_mut().unwrap().lease.writer_id = WriterId("test".into());
    f.overlay.set_routed_chdir(false);
    f.overlay.set_routed_chdir(true);
    cold(&mut f);
    let create = open(
        b"/new",
        OpenFlags {
            create: true,
            write: true,
            ..Default::default()
        },
    );
    f.overlay.name_generation = u64::MAX;
    prefix_request(&mut f);
    let p = f.prepare(&create);
    assert_eq!(f.overlay.name_generation, 0);
    assert_eq!(
        f.overlay.resolve(&f.process, &a).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    f.observe_emulated_refusal(Errno(14));
    f.overlay
        .abort(p.operation_id, &AbortReason::KernelRefused(Errno(14)))
        .unwrap();
    cold(&mut f);
    prefix_request(&mut f);
    let action = f
        .overlay
        .resolve(
            &f.process,
            &open(
                b"/a",
                OpenFlags {
                    write: true,
                    ..Default::default()
                },
            ),
        )
        .unwrap();
    f.log.lock().unwrap().fail_prepare = true;
    assert_eq!(
        f.overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap_err()
            .kind,
        ErrorKind::Io
    );
    assert_eq!(
        f.overlay.resolve(&f.process, &a).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    let mut f = descriptor_fixture(true);
    cold(&mut f);
    let listed = Arc::new(Mutex::new(Vec::new()));
    f.overlay
        .set_directory_encoder(Box::new(PaceEncoder(listed.clone())))
        .unwrap();
    for op in [
        create,
        open(
            b"/a",
            OpenFlags {
                write: true,
                ..Default::default()
            },
        ),
    ] {
        let (answer, _, _) = prefix_work(&mut f, &op);
        assert!(matches!(answer, ResolvedAction::Emulate(_)));
        let FsOp::Open { path, .. } = op else {
            unreachable!()
        };
        if path.as_bytes() == b"/new" {
            prefix_work(
                &mut f,
                &FsOp::ReadDir {
                    fd: TracedFd(3),
                    max_bytes: 128,
                },
            );
            assert!(listed
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.name.as_bytes() == b"new"));
        }
        let (answer, stats, _) = prefix_work(&mut f, &prefix_open(path.as_bytes()));
        assert!(matches!(answer, ResolvedAction::Emulate(_)));
        assert!(stats.contains(&root(&path.as_bytes()[1..]).unwrap()));
        assert!(f
            .shadow_root
            .join(native(&bytes(&path.as_bytes()[1..])))
            .exists());
    }
    let mut f = descriptor_fixture(true);
    fs::create_dir(f.base_root.join("dir")).unwrap();
    fs::write(f.base_root.join("dir/c"), b"x").unwrap();
    let child = prefix_open(b"/dir/c");
    prefix_work(&mut f, &child);
    prefix_request(&mut f);
    f.run(&unlink(b"/dir/c"));
    assert_eq!(
        prefix_work(&mut f, &child).0,
        ResolvedAction::Deny(Errno::ENOENT)
    );
    prefix_request(&mut f);
    f.run(&rmdir(b"/dir"));
    assert_eq!(
        prefix_work(&mut f, &child).0,
        ResolvedAction::Deny(Errno::ENOENT)
    );
    cold(&mut f);
    prefix_request(&mut f);
    let action = f
        .overlay
        .resolve(&f.process, &rename(b"/a", b"/b"))
        .unwrap();
    assert_eq!(action, ResolvedAction::Deny(Errno(45)));
    // Exercise both names through the same engine's rewrite-capable binding.
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = Some(bytes(f.shadow_root.as_os_str().as_bytes()));
    f.run(&rename(b"/a", b"/b"));
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    assert_eq!(
        prefix_work(&mut f, &a).0,
        ResolvedAction::Deny(Errno::ENOENT)
    );
    assert_eq!(fs::read(f.shadow_root.join("b")).unwrap(), b"a");
}

/// A stored folder `dir`, stored files `a` and `dir/f`, a stored link `up` to
/// `/../dir`, and one base file, in a store without a physical path.
fn parent_fixture() -> Fixture {
    let mut f = local_parent_fixture();
    f.overlay
        .config
        .as_mut()
        .unwrap()
        .binding
        .root
        .physical_path = None;
    f.overlay.set_routed_chdir(true);
    f
}
/// The same names in a store with a physical path.
fn local_parent_fixture() -> Fixture {
    let mut f = Fixture::new(&[(b"base", b"b")]);
    for name in [b"a".as_slice(), b"dir/f"] {
        f.run(&open(
            name,
            OpenFlags {
                create: true,
                write: true,
                ..Default::default()
            },
        ));
    }
    f.run(&symlink(b"up", b"/../dir"));
    f
}
fn operand(f: &mut Fixture, dir: DirRef, path: &[u8]) -> Result<StoragePath> {
    f.overlay
        .resolve_path_follow(&f.process, dir, &bytes(path), false, true)
}
fn stored_directory(f: &mut Fixture, name: &[u8]) -> FdState {
    let path = root(name.strip_prefix(b"/").unwrap()).unwrap();
    FdState {
        filesystem: None,
        object: f.overlay.lookup(&path).unwrap().0.object_id,
        logical_path: Some(bytes(name)),
        directory: true,
        flags: OpenFlags::default(),
        offset: 0,
    }
}

#[test]
fn routed_exists_answer() {
    let mut f = parent_fixture();
    for path in [b"/a".as_slice(), b"/dir", b"/dir/f", b"/"] {
        for follow in [false, true] {
            for mask in 0..8u8 {
                let mode = AccessMode {
                    read: mask & 4 != 0,
                    write: mask & 2 != 0,
                    execute: mask & 1 != 0,
                };
                let answer = f
                    .overlay
                    .resolve(&f.process, &access(path, mode, follow))
                    .unwrap();
                if mask == 0 {
                    let ResolvedAction::Emulate(result) = answer else {
                        panic!("{path:?}: {answer:?}")
                    };
                    assert_eq!(
                        result.outcome,
                        OperationOutcome::Success { return_value: 0 }
                    );
                    assert!(result.memory_writes.is_empty());
                } else {
                    assert_eq!(answer, ResolvedAction::Deny(Errno(45)), "{path:?} {mask}");
                }
            }
        }
    }
    let exists = |f: &mut Fixture, path: &[u8]| {
        f.overlay
            .resolve(&f.process, &access(path, AccessMode::default(), true))
    };
    // An object only the base has still goes to the kernel. A missing name and a
    // name the run removed are answered here.
    assert_eq!(
        exists(&mut f, b"/missing").unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
    assert!(matches!(
        exists(&mut f, b"/base").unwrap(),
        ResolvedAction::Rewrite(_)
    ));
    f.overlay
        .set_whiteout(&root(b"base").unwrap(), true)
        .unwrap();
    assert_eq!(
        exists(&mut f, b"/base").unwrap(),
        ResolvedAction::Deny(Errno::ENOENT)
    );
}

#[test]
fn routed_exists_local() {
    let mut f = local_parent_fixture();
    for path in [b"/a".as_slice(), b"/dir", b"/"] {
        assert!(matches!(
            f.overlay
                .resolve(&f.process, &access(path, AccessMode::default(), true))
                .unwrap(),
            ResolvedAction::Rewrite(_)
        ));
    }
}

#[test]
fn routed_parent_operand() {
    let mut f = parent_fixture();
    let dir = stored_directory(&mut f, b"/dir");
    f.process.fds.insert(TracedFd(8), dir);
    f.process.cwd = bytes(b"/dir");
    let held = DirRef::Fd(TracedFd(8));
    for (dir, path, want) in [
        (DirRef::Cwd, b"/..".as_slice(), b"".as_slice()),
        (DirRef::Cwd, b"/../..", b""),
        (DirRef::Cwd, b"/../a", b"a"),
        (DirRef::Cwd, b"/dir/../../a", b"a"),
        (DirRef::Cwd, b"../../a", b"a"),
        (held, b"../../a", b"a"),
        (DirRef::Cwd, b"/up/f", b"dir/f"),
    ] {
        assert_eq!(
            operand(&mut f, dir, path).unwrap(),
            root(want).unwrap(),
            "{path:?}"
        );
    }
    // A lower process root still refuses, as before.
    f.process.root = bytes(b"/dir");
    let refused = operand(&mut f, DirRef::Cwd, b"/../a").unwrap_err();
    assert_eq!(refused.kind, ErrorKind::InvalidPath);
}

#[test]
fn routed_parent_strict() {
    fn refused<T: std::fmt::Debug>(answer: Result<T>) {
        let error = answer.unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidPath);
        assert_eq!(error.context, "parent escapes logical root");
    }
    let mut f = parent_fixture();
    // The public resolver.
    for path in [b"/..".as_slice(), b"/../a", b"/up/f"] {
        refused(
            f.overlay
                .resolve_path(&f.process, DirRef::Cwd, &bytes(path), false),
        );
    }
    // Typed calls, which reach `..` only through a link.
    refused(f.read(b"up/f"));
    // The recheck of an open file's saved name, after its folder became a link.
    let mut saved = stored_directory(&mut f, b"/dir/f");
    saved.directory = false;
    saved.logical_path = Some(bytes(b"/up/f"));
    f.process.fds.insert(TracedFd(9), saved);
    refused(f.overlay.routed_binding(&f.process, TracedFd(9), false));
    // The start folder of a relative operand.
    f.process.cwd = bytes(b"/up");
    refused(operand(&mut f, DirRef::Cwd, b"f"));
}

#[test]
fn routed_parent_local() {
    let mut f = local_parent_fixture();
    for path in [b"/..".as_slice(), b"/../a", b"../a", b"/up/f"] {
        assert_eq!(
            f.overlay.resolve(&f.process, &stat(path)).unwrap_err().kind,
            ErrorKind::InvalidPath,
            "{path:?}"
        );
    }
}
