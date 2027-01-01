use std::{
    collections::BTreeMap,
    fs,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use umbra_core::special_mount::Mount;
use umbra_core::*;
use umbra_journal::Journal;
use umbra_overlay::{
    Base, HostEntry, NamespaceResolver, NamespaceSession, Overlay, SessionConfig, StorageBase,
};
use umbra_storage::Storage;
use umbra_storage_local::LocalStorage;
use uuid::Uuid;
fn error(kind: ErrorKind, message: &str) -> UmbraError {
    UmbraError::new(kind, "special-mount-test", message)
}
#[derive(Default)]
struct Log {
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

struct MountBase {
    inner: StorageBase,
    mounts: Vec<Mount>,
}
impl Base for MountBase {
    fn mounts(&self) -> &[Mount] {
        &self.mounts
    }
    fn host_entry(&mut self, path: &StoragePath) -> Result<HostEntry> {
        let native_path = native(&self.inner.physical_path(path)?.0);
        let stat = fs::symlink_metadata(&native_path).map_err(|e| {
            error(
                if e.kind() == std::io::ErrorKind::NotFound {
                    ErrorKind::NotFound
                } else {
                    ErrorKind::Io
                },
                &e.to_string(),
            )
        })?;
        Ok(HostEntry {
            directory: stat.is_dir(),
            link: if stat.is_symlink() {
                Some(bytes(
                    fs::read_link(native_path).unwrap().as_os_str().as_bytes(),
                ))
            } else {
                None
            },
        })
    }
    fn stat(&mut self, path: &StoragePath) -> Result<BlobStat> {
        if self
            .inner
            .physical_path(path)?
            .0
            .as_bytes()
            .ends_with(b"/ordinary/socket")
        {
            return Err(error(
                ErrorKind::UnsupportedCapability,
                "ordinary socket entry",
            ));
        }
        self.inner.stat(path)
    }
    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        self.inner.read_link(path)
    }
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        self.inner.read_at(path, offset, out)
    }
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage> {
        self.inner.list(path, cursor, limit)
    }
    fn physical_path(&self, path: &StoragePath) -> Result<PhysicalPath> {
        self.inner.physical_path(path)
    }
}

struct RecordingStorage {
    inner: Box<dyn Storage>,
    mutations: Arc<Mutex<Vec<StorageOperation>>>,
}
impl Storage for RecordingStorage {
    fn capabilities(&self) -> StorageCapabilities {
        self.inner.capabilities()
    }
    fn open_run(&mut self, r: &OpenRunRequest) -> Result<RunBinding> {
        self.inner.open_run(r)
    }
    fn acquire_writer(&mut self, r: &AcquireWriterRequest) -> Result<WriterLease> {
        self.inner.acquire_writer(r)
    }
    fn renew_writer(&mut self, r: &WriterLease) -> Result<WriterLease> {
        self.inner.renew_writer(r)
    }
    fn release_writer(&mut self, r: &WriterLease) -> Result<()> {
        self.inner.release_writer(r)
    }
    fn execute(&mut self, r: &StorageRequest) -> Result<StorageResponse> {
        if !matches!(
            r.operation,
            StorageOperation::Lookup { .. }
                | StorageOperation::Stat { .. }
                | StorageOperation::List { .. }
                | StorageOperation::ReadAt { .. }
        ) {
            self.mutations.lock().unwrap().push(r.operation.clone());
        }
        self.inner.execute(r)
    }
    fn flush(&mut self, r: &FlushRequest) -> Result<DurabilityReceipt> {
        self.inner.flush(r)
    }
    fn close_run(&mut self) -> Result<()> {
        self.inner.close_run()
    }
}

pub struct Fixture {
    config: SessionConfig,
    base_binding: RunBinding,
    mutations: Arc<Mutex<Vec<StorageOperation>>>,
    pub overlay: Overlay,
    pub process: ProcessContext,
    pub base_root: PathBuf,
    pub shadow_root: PathBuf,
    log: Arc<Mutex<Log>>,
    _dirs: [TempDir; 2],
}
impl Fixture {
    pub fn new(mounts: Vec<Mount>) -> Self {
        Self::with_routing(mounts, false)
    }

    pub fn with_routing(mounts: Vec<Mount>, routed: bool) -> Self {
        let base_dir = tempfile::tempdir().unwrap();
        let shadow_dir = tempfile::tempdir().unwrap();
        let (mut base, binding, lease) = open_storage(&base_dir);
        let base_root = native(binding.root.physical_path.as_ref().unwrap());
        for path in ["dev/fd", "dev/ordinary", "ordinary"] {
            fs::create_dir_all(base_root.join(path)).unwrap();
        }
        for path in [
            "dev/urandom",
            "dev/null",
            "ordinary/file",
            "dev/ordinary/file",
        ] {
            fs::write(base_root.join(path), b"base").unwrap();
        }
        base.release_writer(&lease).unwrap();
        let base_binding = binding.clone();
        let base = StorageBase::new(
            Box::new(base),
            binding.clone(),
            context(binding.run_id, None),
        )
        .unwrap();
        let (shadow, mut binding, lease) = open_storage(&shadow_dir);
        let shadow_root = native(binding.root.physical_path.as_ref().unwrap());
        if routed {
            binding.root.physical_path = None;
        }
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
        let mutations = Arc::new(Mutex::new(vec![]));
        let storage = RecordingStorage {
            inner: Box::new(shadow),
            mutations: mutations.clone(),
        };
        let mut overlay = Overlay::new(Box::new(storage), Box::new(journal));
        overlay
            .bind(
                config.clone(),
                Box::new(MountBase {
                    inner: base,
                    mounts,
                }),
            )
            .unwrap();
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
            config,
            base_binding,
            mutations,
            overlay,
            process,
            base_root,
            shadow_root,
            log,
            _dirs: [base_dir, shadow_dir],
        }
    }
    pub fn resolve(&mut self, op: &FsOp) -> Result<ResolvedAction> {
        self.overlay.resolve(&self.process, op)
    }
    pub fn record_count(&self) -> usize {
        self.log.lock().unwrap().records.len()
    }
    pub fn shadow_link(&mut self, name: &[u8], target: &[u8]) {
        let op = FsOp::Symlink {
            link_dir: DirRef::Cwd,
            link_name: bytes(name),
            target: bytes(target),
        };
        let action = self.resolve(&op).unwrap();
        let prepared = self
            .overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap();
        self.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success { return_value: 0 },
            )
            .unwrap();
        self.overlay.commit(prepared.operation_id).unwrap();
    }
}
pub fn open(path: &[u8], flags: OpenFlags) -> FsOp {
    FsOp::Open {
        dir: DirRef::Cwd,
        path: bytes(path),
        flags,
        mode: 0o600,
    }
}

impl Fixture {
    pub fn snapshot(&self) -> Vec<(PathBuf, Vec<u8>)> {
        fn visit(
            root: &std::path::Path,
            relative: &std::path::Path,
            out: &mut Vec<(PathBuf, Vec<u8>)>,
        ) {
            let mut entries: Vec<_> = fs::read_dir(root.join(relative))
                .unwrap()
                .map(|e| e.unwrap())
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let name = relative.join(entry.file_name());
                let meta = fs::symlink_metadata(entry.path()).unwrap();
                if meta.is_dir() {
                    out.push((name.clone(), b"directory".to_vec()));
                    visit(root, &name, out);
                } else if meta.is_symlink() {
                    out.push((
                        name,
                        fs::read_link(entry.path())
                            .unwrap()
                            .as_os_str()
                            .as_bytes()
                            .to_vec(),
                    ));
                } else {
                    out.push((name, fs::read(entry.path()).unwrap()));
                }
            }
        }
        let mut out = vec![];
        visit(&self.shadow_root, std::path::Path::new(""), &mut out);
        out
    }
}

impl Fixture {
    pub fn ordinary_write(&mut self, name: &[u8], data: &[u8]) {
        let op = open(
            name,
            OpenFlags {
                write: true,
                create: true,
                truncate: true,
                ..OpenFlags::default()
            },
        );
        let action = self.resolve(&op).unwrap();
        let prepared = self
            .overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap();
        let ResolvedAction::Rewrite(physical) = &prepared.action else {
            panic!("expected ordinary rewrite")
        };
        fs::write(native(&physical.paths[0].path.0), data).unwrap();
        self.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success { return_value: 0 },
            )
            .unwrap();
        self.overlay.commit(prepared.operation_id).unwrap();
    }
    pub fn operation_records(&self) -> Vec<JournalPayload> {
        self.log
            .lock()
            .unwrap()
            .records
            .iter()
            .map(|r| r.payload.clone())
            .collect()
    }
}

impl Fixture {
    pub fn mutation_count(&self) -> usize {
        self.mutations.lock().unwrap().len()
    }
    pub fn resume(mut self, mounts: Vec<Mount>) -> Self {
        let mut base = LocalStorage::new(self._dirs[0].path()).unwrap();
        let binding = base
            .open_run(&OpenRunRequest {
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
        let base = StorageBase::new(
            Box::new(base),
            binding.clone(),
            context(binding.run_id, None),
        )
        .unwrap();
        self.config.recovery.last_valid_sequence = Sequence(self.record_count() as u64);
        let (storage, journal) = self.overlay.into_backends();
        let mut overlay = Overlay::new(storage, journal);
        overlay
            .bind(
                self.config.clone(),
                Box::new(MountBase {
                    inner: base,
                    mounts,
                }),
            )
            .unwrap();
        self.overlay = overlay;
        self
    }
}
