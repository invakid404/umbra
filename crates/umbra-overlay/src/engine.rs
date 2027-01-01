use super::{Journal, Lent, NamespaceResolver, NamespaceSession, Storage};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use umbra_core::*;
mod cwd;
use cwd::DirectoryIdentity;
mod special;
mod views;

fn error(kind: ErrorKind, message: &str) -> UmbraError {
    UmbraError::new(kind, "overlay", message)
}
fn unsupported(message: &str) -> UmbraError {
    error(ErrorKind::UnsupportedCapability, message)
}
/// The clock lease renewals go by. A unit test can set it.
fn clock_now() -> std::time::Instant {
    #[cfg(test)]
    if let Some(at) = tests::CLOCK.get() {
        return at;
    }
    std::time::Instant::now()
}
/// Mode for a shadow directory with no base directory whose bits it can take.
/// Four paths reach it: a control-anchored ancestor, one whose logical path is
/// whiteouted at any level, one the base does not hold or holds as something
/// other than a directory, and one whose base stat fails — that last one *is* a
/// live base directory, so this is not "nothing to shadow", it is "nothing
/// legible to shadow". See `Overlay::shadow_parent_mode`.
const DEFAULT_DIRECTORY_MODE: u32 = 0o755;

/// Owner bits every shadow directory carries regardless of its base counterpart.
///
/// umbra owns the shadow, so POSIX applies the *owner* bits to umbra's own writes
/// into it — and the engine must be able to create inside every ancestor it
/// materialises. A base directory without owner-write is the ordinary case, not
/// an exotic one: read-only artifact trees are what an overlay exists to make
/// writable. Copying such a mode verbatim yields an ancestor the next `create`
/// cannot enter, and `parents` runs inside `prepare`, which poisons the run on
/// any error — so a plain `0o555` base would kill the session for an operation
/// POSIX itself allows. Forcing these bits never widens group or other beyond
/// what the base granted.
const SHADOW_OWNER_BITS: u32 = 0o700;

/// Whether the logical path `parents` is materialising is whiteouted, carried
/// across one walk so the prefix scan runs at most once.
///
/// The distinction that matters is `Unscanned` vs `Clear`. `parents` skips
/// ancestors that already exist in the shadow, so the ancestors
/// `shadow_parent_mode` is asked about are not the whole prefix chain, and a
/// marker above the first of them would otherwise never be seen — a shadow
/// directory and a whiteout marker for the same path coexist by design, which is
/// what `prepare`'s `FsOp::Mkdir` arm means by keeping one as an opaque-base
/// marker. So the first ancestor scans every prefix.
///
/// After that the remaining ancestors are contiguous — once one is missing, every
/// deeper one is missing too, because a directory cannot hold children before it
/// exists, which every hierarchical `Storage` backend guarantees — so each
/// arrives here in turn and its own marker is the only one still unexamined.
/// This type is what keeps that optimisation honest; it is not what makes the
/// scan correct. Collapsing it to a bool would cost `O(depth²)` marker stats, not
/// a wrong answer.
enum WhiteoutScan {
    /// No prefix examined yet: the next ancestor needs a full scan from the root.
    Unscanned,
    /// Every prefix down to the last ancestor examined is live.
    Clear,
    /// Some prefix is whiteouted, so every deeper one is too.
    Hidden,
}

/// What `shadow_parent_mode` decided about one missing shadow ancestor.
///
/// The two fields answer different questions off the same evidence and must not
/// be collapsed into one: the mode is a fidelity choice that rounds *down* to a
/// safe default whenever the base cannot be consulted, while the creation
/// verdict is a safety gate that rounds the same non-answer *up* to "a logical
/// creation, so record an undo for it". See `parents`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShadowAncestor {
    /// The mode to materialise the ancestor with.
    mode: u32,
    /// Whether the base holds a live directory at this path — the one arm the
    /// base corroborates. Every early return, every whiteouted prefix, every
    /// non-directory and every swallowed base error answers `false`, because
    /// `parents` turns this into the ancestor's place on `Pending.rollback`, and
    /// false — "record it, and remove it on a reconciled abort" — is the
    /// fail-closed side.
    shadows_base_directory: bool,
    base_identity: Option<ObjectId>,
}
impl ShadowAncestor {
    /// An ancestor that shadows no base directory: default mode, and a logical
    /// creation as far as `Pending.rollback` is concerned.
    fn unshadowed() -> Self {
        Self {
            mode: DEFAULT_DIRECTORY_MODE,
            shadows_base_directory: false,
            base_identity: None,
        }
    }
}

fn absent<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn root(bytes: &[u8]) -> Result<StoragePath> {
    StoragePath::new(StorageAnchor::Root, bytes.to_vec())
}
fn logical(path: &StoragePath) -> Result<BytePath> {
    let mut bytes = vec![b'/'];
    bytes.extend_from_slice(path.as_bytes());
    BytePath::new(bytes)
}
fn join(path: &StoragePath, name: &[u8]) -> Result<StoragePath> {
    let mut bytes = path.as_bytes().to_vec();
    if !bytes.is_empty() {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(name);
    StoragePath::new(path.anchor(), bytes)
}
fn physical(binding: &RuntimeDirectoryBinding, path: &StoragePath) -> Result<PhysicalPath> {
    let mut bytes = binding
        .physical_path
        .as_ref()
        .ok_or_else(|| unsupported("backend has no kernel path binding"))?
        .as_bytes()
        .to_vec();
    if bytes.first() != Some(&b'/') {
        return Err(error(
            ErrorKind::InvalidPath,
            "runtime binding is not absolute",
        ));
    }
    if !path.as_bytes().is_empty() {
        if bytes.last() != Some(&b'/') {
            bytes.push(b'/');
        }
        bytes.extend_from_slice(path.as_bytes());
    }
    Ok(PhysicalPath(BytePath::new(bytes)?))
}

/// Maximum number of logical symlinks expanded by one path lookup.
pub const MAX_SYMLINK_EXPANSIONS: usize = 40;

fn symlink_target(object: ObjectId) -> Result<StoragePath> {
    StoragePath::new(
        StorageAnchor::Control,
        format!("symlinks/targets/{}", object.0).into_bytes(),
    )
}
fn symlink_index(object: ObjectId) -> Result<StoragePath> {
    StoragePath::new(
        StorageAnchor::Control,
        format!("symlinks/objects/{}", object.0).into_bytes(),
    )
}
fn read_control(
    storage: &mut dyn Storage,
    context: &RequestContext,
    path: &StoragePath,
) -> Result<Option<Vec<u8>>> {
    let Some(stat) = absent(storage.stat(context, path))? else {
        return Ok(None);
    };
    if stat.kind != ObjectKind::File || stat.len > MAX_IO_BYTES as u64 {
        return Err(error(ErrorKind::CorruptJournal, "invalid symlink metadata"));
    }
    let max = (storage.capabilities().max_io_bytes as usize).min(MAX_IO_BYTES);
    if max == 0 {
        return Err(error(ErrorKind::ProtocolMismatch, "zero storage I/O limit"));
    }
    let mut bytes = vec![0; stat.len as usize];
    let mut offset = 0;
    while offset < bytes.len() {
        let end = bytes.len().min(offset + max);
        let count = storage.read_at(context, path, offset as u64, &mut bytes[offset..end])?;
        if count == 0 {
            return Err(error(
                ErrorKind::CorruptJournal,
                "truncated symlink metadata",
            ));
        }
        offset += count;
    }
    Ok(Some(bytes))
}
fn logical_stat(
    storage: &mut dyn Storage,
    context: &RequestContext,
    mut stat: BlobStat,
) -> Result<BlobStat> {
    if stat.kind == ObjectKind::File {
        if let Some(index) = read_control(storage, context, &symlink_index(stat.object_id)?)? {
            let id = std::str::from_utf8(&index)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| {
                    error(
                        ErrorKind::CorruptJournal,
                        "invalid logical symlink identity",
                    )
                })?;
            stat.object_id = ObjectId(id);
            let target = read_control(storage, context, &symlink_target(stat.object_id)?)?
                .ok_or_else(|| error(ErrorKind::CorruptJournal, "missing symlink target"))?;
            BytePath::new(target.clone())?;
            stat.kind = ObjectKind::LogicalSymlink;
            stat.len = target.len() as u64;
            stat.mode = 0o777;
        }
    }
    Ok(stat)
}

/// Injected ABI boundary for stat of a logical symlink placeholder.
/// The adapter binds the stopped syscall's output buffer and native stat layout.
pub trait StatEncoder: Send {
    /// Encode logical metadata, never the placeholder's native file kind or size.
    fn encode(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        stat: &BlobStat,
    ) -> Result<EmulatedResult>;
}

/// No-follow host metadata used only while resolving a selected mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEntry {
    /// Whether this entry permits directory traversal.
    pub directory: bool,
    /// Link text, without following the link in the supervisor.
    pub link: Option<BytePath>,
}

/// A starting-directory walk can reject a special entry without opening it
/// or representing it as a stored object.
pub enum StartEntry {
    /// Directory or logical link to walk.
    Stat(BlobStat),
    /// A known non-directory, including a device.
    NotDirectory,
}

/// Read-only access to a supervisor-approved immutable base; no arbitrary host paths.
/// Implementations must reject kernel symlink traversal and keep object bytes stable.
/// Final logical symlinks may be exposed through stat/read_link for overlay expansion.
pub trait Base: Send {
    /// Immutable platform mount snapshot for this run.
    fn mounts(&self) -> &[umbra_core::special_mount::Mount] {
        &[]
    }
    /// Inspect a selected-mount entry without converting it to a stored object.
    fn host_entry(&mut self, _path: &StoragePath) -> Result<HostEntry> {
        Err(unsupported("base does not expose special-mount entries"))
    }
    /// Inspect an anchored logical object, returning NotFound for absence.
    fn stat(&mut self, path: &StoragePath) -> Result<BlobStat>;
    /// Inspect a base component for a spawn starting directory.
    fn start_entry(&mut self, path: &StoragePath) -> Result<StartEntry> {
        self.stat(path).map(StartEntry::Stat)
    }
    /// Test search access to the selected directory before consuming `..`.
    fn can_search(&self, _directory: &PhysicalPath) -> Result<bool> {
        Err(unsupported("base cannot check search access"))
    }
    /// Does the selected directory reject this component for length?
    fn start_name_too_long(&self, _directory: &PhysicalPath, _name: &[u8]) -> Result<bool> {
        Ok(false)
    }
    /// Read a logical target without following the final component.
    fn read_link(&mut self, _path: &StoragePath) -> Result<BytePath> {
        Err(unsupported("base does not expose logical symlink targets"))
    }
    /// Once the run has a shared host mapping, stage every host copy
    /// from one checked handle, even when the name is unrelated.
    fn stage_copy(
        &mut self,
        _path: &StoragePath,
        _expected: &BlobStat,
    ) -> Result<Box<dyn std::io::Read>> {
        Err(unsupported("base cannot pin a shared mapping copy source"))
    }
    /// Read bounded file bytes at an explicit offset.
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize>;
    /// Enumerate a bounded page of immutable names.
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage>;
    /// Resolve a validated object to a runtime kernel read target.
    fn physical_path(&self, path: &StoragePath) -> Result<PhysicalPath>;
}

/// Native directory response encoded by the caller's ABI adapter.
pub struct EncodedDirectory {
    /// Emulated native return value and writes to the current syscall's output buffer.
    pub result: EmulatedResult,
    /// Number of whole directory entries consumed from the supplied snapshot.
    pub consumed: usize,
}

/// Injected ABI boundary for ReadDir, whose core FsOp does not carry an output address.
/// The adapter must bind the stopped syscall's buffer and encode native dirent records.
pub trait DirectoryEncoder: Send {
    /// True for a Darwin dirent refill. Bulk attribute calls omit the dot
    /// entries and return a record count instead of a byte count.
    fn dirent_refill(&self) -> Result<bool> {
        Ok(false)
    }

    /// Encode a prefix of entries within the operation's max_bytes bound.
    fn encode(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        entries: &[DirectoryEntry],
    ) -> Result<EncodedDirectory>;
}

type DirectoryKey = (TaskId, u64, TracedFd, ObjectId);

// Aliases share this cell even before the first read. None means unstarted;
// a cursor with no remaining entries means EOF. Only commit advances it.
type Listing = std::sync::Arc<std::sync::Mutex<Option<DirectoryCursor>>>;

#[derive(Clone)]
struct DirectoryCursor {
    consumed: u64,
    remaining: Vec<DirectoryEntry>,
}

/// Adapter for an already-open immutable base supplied through the Storage contract.
/// The caller must freeze this run for the lifetime of the overlay.
pub struct StorageBase {
    storage: Box<dyn Storage>,
    context: RequestContext,
    binding: RunBinding,
}
impl StorageBase {
    /// Wrap an approved immutable run without acquiring authority or performing I/O.
    pub fn new(
        storage: Box<dyn Storage>,
        binding: RunBinding,
        context: RequestContext,
    ) -> Result<Self> {
        if binding.run_id != context.run_id {
            return Err(error(ErrorKind::InvalidInput, "base run mismatch"));
        }
        Ok(Self {
            storage,
            context,
            binding,
        })
    }
}
impl Base for StorageBase {
    #[cfg(all(test, unix))]
    fn can_search(&self, directory: &PhysicalPath) -> Result<bool> {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::OsStr::from_bytes(directory.0.as_bytes());
        Ok(std::path::Path::new(path).join(".").is_dir())
    }

    fn stat(&mut self, path: &StoragePath) -> Result<BlobStat> {
        let stat = self.storage.stat(&self.context, path)?;
        logical_stat(self.storage.as_mut(), &self.context, stat)
    }
    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        let stat = self.stat(path)?;
        if stat.kind != ObjectKind::LogicalSymlink {
            return Err(error(
                ErrorKind::InvalidInput,
                "readlink target is not a symlink",
            ));
        }
        if let Some(target) = read_control(
            self.storage.as_mut(),
            &self.context,
            &symlink_target(stat.object_id)?,
        )? {
            return BytePath::new(target);
        }
        match self.storage.execute(&StorageRequest {
            context: self.context.clone(),
            operation: StorageOperation::ReadLink { path: path.clone() },
        })? {
            StorageResponse::ReadLink(target) => Ok(target),
            _ => Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid base readlink response",
            )),
        }
    }
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        let len = out
            .len()
            .min(self.storage.capabilities().max_io_bytes as usize);
        self.storage
            .read_at(&self.context, path, offset, &mut out[..len])
    }
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage> {
        self.storage.list(
            &self.context,
            path,
            cursor,
            limit.min(self.storage.capabilities().max_directory_entries),
        )
    }
    fn physical_path(&self, path: &StoragePath) -> Result<PhysicalPath> {
        physical(&self.binding.root, path)
    }
}

/// Runtime authority supplied by the owner of already-open storage and journal sessions.
/// The journal must have been opened against `binding.control` with this writer epoch.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Current shadow/control binding; physical paths never enter journal payloads.
    pub binding: RunBinding,
    /// Matching fenced writer and unique session idempotency prefix.
    pub context: RequestContext,
    /// Validated journal recovery inventory from the owner of the journal session.
    pub recovery: RecoveryState,
    /// The writer lease this session mutates under. It is kept next to the
    /// storage session that issued it so renewal, release and mutation share one
    /// owner; nothing else may hold a second mutable session for this run.
    pub lease: WriterLease,
}

type CopyEntry = (BlobStat, bool);

#[derive(Clone)]
struct CopyBindings {
    source: Option<CopyEntry>,
    destination: Option<CopyEntry>,
}

#[derive(Clone)]
struct Plan {
    bindings: Option<CopyBindings>,
    local_open: Option<umbra_core::PreparedOpen>,
    action: ResolvedAction,
    operation: FsOp,
    path: StoragePath,
    destination: Option<StoragePath>,
    mutation: bool,
    directory_next: Option<(DirectoryKey, DirectoryCursor)>,
    /// The absolute offset and bytes a routed `FsOp::Write` must persist.
    ///
    /// Carried on the plan rather than left on the engine because `prepare` is
    /// what performs the write, and it must perform *the* write `resolve`
    /// planned: the offset is the descriptor's position at resolve time and the
    /// byte count is what the emulated result already promised the tracee. A
    /// second field on `Overlay` would be a channel `prepare` could read out of
    /// step with the plan it is validating against.
    routed_write: Option<(u64, std::sync::Arc<Vec<u8>>)>,
    /// The write lands nothing, but the file grows to its offset first.
    routed_grows: bool,
    /// The descriptor whose cached directory pages an observed-successful
    /// `FsOp::Close` must drop, as a `(task, exec_generation, fd)` prefix of
    /// [`DirectoryKey`].
    ///
    /// **Carried to `commit` rather than applied at `resolve` because the close
    /// might not happen.** A refused close leaves the descriptor open and its
    /// enumeration mid-flight, and dropping the pages there would restart a
    /// partial read from the beginning and hand the tracee entries it had
    /// already been given. This is the same rule `directory_next` follows one
    /// field up, and the two are applied in the same place for that reason.
    directory_closed: Option<(TaskId, u64, TracedFd)>,
}
/// What `create_symlink` created, for a caller that has to record an undo.
///
/// Returned rather than pushed, on the same terms as `parents`: `copy_up` also
/// reaches `create_symlink` and deliberately records nothing (see `copy_up`), so
/// the recording decision belongs to the caller. `placeholder` is not here --
/// every caller passes it in.
struct CreatedSymlink {
    /// `symlinks/objects/<backend object id>`. The one path here the caller could
    /// not have derived: the backend object ID is whatever the shadow assigned
    /// the placeholder, so re-deriving it means stat-ing a placeholder that the
    /// undo is about to remove. See `RollbackEntry::Symlink`.
    backing_index: StoragePath,
    /// `symlinks/targets/<logical object id>`, derivable from the identity the
    /// caller passed in and returned anyway so the entry transcribes one answer
    /// rather than recomputing half of it.
    target_blob: StoragePath,
    /// The Root-anchored ancestors `parents` materialised over nothing **for the
    /// placeholder only**. The two Control-path walks `write_control` drives
    /// (`symlinks/targets/`, `symlinks/objects/`) are deliberately not here:
    /// those directories are shared by every symlink in the run, so recording
    /// them would make a second live symlink meet `ENOTEMPTY` at
    /// `remove_directory` and poison a run that should have reconciled.
    ancestors: Vec<StoragePath>,
}

/// One undo a reconciled `abort` performs, and the removal(s) that perform it.
///
/// `File` and `Directory` are the storage surface's own split, not this engine's
/// invention: removal is split into `StorageOperation::Unlink` and
/// `StorageOperation::RemoveDirectory`, and the backends that implement both
/// already carry the split as a local `bool`. This is that bool, named and
/// hoisted to the site that has to *decide* it -- `prepare` knows whether it
/// asked for a file or a directory; `abort` would have to stat to find out.
///
/// `Symlink` is **not** a storage-surface discriminant, and the enum should not
/// be read as if every variant were one. It is three `Unlink`s that only make
/// sense as a single entry, because the pieces are not independently reachable --
/// see the variant's own note. Recording them as three separate entries would
/// remove the same three objects in the same order today, but the order would be
/// an emergent property of three independent pushes rather than a stated one, and
/// a future arm could interleave an entry between them.
#[derive(Clone)]
enum RollbackEntry {
    /// A shadow file `prepare` created: `unlink`.
    File(StoragePath),
    /// A shadow directory `prepare` materialised over nothing:
    /// `remove_directory`.
    Directory(StoragePath),
    /// A logical symlink `prepare` created: three `unlink`s, **in field order**.
    ///
    /// The backing index goes first and that step is *forced*. Its name is
    /// `symlinks/objects/<backend object id>`, derived from whatever the shadow
    /// assigned the placeholder, so once the placeholder is gone nothing in the
    /// session can derive it -- `JournalIntent::Symlink` carries the link path and
    /// the *logical* identity, not the backend's. Recording the path here is what
    /// lets a rollback that *runs* remove it; it does nothing for a rollback that
    /// fails, which is the second reason for the order: the README's own rule is
    /// that a retired index is removed so backend inode reuse cannot inherit a
    /// deleted link, and an index outliving its placeholder is the one residue
    /// that can make a later, unrelated object read back as a logical symlink.
    ///
    /// Target blob before placeholder is a **tiebreak, not a constraint**, and
    /// saying so plainly is the point. Once the index is gone there is no
    /// referential structure left -- the blob is unreferenced and the placeholder
    /// is an ordinary empty `0o444` file -- so either order is correct. What
    /// decides it is residue quality on a rollback that *fails*. The placeholder
    /// unlink is the one of the three that can plausibly fail on an otherwise
    /// healthy backend: it is Root-anchored, inside the tracee-visible shadow
    /// tree, subject to that tree's own directory permissions, which is exactly
    /// what `a_symlink_rollback_that_cannot_unlink_the_placeholder_poisons`
    /// injects. The two Control blobs live in a tree only umbra writes, and their
    /// unlink fails only under conditions that would fail all three. Ordering the
    /// most-likely-to-fail step last therefore puts the two-object residue on the
    /// rare failure rather than the common one.
    ///
    /// On the success path the order buys nothing and is unobservable, which is
    /// why `the_symlink_undo_unlinks_the_index_before_the_blob_and_the_placeholder`
    /// pins it against the recorder rather than against the tree.
    ///
    /// The ancestors `parents` materialised for the placeholder are *not* here.
    /// They are ordinary `Directory` entries the `FsOp::Symlink` arm queues before
    /// this one, so the reverse walk in `abort` unwinds them leaf-first like every
    /// other materialised ancestor; folding them in would duplicate that ordering
    /// logic inside one variant for no gain.
    Symlink {
        backing_index: StoragePath,
        target_blob: StoragePath,
        placeholder: StoragePath,
    },
}
/// What `commit` must remove for a `Pending.destroy`, and the storage call that
/// removes it.
///
/// The same split `RollbackEntry::File`/`Directory` names, for the same reason
/// and hoisted to the same kind of site: removal is `StorageOperation::Unlink`
/// or `StorageOperation::RemoveDirectory`, and `prepare` knows which one it is
/// asking for from `FsOp::Unlink`'s own `directory` flag, while `commit` would
/// have to stat to find out.
///
/// A separate enum rather than a reuse of `RollbackEntry`: that list means
/// "things this transaction created and an abort must un-create", this field
/// means "the thing this transaction's whiteout replaces and a commit must
/// destroy", and `RollbackEntry::Symlink` has no meaning here at all.
///
/// One `Option<Destroy>` rather than a second `destroy_directory` field, so
/// "both set" is unrepresentable: two `Option`s would put a silent
/// double-destroy of two different paths in one transaction one typo away, and
/// would need a written cannot-happen note in place of a type that says it.
#[derive(Clone)]
enum Destroy {
    /// A shadow file or logical-symlink placeholder: retire the backing index,
    /// then `unlink`.
    File(StoragePath),
    /// A shadow directory: `remove_directory`. No index to retire -- a
    /// directory's object ID never keys a `symlinks/objects/` entry.
    Directory(StoragePath),
}
struct Pending {
    id: OperationId,
    plan: Plan,
    outcome: Option<OperationOutcome>,
    whiteouts: Vec<(StoragePath, bool)>,
    retired_index: Option<StoragePath>,
    /// The shadow object this transaction's whiteout replaces, removed in
    /// `commit` beside the marker.
    ///
    /// A plan, like `whiteouts` and `retired_index` and for the same reason: a
    /// transaction that does not commit must leave the namespace as it found it,
    /// and an object `prepare` had already unlinked could not be put back. The
    /// bytes of a shadow-only object exist nowhere else in the run, and even a
    /// byte-exact restore would hand the tracee a new backend object ID for a
    /// syscall it was told had failed. So the destruction waits (#66).
    ///
    /// `None` for every other operation. `commit` re-probes `shadow_stat` rather
    /// than trusting a prepare-time probe: the two are equivalent because the
    /// engine serialises the transaction, and probing next to the removal keeps
    /// the condition and the effect in one place.
    ///
    /// The variant says which storage removal `commit` performs; see `Destroy`
    /// for why the kind is carried here rather than restated as a second field
    /// or re-derived by a stat in `commit`.
    destroy: Option<Destroy>,
    /// Shadow objects `prepare` created that `abort` can undo, in creation
    /// order, each carrying the removal that undoes it. A reconciled abort walks
    /// the list in reverse and performs each entry's removal(s).
    ///
    /// **Every prepare-time logical creation records an entry here.** That rule
    /// used to have an escape: an arm that could not express its undo latched
    /// `Pending.created` instead, and the gate poisoned. There is no such latch
    /// any more ([#69](https://github.com/invakid404/umbra/issues/69) gave the
    /// last holdout, `FsOp::Symlink`, the `RollbackEntry::Symlink` arm), so an arm
    /// that creates and forgets to record does not fail closed -- it publishes a
    /// path the tracee was told its syscall failed to make, and a later
    /// `O_CREAT|O_EXCL` on that path answers `EEXIST` forever. A new
    /// materialising arm has to record; see `RollbackEntry` for the shapes
    /// available and `FsOp::Link` in the README for the arm most likely to forget.
    ///
    /// Directories belong here since
    /// [#64](https://github.com/invakid404/umbra/issues/64) gave `LocalStorage`
    /// the `RemoveDirectory` arm the other backends already had. Before that the
    /// engine could not rely on the storage *surface* for a directory removal, so
    /// a materialised shadow directory had no undo and latched the since-retired
    /// `Pending.created` instead; it can now, and does.
    ///
    /// Reverse-insertion order is sufficient without a depth key, and the reason
    /// is structural rather than lucky. `parents` walks root-to-leaf and creates
    /// only where `shadow_stat` misses, so one walk contributes ancestors in
    /// strictly increasing depth with no duplicates; `create` runs `parents`
    /// before creating the object, so the object always lands after every
    /// ancestor it needs; and each prepare arm performs at most one
    /// rollback-pushing walk per transaction, so two independently-rooted groups
    /// never interleave. `a/b/c/fresh` over an empty base therefore inserts
    /// `[Directory(a), Directory(a/b), Directory(a/b/c), File(a/b/c/fresh)]` and
    /// unwinds
    /// leaf-first, every `rmdir` seeing an empty directory. A `depth` field
    /// would today be a function of the path and would never change the order.
    ///
    /// `RollbackEntry::Symlink` does not disturb that invariant. It is pushed by
    /// the `FsOp::Symlink` arm *after* that arm's `queue_ancestors`, like every
    /// other object entry, and the three paths inside it are removed in the
    /// variant's own field order rather than by this loop's reversal -- two
    /// Control blobs that no directory entry here contains, and the placeholder,
    /// which is a file.
    ///
    /// A removal that fails poisons, `ENOTEMPTY` included — see `abort`. Given
    /// which sites push (below), a non-empty shadow directory here means the
    /// invariant above is broken, so the loud backstop is the point.
    ///
    /// Not every materialised ancestor is here. `parents` returns only those it
    /// created over *nothing*; one that shadows a live base directory stays
    /// standing, because it publishes no path the run did not already expose.
    /// And `parents` itself pushes nothing — it *returns*, and only the prepare
    /// arms that read the verdict record it. That is load-bearing rather than
    /// stylistic: `parents` is also reached from `copy_up`, `write_control` and
    /// `set_whiteout`, which deliberately keep their own object off this list, so
    /// a `parents` that pushed would queue an ancestor whose contents are not
    /// queued. A refused write-open onto a base file
    /// under a not-yet-shadowed base directory would then reach abort with
    /// `[(dir,Dir)]` and a copied-up file inside `dir`: `rmdir` → `ENOTEMPTY` →
    /// poison, converting today's clean reconcile into a dead run — exactly the
    /// ordinary `EPERM` class [#53](https://github.com/invakid404/umbra/issues/53)
    /// exists to survive.
    ///
    /// Nothing else has to be restored alongside the object. `whiteouts`,
    /// `retired_index` and `destroy` are plans consumed in `commit` alone, so a
    /// reconciled abort never applied any of them; and the shadow object
    /// outranks even a stale
    /// whiteout marker, because `lookup` consults `shadow_stat` first and
    /// `whiteouted` only on a shadow miss. Removing the object therefore
    /// restores the marker's rank by itself.
    ///
    /// The list is process-local and dies with the session, and since
    /// [#65](https://github.com/invakid404/umbra/issues/65) that is a priced
    /// cost rather than an unexamined premise. `bind` no longer refuses a
    /// journal carrying unfinished operations. It reads their intents and
    /// poisons for any that implies a prepare-time creation, precisely because
    /// this list is what would have taken that creation back and it is gone.
    /// The evidence reaching that verdict is positive, not inferred from a
    /// missing record: `prepare` fsyncs its `Prepare` before any creating arm
    /// runs, so no creation is ever durable without its intent. See
    /// `replay_must_poison` for the classification, and `abort` for the
    /// ordering -- and the flush -- that make an *empty* `pending` assert every
    /// recorded removal is durable, rather than merely that an undo was
    /// attempted.
    ///
    /// A new materialising arm therefore owes two things, not one: an entry
    /// here, and an answer at `replay_must_poison` for the intent it journals.
    /// The second is compiler-enforced only for a new `JournalIntent` variant;
    /// an arm that starts creating under an *existing* intent has to be carried
    /// across by hand, which is why the two sites name each other.
    rollback: Vec<RollbackEntry>,
}

// Only a single routed walk can reuse these checks. A shadow hit does not
// establish that the marker is absent. Both sets use full Root paths.
#[derive(Default)]
struct WalkFacts {
    shadow: std::collections::HashMap<StoragePath, Option<BlobStat>>,
    clear: std::collections::HashSet<StoragePath>,
}

// A negative store lookup for one uninterrupted open. The next resolution
// consumes it, even if that resolution fails. Never retain base metadata or data.
#[derive(PartialEq, Eq)]
struct BaseRead {
    task: TaskId,
    exec: u64,
    fd: TracedFd,
    object: ObjectId,
    root: BytePath,
    logical: BytePath,
    path: StoragePath,
    generation: u64,
    offset: u64,
}

/// Standard storage-independent namespace engine. Construction performs no I/O.
/// Call NamespaceSession::bind before use and serialize resolve/prepare/observe/commit.
pub struct Overlay {
    // Shared by all tasks. Close and unmap cannot establish that the last
    // inherited view disappeared, so keep each identity until the file's mappings
    // moved to the run's own view, or until run end.
    protected_maps: BTreeSet<ObjectId>,
    views: views::Views,
    /// The request of the call being resolved, while a mapped file may have to move first.
    kept_request: Option<RoutedRequest>,
    // Only this supervisor writes the run's store. A changed base prefix
    // or link may go unnoticed until the next prepare that can change names.
    name_generation: u64,
    // Root keys are absent shadow objects; Control keys are absent whiteout
    // markers. Never retain a positive stat, base answer or link decision.
    prefix_misses: std::collections::HashSet<StoragePath>,
    prefix_scope: Option<(RunBinding, WriterId, LeaseEpoch, BytePath, u64)>,
    checking_prefixes: bool,
    planned_prefix_open: bool,
    last_base_read: Option<BaseRead>,
    // Staged through prepare and observation; only commit can publish it.
    planned_base_read: Option<BaseRead>,
    #[allow(clippy::type_complexity)]
    walks: BTreeMap<(TaskId, u64, TracedFd), (u64, ObjectId, BytePath, BytePath, StoragePath)>,
    routed_chdir: bool,
    routed_start: Option<DirectoryIdentity>,
    working_directories: BTreeMap<TaskId, DirectoryIdentity>,
    storage: Box<dyn Storage>,
    journal: Box<dyn Journal>,
    config: Option<SessionConfig>,
    /// When the lease was last renewed, or bound if it never was.
    renewed_at: Option<std::time::Instant>,
    base: Option<Box<dyn Base>>,
    planned: Option<Plan>,
    pending: Option<Pending>,
    poisoned: bool,
    completed_run: Option<RunId>,
    custody: Option<CustodyState>,
    custody_durable: bool,
    prepared_custody: Option<(CustodyFinishProof, DurabilityReceipt, Sequence)>,
    completed_custody: Option<(CustodyFinishProof, FinishRunReceipt)>,
    serial: u64,
    last_committed: Sequence,
    pages: BTreeMap<Vec<u8>, (StoragePath, Vec<DirectoryEntry>)>,
    session: u64,
    directory_encoder: Option<Box<dyn DirectoryEncoder>>,
    directories: BTreeMap<DirectoryKey, Listing>,
    used_operations: BTreeSet<OperationId>,
    readlink_buffer: Option<(u64, u32)>,
    stat_encoder: Option<Box<dyn StatEncoder>>,
    /// The routing binding for the next resolution. See [`RoutedRequest`].
    routed_request: Option<RoutedRequest>,
    /// A routed `Open` that `resolve` planned and `prepare` has yet to complete.
    ///
    /// Two stages because the object's identity is not knowable at the first one:
    /// a creating open has no object until `prepare` makes it. `resolve` records
    /// what it decided, `prepare` reads the materialised object's identity and
    /// turns this into [`Self::routed_descriptor`]. Both are cleared at the head
    /// of every `resolve`, so neither can describe an earlier operation.
    routed_open: Option<(TracedFd, OpenFlags, BytePath)>,
    /// What the last routed `Open` bound, for the caller's descriptor table.
    routed_descriptor: Option<(TracedFd, FdState)>,
    /// The metadata the last routed `Fstat` resolved to, for the caller's ABI to
    /// encode. Cleared at the head of every `resolve` beside the two above, so
    /// it can never describe an earlier operation.
    routed_stat: Option<BlobStat>,
    /// The absolute logical directory the last routed `Chdir` resolved to, for
    /// the caller to make this process's working directory.
    ///
    /// The third member of the `routed_descriptor` / `routed_stat` family, read
    /// the same way and for the same reason: the namespace resolves *which*
    /// directory the operand names, and only the caller owns
    /// [`umbra_core::ProcessContext`] to put it in. `fchdir`'s sibling effect
    /// needs no channel like this because its answer is already in the caller's
    /// hands -- the descriptor's own binding carries a `logical_path` -- while a
    /// `chdir` operand has been through symlink expansion and whiteout
    /// traversal that only this engine performed.
    ///
    /// Cleared at the head of every `resolve` beside the three above, so it can
    /// never describe an earlier operation.
    routed_cwd: Option<BytePath>,
    /// The file's end after the append write being resolved. Cleared like the
    /// ones above.
    routed_end: Option<u64>,
    /// Set by `whiteouted()` whenever a marker hid a component during the current
    /// `resolve`. Reset at the top of every `resolve`, read only inside that same
    /// call, through `hidden_or`. It is the difference between "the namespace
    /// knows nothing is here" (resuming the tracee's own syscall is equivalent)
    /// and "the namespace deliberately hides a base object that still exists on
    /// the host" (resuming would reveal it — #49). `lookup()` consults
    /// `whiteouted()` only when the shadow has no object, so a set latch during a
    /// resolve that ends NotFound-shaped means a whiteout is why. A resolve that
    /// touches a whiteout yet still succeeds leaves it set but unread until the
    /// next reset. Stale sets from lookups outside `resolve` are harmless: the
    /// reset precedes every read.
    whiteout_hit: bool,
    resolved_local_path: Option<StoragePath>,
    local_descriptors: bool,
    // Live store directory -> base directory, independent of path spelling.
    local_directory_origins: BTreeMap<ObjectId, ObjectId>,
    // A read-only open may predate the first writable open of this name.
    // Only a completed copy of that exact object can bridge the two IDs.
    routed_copies: BTreeMap<Vec<u8>, (ObjectId, ObjectId)>,
    // The server can recycle a file ID while an unlinked description survives.
    // Reopens share the committed creation until the name is retired.
    routed_creations: BTreeMap<Vec<u8>, OperationId>,
    resolved_local_destination: Option<Result<BytePath>>,
}
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
impl Overlay {
    fn follow_final(operation: &FsOp) -> bool {
        match operation {
            FsOp::Open { flags, .. } => !(flags.no_follow || flags.create && flags.exclusive),
            FsOp::Stat { follow, .. } => *follow,
            // Following is the POSIX default for both; the decoded flag says so
            // explicitly, so neither may inherit the nofollow default below.
            FsOp::Access { flags, .. } => flags.follow,
            FsOp::Fchownat { flags, .. } => flags.follow,
            // Following is the POSIX default here too, and `FSOPT_NOFOLLOW` is
            // what `AT_SYMLINK_NOFOLLOW` became by the time the decode saw it.
            FsOp::SetTimes { follow, .. } => *follow,
            _ => false,
        }
    }

    /// Persist a sequenced failure for the current managed generation. Stale
    /// evidence is rejected before append; accepted failure blocks completion.
    pub fn fail_custody(&mut self, record: CustodyRecord) -> Result<Sequence> {
        if !matches!(&record.state, CustodyPhase::Failed { reason } if !reason.is_empty()) {
            return Err(error(
                ErrorKind::InvalidInput,
                "expected attributable custody failure",
            ));
        }
        let sequence = self.persist_custody(record)?;
        self.poisoned = true;
        Ok(sequence)
    }

    /// Persist a managed generation before the caller may send GO.
    /// The managed supervisor uses this durable boundary before target launch.
    pub fn arm_custody(&mut self, record: CustodyRecord) -> Result<Sequence> {
        self.idle()?;
        if !matches!(record.state, CustodyPhase::Armed { .. }) {
            return Err(error(
                ErrorKind::InvalidState,
                "arming requires Armed phase",
            ));
        }
        if self
            .custody
            .as_ref()
            .is_some_and(CustodyState::recovery_only)
            || self.planned.is_some()
        {
            return Err(error(
                ErrorKind::InvalidState,
                "custody already armed or operation planned",
            ));
        }
        self.persist_custody(record)
    }

    fn persist_custody(&mut self, record: CustodyRecord) -> Result<Sequence> {
        let config = self.config()?;
        let next = CustodyState::transition(
            self.custody.as_ref(),
            config.context.run_id,
            config.lease.epoch,
            &record,
        )?;
        let operation = config.context.operation_id;
        self.custody_durable = false;
        match self.record(operation, JournalPayload::Custody(record), true) {
            Ok(sequence) => {
                self.custody = Some(next);
                self.custody_durable = true;
                Ok(sequence)
            }
            Err(e) => {
                // An append or flush error may have persisted the transition.
                // Retain its custody obligation even without an acknowledgement.
                if !self
                    .custody
                    .as_ref()
                    .is_some_and(CustodyState::recovery_only)
                {
                    self.custody = Some(next);
                }
                self.poisoned = true;
                Err(e)
            }
        }
    }

    /// Flush data and prepare an exact terminal decision while retaining the
    /// writer claim. Ordinary namespace operations stop after preparation.
    pub fn prepare_finish(&mut self, proof: CustodyFinishProof) -> Result<Sequence> {
        if !self.poisoned || self.completed_custody.is_some() {
            if let Some((prepared, _, sequence)) = &self.prepared_custody {
                return if prepared == &proof {
                    Ok(*sequence)
                } else {
                    Err(error(
                        ErrorKind::InvalidState,
                        "custody certificate changed",
                    ))
                };
            }
        }
        // A stopped local thread may never report its file call's exit. Keep
        // the usual idle check for every other session, including failed ones.
        let interrupted = self.pending.as_ref().filter(|_| {
            self.local_descriptors
                && self.custody_durable
                && !self.poisoned
                && self.prepared_custody.is_none()
        });
        if interrupted.is_some() {
            self.config()?;
        } else {
            self.idle()?;
        }
        if self.planned.is_some()
            || !proof.ledger_final
            || !proof.provider_collected
            || !proof.creators_terminal
            || !proof.cleanup_confirmed
        {
            return Err(error(
                ErrorKind::InvalidState,
                "incomplete custody certificate",
            ));
        }
        let prior = self
            .custody
            .as_ref()
            .ok_or_else(|| error(ErrorKind::InvalidState, "custody is not armed"))?;
        if prior.record.generation != proof.generation
            || !matches!(prior.record.state, CustodyPhase::Armed { .. })
        {
            return Err(error(
                ErrorKind::InvalidState,
                "wrong custody generation or phase",
            ));
        }
        let mut next = prior.record.clone();
        next.sequence = next
            .sequence
            .checked_add(1)
            .ok_or_else(|| error(ErrorKind::InvalidState, "custody sequence exhausted"))?;
        if let Some(pending) = interrupted {
            // Check room for Complete as well as FinishPrepared before touching
            // the store. Only the recorded outcome can justify commit or undo.
            next.sequence
                .checked_add(1)
                .ok_or_else(|| error(ErrorKind::InvalidState, "custody sequence exhausted"))?;
            let id = pending.id;
            match pending.outcome {
                Some(OperationOutcome::Success { .. }) => {
                    self.commit(id)?;
                }
                Some(OperationOutcome::Failure(errno)) => {
                    self.abort(id, &AbortReason::KernelRefused(errno))?;
                }
                // For an unknown change abort records recovery and refuses
                // finish. A read can be cancelled only if it has no effects.
                None if pending.plan.mutation || pending.rollback.is_empty() => {
                    self.abort(id, &AbortReason::Cancelled)?;
                }
                None => return Err(error(ErrorKind::InvalidState, "unexpected read effects")),
            }
            self.idle()?;
        }
        next.state = CustodyPhase::FinishPrepared {
            certificate: proof.certificate,
            root_result: proof.root_result,
        };
        self.send_all()?;
        let context = self.context()?;
        let durability = self.storage.flush(&FlushRequest {
            context,
            scope: FlushScope::EntireRun,
        })?;
        let config = self.config()?;
        if durability.run_id != config.context.run_id
            || durability.writer_epoch != config.lease.epoch
            || durability.durability == Durability::None
            || durability.scope != FlushScope::EntireRun
        {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid storage durability receipt",
            ));
        }
        self.sent_all()?;
        let sequence = self.persist_custody(next)?;
        self.prepared_custody = Some((proof, durability, sequence));
        Ok(sequence)
    }

    /// Commit the prepared decision durably before releasing writer authority.
    /// A lost acknowledgement is resolved by replaying this exact generation.
    pub fn commit_custody(&mut self, proof: &CustodyFinishProof) -> Result<FinishRunReceipt> {
        if let Some((completed, receipt)) = &self.completed_custody {
            return if completed == proof {
                Ok(receipt.clone())
            } else {
                Err(error(
                    ErrorKind::InvalidState,
                    "custody certificate changed",
                ))
            };
        }
        if self.poisoned {
            return Err(error(ErrorKind::InvalidState, "custody requires recovery"));
        }
        let (prepared, durability, _) = self
            .prepared_custody
            .as_ref()
            .ok_or_else(|| error(ErrorKind::InvalidState, "custody finish is not prepared"))?;
        if prepared != proof {
            return Err(error(
                ErrorKind::InvalidState,
                "custody certificate changed",
            ));
        }
        let durability = durability.clone();
        let mut next = self
            .custody
            .as_ref()
            .expect("prepared custody")
            .record
            .clone();
        next.sequence = next
            .sequence
            .checked_add(1)
            .ok_or_else(|| error(ErrorKind::InvalidState, "custody sequence exhausted"))?;
        next.state = CustodyPhase::Complete {
            certificate: proof.certificate,
        };
        let lease = self.config()?.lease.clone();
        let completed_through = self.persist_custody(next)?;
        self.poisoned = true;
        self.completed_run = Some(lease.run_id);
        let mut cleanup: Result<()> = Ok(());
        for result in [
            self.views.remove(),
            self.journal.close(),
            self.storage.release_writer(&lease),
            self.storage.close_run(),
        ] {
            if let Err(e) = result {
                match &mut cleanup {
                    Ok(()) => cleanup = Err(e),
                    Err(primary) => primary.context.push_str(&format!("; {e}")),
                }
            }
        }
        self.clear_prefixes();
        self.config = None;
        self.base = None;
        cleanup?;
        let receipt = FinishRunReceipt {
            run_id: lease.run_id,
            durability,
            completed_through,
        };
        self.completed_custody = Some((proof.clone(), receipt.clone()));
        Ok(receipt)
    }

    /// Inject contracts without selecting, opening, or acquiring a backend.
    pub fn new(storage: Box<dyn Storage>, journal: Box<dyn Journal>) -> Self {
        Self {
            storage,
            journal,
            config: None,
            base: None,
            planned: None,
            pending: None,
            poisoned: false,
            completed_run: None,
            custody: None,
            custody_durable: false,
            prepared_custody: None,
            completed_custody: None,
            serial: 0,
            last_committed: Sequence(0),
            pages: BTreeMap::new(),
            session: NEXT_SESSION.fetch_add(1, Ordering::Relaxed),
            directory_encoder: None,
            directories: BTreeMap::new(),
            used_operations: BTreeSet::new(),
            protected_maps: BTreeSet::new(),
            views: views::Views::default(),
            kept_request: None,
            readlink_buffer: None,
            stat_encoder: None,
            routed_request: None,
            routed_open: None,
            routed_descriptor: None,
            routed_stat: None,
            routed_cwd: None,
            routed_end: None,
            name_generation: 0,
            prefix_misses: Default::default(),
            prefix_scope: None,
            checking_prefixes: false,
            planned_prefix_open: false,
            last_base_read: None,
            renewed_at: None,
            planned_base_read: None,
            walks: BTreeMap::new(),
            routed_chdir: false,
            routed_start: None,
            working_directories: BTreeMap::new(),
            whiteout_hit: false,
            resolved_local_path: None,
            local_descriptors: false,
            local_directory_origins: BTreeMap::new(),
            routed_copies: BTreeMap::new(),
            routed_creations: BTreeMap::new(),
            resolved_local_destination: None,
        }
    }
    /// Report the injected storage capabilities without claiming qualification.
    pub fn storage_capabilities(&self) -> StorageCapabilities {
        self.storage.capabilities()
    }
    /// Return ownership without flushing, closing, or asserting clean handoff.
    pub fn into_backends(self) -> (Box<dyn Storage>, Box<dyn Journal>) {
        (self.storage, self.journal)
    }
    fn config(&self) -> Result<&SessionConfig> {
        self.config
            .as_ref()
            .ok_or_else(|| error(ErrorKind::InvalidState, "namespace is not bound"))
    }
    fn idle(&self) -> Result<()> {
        self.config()?;
        if self.poisoned || self.pending.is_some() || self.prepared_custody.is_some() {
            return Err(error(
                ErrorKind::InvalidState,
                "transaction pending or recovery required",
            ));
        }
        Ok(())
    }
    fn context(&mut self) -> Result<RequestContext> {
        let mut context = self.config()?.context.clone();
        self.serial += 1;
        // One logical transaction issues several storage requests: a copy-up, its
        // parent directories, the create itself. A backend may bind an operation
        // ID to the one idempotency key it was first used with and refuse a
        // second, different request under it, so each request gets its own
        // derived identity. The transaction's own ID still seeds the derivation,
        // keeping requests attributable to the operation the journal recorded.
        let seed = self.pending.as_ref().map_or(context.operation_id, |p| p.id);
        context.operation_id = seed.derive(self.session, self.serial);
        context.idempotency_key.0 = format!(
            "{}/{}/{}",
            context.idempotency_key.0, self.session, self.serial
        );
        Ok(context)
    }
    fn base(&mut self) -> &mut dyn Base {
        self.base.as_mut().expect("bound base").as_mut()
    }
    fn clear_prefixes(&mut self) {
        self.prefix_misses.clear();
        self.prefix_scope = None;
        self.planned_prefix_open = false;
    }

    fn prefix_writer_matches(&self) -> bool {
        let (Some((binding, writer, epoch, _, generation)), Some(config)) =
            (&self.prefix_scope, &self.config)
        else {
            return false;
        };
        *generation == self.name_generation
            && binding == &config.binding
            && binding.run_id == config.context.run_id
            && binding.run_id == config.lease.run_id
            && binding
                .admitted_writer
                .as_ref()
                .is_none_or(|id| id == writer)
            && writer == &config.lease.writer_id
            && *epoch == config.lease.epoch
            && Some(*epoch) == config.context.writer_epoch
    }

    fn start_prefixes(&mut self, root: &BytePath) -> bool {
        #[cfg(feature = "descriptor-work")]
        if std::env::var_os("UMBRA_PREFIX_CONTROL").is_some_and(|v| v == "1") {
            return false;
        }
        if !self.prefix_writer_matches()
            || self
                .prefix_scope
                .as_ref()
                .is_none_or(|scope| &scope.3 != root)
        {
            self.clear_prefixes();
            let config = self.config.as_ref().expect("idle session");
            self.prefix_scope = Some((
                config.binding.clone(),
                config.lease.writer_id.clone(),
                config.lease.epoch,
                root.clone(),
                self.name_generation,
            ));
        }
        self.prefix_writer_matches()
    }

    fn shadow_stat(&mut self, path: &StoragePath) -> Result<Option<BlobStat>> {
        self.prefix_stat(path, path.anchor() == StorageAnchor::Root)
    }

    fn prefix_stat(&mut self, path: &StoragePath, eligible: bool) -> Result<Option<BlobStat>> {
        let remember =
            self.checking_prefixes && eligible && (1..=4096).contains(&path.as_bytes().len());
        if remember && self.prefix_misses.contains(path) {
            return Ok(None);
        }
        let context = self.context()?;
        let stat = absent(self.storage.stat(&context, path))?;
        if remember && stat.is_none() {
            if self.prefix_misses.len() == 4096 {
                self.prefix_misses.clear();
            }
            self.prefix_misses.insert(path.clone());
        }
        Ok(stat)
    }
    // Hex-encode each byte component, splitting long encodings to stay below NAME_MAX.
    // A terminal .wh distinguishes a whiteout from directory prefixes.
    fn marker(path: &StoragePath) -> Result<StoragePath> {
        let mut bytes = b"whiteouts".to_vec();
        for component in path
            .as_bytes()
            .split(|b| *b == b'/')
            .filter(|c| !c.is_empty())
        {
            let encoded: String = component.iter().map(|b| format!("{b:02x}")).collect();
            bytes.extend_from_slice(b"/c");
            for chunk in encoded.as_bytes().chunks(120) {
                bytes.push(b'/');
                bytes.extend_from_slice(chunk);
            }
        }
        bytes.extend_from_slice(b"/.wh");
        StoragePath::new(StorageAnchor::Control, bytes)
    }
    fn whiteouted(&mut self, path: &StoragePath) -> Result<bool> {
        self.walk_hidden(path, &mut None)
    }
    fn walk_hidden(&mut self, path: &StoragePath, facts: &mut Option<WalkFacts>) -> Result<bool> {
        let mut prefix = root(b"")?;
        for component in path
            .as_bytes()
            .split(|b| *b == b'/')
            .filter(|c| !c.is_empty())
        {
            prefix = join(&prefix, component)?;
            if facts.as_ref().is_some_and(|f| f.clear.contains(&prefix)) {
                continue;
            }
            if self.marker_present(&prefix)? {
                return Ok(true);
            }
            if let Some(f) = facts {
                f.clear.insert(prefix.clone());
            }
        }
        Ok(false)
    }
    fn marker_present(&mut self, path: &StoragePath) -> Result<bool> {
        let marker = Self::marker(path)?;
        if self
            .prefix_stat(&marker, !path.as_bytes().is_empty())?
            .is_some()
        {
            // Latch here, the one place a whiteout is ever detected, so no
            // NotFound-shaped resolve — final component or whiteouted
            // ancestor — can miss that a marker is the reason. See the field
            // comment and `hidden_or`.
            self.whiteout_hit = true;
            return Ok(true);
        }
        Ok(false)
    }
    /// A `NotFound` the overlay produced *because a whiteout hides a base object*
    /// is a decision, not a failed lookup: the base object is still on the host,
    /// so handing the error to the supervisor makes it resume the tracee's own
    /// unrewritten syscall and reveal the file (#49). Deny it with ENOENT instead.
    /// A truly-absent NotFound keeps the error, whose resume is equivalent to the
    /// answer the namespace predicts because the base *is* the host filesystem.
    /// Mutating operations are untouched: they have no resume escape in the
    /// supervisor and every other resolve error already ends the run, so the
    /// `!mutation` guard is what confines this to the non-mutating path.
    ///
    /// The link-loop arm below is the one exception to that "every other", and it
    /// is deliberately not `!mutation`-gated: a denial mutates nothing, and the
    /// `O_NOFOLLOW` leaf refusal answers a mutating open the same way.
    fn hidden_or(&self, e: UmbraError, mutation: bool) -> Result<ResolvedAction> {
        // **A link loop is the program's own doing, so the program gets it back**
        // (#177 item (a)). The errno carries the value -- `walk` attached it at
        // the refusal -- and this is only the gate, which is why no number is
        // written here. Routing the *kind* to a number at this end is what would
        // have reproduced #167 under a new name.
        //
        // **Gated on the kind and not on the errno alone**, which is the same
        // narrowing the `NotFound` comment above describes. `resolve_path_follow`
        // reaches the backing store, and every `Storage` implementation attaches
        // the host's errno to its io errors, so an errno-only predicate here
        // would answer the tracee for an unreachable store, a stale handle or a
        // backing-store `EIO`. None of those is the program's problem and they
        // all still stop the run.
        if e.kind == ErrorKind::SymlinkLoop {
            if let Some(errno) = e.errno {
                return Ok(ResolvedAction::Deny(errno));
            }
        }
        if e.kind != ErrorKind::NotFound {
            return Err(e);
        }
        if !mutation && self.whiteout_hit {
            return Ok(ResolvedAction::Deny(Errno::ENOENT));
        }
        // A routed run answers its own `ENOENT`, and this is the *only* place a
        // routed name-resolution failure becomes one.
        //
        // The caller cannot fall back to resuming the tracee's own syscall the
        // way a rewrite-backed run does: for a routed operation that syscall is
        // umbra's reserved trap, which Darwin's `nosys` answers `ENOSYS` while
        // posting `SIGSYS`. So the refusal has to be produced here.
        //
        // **Here, and not by matching `NotFound` in the caller**, which is the
        // narrowing this is. An earlier shape caught any `NotFound` a routed
        // `resolve` returned, which also caught one raised by `Storage` for an
        // object the journal says it committed -- a namespace/store disagreement
        // reported to the program as an ordinary missing file. Those still
        // propagate and still stop the run; only a name that does not resolve
        // reaches this line.
        if self.routed()? {
            return Ok(ResolvedAction::Deny(Errno::ENOENT));
        }
        Err(e)
    }
    fn lookup(&mut self, path: &StoragePath) -> Result<(BlobStat, bool)> {
        self.walk_lookup(path, &mut None)
    }
    fn walk_lookup(
        &mut self,
        path: &StoragePath,
        facts: &mut Option<WalkFacts>,
    ) -> Result<(BlobStat, bool)> {
        if path.anchor() != StorageAnchor::Root {
            return Err(error(ErrorKind::Denied, "control is not tracee-visible"));
        }
        let shadow = if let Some(f) = facts.as_mut() {
            match f.shadow.entry(path.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.get().clone(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(self.shadow_stat(path)?).clone()
                }
            }
        } else {
            self.shadow_stat(path)?
        };
        let found = if let Some(stat) = shadow {
            let context = self.context()?;
            (logical_stat(self.storage.as_mut(), &context, stat)?, true)
        } else {
            if self.walk_hidden(path, facts)? {
                return Err(error(ErrorKind::NotFound, "logical path is whiteouted"));
            }
            // A relative walk can create a shadow-only subtree deeper than a
            // single host pathname. Prove a missing base parent before asking
            // the host to stat an unrepresentable full name.
            if self.routed_start.is_some() && path.as_bytes().len() >= 1023 {
                let mut prefix = root(b"")?;
                for component in path.as_bytes().split(|b| *b == b'/') {
                    prefix = join(&prefix, component)?;
                    if prefix.as_bytes().len() >= 1023 {
                        break;
                    }
                    self.base().stat(&prefix)?;
                }
            }
            let stat = self.base().stat(path)?;
            (self.viewed(path, stat)?, false)
        };
        Ok(found)
    }
    fn directory(&mut self, path: &StoragePath) -> Result<()> {
        self.walk_directory(path, &mut None)
    }
    fn walk_directory(&mut self, path: &StoragePath, facts: &mut Option<WalkFacts>) -> Result<()> {
        if self.walk_lookup(path, facts)?.0.kind != ObjectKind::Directory {
            return Err(error(
                ErrorKind::InvalidPath,
                "path component is not a directory",
            ));
        }
        Ok(())
    }
    /// Resolve byte components from logical cwd or a tracked directory descriptor.
    /// Parent traversal above ProcessContext::root fails, including absolute paths.
    /// Only a program's own operand in a routed run stays at `/` instead; see
    /// `resolve_path_follow`.
    pub fn resolve_path(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        path: &BytePath,
        create_parents: bool,
    ) -> Result<StoragePath> {
        self.resolve_path_from(context, dir, path, create_parents, true, false)
    }
    fn resolve_path_follow(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        path: &BytePath,
        create_parents: bool,
        follow_final: bool,
    ) -> Result<StoragePath> {
        // A `..` part met at `/` stays at `/`, as on macOS, for a program's operand
        // in a routed run (#590). `walk` applies this only while the process root is
        // `/`. The start folder of a relative operand still refuses it.
        let stay = self.routed()?;
        self.resolve_path_from(context, dir, path, create_parents, follow_final, stay)
    }
    fn resolve_path_from(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        path: &BytePath,
        create_parents: bool,
        follow_final: bool,
        stay_at_root: bool,
    ) -> Result<StoragePath> {
        self.idle()?;
        if path.as_bytes().is_empty() {
            return Err(error(ErrorKind::NotFound, "empty path"));
        }
        let mut facts = (self.routed_chdir && self.routed()?).then(WalkFacts::default);
        let logical_root = absolute_components(&context.root)?;
        // The process root is a trusted canonical boundary, never a link alias.
        for n in 0..=logical_root.len() {
            self.walk_directory(&root(&logical_root[..n].join(&b'/'))?, &mut facts)?;
        }
        let mut expansions = 0;
        let parts = if path.as_bytes().first() == Some(&b'/') {
            logical_root.clone()
        } else {
            let (anchor, expected) = match dir {
                DirRef::Cwd => match self.working_directories.get(&context.task).cloned() {
                    Some(binding) => {
                        let verified = self.verified_directory(&binding)?.ok_or_else(|| {
                            error(ErrorKind::StaleHandle, "relative access from deleted cwd")
                        })?;
                        (logical(&verified)?, Some(binding.object))
                    }
                    None => (context.cwd.clone(), None),
                },
                DirRef::Fd(fd) => {
                    let state = context
                        .fds
                        .get(&fd)
                        .ok_or_else(|| error(ErrorKind::StaleHandle, "unknown dirfd"))?;
                    if !state.directory {
                        return Err(error(ErrorKind::InvalidPath, "dirfd is not a directory"));
                    }
                    let name = state.logical_path.clone().ok_or_else(|| {
                        error(ErrorKind::StaleHandle, "dirfd has no logical anchor")
                    })?;
                    (name, Some(state.object))
                }
            };
            let parts = absolute_components(&anchor)?;
            if !parts.starts_with(&logical_root) {
                return Err(error(ErrorKind::InvalidPath, "anchor outside logical root"));
            }
            let suffix = if parts.len() == logical_root.len() {
                BytePath::new(b".".to_vec())?
            } else {
                BytePath::new(parts[logical_root.len()..].join(&b'/'))?
            };
            let anchored = self.walk(
                logical_root.clone(),
                &logical_root,
                &suffix,
                false,
                true,
                false,
                &mut expansions,
                &mut facts,
            )?;
            self.walk_directory(&anchored, &mut facts)?;
            if let Some(object) = expected {
                let (current, in_store) = self.walk_lookup(&anchored, &mut facts)?;
                let materialized = (self.local_descriptors || matches!(dir, DirRef::Cwd))
                    && in_store
                    && self.local_directory_origins.get(&current.object_id) == Some(&object);
                if current.object_id != object && !materialized {
                    return Err(error(ErrorKind::StaleHandle, "dirfd identity changed"));
                }
            }
            absolute_components(&logical(&anchored)?)?
        };
        self.walk(
            parts,
            &logical_root,
            path,
            create_parents,
            follow_final,
            stay_at_root,
            &mut expansions,
            &mut facts,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        mut parts: Vec<Vec<u8>>,
        logical_root: &[Vec<u8>],
        path: &BytePath,
        create_parents: bool,
        follow_final: bool,
        stay_at_root: bool,
        expansions: &mut usize,
        facts: &mut Option<WalkFacts>,
    ) -> Result<StoragePath> {
        let mut queue: VecDeque<Vec<u8>> = path
            .as_bytes()
            .split(|b| *b == b'/')
            .map(<[u8]>::to_vec)
            .collect();
        while let Some(component) = queue.pop_front() {
            match component.as_slice() {
                b"" | b"." => {}
                b".." => {
                    if parts.len() == logical_root.len()
                        && !(stay_at_root && logical_root.is_empty())
                    {
                        return Err(error(ErrorKind::InvalidPath, "parent escapes logical root"));
                    }
                    parts.pop();
                }
                name => {
                    parts.push(name.to_vec());
                    let prefix = root(&parts.join(&b'/'))?;
                    if let Some((stat, shadow)) = absent(self.walk_lookup(&prefix, facts))? {
                        if stat.kind == ObjectKind::LogicalSymlink
                            && (follow_final || !queue.is_empty())
                        {
                            *expansions += 1;
                            if *expansions > MAX_SYMLINK_EXPANSIONS {
                                // A distinct kind, not a distinguishing
                                // message: the platform answers a link loop
                                // with its own native errno, and containment
                                // failures must not be mistaken for one.
                                //
                                // **The errno rides on the error because that
                                // is what makes it answerable.** The kind alone
                                // is inert: the supervisor does not unwrap
                                // errnos from a `resolve` failure, so nothing
                                // downstream turns this into a tracee answer,
                                // and the bound ended the run until #177 item
                                // (a). `hidden_or` converts it: the kind gates
                                // the arm, the errno supplies the number. A
                                // kind-to-number map at the translator is what
                                // would have reproduced #167 under a new name.
                                //
                                // 62 is `ELOOP` on Darwin, spelled at the
                                // refusal and not at the translator so the one
                                // platform number lives with the one refusal,
                                // which is the idiom `Overlay::resolve` uses
                                // for the `O_NOFOLLOW` leaf #167 answers.
                                return Err(error(
                                    ErrorKind::SymlinkLoop,
                                    "symlink expansion limit exceeded",
                                )
                                .with_errno(Errno(62)));
                            }
                            if let Some(f) = facts {
                                *f = WalkFacts::default();
                            }
                            let target = self.target(&prefix, &stat, shadow)?;
                            if target.as_bytes().is_empty() {
                                return Err(error(ErrorKind::NotFound, "empty symlink target"));
                            }
                            parts.pop();
                            if target.as_bytes().first() == Some(&b'/') {
                                parts = logical_root.to_vec();
                            }
                            for part in target.as_bytes().split(|b| *b == b'/').rev() {
                                queue.push_front(part.to_vec());
                            }
                            continue;
                        }
                    }
                }
            }
            if !queue.is_empty() {
                let prefix = root(&parts.join(&b'/'))?;
                match self.walk_directory(&prefix, facts) {
                    Err(e) if create_parents && e.kind == ErrorKind::NotFound => {}
                    other => other?,
                }
            }
        }
        root(&parts.join(&b'/'))
    }
    fn typed_path(&mut self, path: &StoragePath, follow: bool) -> Result<StoragePath> {
        self.idle()?;
        if path.anchor() != StorageAnchor::Root {
            return Err(error(ErrorKind::Denied, "control is not tracee-visible"));
        }
        let mut facts = (self.routed_chdir && self.routed()?).then(WalkFacts::default);
        self.walk_directory(&root(b"")?, &mut facts)?;
        self.walk(
            vec![],
            &[],
            &logical(path)?,
            false,
            follow,
            false,
            &mut 0,
            &mut facts,
        )
    }
    fn target(&mut self, path: &StoragePath, stat: &BlobStat, shadow: bool) -> Result<BytePath> {
        if stat.kind != ObjectKind::LogicalSymlink {
            return Err(error(
                ErrorKind::InvalidInput,
                "readlink target is not a symlink",
            ));
        }
        if !shadow {
            return self.base().read_link(path);
        }
        let context = self.context()?;
        let bytes = read_control(
            self.storage.as_mut(),
            &context,
            &symlink_target(stat.object_id)?,
        )?
        .ok_or_else(|| error(ErrorKind::CorruptJournal, "missing symlink target"))?;
        BytePath::new(bytes)
    }
    fn write_control(&mut self, path: &StoragePath, bytes: &[u8]) -> Result<()> {
        self.create(path, CreateKind::File, 0o600)?;
        let max = self.storage.capabilities().max_io_bytes as usize;
        if max == 0 {
            return Err(error(ErrorKind::ProtocolMismatch, "zero storage I/O limit"));
        }
        let mut offset = 0;
        while offset < bytes.len() {
            if offset > 0 {
                self.renew_between_pieces()?;
            }
            let context = self.context()?;
            let end = bytes.len().min(offset + max.min(MAX_IO_BYTES));
            let count =
                self.storage
                    .write_at(&context, path, offset as u64, &bytes[offset..end])?;
            if count == 0 {
                return Err(error(ErrorKind::Io, "metadata write made no progress"));
            }
            offset += count;
        }
        Ok(())
    }
    /// Materialise a logical symlink: the target blob, the placeholder, and the
    /// backing index keyed on the placeholder's backend object ID.
    ///
    /// Reports what it created so a caller that has to undo it can record the
    /// paths rather than re-derive them. Only the *placeholder's* ancestors are
    /// reported; `write_control`'s own two `parents` walks keep discarding theirs,
    /// for the reason `CreatedSymlink::ancestors` gives.
    fn create_symlink(
        &mut self,
        path: &StoragePath,
        target: &BytePath,
        object: ObjectId,
    ) -> Result<CreatedSymlink> {
        let metadata = symlink_target(object)?;
        let context = self.context()?;
        match read_control(self.storage.as_mut(), &context, &metadata)? {
            Some(existing) if existing != target.as_bytes() => {
                return Err(error(
                    ErrorKind::CorruptJournal,
                    "conflicting logical symlink identity",
                ))
            }
            Some(_) => {}
            None => self.write_control(&metadata, target.as_bytes())?,
        }
        let ancestors = self.create(path, CreateKind::File, 0o444)?;
        let backend = self
            .shadow_stat(path)?
            .expect("created placeholder")
            .object_id;
        let backing_index = symlink_index(backend)?;
        self.renew_between_pieces()?;
        self.write_control(&backing_index, object.0.to_string().as_bytes())?;
        Ok(CreatedSymlink {
            backing_index,
            target_blob: metadata,
            ancestors,
        })
    }
    fn remove_symlink_index(&mut self, path: &StoragePath) -> Result<()> {
        if let Some(stat) = self.shadow_stat(path)? {
            let index = symlink_index(stat.object_id)?;
            if self.shadow_stat(&index)?.is_some() {
                let context = self.context()?;
                self.storage.unlink(&context, &index)?;
            }
        }
        Ok(())
    }
    /// Whether the shadow backend has qualified applying `MetadataUpdate`'s
    /// uid/gid, which is what decides whether the engine carries base ownership
    /// onto a shadow object at all.
    ///
    /// Gating on an advertised name rather than on a backend identity is the
    /// `features` set's documented purpose, and it is what makes this change's
    /// degraded mode provably a no-op: against a backend that does not advertise
    /// the name, no `SetMetadata` is emitted and every materialised object looks
    /// exactly as it did before ownership carry existed.
    fn ownership_fidelity(&self) -> bool {
        self.storage
            .capabilities()
            .features
            .contains(capabilities::STORAGE_OWNERSHIP_FIDELITY_V1)
    }
    /// Whether the shadow backend advertises that a new object takes its
    /// parent directory's identity, so `identity_at` may read a materialised
    /// shadow parent rather than fall back to the shadow root.
    ///
    /// Gated on the advertised name for the same reason as `ownership_fidelity`:
    /// the created-identity rule is the backend's, not the host's, and the
    /// overlay and the storage backend are separately spawned subprocesses, so
    /// only the backend can qualify the claim. A backend that stays silent is
    /// read the old way and its behaviour is byte-identical to before this
    /// name existed.
    fn parent_identity_backend(&self) -> bool {
        self.storage
            .capabilities()
            .features
            .contains(capabilities::STORAGE_PARENT_IDENTITY_V1)
    }
    /// Give a freshly materialised shadow object the ownership of the base
    /// object it shadows, and report whether that actually held.
    ///
    /// `CreateOptions` carries a mode and no uid/gid, so this is necessarily a
    /// second operation: `create` first, ownership after. The window between
    /// them is discussed under `parents` and `copy_up`; it is not new exposure,
    /// because both callers run inside `prepare`, and
    /// [#65](https://github.com/invakid404/umbra/issues/65)'s widening of `bind`
    /// does not make it new exposure either. A crash in that window leaves a
    /// durable `Prepare`
    /// that a reopen classifies rather than refuses, and every intent whose arm
    /// *creates* through this path poisons there (`replay_must_poison`). The
    /// intents that reconcile reach this function only through `copy_up`, whose
    /// materialised objects this contract has accepted as surviving residue
    /// since #56: an object wearing umbra's ownership instead of the base's is
    /// the same divergence a *committed* copy-up leaves behind, not a path the
    /// run did not already expose.
    ///
    /// Two error kinds are **refusals to carry**, not failures, and both leave
    /// the object wearing umbra's ownership and let the operation stand:
    ///
    /// - `Denied` is the privilege answer. A non-root process cannot give an
    ///   object away to another uid, and a base tree owned by root is the
    ///   ordinary case for an overlay, not an exotic one.
    /// - `UnsupportedCapability` is the *store's* answer, and it is the same
    ///   class of refusal arriving under a different kind. An NFS export that
    ///   does not honour SETATTR owner attributes answers `NFS4ERR_NOTSUPP`, and
    ///   a mounted export that cannot chown answers `ENOTSUP`; both land here as
    ///   `UnsupportedCapability`. `umbra-storage-nfs` now qualifies the
    ///   capability with a live probe before advertising it, so this should not
    ///   be reachable there -- but a probe is a measurement at `open_run` and an
    ///   export can change under a live run, and `umbra-storage-nfs-userspace`
    ///   advertises from its capability table rather than from a probe. Treating
    ///   it as fatal would mean a store that merely declines one metadata update
    ///   kills the run.
    ///
    /// Failing on either would mean "you may never overlay a tree you do not
    /// own" or "you may never overlay onto a store that will not chown", and
    /// `parents` runs inside `prepare` where a failure poisons the run -- so
    /// fail-closed would not degrade the session, it would kill it. The object
    /// keeps umbra's ownership, which is byte-for-byte what it had before this
    /// function existed, and the divergence is recorded rather than swallowed.
    ///
    /// `NotImplemented` is deliberately **not** in that set. It names a deferred
    /// or unbound code path rather than a store declining a supported request,
    /// and swallowing it would hide exactly the wiring gap it exists to report.
    /// Every other error propagates exactly as a `create` failure does today.
    ///
    /// This does not weaken the unchanged-ID `Fchownat` guarantee, which is the
    /// one contract a silent fallback could have undermined. `resolve` admits
    /// that sentinel only when `ownership_will_carry` holds, and that predicate
    /// is `(stat.uid, stat.gid) == identity_at(path)` -- the base object already
    /// wears the identity `create` gives the shadow, whether that is the shadow
    /// root's (the fallback) or a materialised shadow parent's (the widening
    /// #84 adds). So on the path where the sentinel was admitted, a refused
    /// carry is a refused *no-op*: the shadow object carries the base's uid and
    /// gid either way, and the ID the tracee asked to leave alone is left alone.
    ///
    /// The carry's own verdict is deliberately **not** returned. The one decision
    /// that depends on it -- whether `resolve` admits an unchanged-ID `Fchownat`
    /// -- has to be made before `prepare` flushes a journal record, which is
    /// before this runs at all, so it is answered ahead of time by
    /// `ownership_will_carry`. A second answer derived here, after the fact,
    /// would be a second source of truth for one question.
    fn carry_ownership(&mut self, path: &StoragePath, owner: (u32, u32)) -> Result<()> {
        if !self.ownership_fidelity() {
            return Ok(());
        }
        let context = self.context()?;
        let result = self.storage.execute(&StorageRequest {
            context,
            operation: StorageOperation::SetMetadata {
                path: path.clone(),
                update: MetadataUpdate {
                    mode: None,
                    uid: Some(owner.0),
                    gid: Some(owner.1),
                    accessed_nanos: None,
                    modified_nanos: None,
                },
            },
        });
        match result {
            Ok(StorageResponse::MetadataSet(_)) => Ok(()),
            Ok(_) => Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid set_metadata response",
            )),
            Err(e) if matches!(e.kind, ErrorKind::Denied | ErrorKind::UnsupportedCapability) => {
                tracing::info!(
                    uid = owner.0,
                    gid = owner.1,
                    error = %e,
                    "shadow object keeps umbra ownership: carrying the base's was refused"
                );
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
    /// The uid/gid this backend gives an object umbra creates with **no
    /// materialised parent** -- i.e. directly under the shadow root.
    ///
    /// Read from the shadow root, which the backend materialised when it opened
    /// the run and which nothing else has chowned. Asking the backend rather
    /// than the host is what keeps this correct for all four of them: tar
    /// answers with its archive convention, the userspace NFS client answers
    /// with whatever the server assigned, and the two kernel-VFS backends answer
    /// with the identity their kernel gives a new object under the root -- which
    /// is the process's own identity on Linux, but on macOS is the process's uid
    /// and the *root directory's* gid, because BSD inherits the parent's gid
    /// unconditionally. It is the backend's answer, not the host's, that a
    /// carried chown has to match, and this is that answer only for the root's
    /// own children; `identity_at` reads a materialised parent instead once one
    /// exists.
    fn shadow_identity(&mut self) -> Result<(u32, u32)> {
        let root = StoragePath::new(StorageAnchor::Root, Vec::new())?;
        let stat = self
            .shadow_stat(&root)?
            .ok_or_else(|| error(ErrorKind::InvalidState, "shadow root is absent"))?;
        Ok((stat.uid, stat.gid))
    }
    /// The shadow path of `path`'s prospective parent directory, or `None` when
    /// `path` names a top-level object whose parent is the anchor root.
    ///
    /// A `None` and a `Some(root)` would give `identity_at` the same answer --
    /// the anchor root always exists and its identity is exactly what
    /// `shadow_identity` reads -- so `None` simply lets the fallback issue the
    /// one stat rather than issuing it twice. Mirrors the inline parent
    /// computation `parents` performs, byte for byte.
    fn parent_of(path: &StoragePath) -> Result<Option<StoragePath>> {
        match path.as_bytes().iter().rposition(|b| *b == b'/') {
            Some(end) => Ok(Some(StoragePath::new(
                path.anchor(),
                path.as_bytes()[..end].to_vec(),
            )?)),
            None => Ok(None),
        }
    }
    /// The uid/gid this backend will give an object umbra creates at `path`.
    ///
    /// **Case A -- the shadow parent already exists** (a sibling was copied up
    /// earlier in the run) and the backend advertises `storage-parent-identity-v1`:
    /// the answer is `shadow_stat` of that parent, an *observation* of the
    /// identity a new child under it will inherit. Exact, because it is a fact
    /// the run has already produced, not a guess about one it might.
    ///
    /// The caller compares the full `(uid, gid)` pair against this, even though
    /// a kernel-VFS backend inherits only the parent's gid and gives the child
    /// the creating process's euid for uid (tar inherits both). That stays exact
    /// on the strength of the premise `STORAGE_PARENT_IDENTITY_V1` records and a
    /// future advertiser must preserve: a shadow parent wears a uid other than
    /// the creator's euid only after a *successful*, hence privileged, carry --
    /// under which the child's own carry also succeeds -- so the pair can differ
    /// on uid only where the carry it gates is guaranteed anyway.
    ///
    /// **Case B -- the shadow parent is not yet materialised, or the backend
    /// does not advertise the name:** falls back to `shadow_identity` -- today's
    /// exact answer.
    ///
    /// The split is the whole point, and it is a soundness constraint, not an
    /// optimisation. At `resolve` time the shadow parent *usually does not exist
    /// yet* (`parents` materialises the shadow ancestor chain inside `prepare`,
    /// after the predicate has answered). Predicting its eventual identity from
    /// the **base** parent would fail open: `parents` carries the base owner
    /// onto the new shadow ancestor with `carry_ownership`, which **swallows a
    /// `Denied` carry**, so a base parent owned by a uid umbra cannot take would
    /// be predicted as the shadow parent's identity, the sentinel admitted, the
    /// durable `Chown` flushed -- and then the carry refused and the object left
    /// wearing umbra's identity, a silent re-owning with a journal record saying
    /// otherwise. Reading the *shadow* parent (which exists only once a real
    /// carry has already decided its identity) or falling back to the root
    /// cannot make that mistake: the widening happens only against an identity
    /// that is already a fact.
    fn identity_at(&mut self, path: &StoragePath) -> Result<(u32, u32)> {
        if self.parent_identity_backend() {
            if let Some(parent) = Self::parent_of(path)? {
                if let Some(stat) = self.shadow_stat(&parent)? {
                    return Ok((stat.uid, stat.gid));
                }
            }
        }
        self.shadow_identity()
    }
    /// Whether materialising `stat`'s object at `path` in the shadow will leave
    /// it wearing the base's ownership -- answered *before* the materialisation
    /// happens.
    ///
    /// `resolve` has to decide the `Fchownat` sentinel question before `prepare`
    /// flushes a `JournalIntent::Chown`, so it cannot wait for the carry and
    /// read the result. It predicts instead, and the prediction is sound rather
    /// than optimistic: it admits the sentinel only where the base object
    /// already wears the identity the shadow `create` would give it anyway, so a
    /// refused carry there is a refused *no-op*. `identity_at` supplies that
    /// identity -- the materialised shadow parent's where one exists, the shadow
    /// root's otherwise -- so the comparison widens against an observation and
    /// never against a prediction. Anything else (another user's object, a
    /// root-owned tree) may or may not be permitted, cannot be known without
    /// trying, and so answers `false` and keeps the refusal. That is per object,
    /// which is what privilege to chown actually is: umbra may own one base file
    /// and not the one beside it.
    fn ownership_will_carry(&mut self, stat: &BlobStat, path: &StoragePath) -> Result<bool> {
        if !self.ownership_fidelity() {
            return Ok(false);
        }
        Ok((stat.uid, stat.gid) == self.identity_at(path)?)
    }
    /// Materialise the shadow parent directories of `path`, returning the ones
    /// that were *logical* creations, in walk (root-to-leaf) order.
    ///
    /// The answer used to be shadow-shaped: decided by `shadow_stat` alone, so an
    /// ancestor that already existed in the base but had not been copied up yet
    /// was reported as created, and the since-retired `Pending.created` latch
    /// inherited the over-approximation. That is what made a refused cross-path rename onto a
    /// base-only destination parent poison rather than reconcile — named in the
    /// README as #53 under-delivering, and held in place by the missing rollback
    /// [#55](https://github.com/invakid404/umbra/issues/55) tracks.
    ///
    /// It is now logical, and the evidence was already being gathered and
    /// discarded: `shadow_parent_mode` stats the base for the *mode*
    /// ([#56](https://github.com/invakid404/umbra/issues/56)) and carries a
    /// `WhiteoutScan` across the walk, which is exactly what separates
    /// "materialised a shadow over a base directory the run already exposes"
    /// from "created a directory that logically did not exist". Only the second
    /// is reported here. A caller that records the answer gets the ancestor
    /// removed on a reconciled abort; one that discards it leaves the ancestor
    /// standing, which is the right answer for both — see below:
    ///
    /// | evidence | verdict |
    /// |---|---|
    /// | base holds a directory, no whiteout hides it | shadow of an existing directory — not a creation |
    /// | a whiteout hides it | the base directory is logically deleted; this is a new one |
    /// | the base holds nothing, or not a directory | a genuine logical creation |
    /// | the base stat failed | evidence unavailable — report it, and remove it |
    ///
    /// The last row used to read "fail closed", and
    /// [#64](https://github.com/invakid404/umbra/issues/64) **retired it rather
    /// than reversing it**. `shadow_parent_mode` deliberately swallows base
    /// errors, because propagating one would fail a `create` that succeeds today
    /// and would take `commit` — and with it #53's reconciliation — down; the
    /// creation decision therefore had to guess what the swallow hid, and guessed
    /// "a creation", because a directory could not be removed and a wrong guess
    /// the other way would publish a phantom path forever. Removal makes the
    /// guess unnecessary under *both* readings: if the base does hold a directory
    /// at that name, the shadow was a benign uncopied shadow and removing it is
    /// harmless; if it holds nothing, the shadow was a phantom and removing it is
    /// required. The mode half of the swallow is untouched.
    ///
    /// The answer is **returned, never pushed**, and the decision of what to do
    /// with it belongs to the caller. Three of `create`'s callers — `copy_up`,
    /// `write_control` and `set_whiteout` — reach this walk while deliberately
    /// keeping their own object off `Pending.rollback`, and so must discard the
    /// verdict too: queueing an ancestor from here would queue a directory whose
    /// contents are not queued, and the `rmdir` would meet `ENOTEMPTY`.
    ///
    /// That is the test a new `create` caller has to apply, and it is about the
    /// *object*, not the caller: **record the ancestors exactly when the object
    /// under them is recorded.** `create_symlink` was a fourth discarder until
    /// [#69](https://github.com/invakid404/umbra/issues/69) and is no longer one,
    /// because its object is now recorded — but only on one of its two paths, so
    /// it does not simply move to the other list either. It *forwards*: the
    /// `FsOp::Symlink` prepare arm queues what it forwards, while `copy_up`, whose
    /// symlink is not a creation, drops it. Its two `write_control` calls reach
    /// this walk separately, under Control, and still discard there — those
    /// ancestors are the `symlinks/targets/` and `symlinks/objects/` directories,
    /// shared by every symlink in the run, so recording them would make a second
    /// live symlink meet `ENOTEMPTY` and poison a run that should have reconciled.
    ///
    /// See `create` for the same split from the caller's side, and
    /// `Pending.rollback` for what the prepare arms that read the verdict do
    /// with it.
    fn parents(&mut self, path: &StoragePath) -> Result<Vec<StoragePath>> {
        let parts: Vec<_> = path.as_bytes().split(|b| *b == b'/').collect();
        let mut created = Vec::new();
        let mut whiteout = WhiteoutScan::Unscanned;
        for n in 1..parts.len() {
            let parent = StoragePath::new(path.anchor(), parts[..n].join(&b'/'))?;
            if let Some(stat) = self.shadow_stat(&parent)? {
                if stat.kind != ObjectKind::Directory {
                    return Err(error(
                        ErrorKind::InvalidPath,
                        "shadow parent is not a directory",
                    ));
                }
            } else {
                let ancestor = self.shadow_parent_mode(&parent, &mut whiteout)?;
                // Reuse the identity already read for the ancestor mode; no extra query.
                let origin = if ancestor.shadows_base_directory
                    && (self.local_descriptors || self.routed_start.is_some())
                {
                    ancestor.base_identity
                } else {
                    None
                };
                let context = self.context()?;
                let materialized = self.storage.create(
                    &context,
                    &parent,
                    &CreateOptions {
                        kind: CreateKind::Directory,
                        mode: ancestor.mode,
                    },
                )?;
                if let Some(origin) = origin {
                    self.local_directory_origins
                        .insert(materialized.stat.object_id, origin);
                }
                // Ownership after the create, because `CreateOptions` carries a
                // mode and nothing else, and after `SHADOW_OWNER_BITS` has
                // already been folded into that mode: a successful chown by an
                // unprivileged process clears setuid/setgid but leaves the owner
                // permission bits alone, so the widening survives. Ordering the
                // other way is not available anyway -- there is no object to
                // chown until the create has made one.
                //
                // `SHADOW_OWNER_BITS` is *more* load-bearing after a carry, not
                // less. Once this ancestor wears the base's uid, umbra is no
                // longer its owner, so POSIX applies the `other` bits to umbra's
                // own writes into it -- and a `0o555` base directory carried to
                // root would leave the next `create` inside it with `r-x` and an
                // `EACCES` that poisons the run. The widening is what keeps that
                // from happening, on the carry path exactly as on the fallback
                // path.
                //
                // `shadows_base_directory` is exactly the arm the base
                // corroborated -- a live, legible, un-whiteouted base directory
                // -- and so is exactly the set of ancestors with a counterpart
                // whose ownership there is to carry. Everything else is the
                // deliberate half of the policy, not a gap: an ancestor that
                // shadows no base directory, and one materialised over a
                // whiteouted grave, are *new* directories and belong to umbra.
                // They must no more wear a base object's uid than its mode.
                //
                // The base is asked a second time here rather than having
                // `shadow_parent_mode` hand the uid/gid back on its return
                // value, and the cost is one extra `stat` per carried ancestor
                // against an immutable base. The gate is ordered so that cost is
                // only paid where a carry can actually happen: against a backend
                // that has not qualified ownership fidelity this walk's base
                // traffic is byte-identical to what it was before the carry
                // existed, which is what makes the degraded mode a true no-op
                // rather than a nearly-identical one.
                if ancestor.shadows_base_directory && self.ownership_fidelity() {
                    // Swallowed exactly as `shadow_parent_mode` swallows its own
                    // base error and for the same reason: `parents` runs inside
                    // `prepare`, where propagating costs the run and losing one
                    // directory's ownership fidelity costs one directory's
                    // ownership fidelity.
                    if let Ok(stat) = self.base().stat(&parent) {
                        self.carry_ownership(&parent, (stat.uid, stat.gid))?;
                    }
                }
                // Only the ancestors that shadow nothing count. One that shadows
                // a live base directory publishes no *path* the run did not
                // already expose, so leaving it standing after a reconciled
                // abort adds no path-level divergence.
                //
                // It is not free of divergence altogether, and the claim is
                // deliberately not made that broadly: #56 widens the owner bits
                // (`SHADOW_OWNER_BITS`), so a base directory at `0o555` reads
                // back as `0o755` once materialised, and `lookup` prefers the
                // shadow stat from then on. That is the same mode divergence the
                // commit path has already accepted since #56 — the reconciled
                // abort inherits it rather than introducing it, and `copy_up`
                // has been leaving it behind on this exact walk all along.
                if !ancestor.shadows_base_directory {
                    created.push(parent);
                }
            }
        }
        Ok(created)
    }
    /// What one missing shadow ancestor has to be materialised as, and whether it
    /// can be said to shadow a base directory that logically exists.
    ///
    /// `whiteout` carries the scan across one `parents` walk; see `Whiteout` for
    /// why the first ancestor needs every prefix checked and later ones do not.
    fn shadow_parent_mode(
        &mut self,
        parent: &StoragePath,
        whiteout: &mut WhiteoutScan,
    ) -> Result<ShadowAncestor> {
        // `Base` is Root-anchored only — `lookup` answers `Denied` for anything
        // else — and `write_control` and `set_whiteout` drive this walk over
        // Control paths for symlink blobs and whiteout markers. Those ancestors
        // shadow nothing, so there is nothing to ask the base about.
        if parent.anchor() != StorageAnchor::Root {
            return Ok(ShadowAncestor::unshadowed());
        }
        match whiteout {
            WhiteoutScan::Hidden => {}
            WhiteoutScan::Unscanned => {
                *whiteout = if self.marked_prefix(parent)? {
                    WhiteoutScan::Hidden
                } else {
                    WhiteoutScan::Clear
                };
            }
            WhiteoutScan::Clear => {
                if self.marked(parent)? {
                    *whiteout = WhiteoutScan::Hidden;
                }
            }
        }
        // A whiteouted base directory is logically deleted. The shadow directory
        // materialised over its grave is a new directory, not that one, and must
        // not wear its mode.
        if matches!(whiteout, WhiteoutScan::Hidden) {
            return Ok(ShadowAncestor::unshadowed());
        }
        // Ordering: `bind` sets `config` and `base` in the same call, so a bound
        // config proves `base()`'s `expect("bound base")` cannot fire.
        self.config()?;
        match self.base().stat(parent) {
            // Group and other bits exactly as the base grants them; owner bits
            // widened to at least rwx because umbra owns the shadow and has to be
            // able to write into it (see `SHADOW_OWNER_BITS`). Masking rather than
            // truncating keeps setgid and sticky, which are part of the
            // directory's identity, and `LocalStorage` rejects `mode & !0o7777`
            // outright.
            Ok(stat) if stat.kind == ObjectKind::Directory => Ok(ShadowAncestor {
                mode: stat.mode & 0o7777 | SHADOW_OWNER_BITS,
                shadows_base_directory: true,
                base_identity: Some(stat.object_id),
            }),
            // Never inherit a file's or a symlink's mode onto a directory.
            Ok(_) => Ok(ShadowAncestor::unshadowed()),
            // Deliberate swallow, not an oversight. This path never touched the
            // base at all before #56, so propagating a base error out of `parents`
            // would turn creates that succeed today into hard failures — and
            // `parents` runs inside `commit`, where a failure poisons the run and
            // takes #53/#59's kernel-refusal reconciliation down with it.
            // Swallowing costs one directory's mode fidelity; propagating costs
            // the run. NotFound is the ordinary case here (a shadow ancestor with
            // no base counterpart at all) and is not an error worth reporting.
            //
            // Swallowing it for the *mode* is not swallowing it for the creation
            // verdict: `shadows_base_directory` stays false here, so `parents`
            // reports a logical creation and the ancestor joins the rollback
            // list. Since #64 that is no longer a guess rounded one way — the
            // shadow is removed on a reconciled abort, which is the right answer
            // whether or not the base holds a directory there. See `parents`.
            Err(_) => Ok(ShadowAncestor::unshadowed()),
        }
    }
    /// Whether a whiteout marker exists for `path` itself.
    ///
    /// Non-latching, and that is the point: `whiteouted` sets `self.whiteout_hit`
    /// — the latch `hidden_or` consumes to turn a later NotFound into
    /// Deny(ENOENT) (#49/#54) — and this runs from `prepare` and `commit`, after
    /// resolve has returned, so a latch set here would outlive the operation that
    /// set it. `resolve` clearing the latch on entry happens to mask that today,
    /// but the guarantee #49 rests on is "only a real whiteout lookup latches",
    /// not the order two unrelated functions run in.
    fn marked(&mut self, path: &StoragePath) -> Result<bool> {
        let marker = Self::marker(path)?;
        let context = self.context()?;
        Ok(absent(self.storage.stat(&context, &marker))?.is_some())
    }
    /// Whether `path` or any prefix of it carries a whiteout marker. Walks the
    /// same prefixes `whiteouted` does, without its latch.
    fn marked_prefix(&mut self, path: &StoragePath) -> Result<bool> {
        // Prefixes are rebuilt Root-anchored, as `whiteouted` does, so a
        // Control-anchored argument would silently probe the wrong tree. The only
        // caller sits behind `shadow_parent_mode`'s anchor guard; say so here so a
        // future one cannot lose that quietly.
        debug_assert_eq!(path.anchor(), StorageAnchor::Root);
        let mut prefix = root(b"")?;
        for component in path
            .as_bytes()
            .split(|b| *b == b'/')
            .filter(|c| !c.is_empty())
        {
            prefix = join(&prefix, component)?;
            if self.marked(&prefix)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// Create one shadow object and every shadow ancestor it needs, forwarding
    /// `parents`'s verdict on those ancestors — *not* on the object itself,
    /// which every caller already knows it asked for.
    ///
    /// Three callers discard the answer, and none of them needs it. `copy_up` and
    /// `write_control` duplicate or annotate what the run already exposes, and
    /// `set_whiteout` writes under Control, which shadows nothing at all.
    /// Discarding here is what keeps those three off `Pending.rollback` — see
    /// `parents` for why that matters and is not merely tidy.
    ///
    /// `create_symlink` used to be a fourth, on the premise that the whole
    /// operation latched and an ancestor verdict could not change the caller's
    /// mind. [#69](https://github.com/invakid404/umbra/issues/69) removed the
    /// latch, so it *forwards* the placeholder's verdict now (a
    /// `symlink("newdir/link", …)` materialises `newdir/` over nothing, and a
    /// reconciled abort that left it standing would publish exactly the phantom
    /// path the gate exists to prevent). Forwarding is not recording: its
    /// `copy_up` caller still discards, and its two `write_control` calls still
    /// reach this walk under Control and discard there.
    ///
    /// The callers that read the answer are `prepare`'s creating-`Open`, `Mkdir`
    /// and `Symlink` arms.
    fn create(
        &mut self,
        path: &StoragePath,
        kind: CreateKind,
        mode: u32,
    ) -> Result<Vec<StoragePath>> {
        let created_parents = self.parents(path)?;
        let context = self.context()?;
        self.storage
            .create(&context, path, &CreateOptions { kind, mode })?;
        Ok(created_parents)
    }
    /// Record the ancestors `parents` materialised over nothing for rollback.
    ///
    /// In walk order, before whatever the arm creates under them, so the reverse
    /// walk in `abort` unwinds leaf-first and every `remove_directory` meets an
    /// empty directory. Called only from the prepare arms that read the verdict;
    /// see `parents` for why this is not `parents`' own job.
    fn queue_ancestors(&mut self, ancestors: Vec<StoragePath>) {
        self.pending
            .as_mut()
            .unwrap()
            .rollback
            .extend(ancestors.into_iter().map(RollbackEntry::Directory));
    }
    fn verify_copy_binding(
        &mut self,
        path: &StoragePath,
        expected: &Option<CopyEntry>,
        changes: bool,
    ) -> Result<()> {
        let current = absent(self.lookup(path))?;
        let mapped = |(s, _): &CopyEntry| self.maps_host(&s.object_id);
        // The call was resolved without a view, so the name shows another file now.
        if changes && current.as_ref().is_some_and(mapped) {
            return Err(unsupported(
                "first copy of a routed file: its name shows another file since the call was \
                 looked up, and programs map that one. Its mappings had to move to the run's \
                 copy before the call, so the change cannot reach them now",
            ));
        }
        let identity = |(s, shadow): &CopyEntry| (s.object_id, s.kind, s.len, *shadow);
        if current.as_ref().map(identity) != expected.as_ref().map(identity) {
            return Err(unsupported(
                "first copy of a routed file: its name shows another file or size than when the \
                 call was looked up, so Umbra cannot tell which bytes the call is for",
            ));
        }
        Ok(())
    }

    fn verify_copy_names(&mut self, plan: &Plan, bindings: &CopyBindings) -> Result<()> {
        // A mapping keeps the bytes of a file whose name goes.
        let changes = !matches!(plan.operation, FsOp::Unlink { .. });
        self.verify_copy_binding(&plan.path, &bindings.source, changes)?;
        if let Some(dest) = &plan.destination {
            self.verify_copy_binding(dest, &bindings.destination, changes)?;
        }
        Ok(())
    }

    /// Answers the host object that this call copied, or `None` when the run has
    /// its own already.
    fn copy_up(
        &mut self,
        path: &StoragePath,
        bindings: Option<&CopyBindings>,
        mut staged: Option<Box<dyn std::io::Read>>,
    ) -> Result<Option<BlobStat>> {
        // The last name check before Prepare fixes the source. Never combine
        // staged bytes with another inode's length, mode or ownership.
        let (stat, shadow) = match bindings {
            Some(verified) => verified
                .source
                .clone()
                .ok_or_else(|| error(ErrorKind::InvalidState, "missing copy source"))?,
            None => self.lookup(path)?,
        };
        if shadow {
            return Ok(None);
        }
        if stat.kind == ObjectKind::LogicalSymlink {
            let target = self.base().read_link(path)?;
            // Discarded, deliberately, all of it. Copy-up is not a creation (see
            // the note on this function and `Pending.rollback`), so neither the
            // symlink's own three objects nor the ancestors materialised for its
            // placeholder go on the rollback list: recording them would poison
            // the first refused write into a not-yet-shadowed base subdirectory,
            // which is a large share of the ordinary `EPERM` cases #53 exists to
            // survive.
            self.create_symlink(path, &target, stat.object_id)?;
            self.renew_between_pieces()?;
            return Ok(Some(stat));
        }
        if stat.kind != ObjectKind::File {
            return Err(unsupported("recursive directory copy-up is deferred"));
        }
        // `| SHADOW_OWNER_BITS`, for the reason `parents` has carried it since
        // #56 and this site never did: the write loop below reopens the object
        // it just created, and both syscall backends reopen it *write-only*
        // (`OpenOptions::write(true)` in `umbra-storage-local`, `O_WRONLY` in
        // `umbra-storage-nfs`). Opening your own `0o444` file `O_WRONLY` is
        // `EACCES`, so copy-up of a read-only base file with content has been
        // failing here all along, whatever its ownership -- a latent defect this
        // line fixes and `copy_up_of_a_read_only_base_file_carries_content_and_
        // base_ownership` pins. It is also the precondition for the carry below:
        // the chown is emitted after the writes, so the widening has already
        // done its work by the time umbra stops being the owner.
        //
        // The cost is the mode divergence #56 already accepted for directories,
        // now also on files: a `0o444` base file reads back `0o744` in the
        // shadow. This PR neither widens nor narrows that divergence's
        // *justification*; it applies the existing one at the second of the
        // engine's two create sites, which is what makes them symmetric.
        self.create(
            path,
            CreateKind::File,
            stat.mode & 0o7777 | SHADOW_OWNER_BITS,
        )?;
        let max = (self.storage.capabilities().max_io_bytes as usize).min(MAX_IO_BYTES);
        if max == 0 {
            return Err(error(ErrorKind::ProtocolMismatch, "zero storage I/O limit"));
        }
        let mut buffer = vec![0; max];
        let mut offset = 0;
        while offset < stat.len {
            let count = (stat.len - offset).min(max as u64) as usize;
            let read = if let Some(input) = staged.as_mut() {
                input
                    .read(&mut buffer[..count])
                    .map_err(|_| error(ErrorKind::Io, "read staged host copy"))?
            } else {
                self.read_file(path, false, offset, &mut buffer[..count])?
            };
            if read == 0 || read > count {
                return Err(error(
                    ErrorKind::ProtocolMismatch,
                    "immutable base changed or returned invalid read",
                ));
            }
            let mut written = 0;
            while written < read {
                if offset + written as u64 > 0 {
                    self.renew_between_pieces()?;
                }
                let context = self.context()?;
                let count = self.storage.write_at(
                    &context,
                    path,
                    offset + written as u64,
                    &buffer[written..read],
                )?;
                if count == 0 {
                    return Err(error(ErrorKind::Io, "copy-up made no progress"));
                }
                written += count;
            }
            offset += read as u64;
        }
        // Last, after every write: see the `create` above for why the order is
        // load-bearing rather than incidental. `stat` is the base object's, so
        // `uid`/`gid` are the base's -- `lookup` returned it from `self.base()`
        // precisely because the shadow had nothing, which is the definition of
        // the case this function exists for.
        //
        // A `Denied` carry leaves the object exactly as copy-up left it before
        // this PR; see `carry_ownership` for why no verdict comes back from it.
        self.renew_between_pieces()?;
        self.carry_ownership(path, (stat.uid, stat.gid))?;
        if self.routed()? {
            let copy = self.shadow_stat(path)?.ok_or_else(|| {
                error(
                    ErrorKind::InvalidState,
                    "copy-up completed without a shadow file",
                )
            })?;
            self.routed_copies
                .insert(path.as_bytes().to_vec(), (stat.object_id, copy.object_id));
        }
        // The caller's own change to the copy is a further piece.
        self.renew_between_pieces()?;
        Ok(Some(stat))
    }
    /// Whether this run's operations have to be *routed* rather than rewritten.
    ///
    /// Evidence, not configuration: the run binding's own `physical_path`. A
    /// backend that has one gets the rewrite path it always got; a backend that
    /// has none could not be handed a rewrite target at all -- `physical()`
    /// answers `UnsupportedCapability` for exactly this case -- so there is no
    /// third possibility to choose between.
    ///
    /// Read from `root`, the tracee-visible anchor, because that is the anchor
    /// every operation reaching here resolves against. `control` is umbra's own
    /// and no tracee operation names it.
    fn routed(&self) -> Result<bool> {
        Ok(self.config()?.binding.root.physical_path.is_none())
    }

    /// Renew the writer lease before a further storage piece of one routed call: a
    /// write, or the change that follows a copy.
    ///
    /// The supervisor renews between its own steps, at [`crate::renewal_interval`],
    /// and it admits a provider timeout only below that. One call can need many
    /// pieces, and together they can outlast the lease, so the same interval is
    /// checked here before each further piece. A renewal that fails ends the
    /// call, and with it the run.
    fn renew_between_pieces(&mut self) -> Result<()> {
        if !self.routed()? {
            return Ok(());
        }
        let interval = crate::renewal_interval(self.config()?.lease.renew_after_millis);
        let due = self
            .renewed_at
            .is_none_or(|at| clock_now().saturating_duration_since(at) >= interval);
        if due {
            self.renew_writer()?;
        }
        Ok(())
    }

    /// The largest single transfer this run's storage will accept.
    ///
    /// **Not [`MAX_IO_BYTES`].** That is the *contract* ceiling; a backend
    /// advertises its own, `Storage::read_at`/`write_at` enforce it locally, and
    /// exceeding it is an `Err` rather than a short answer. `LibnfsRawTransport`
    /// advertises 1 048 572, so clamping to the contract ceiling produced a
    /// request the backend refused and aborted the run -- measured, a single
    /// 2 MiB `write` ended the run with "I/O exceeds size or offset bounds".
    ///
    /// Clamping here instead turns every over-large transfer into a short one,
    /// which is what POSIX says `read` and `write` may answer and what the
    /// program is already required to handle.
    fn transfer_bound(&self) -> Result<u64> {
        let bound = u64::from(self.storage.capabilities().max_io_bytes).min(MAX_IO_BYTES as u64);
        if bound == 0 {
            // An open run always advertises one. Zero means the capabilities
            // being read are an unbound provider's, which is a wiring fault
            // rather than a transfer this engine should silently answer as EOF.
            return Err(error(
                ErrorKind::InvalidState,
                "storage advertises no transfer bound for this run",
            ));
        }
        Ok(bound)
    }

    /// The descriptor this operation names, and the logical path it is bound to.
    ///
    /// A descriptor absent from `ProcessContext::fds` is not umbra's: the
    /// interposer routes only numbers at or above the fence umbra put on the
    /// kernel's own allocation range, so a routed operation naming an unbound
    /// number is a stale or forged descriptor either way. It gets `EBADF`, as a
    /// [`ResolvedAction::Deny`] rather than an error, because that is precisely
    /// what POSIX says and the run has no reason to stop over it.
    ///
    /// `Errno(9)` is spelled out. `Errno::ENOENT` is the only named constant in
    /// the contract because it is the only one this engine needed before, and the
    /// comment in the `rmdir` arm explains why raw numbers are otherwise avoided:
    /// they are ABI-specific, and `ENOTEMPTY` is 39 on Linux and 66 on
    /// macOS/BSD. `EBADF` is **9 on both**, which is what makes it safe to name
    /// here. Do not extend this pattern to an errno that is not.
    fn routed_binding(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        reuse: bool,
    ) -> Result<std::result::Result<(FdState, StoragePath), ResolvedAction>> {
        let Some(state) = context.fds.get(&fd).cloned() else {
            return Ok(Err(ResolvedAction::Deny(Errno(9))));
        };
        let Some(logical) = state.logical_path.clone() else {
            return Ok(Err(ResolvedAction::Deny(Errno(9))));
        };
        // Reusing a successful walk still binds a *name*, not a handle: an
        // operation on a descriptor whose name no longer resolves is refused,
        // where POSIX would have kept serving the object. Fixing that needs
        // handle-based `Storage` operations the surface does not have -- see
        // `docs/design/syscall-matrix.md`.
        //
        // The refusal is `ENOENT` and it is produced *here*, for the same reason
        // the `EBADF` above is: the caller has no way to tell a name that stopped
        // resolving from a store that lost a committed object, and only one of
        // those is the program's problem. A `NotFound` from anywhere else in this
        // engine still propagates and still stops the run.
        let key = (context.task, context.exec_generation, fd);
        let reuse =
            reuse && self.routed_chdir && self.routed()? && logical.as_bytes().starts_with(b"/");
        if reuse {
            if let Some((g, id, root, name, path)) = self.walks.get(&key) {
                if *g == self.name_generation
                    && *id == state.object
                    && root == &context.root
                    && name == &logical
                {
                    return Ok(Ok((state, path.clone())));
                }
            }
        }
        #[cfg(test)]
        tests::count_descriptor_walk();
        #[cfg(feature = "descriptor-work")]
        crate::descriptor_mark("walk");
        let path = match self.resolve_path(context, DirRef::Cwd, &logical, false) {
            Ok(path) => path,
            Err(e) if e.kind == ErrorKind::NotFound => {
                return Ok(Err(ResolvedAction::Deny(Errno::ENOENT)))
            }
            Err(e) => return Err(e),
        };
        if reuse {
            self.walks.insert(
                key,
                (
                    self.name_generation,
                    state.object,
                    context.root.clone(),
                    logical,
                    path.clone(),
                ),
            );
        }
        Ok(Ok((state, path)))
    }

    fn positioned_binding(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
    ) -> Result<std::result::Result<(FdState, StoragePath, BlobStat, bool), ResolvedAction>> {
        let lost = || error(ErrorKind::NotFound, "routed file removed while open");
        let (state, path) = match self.routed_binding(context, fd, true)? {
            Ok(binding) => binding,
            Err(ResolvedAction::Deny(Errno::ENOENT)) => return Err(lost()),
            Err(denial) => return Ok(Err(denial)),
        };
        let (stat, shadow) = match self.lookup(&path) {
            Err(e) if e.kind == ErrorKind::NotFound => return Err(lost()),
            result => result?,
        };
        let same_origin = if state.directory {
            stat.kind == ObjectKind::Directory
                && self.local_directory_origins.get(&stat.object_id) == Some(&state.object)
        } else {
            self.routed_copies.get(path.as_bytes()) == Some(&(state.object, stat.object_id))
        };
        if stat.object_id != state.object && !(shadow && same_origin) {
            return Err(unsupported("routed file replaced while open"));
        }
        Ok(Ok((state, path, stat, shadow)))
    }

    fn resolve_seek(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
        delta: i64,
        whence: i32,
    ) -> Result<ResolvedAction> {
        let (state, path, stat, _) = match self.positioned_binding(context, fd)? {
            Ok(binding) => binding,
            Err(denial) => return Ok(denial),
        };
        if state.directory || stat.kind != ObjectKind::File {
            return Ok(ResolvedAction::Deny(Errno(9)));
        }
        let base = match whence {
            0 => 0,
            1 => state.offset,
            2 => stat.len,
            3 | 4 => return Ok(ResolvedAction::Deny(Errno(45))),
            _ => return Ok(ResolvedAction::Deny(Errno(22))),
        };
        let position = i128::from(base) + i128::from(delta);
        if position < 0 {
            return Ok(ResolvedAction::Deny(Errno(22)));
        }
        if position > i128::from(i64::MAX) {
            return Ok(ResolvedAction::Deny(Errno(84)));
        }
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success {
                return_value: position as u64,
            },
            memory_writes: vec![],
        });
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }

    /// Resolve a routed `read`: fetch the bytes now and answer with them.
    ///
    /// The read is performed here, during `resolve`, which is correct for a
    /// non-mutating operation and is the same thing the `ReadLink` arm does: the
    /// answer *is* the resolution, there is nothing to journal, and the emulated
    /// result carries the bytes into the tracee's buffer. `Dispatch::ReadThrough`
    /// already classifies it, so `prepare` records no intent.
    fn resolve_routed_read(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        routed: Option<RoutedRequest>,
        previous: Option<BaseRead>,
    ) -> Result<ResolvedAction> {
        let FsOp::Read { fd, length, offset } = *operation else {
            unreachable!()
        };
        let (state, path, positioned) = if let Some(position) = offset {
            let (state, path, stat, shadow) = match self.positioned_binding(context, fd)? {
                Ok(binding) => binding,
                Err(denial) => return Ok(denial),
            };
            if position > i64::MAX as u64 {
                return Ok(ResolvedAction::Deny(Errno(22)));
            }
            if state.directory && state.flags.read {
                return Ok(ResolvedAction::Deny(Errno(21)));
            }
            (state, path, Some((stat, shadow)))
        } else {
            match self.routed_binding(context, fd, true)? {
                Ok((state, path)) => (state, path, None),
                Err(denied) => return Ok(denied),
            }
        };
        if state.directory {
            return Ok(ResolvedAction::Deny(Errno(9)));
        }
        if !state.flags.read {
            // Opened write-only. `EBADF` is what POSIX specifies for a read on a
            // descriptor that was not opened for reading.
            return Ok(ResolvedAction::Deny(Errno(9)));
        }
        // A buffer the caller could not bind is the tracee's own bad pointer, and
        // the errno it carries is what Darwin answers. It must be a `Deny` rather
        // than an `Err`: `read(fd, NULL, 4)` is an ordinary program bug and used
        // to stop the whole run.
        let buffer = match routed.as_ref().and_then(|routed| routed.read_buffer) {
            Some(Err(errno)) => return Ok(ResolvedAction::Deny(errno)),
            Some(Ok(buffer)) => Some(buffer),
            None => None,
        };
        // The same gate as the routed descriptor walk: interposed userspace
        // NFS only. Long names need lookup's base-prefix checks every time.
        let mut candidate = None;
        if offset.is_none()
            && routed.is_some()
            && self.routed_chdir
            && self.routed()?
            && length <= self.transfer_bound()?
            && path.as_bytes().len() < 1023
            && context.root.as_bytes().len() < 1023
        {
            if let Some(logical) = state
                .logical_path
                .as_ref()
                .filter(|name| name.as_bytes().starts_with(b"/") && name.as_bytes().len() < 1023)
            {
                candidate = Some(BaseRead {
                    task: context.task,
                    exec: context.exec_generation,
                    fd,
                    object: state.object,
                    root: context.root.clone(),
                    logical: logical.clone(),
                    path: path.clone(),
                    generation: self.name_generation,
                    offset: state.offset,
                });
            }
        }
        let reuse = candidate.is_some() && candidate == previous;
        let (stat, shadow) = match positioned {
            Some(found) => found,
            None if reuse => {
                let stat = self.base().stat(&path)?;
                (self.viewed(&path, stat)?, false)
            }
            None => self.lookup(&path)?,
        };
        if stat.kind != ObjectKind::File {
            return Err(error(ErrorKind::InvalidPath, "read target is not a file"));
        }
        let offset = offset.unwrap_or(state.offset);
        // Clamped against the object's own length rather than trusting the
        // backend to report a short read at EOF: a backend that answered the full
        // request with zero-filled bytes would otherwise be indistinguishable
        // from a file that really held zeroes. And against the run's own transfer
        // bound, so an over-large request is short rather than refused -- see
        // `transfer_bound`.
        let remaining = stat.len.saturating_sub(offset);
        let step = self.transfer_bound()?;
        // A vector read has one answer, so it takes as many transfers as it needs.
        let whole = routed
            .as_ref()
            .is_some_and(|r| r.write_extent == umbra_core::WriteExtent::Whole);
        let wanted = length
            .min(remaining)
            .min(if whole { u64::MAX } else { step });
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(wanted as usize).map_err(|_| {
            unsupported(&format!("routed read of {wanted} bytes: Umbra holds one call in memory to give it one answer, and could not reserve that much"))
        })?;
        bytes.resize(wanted as usize, 0u8);
        let mut read = 0;
        for piece in bytes.chunks_mut(step as usize) {
            if read > 0 {
                self.renew_between_pieces()?;
            }
            let at = offset + read as u64;
            let got = self.read_file(&path, shadow, at, piece)?;
            read += got;
            if got < piece.len() {
                break;
            }
        }
        #[cfg(feature = "descriptor-work")]
        crate::descriptor_mark(&format!(
            "fetched {read} {}",
            if shadow { "store" } else { "base" }
        ));
        bytes.truncate(read);
        // MUTATION PROBE A -- read routing. Compiled out of every build that does
        // not ask for it, so no product binary contains this branch.
        //
        // It corrupts the *provenance* of the bytes and nothing else: the count
        // and the mechanism are left exactly as they were, so a test that passes
        // with it enabled would be a test that never depended on the bytes coming
        // from the store. The end-to-end toy compares what it read against what
        // it wrote and rejects the mismatch with its own exit code, and the store
        // still holds the correct bytes -- which is what stops this probe from
        // being satisfiable by breaking the write direction instead.
        #[cfg(feature = "mutation-probe-read")]
        if let Some(first) = bytes.first_mut() {
            *first ^= 0xFF;
        }
        let memory_writes = match (&buffer, bytes.is_empty()) {
            // Nothing to copy: end of file, or a zero-length request. Answering
            // zero needs no buffer, which is why the binding is optional here and
            // required below.
            (_, true) => vec![],
            (Some(buffer), false) => {
                if bytes.len() > buffer.length as usize {
                    return Err(error(
                        ErrorKind::InvalidInput,
                        "the routed read produced more bytes than its buffer binding covers",
                    ));
                }
                vec![MemoryWrite {
                    address: buffer.address,
                    bytes: bytes.clone(),
                }]
            }
            (None, false) => {
                return Err(unsupported(
                    "a routed read needs a buffer binding from set_routed_request; typed \
                     read_at is available for a caller with no tracee to write into",
                ))
            }
        };
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success {
                return_value: bytes.len() as u64,
            },
            memory_writes,
        });
        if !shadow {
            if let (Some(mut fact), Some(end)) = (candidate, offset.checked_add(read as u64)) {
                if end > 0 && end <= i64::MAX as u64 {
                    fact.offset = end;
                    self.planned_base_read = Some(fact);
                }
            }
        }
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }

    /// Resolve a routed `write`: plan it, and leave the bytes for `prepare`.
    ///
    /// Nothing is written here. `Dispatch::Materialise` classifies a write, so it
    /// is a journaled transaction, and the rule the whole engine is built on is
    /// that the durable intent lands before the effect. `prepare` appends and
    /// flushes `JournalIntent::Write` and *then* performs the write, which is the
    /// same order `copy_up` and `create` already run in.
    fn resolve_routed_write(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
        length: u64,
        offset: Option<u64>,
        routed: Option<RoutedRequest>,
    ) -> Result<ResolvedAction> {
        let (state, path) = match self.routed_binding(context, fd, false)? {
            Ok(binding) => binding,
            Err(denied) => return Ok(denied),
        };
        if state.directory || !state.flags.write {
            return Ok(ResolvedAction::Deny(Errno(9)));
        }
        if offset.is_some_and(|offset| (offset as i64) < 0) {
            return Ok(ResolvedAction::Deny(Errno(22)));
        }
        // Same rule as the read side: a source buffer the caller could not read is
        // the tracee's own bad pointer, and `EFAULT` is the answer rather than a
        // dead run.
        let extent = routed
            .as_ref()
            .map(|routed| routed.write_extent)
            .unwrap_or_default();
        let fault = match extent {
            umbra_core::WriteExtent::Faulted { parts, .. } => Some(parts),
            _ => None,
        };
        let mut bytes = match routed.and_then(|routed| routed.write_bytes) {
            Some(Err(errno)) => return Ok(ResolvedAction::Deny(errno)),
            Some(Ok(bytes)) => bytes,
            None => {
                return Err(unsupported(
                    "a routed write needs its bytes from set_routed_request; FsOp::Write \
                     carries only their count",
                ))
            }
        };
        // The binding must describe *this* operation before anything is clamped:
        // fewer bytes than the operation names would mean the caller read the
        // wrong buffer, which is a wiring fault rather than a short write.
        if bytes.len() as u64 != length {
            return Err(error(
                ErrorKind::InvalidInput,
                "the bound write bytes do not match the operation's length",
            ));
        }
        // Then shorten to what this run's storage accepts. A short write is
        // POSIX-legal and is what the caller is already required to handle; the
        // alternative, measured, was the backend refusing a 2 MiB request and the
        // run ending on it. See `transfer_bound`.
        if extent == umbra_core::WriteExtent::Short {
            bytes.truncate(self.transfer_bound()? as usize);
        }
        let (stat, shadow) = self.lookup(&path)?;
        self.check_mapped(&path, &stat)?;
        if stat.kind != ObjectKind::File {
            return Err(error(ErrorKind::InvalidPath, "write target is not a file"));
        }
        let appends = offset.is_none() && state.flags.append && (length != 0 || fault.is_some());
        let positional = offset.is_some();
        let offset = offset.unwrap_or(if appends { stat.len } else { state.offset });
        // Nothing lands before an unreadable byte when the write starts at or past
        // the end, no whole part is done and it stays inside one 16 KiB block.
        if let Some(part) = fault {
            let readable = bytes.len() as u64;
            if readable != 0
                && (part != 0 || offset < stat.len || offset % 0x4000 + readable >= 0x4000)
            {
                return Err(unsupported(&format!(
                    "routed {} at offset {offset} of a file of {} bytes: its buffer cannot be read after {readable} bytes, and which of them the file keeps depends on the kernel's own copy steps",
                    match (positional, matches!(extent, umbra_core::WriteExtent::Faulted { vector: true, .. })) {
                        (true, true) => "pwritev",
                        (true, false) => "pwrite",
                        (false, true) if appends => "append writev",
                        (false, true) => "writev",
                        (false, false) => "append write",
                    },
                    stat.len,
                )));
            }
            bytes.clear();
        }
        let grows = fault.is_some() && positional && bytes.is_empty() && offset > stat.len;
        let mutation = !bytes.is_empty() || grows || fault.is_none();
        self.routed_end = appends.then(|| offset.saturating_add(bytes.len() as u64));
        if offset.checked_add(bytes.len() as u64).is_none() {
            return Err(error(
                ErrorKind::InvalidInput,
                "routed write offset overflows",
            ));
        }
        // The whole request or nothing: `prepare` writes in a loop until every
        // byte has landed, exactly as `copy_up` does, so the count promised here
        // is the count delivered. A short answer would be POSIX-legal but would
        // leave the descriptor's position and the tracee's own accounting to
        // disagree about a write umbra could simply finish.
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success {
                return_value: bytes.len() as u64,
            },
            memory_writes: vec![],
        });
        self.planned = Some(Plan {
            bindings: self.maps_hosts().then_some(CopyBindings {
                source: Some((stat, shadow)),
                destination: None,
            }),
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation,
            directory_next: None,
            routed_write: Some((offset, std::sync::Arc::new(bytes))),
            routed_grows: grows,
            directory_closed: None,
        });
        Ok(action)
    }

    /// Resolve a routed `close`.
    ///
    /// Releasing the descriptor is the caller's, on observed success: this engine
    /// does not own `ProcessContext::fds`. What it does own is refusing a number
    /// it never issued, so a `close` of an unbound descriptor answers `EBADF`
    /// rather than succeeding vacuously -- which would let a later `read` on a
    /// reused number find a stale binding.
    ///
    /// No flush. A `close` is not a durability barrier in this engine: every
    /// routed write is already a committed transaction by the time it returns,
    /// and `finish_run` is what certifies the run-wide barrier.
    fn resolve_routed_close(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
    ) -> Result<ResolvedAction> {
        // Close uses the path only to fill the non-mutating plan. A moved
        // parent must not prevent release of an already open descriptor.
        let direct = if self.routed_chdir && self.routed()? {
            context
                .fds
                .get(&fd)
                .and_then(|state| state.logical_path.as_ref())
                .and_then(|name| name.as_bytes().strip_prefix(b"/"))
                .and_then(|relative| root(relative).ok())
        } else {
            None
        };
        let path = if let Some(path) = direct {
            path
        } else {
            match self.routed_binding(context, fd, false)? {
                Ok((_, path)) => path,
                Err(denied) => return Ok(denied),
            }
        };
        // **A closed descriptor takes its cached directory pages with it, and
        // this is the only thing that makes the cache safe.**
        //
        // `self.directories` is keyed by descriptor *number*, and
        // `allocate_descriptor` hands back the lowest free number -- so a closed
        // virtual descriptor's number is reused immediately, and reopening the
        // same directory reproduces the key exactly. Without this the second
        // enumeration hit the first one's leftovers. Measured, before it: a
        // program that listed a directory, closed it and listed it again got
        // three names then **nothing**, exit 0, because a completed enumeration
        // leaves the entry holding the *empty remainder* and `resolve_directory`
        // prefers the cache over `merged`. `/bin/ls <dir> <dir>` reaches it, and
        // a tracee's stdout goes to `Stdio::null()`, so it is invisible.
        //
        // The partial case is the same bug and is fixed by the same line: a
        // program that reads part of a directory, closes and reopens would
        // otherwise resume from the leftover *tail* rather than from the start.
        // Dropping the pages sends the reopen back through `merged`, which is
        // what a fresh `open` means.
        let directory_closed = Some((context.task, context.exec_generation, fd));
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![],
        });
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed,
        });
        Ok(action)
    }

    /// Resolve a routed `fchdir`: check the descriptor names a directory and let
    /// the caller move the logical working directory to it.
    ///
    /// **The engine cannot perform the move, and that is deliberate rather than
    /// a gap.** `ProcessContext` arrives here by shared reference and is owned by
    /// the supervisor, which applies every context change *after* the operation's
    /// outcome has been observed -- the rule `FdState::offset` states for a
    /// routed transfer's position and `apply_routed_effect` enforces for every
    /// descriptor effect. A working directory moved during `resolve` would have
    /// moved for a call the tracee might still see refused.
    ///
    /// So what this produces is the permission and the target: the descriptor's
    /// logical path is already in `ProcessContext::fds`, and the supervisor reads
    /// it there when the emulated success is observed.
    ///
    /// **`ENOTDIR`, not a refusal that ends the run.** `fchdir` on a
    /// non-directory is an ordinary program error with an ordinary POSIX answer,
    /// and answering it as one keeps the tracee alive to handle it -- the
    /// distinction `routing_for`'s doc comment draws between a failure of
    /// interception and a failure of the request.
    fn resolve_routed_fchdir(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
    ) -> Result<ResolvedAction> {
        let (state, path) = match self.routed_binding(context, fd, false)? {
            Ok(binding) => binding,
            Err(denied) => return Ok(denied),
        };
        let (stat, _) = self.lookup(&path)?;
        if !state.directory || stat.kind != ObjectKind::Directory {
            // `ENOTDIR` is 20 on Linux and on macOS/BSD alike, so spelling it
            // as a literal here does not make this engine depend on a tracee
            // ABI -- the caution the `Unlink` arm states about `ENOTEMPTY`
            // (39 against 66) is exactly why this one is checked rather than
            // assumed. `routed_binding`'s `EBADF` (9) is the same case.
            return Ok(ResolvedAction::Deny(Errno(20)));
        }
        if self.routed()? {
            let identity = self.directory_identity(&logical(&path)?)?;
            if state.object != stat.object_id && identity.object != state.object {
                return Err(error(ErrorKind::StaleHandle, "fchdir directory replaced"));
            }
            self.working_directories.insert(context.task, identity);
        }
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![],
        });
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }

    /// Resolve a routed `chdir`: make the named directory this process's logical
    /// working directory.
    ///
    /// The sibling of [`Self::resolve_routed_fchdir`], and it answers the same
    /// question from the other end. `fchdir` is handed a descriptor whose
    /// binding already carries the logical path it names; `chdir` is handed a
    /// path operand, which has to go through the same resolution every other
    /// path operation does -- symlink expansion, whiteout traversal, the
    /// logical-root containment check -- before there is a directory to move to.
    /// So this one resolves and then reports its answer through
    /// [`Self::routed_cwd`], because the working directory belongs to the
    /// caller's `ProcessContext` and not to this engine.
    ///
    /// **The path it reports is absolute and logical, never physical.** That is
    /// what `cwd` has to be: it is the anchor relative resolution is measured
    /// against, so a relative value would anchor against itself, and a physical
    /// one would put a host path where the next `DirRef::Cwd` expects a name in
    /// the run's own namespace. `logical()` is the same conversion a routed
    /// `Open` binding uses, so the two agree by construction.
    ///
    /// Two refusals, both answered *to the tracee* rather than stopping the run,
    /// because both are things an ordinary program gets wrong: a name that does
    /// not resolve is `ENOENT` through `hidden_or`, exactly as an `open` of an
    /// absent path is, and a name that resolves to something that is not a
    /// directory is `ENOTDIR`. 20 is `ENOTDIR` on macOS/BSD and on Linux alike,
    /// which is why `resolve_routed_fchdir` spells it as a literal too.
    fn resolve_routed_chdir(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        dir: DirRef,
        name: &BytePath,
    ) -> Result<ResolvedAction> {
        // `create_parents` is false and `follow_final` is true: `chdir` creates
        // nothing, and POSIX follows a symlink named as its operand.
        let path = match self.resolve_path_follow(context, dir, name, false, true) {
            Ok(path) => path,
            Err(e) => return self.hidden_or(e, false),
        };
        let Some((stat, _)) = absent(self.lookup(&path))? else {
            return self.hidden_or(error(ErrorKind::NotFound, "chdir target absent"), false);
        };
        if stat.kind != ObjectKind::Directory {
            return Ok(ResolvedAction::Deny(Errno(20)));
        }
        let action = ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![],
        });
        let cwd = logical(&path)?;
        if self.routed()? {
            let identity = self.directory_identity(&cwd)?;
            self.working_directories.insert(context.task, identity);
        }
        self.routed_cwd = Some(cwd);
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }

    /// Resolve a routed `fstat`: answer from the descriptor's logical object.
    ///
    /// The metadata is read here, during `resolve`, for `resolve_routed_read`'s
    /// reason: the answer *is* the resolution, `Dispatch::ReadThrough` already
    /// classifies it so `prepare` records no intent, and there is nothing to
    /// journal.
    ///
    /// **The bytes are not produced here, and that is the boundary this engine
    /// is built on.** What a `struct stat` looks like in a tracee's memory is
    /// the ABI's knowledge, not the namespace's -- the same split
    /// `StatEncoder` and `DirectoryEncoder` name. So the resolution answers
    /// `Success { 0 }` with no memory write and leaves the metadata for
    /// [`NamespaceResolver::routed_stat`], which the caller reads after
    /// `resolve` exactly as it reads `routed_descriptor` after a routed `Open`.
    /// A caller that ignores it writes nothing into the tracee's buffer and
    /// hands back an untouched `struct stat`; `syscall_entry` is the one caller,
    /// and it fails rather than doing that.
    ///
    /// Unlike a routed `read` this does **not** require the descriptor to have
    /// been opened readable: POSIX's `fstat` answers on any open descriptor, and
    /// a write-only one is open.
    fn resolve_routed_fstat(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
    ) -> Result<ResolvedAction> {
        let (_, path) = match self.routed_binding(context, fd, true)? {
            Ok(binding) => binding,
            Err(denied) => return Ok(denied),
        };
        let (stat, _) = self.lookup(&path)?;
        // MUTATION PROBE -- fstat routing. Compiled out of every build that does
        // not ask for it, so no product binary contains this branch.
        //
        // It answers the descriptor with `EBADF`, which is *exactly* what the
        // tracee received before this arm existed: the number is not a kernel
        // object, so an unrouted `fstat` reached the kernel and was refused.
        //
        // This is the **one** of the three probes whose "restores the previous
        // behaviour" claim is true, and the reason is worth naming because the
        // other two had to have theirs corrected: this probe answers a
        // tracee-visible `Deny`, so the tracee sees an errno and the run lives
        // on. The `mkdir` and `setattrlistat` probes refuse at the *decode*,
        // and a decode error stops the run -- a third state that neither ships
        // nor shipped. Restoring a prior behaviour and breaking a route are
        // different mutations, and only a `Deny` can do the first.
        // Measured, before routing: `touch <absent>` created the file and then
        // exited 1 with `touch: <path>: Bad file descriptor`. A test that passes
        // with this enabled is a test that never depended on the emulated
        // answer, and the discriminator is that the file is still created --
        // this breaks the reply and nothing else.
        #[cfg(feature = "mutation-probe-fstat")]
        {
            let _ = (stat, operation);
            Ok(ResolvedAction::Deny(Errno(9)))
        }
        #[cfg(not(feature = "mutation-probe-fstat"))]
        {
            self.routed_stat = Some(stat);
            let action = ResolvedAction::Emulate(EmulatedResult {
                outcome: OperationOutcome::Success { return_value: 0 },
                memory_writes: vec![],
            });
            self.planned = Some(Plan {
                bindings: None,
                local_open: None,
                action: action.clone(),
                operation: operation.clone(),
                path,
                destination: None,
                mutation: false,
                directory_next: None,
                routed_write: None,
                routed_grows: false,
                directory_closed: None,
            });
            Ok(action)
        }
    }

    fn rewrite(
        &self,
        operation: &FsOp,
        path: &StoragePath,
        destination: Option<&StoragePath>,
        shadow: bool,
    ) -> Result<ResolvedAction> {
        let target = if shadow {
            physical(&self.config()?.binding.root, path)?
        } else {
            self.base
                .as_ref()
                .expect("bound base")
                .physical_path(path)?
        };
        let mut paths = vec![PathRewrite {
            operand: if destination.is_some() {
                PathOperand::Source
            } else {
                PathOperand::Path
            },
            path: target,
        }];
        if let Some(destination) = destination {
            paths.push(PathRewrite {
                operand: PathOperand::Destination,
                path: physical(&self.config()?.binding.root, destination)?,
            });
        }
        Ok(ResolvedAction::Rewrite(PhysicalOperation {
            operation: operation.clone(),
            paths,
        }))
    }
    fn record(
        &mut self,
        id: OperationId,
        payload: JournalPayload,
        flush: bool,
    ) -> Result<Sequence> {
        let config = self.config()?;
        let sequence = self.journal.append(&JournalRecord {
            format_version: 1,
            sequence: Sequence(0),
            operation_id: id,
            writer_epoch: config.context.writer_epoch.expect("validated epoch"),
            payload,
        })?;
        if flush {
            self.flush_journal(sequence)?;
        }
        Ok(sequence)
    }
    fn flush_journal(&mut self, sequence: Sequence) -> Result<DurableSequence> {
        let receipt = self.journal.flush(sequence)?;
        let config = self.config()?;
        if receipt.run_id != config.context.run_id
            || Some(receipt.writer_epoch) != config.context.writer_epoch
            || receipt.sequence.0 < sequence.0
        {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid journal durability receipt",
            ));
        }
        Ok(receipt)
    }
    fn set_whiteout(&mut self, path: &StoragePath, present: bool) -> Result<()> {
        let marker = Self::marker(path)?;
        let exists = self.shadow_stat(&marker)?.is_some();
        if present && !exists {
            self.create(&marker, CreateKind::File, 0o600)?;
        }
        if !present && exists {
            let context = self.context()?;
            self.storage.unlink(&context, &marker)?;
        }
        Ok(())
    }
    fn merged(&mut self, path: &StoragePath, use_listed_stat: bool) -> Result<Vec<DirectoryEntry>> {
        self.directory(path)?;
        let mut entries = BTreeMap::new();
        if !self.whiteouted(path)?
            && absent(self.base().stat(path))?.is_some_and(|s| s.kind == ObjectKind::Directory)
        {
            let mut cursor = None;
            loop {
                let page = self
                    .base()
                    .list(path, cursor.as_ref(), MAX_DIRECTORY_ENTRIES)?;
                for entry in page.entries {
                    validate_name(&entry.name)?;
                    entries.insert(entry.name.as_bytes().to_vec(), (entry, false));
                }
                if page.next.is_none() {
                    break;
                }
                if page.next == cursor {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "base directory cursor did not advance",
                    ));
                }
                cursor = page.next;
            }
        }
        let names: Vec<_> = entries.keys().cloned().collect();
        #[cfg(feature = "descriptor-work")]
        crate::descriptor_mark("markers");
        for name in names {
            let child = join(path, &name)?;
            // Base names entered this routed refill only after the parent
            // chain tested clear. Nothing changes the store during the merge.
            let hidden = if use_listed_stat {
                self.marker_present(&child)?
            } else {
                self.whiteouted(&child)?
            };
            if hidden {
                entries.remove(&name);
            }
        }
        #[cfg(feature = "descriptor-work")]
        crate::descriptor_mark("endmarkers");
        if self.shadow_stat(path)?.is_some() {
            let mut cursor = None;
            loop {
                let context = self.context()?;
                let limit = self
                    .storage
                    .capabilities()
                    .max_directory_entries
                    .min(MAX_DIRECTORY_ENTRIES);
                let page = self.storage.list(&context, path, cursor.as_ref(), limit)?;
                for entry in page.entries {
                    validate_name(&entry.name)?;
                    entries.insert(entry.name.as_bytes().to_vec(), (entry, true));
                }
                if page.next.is_none() {
                    break;
                }
                if page.next == cursor {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "shadow directory cursor did not advance",
                    ));
                }
                cursor = page.next;
            }
        }
        // The last page supplying the name determines both its identity and
        // whether its file needs the store's logical link interpretation.
        for (name, (entry, store)) in &mut entries {
            let child = join(path, name)?;
            if !use_listed_stat {
                entry.stat = self.lookup(&child)?.0;
            } else if *store && entry.stat.kind == ObjectKind::File {
                let context = self.context()?;
                entry.stat = logical_stat(self.storage.as_mut(), &context, entry.stat.clone())?;
            }
        }
        Ok(entries.into_values().map(|(entry, _)| entry).collect())
    }
}
fn absolute_components(path: &BytePath) -> Result<Vec<Vec<u8>>> {
    if path.as_bytes().first() != Some(&b'/') {
        return Err(error(
            ErrorKind::InvalidPath,
            "context anchor must be absolute",
        ));
    }
    let mut parts = Vec::new();
    for part in path.as_bytes().split(|b| *b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                return Err(error(
                    ErrorKind::InvalidPath,
                    "context anchor contains parent",
                ))
            }
            name => parts.push(name.to_vec()),
        }
    }
    Ok(parts)
}
fn validate_name(name: &BytePath) -> Result<()> {
    if name.as_bytes().contains(&b'/') || matches!(name.as_bytes(), b"." | b"..") {
        return Err(error(
            ErrorKind::ProtocolMismatch,
            "invalid directory entry name",
        ));
    }
    Ok(())
}
fn success() -> ResolvedAction {
    ResolvedAction::Emulate(EmulatedResult {
        outcome: OperationOutcome::Success { return_value: 0 },
        memory_writes: vec![],
    })
}

impl Overlay {
    // A materialized ancestor can have wider permissions than the caller
    // requested. Only a committed mkdir supplies a mode for a new directory.
    fn created_directory_search(&mut self, path: &StoragePath, stat: &BlobStat) -> Result<bool> {
        let uid = rustix::process::geteuid().as_raw();
        if uid == 0 || stat.uid != uid {
            return Err(unsupported("unverified starting directory owner"));
        }
        let name = logical(path)?;
        let mut mode = None;
        let mut pending = None;
        for record in self.journal.replay(Sequence(0))? {
            let record = record?;
            match record.payload {
                JournalPayload::Prepare { intent } => {
                    let change = match intent {
                        JournalIntent::Create {
                            path,
                            directory: true,
                            mode,
                            ..
                        } if path == name => Some(mode),
                        JournalIntent::Unlink { path, .. } if path == name => None,
                        JournalIntent::Rename { from, to, .. } if from == name || to == name => {
                            None
                        }
                        _ => continue,
                    };
                    pending = Some((record.operation_id, change));
                }
                JournalPayload::Commit
                    if pending.is_some_and(|(id, _)| id == record.operation_id) =>
                {
                    mode = pending.take().unwrap().1;
                }
                JournalPayload::Abort { .. } => pending = None,
                _ => {}
            }
        }
        let mode = mode.ok_or_else(|| unsupported("unverified starting directory origin"))?;
        if (mode ^ stat.mode) & 0o100 != 0 {
            return Err(unsupported("uncertain starting directory search access"));
        }
        Ok(mode & 0o100 != 0)
    }

    // Unlike ordinary planning, stop at the first failed component, including
    // components before "..". Do not allocate a plan or bind an open request.
    fn walk_start(
        &mut self,
        mut script: Option<&mut ScriptView>,
        context: &ProcessContext,
        name: &BytePath,
        previous: Option<&crate::StartingDirectory>,
    ) -> Result<crate::StartLookup> {
        use crate::StartLookup::*;
        self.idle()?;
        let routed = script.is_none() && self.routed_chdir;
        if script.is_none() && !self.local_descriptors && !routed {
            return Err(unsupported("spawn unsupported action CHDIR"));
        }
        let boundary = absolute_components(&context.root)?;
        let mut chain = Vec::new();
        let neutral = if routed {
            if self.local_descriptors
                || !self.routed()?
                || self.routed_start.is_none()
                || !boundary.is_empty()
            {
                return Err(unsupported("unverified routed starting directory"));
            }
            let root = root(b"")?;
            let stat = self.base().stat(&root)?;
            if stat.kind != ObjectKind::Directory {
                return Err(unsupported("invalid kernel root"));
            }
            Some(stat.object_id)
        } else {
            None
        };
        let mut parts = if name.is_absolute() {
            boundary.clone()
        } else if routed {
            let pin = match previous {
                Some(start) => DirectoryIdentity::from_start(start)?,
                None => self
                    .working_directories
                    .get(&context.task)
                    .cloned()
                    .ok_or_else(|| unsupported("unverified routed parent"))?,
            };
            let path = self
                .verified_directory(&pin)?
                .ok_or_else(|| error(ErrorKind::StaleHandle, "deleted starting directory"))?;
            chain = pin.chain();
            absolute_components(&logical(&path)?)?
        } else {
            absolute_components(&context.cwd)?
        };
        if !parts.starts_with(&boundary) {
            return Err(error(
                ErrorKind::StaleHandle,
                "starting directory outside root",
            ));
        }
        let mut todo: VecDeque<_> = name
            .as_bytes()
            .split(|b| *b == b'/')
            .map(<[u8]>::to_vec)
            .collect();
        let mut links = 0;
        loop {
            let path = root(&parts.join(&b'/'))?;
            let (stat, shadow) = if let Some(stat) = self.shadow_stat(&path)? {
                let context = self.context()?;
                (logical_stat(self.storage.as_mut(), &context, stat)?, true)
            } else {
                if self.whiteouted(&path)? {
                    if let Some(view) = &mut script {
                        if **view != ScriptView::ShadowNonScript {
                            **view = ScriptView::Removed;
                        }
                    }
                    return Ok(Missing);
                }
                let entry = if script.is_some() {
                    self.base().stat(&path).map(StartEntry::Stat)
                } else {
                    self.base().start_entry(&path)
                };
                match absent(entry)? {
                    None => {
                        if let Some(base) = &mut script {
                            if **base != ScriptView::ShadowNonScript {
                                **base = ScriptView::Base;
                            }
                        }
                        return Ok(Missing);
                    }
                    Some(StartEntry::NotDirectory) => return Ok(NotDirectory),
                    Some(StartEntry::Stat(stat)) => (stat, false),
                }
            };
            if let Some(base) = &mut script {
                if stat.kind == ObjectKind::File && todo.is_empty() {
                    **base = if !shadow && **base != ScriptView::ShadowNonScript {
                        ScriptView::Base
                    } else {
                        // Follow run-created aliases to classify their final file, but
                        // never treat the changed path as an unchanged host image.
                        let mut marker = [0; 2];
                        let n = if stat.len < 2 {
                            0
                        } else {
                            self.read_file(&path, shadow, 0, &mut marker)?
                        };
                        if stat.len < 2 || (n == 2 && marker != *b"#!") {
                            ScriptView::ShadowNonScript
                        } else {
                            ScriptView::Modified
                        }
                    };
                    return Ok(NotDirectory);
                }
                if shadow
                    && (stat.kind != ObjectKind::Directory
                        || (todo.is_empty()
                            && **base == ScriptView::Unverified
                            && absent(self.base().stat(&path))?.is_none()))
                {
                    // A terminal directory or a non-directory before the end
                    // cannot be a script. For a link, carry the change until
                    // the target's marker can override this answer.
                    **base = ScriptView::ShadowNonScript;
                }
            }
            if stat.kind == ObjectKind::LogicalSymlink {
                links += 1;
                if links > MAX_SYMLINK_EXPANSIONS {
                    no_file(&mut script);
                    return Ok(Loop);
                }
                let target = self.target(&path, &stat, shadow)?;
                if target.is_absolute() {
                    parts.clone_from(&boundary);
                } else if parts.len() > boundary.len() {
                    parts.pop();
                } else {
                    return Err(error(ErrorKind::StaleHandle, "starting root changed"));
                }
                for component in target.as_bytes().split(|b| *b == b'/').rev() {
                    todo.push_front(component.to_vec());
                }
                continue;
            }
            if stat.kind != ObjectKind::Directory {
                no_file(&mut script);
                return Ok(NotDirectory);
            }
            let mut object = stat.object_id;
            let mut directory = None;
            if script.is_none() {
                let origin = if !shadow {
                    Some(stat.object_id)
                } else if let Some(id) = self.local_directory_origins.get(&stat.object_id).copied()
                {
                    let current = absent(self.base().stat(&path))?
                        .filter(|base| base.kind == ObjectKind::Directory && base.object_id == id);
                    if routed && current.is_none() {
                        return Err(error(
                            ErrorKind::StaleHandle,
                            "starting directory origin changed",
                        ));
                    }
                    current.map(|base| base.object_id)
                } else {
                    None
                };
                if let Some(id) = origin {
                    object = id;
                    directory = Some(self.base().physical_path(&path)?);
                } else if !routed {
                    directory = Some(physical(&self.config()?.binding.root, &path)?);
                }
                if let Some(dir) = &directory {
                    if !self.base().can_search(dir)? {
                        return Ok(Denied);
                    }
                } else if !parts.is_empty() {
                    if !self.created_directory_search(&path, &stat)? {
                        return Ok(Denied);
                    }
                } else {
                    // The store root is infrastructure, not a caller mkdir.
                    let root = self.base().physical_path(&path)?;
                    if !self.base().can_search(&root)? {
                        return Ok(Denied);
                    }
                    directory = Some(root);
                }
                if routed {
                    chain.truncate(parts.len() + 1);
                    if chain.len() == parts.len() {
                        chain.push(object);
                    } else if chain.last() != Some(&object) {
                        return Err(error(ErrorKind::StaleHandle, "starting directory changed"));
                    }
                }
            }
            if let Some(component) = todo.pop_front() {
                match component.as_slice() {
                    b"" | b"." => {}
                    b".." => {
                        if parts.len() > boundary.len() {
                            parts.pop();
                        }
                    }
                    _ => {
                        if let Some(dir) = &directory {
                            if self.base().start_name_too_long(dir, &component)? {
                                return Ok(NameTooLong);
                            }
                        } else if routed && component.len() > 255 {
                            return Err(unsupported("uncertain starting directory name length"));
                        }
                        parts.push(component);
                    }
                }
                continue;
            }
            if script.is_some() {
                // A folder of the run can have the name of a host file.
                if !shadow
                    || absent(self.base().stat(&path))?
                        .is_some_and(|base| base.kind == ObjectKind::Directory)
                {
                    no_file(&mut script);
                }
                return Ok(NotDirectory);
            }
            if routed {
                chain.pop();
            }
            return Ok(Found(crate::StartingDirectory {
                logical: logical(&path)?,
                object: if routed { object } else { stat.object_id },
                physical: if routed {
                    PhysicalPath(BytePath::new(b"/".to_vec())?)
                } else {
                    directory.unwrap()
                },
                kernel_object: neutral.unwrap_or(object),
                ancestors: routed.then_some(chain),
            }));
        }
    }
}

/// The walk ends at no file. That is the host's own answer if it met no change.
fn no_file(view: &mut Option<&mut ScriptView>) {
    if let Some(view) = view {
        if **view == ScriptView::Unverified {
            **view = ScriptView::NotAFile;
        }
    }
}

impl NamespaceResolver for Overlay {
    fn base_script(&mut self, context: &ProcessContext, name: &BytePath) -> Result<ScriptView> {
        if !name.is_absolute() || context.root.as_bytes() != b"/" {
            return Ok(ScriptView::Unverified);
        }
        let hit = self.whiteout_hit;
        let mut base = ScriptView::Unverified;
        let result = self.walk_start(Some(&mut base), context, name, None);
        self.whiteout_hit = hit;
        // An absent base path with no whiteout is unchanged too. The platform
        // preserves its original missing-path result in that case.
        result.map(|_| base)
    }

    fn starting_directory(
        &mut self,
        context: &ProcessContext,
        name: &BytePath,
        previous: Option<&crate::StartingDirectory>,
    ) -> Result<crate::StartLookup> {
        let hit = self.whiteout_hit;
        let result = self.walk_start(None, context, name, previous);
        self.whiteout_hit = hit;
        result
    }
    fn local_cwd_path(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        name: &BytePath,
    ) -> Result<Option<BytePath>> {
        let path = self.resolve_path_follow(context, dir, name, false, true)?;
        let (stat, _) = self.lookup(&path)?;
        if stat.kind != ObjectKind::Directory {
            return Ok(None);
        }
        Ok(Some(logical(&path)?))
    }

    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        self.planned_prefix_open = false;
        let previous = self.last_base_read.take();
        self.planned_base_read = None;
        // Every attempt consumes the binding, including idle failures and native routes.
        let readlink_buffer = self.readlink_buffer.take();
        self.idle()?;
        self.planned = None;
        self.whiteout_hit = false;
        self.resolved_local_path = None;
        self.resolved_local_destination = None;
        // Consumed here, at the head, so a resolution that fails anywhere below
        // cannot leave a binding for the next, unrelated operation to pick up --
        // the rule `set_readlink_buffer` already states.
        let routed = self.routed_request.take();
        if routed.is_none() && !self.routed()? {
            if let Some(action) = self.resolve_special(context, operation)? {
                return Ok(action);
            }
        }
        self.routed_open = None;
        self.routed_descriptor = None;
        self.routed_stat = None;
        self.routed_cwd = None;
        self.routed_end = None;
        self.checking_prefixes = routed.is_some()
            && self.routed_chdir
            && matches!(operation, FsOp::Open { .. } | FsOp::ReadDir { .. })
            && self.routed()?
            && self.start_prefixes(&context.root);
        let result = self.resolve_operation(context, operation, routed, previous, readlink_buffer);
        self.planned_prefix_open = self.checking_prefixes
            && result.is_ok()
            && self.routed_open.is_some()
            && self.planned.as_ref().is_some_and(|p| !p.mutation);
        self.checking_prefixes = false;
        result
    }
}

impl Overlay {
    fn resolve_operation(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        routed: Option<RoutedRequest>,
        previous: Option<BaseRead>,
        readlink_buffer: Option<(u64, u32)>,
    ) -> Result<ResolvedAction> {
        if routed.is_some() && self.routed()? {
            if let Some(action) = self.routed_device(context, operation)? {
                return Ok(action);
            }
        }
        if let FsOp::ReadDir { fd, max_bytes } = operation {
            return self.resolve_directory(context, operation, *fd, *max_bytes);
        }
        // The three descriptor-relative operations umbra services itself. They
        // name no path operand, so they cannot go through the path-resolution
        // machinery below; the descriptor's own logical path is what they resolve
        // against, and it is `ProcessContext::fds` that holds it.
        match operation {
            FsOp::Read { .. } => {
                return self.resolve_routed_read(context, operation, routed, previous)
            }
            FsOp::Write { fd, length, offset } => {
                return self.resolve_routed_write(context, operation, *fd, *length, *offset, routed)
            }
            FsOp::Sync { fd, .. } => {
                let Some(state) = context.fds.get(fd) else {
                    return Ok(ResolvedAction::Deny(Errno(9)));
                };
                // The plan names a file whose mapped stores are sent and flushed here, where
                // a failure can still be the call's answer. Otherwise `prepare` flushes.
                let due = self.due(&state.object);
                if let Some(path) = due.clone() {
                    if let Some(errno) = self.sync_file(path)? {
                        return Ok(ResolvedAction::Deny(errno));
                    }
                }
                let action = ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: 0 },
                    memory_writes: vec![],
                });
                self.planned = Some(Plan {
                    bindings: None,
                    local_open: None,
                    action: action.clone(),
                    operation: operation.clone(),
                    path: StoragePath::new(StorageAnchor::Root, due.unwrap_or_default())?,
                    destination: None,
                    mutation: false,
                    directory_next: None,
                    routed_write: None,
                    routed_grows: false,
                    directory_closed: None,
                });
                return Ok(action);
            }
            FsOp::SetDescriptorTimes { fd, .. } => {
                let (_, path) = match self.routed_binding(context, *fd, false)? {
                    Ok(binding) => binding,
                    Err(denied) => return Ok(denied),
                };
                let (stat, shadow) = self.lookup(&path)?;
                if stat.uid != rustix::process::geteuid().as_raw() {
                    return Ok(ResolvedAction::Deny(Errno(1)));
                }
                if !shadow && stat.kind != ObjectKind::File {
                    return Err(unsupported("setting times on a directory that only the host has requires recursive copy-up"));
                }
                self.check_mapped(&path, &stat)?;
                if !self
                    .storage
                    .capabilities()
                    .features
                    .contains(capabilities::STORAGE_TIMESTAMP_FIDELITY_V1)
                {
                    return Err(unsupported(
                        "setting times on a descriptor: this store cannot set file times",
                    ));
                }
                let action = ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: 0 },
                    memory_writes: vec![],
                });
                self.planned = Some(Plan {
                    bindings: self.maps_hosts().then_some(CopyBindings {
                        source: Some((stat, shadow)),
                        destination: None,
                    }),
                    local_open: None,
                    action: action.clone(),
                    operation: operation.clone(),
                    path,
                    destination: None,
                    mutation: true,
                    directory_next: None,
                    routed_write: None,
                    routed_grows: false,
                    directory_closed: None,
                });
                return Ok(action);
            }
            FsOp::Ftruncate { fd, length } => {
                if (*length as i64) < 0 {
                    return Ok(ResolvedAction::Deny(Errno(22)));
                }
                let (state, path) = match self.routed_binding(context, *fd, false)? {
                    Ok(binding) => binding,
                    Err(denied) => return Ok(denied),
                };
                if !state.flags.write {
                    return Ok(ResolvedAction::Deny(Errno(22)));
                }
                let (stat, shadow) = self.lookup(&path)?;
                self.check_mapped(&path, &stat)?;
                let action = ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: 0 },
                    memory_writes: vec![],
                });
                self.planned = Some(Plan {
                    bindings: self.maps_hosts().then_some(CopyBindings {
                        source: Some((stat, shadow)),
                        destination: None,
                    }),
                    local_open: None,
                    action: action.clone(),
                    operation: operation.clone(),
                    path,
                    destination: None,
                    mutation: true,
                    directory_next: None,
                    routed_write: None,
                    routed_grows: false,
                    directory_closed: None,
                });
                return Ok(action);
            }
            FsOp::Fchmod { fd, mode } => {
                let (_, path) = match self.routed_binding(context, *fd, false)? {
                    Ok(binding) => binding,
                    Err(denied) => return Ok(denied),
                };
                let (stat, shadow) = self.lookup(&path)?;
                if stat.kind != ObjectKind::File {
                    return Err(unsupported("fchmod requires a regular file"));
                }
                // Native fchmod ignores the file type in a copied st_mode.
                // Plan the same permissions the journal and store must see.
                let mode = mode & !0o170000;
                let special = mode & !0o777;
                if special != 0 {
                    return Err(unsupported(&format!(
                        "fchmod special bits 0{special:o} are unsupported"
                    )));
                }
                // Use the same owner the descriptor's fstat reports. A
                // read-only descriptor is enough to change an owned file.
                if stat.uid != rustix::process::geteuid().as_raw() {
                    return Ok(ResolvedAction::Deny(Errno(1)));
                }
                self.check_mapped(&path, &stat)?;
                let action = success();
                self.planned = Some(Plan {
                    bindings: self.maps_hosts().then_some(CopyBindings {
                        source: Some((stat, shadow)),
                        destination: None,
                    }),
                    local_open: None,
                    action: action.clone(),
                    operation: FsOp::Fchmod { fd: *fd, mode },
                    path,
                    destination: None,
                    mutation: true,
                    directory_next: None,
                    routed_write: None,
                    routed_grows: false,
                    directory_closed: None,
                });
                return Ok(action);
            }
            FsOp::GetCwd if routed.is_some() => return self.resolve_getcwd(context, routed),
            FsOp::Seek { fd, delta, whence } => {
                return self.resolve_seek(context, operation, *fd, *delta, *whence)
            }
            FsOp::GetDescriptorFlags { fd } => {
                let Some(state) = context.fds.get(fd) else {
                    return Ok(ResolvedAction::Deny(Errno(9)));
                };
                let action = ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success {
                        return_value: u64::from(state.flags.close_on_exec),
                    },
                    memory_writes: vec![],
                });
                // A non-mutating plan participates in the normal operation
                // lifecycle but performs no pathname lookup or journal intent.
                self.planned = Some(Plan {
                    bindings: None,
                    local_open: None,
                    action: action.clone(),
                    operation: operation.clone(),
                    path: StoragePath::new(StorageAnchor::Root, Vec::new())?,
                    destination: None,
                    mutation: false,
                    directory_next: None,
                    routed_write: None,
                    routed_grows: false,
                    directory_closed: None,
                });
                return Ok(action);
            }
            FsOp::Close { fd } => return self.resolve_routed_close(context, operation, *fd),
            FsOp::Fstat { fd } => return self.resolve_routed_fstat(context, operation, *fd),
            FsOp::Fchdir { fd } => return self.resolve_routed_fchdir(context, operation, *fd),
            FsOp::Chdir { dir, path } => {
                return self.resolve_routed_chdir(context, operation, *dir, path)
            }
            _ => {}
        }
        let (dir, name, create_parents) = match operation {
            FsOp::Open {
                dir, path, flags, ..
            } => (*dir, path, flags.create),
            FsOp::Stat { dir, path, .. }
            | FsOp::Access { dir, path, .. }
            | FsOp::Fchownat { dir, path, .. }
            | FsOp::Unlink { dir, path, .. }
            | FsOp::SetTimes { dir, path, .. }
            | FsOp::ReadLink { dir, path } => (*dir, path, false),
            FsOp::Symlink {
                link_dir,
                link_name,
                ..
            } => (*link_dir, link_name, true),
            FsOp::Mkdir { dir, path, .. } => (*dir, path, true),
            FsOp::Rename { from_dir, from, .. } => (*from_dir, from, false),
            _ => {
                return Err(unsupported(
                    "operation requires descriptor or metadata support beyond MVP",
                ))
            }
        };
        let follow_final = Self::follow_final(operation);
        // Hoisted above path resolution so the traversal-failure path can consult
        // it: a whiteouted ancestor makes `resolve_path_follow` itself fail with
        // NotFound before the final-component lookup runs. Depends only on
        // `operation`, so this is a pure move.
        let reads_only = self.routed()?
            && matches!(operation, FsOp::Open { flags, .. }
                if flags.append && !flags.write && !flags.create && !flags.truncate);
        let mutation = !reads_only
            && matches!(
                super::dispatch(operation),
                super::Dispatch::Materialise | super::Dispatch::Whiteout
            );
        let resolved = match self.resolved_local_path.take() {
            Some(path) => Ok(path),
            None => self.resolve_path_follow(context, dir, name, create_parents, follow_final),
        };
        let path = match resolved {
            Ok(path) => path,
            Err(e) => return self.hidden_or(e, mutation),
        };
        let existing = absent(self.lookup(&path))?;
        // These operations reach their collision checks even at the root,
        // which always exists. Symlink target validation retains precedence.
        let collision_operation = matches!(operation, FsOp::Mkdir { .. } | FsOp::Symlink { .. })
            || matches!(operation, FsOp::Open { flags, .. } if flags.create && flags.exclusive);
        // Before validation can return an errno and before a Prepare record.
        // Match object identity so another process or hard link cannot copy it.
        // An append open that can not write changes no object.
        let guard = self.maps_hosts()
            && !reads_only
            && super::dispatch(operation) == super::Dispatch::Materialise;
        // A mapping keeps the bytes of a file whose name goes, and a routed rename is
        // refused below for its own reason (#158, #475).
        let changes = !matches!(operation, FsOp::Unlink { .. } | FsOp::Rename { .. });
        if let (true, Some((stat, _))) = (guard && !collision_operation && changes, &existing) {
            self.check_mapped(&path, stat)?;
        }
        if mutation && path.as_bytes().is_empty() && !collision_operation {
            return Err(error(ErrorKind::Denied, "cannot mutate namespace root"));
        }
        let mut destination = None;
        let mut target_binding = None;
        match operation {
            FsOp::Open { flags, .. } => {
                if existing.is_none() && !flags.create {
                    return self
                        .hidden_or(error(ErrorKind::NotFound, "open target absent"), mutation);
                }
                if existing.is_some() && flags.create && flags.exclusive {
                    // EEXIST is 17 on Darwin and Linux. Deny answers before
                    // operation-ID allocation and prepare, so nothing is journaled.
                    return Ok(ResolvedAction::Deny(Errno(17)));
                }
                if let Some((stat, _)) = &existing {
                    if stat.kind == ObjectKind::LogicalSymlink {
                        return Ok(ResolvedAction::Deny(Errno(62))); // ELOOP on Darwin
                    }
                    if flags.directory && stat.kind != ObjectKind::Directory {
                        return Err(error(ErrorKind::InvalidPath, "open requires directory"));
                    }
                    if mutation && stat.kind != ObjectKind::File {
                        return Err(unsupported("writable directory open"));
                    }
                } else if flags.directory {
                    return Err(unsupported("open cannot create a directory"));
                }
                // The one shape a *routed* open still cannot answer honestly,
                // refused here rather than at the first operation on the
                // descriptor. A routed open hands back a virtual descriptor, and
                // a virtual descriptor is only ever as capable as the operations
                // umbra services for it, so accepting an open whose contract
                // umbra cannot keep would hand out a descriptor that lies about
                // what it is.
                //
                // **There were two, and the directory one is gone.** A routed
                // open of a directory used to be refused whole, because nothing
                // routed a directory read: the tracee would have received
                // `EBADF` from the kernel for every call on the descriptor, so
                // refusing the open said so at the point the program could still
                // see why. That reasoning was sound and is now spent.
                // `getattrlistbulk`(461) is decoded, answered from the merged
                // view through `resolve_directory`, and encoded back into the
                // tracee; `fchdir`(13) and the two `close` forms are routed
                // beside it. The four calls `fts` makes on a dirfd are the four
                // umbra services.
                //
                // **The refusal was narrowed, not deleted**, and the part that
                // stayed true is refused above rather than here: a *writable*
                // directory descriptor still has no honest answer, which
                // `mutation && stat.kind != ObjectKind::File` catches. What is
                // served is the read-only open `fts` issues -- measured
                // `O_RDONLY|O_DIRECTORY|O_NONBLOCK|O_CLOEXEC`.
                //
                // `readdir` refills with getdirentries64 (344). The legacy
                // `getdirentries`(196), `getdirentriesattr`(222) and
                // `listxattr`(240) reach a number the kernel does not know.
                // `TRACED_STUBS`'s own doc comment records why that matters:
                // routing one member of a refused set makes the *next* member
                // reachable for the first time, so the modes this does not claim
                // are listed in `umbra-storage-nfs-userspace/README.md` rather
                // than left to be discovered.
            }
            FsOp::Symlink { target, .. } => {
                if target.as_bytes().is_empty() || target.as_bytes().len() > MAX_IO_BYTES {
                    return Err(error(
                        ErrorKind::InvalidInput,
                        "invalid symlink target length",
                    ));
                }
                if existing.is_some() {
                    return Ok(ResolvedAction::Deny(Errno(17))); // EEXIST, before prepare
                }
            }
            FsOp::Mkdir { .. } => {
                if existing.is_some() {
                    return Ok(ResolvedAction::Deny(Errno(17))); // EEXIST, before prepare
                }
            }
            FsOp::Unlink { directory, .. } => {
                let (stat, _) = existing
                    .as_ref()
                    .ok_or_else(|| error(ErrorKind::NotFound, "unlink target absent"))?;
                if *directory != (stat.kind == ObjectKind::Directory) {
                    return Err(error(ErrorKind::InvalidPath, "unlink kind mismatch"));
                }
                if *directory {
                    // The merged view, not the shadow half and not the base
                    // half. Two cases decide this and they point opposite ways:
                    // a base directory whose children were all unlinked in-run
                    // is empty although `Base::list` still reports them
                    // (`merged` filters them at the per-name whiteout pass),
                    // and an opaque recreated directory is empty although the
                    // base is full (`merged` skips the base enumeration
                    // entirely when the directory's own path is whiteouted).
                    // Only one implementation of the merged view knows both
                    // rules, and `ReadDir` answers the tracee from that same
                    // one -- so the emptiness this refuses on is the emptiness
                    // the tracee can observe.
                    //
                    // An `Err`, not `Emulate(Failure(ENOTEMPTY))`, joining the
                    // sibling refusals absent-target/`NotFound` and
                    // kind-mismatch/`InvalidPath`. Collisions use `Deny`
                    // before prepare instead. The supervisor refuses an
                    // `Emulate` only *after* `prepare` has journaled, so a
                    // failure-shaped `Emulate` would leave a dangling `Prepare`
                    // for an unlink that never happened; and the engine has no
                    // view of the tracee ABI, where `ENOTEMPTY` is 39 on Linux
                    // and 66 on macOS/BSD -- `Errno::ENOENT` is the sole named
                    // constant precisely because it is ABI-stable. `Denied` is
                    // this function's idiom for "POSIX says no" and is
                    // distinguishable from the kind mismatch two lines above.
                    //
                    // `merged` latches `whiteout_hit` through `whiteouted`.
                    // Harmless here, and the obvious reason is the wrong one:
                    // there *is* a `hidden_or` site below this, in the `_ =>`
                    // arm of this same `match`, so "every site is above" would
                    // be false. What actually holds is that the arm cannot run
                    // for an `FsOp::Unlink` -- the arms are mutually exclusive
                    // -- and that `resolve` clears the latch at its head on
                    // every call, so nothing this sets can carry into another.
                    // Stated so a future reorder has to preserve those two
                    // facts rather than a claim about line order.
                    //
                    // Accepted cost, recorded here rather than left to be
                    // discovered: `merged` pages the base half to exhaustion
                    // and stat-fills every surviving entry before `is_empty`
                    // reads the first of them, so an `rmdir` of a 100k-child
                    // directory pays 100k round trips to answer a one-entry
                    // question POSIX answers in one. Not a regression --
                    // `ReadDir` reaches the same function and already pays this
                    // shape -- and deliberately not fixed at this call site: an
                    // early-out here would be a second merged-view
                    // implementation, which is precisely what the bifurcated
                    // predicate was rejected for. The fix is an entry limit
                    // honoured *inside* `merged`, on a hot path `Overlay::list`
                    // and `resolve_directory` share; that is a wider change
                    // than this arm, and is left as a follow-up.
                    if !self.merged(&path, false)?.is_empty() {
                        return Err(error(ErrorKind::Denied, "rmdir target is not empty"));
                    }
                }
            }
            // Refuse here rather than at prepare. `copy_up` rejects a base-only
            // directory, but prepare appends and flushes the Chown intent before
            // it runs, so reaching that failure would leave a durable record of
            // an ownership change that never happened, with the session poisoned
            // and neither Commit nor Abort written. A shadow directory is fine:
            // copy_up returns early for anything already materialised. The
            // condition mirrors `copy_up`'s own; prepare keeps its call as the
            // backstop.
            FsOp::Fchownat { uid, gid, .. } => {
                let (stat, shadow) = existing
                    .as_ref()
                    .ok_or_else(|| error(ErrorKind::NotFound, "chown target absent"))?;
                if !shadow {
                    if !matches!(stat.kind, ObjectKind::File | ObjectKind::LogicalSymlink) {
                        return Err(unsupported("directory chown requires recursive copy-up"));
                    }
                    // The sentinel means "unchanged", so it is honourable only
                    // if the shadow object the kernel is about to chown wears
                    // the base object's ownership. Copy-up now carries it --
                    // `copy_up` emits a `SetMetadata` after the create, because
                    // `CreateOptions` still carries a mode and no uid/gid -- so
                    // the refusal is no longer about a missing mechanism. What
                    // remains is privilege, and privilege to chown is **per
                    // object**: umbra may own one base file and not the one
                    // beside it.
                    //
                    // So the refusal is per object too. `ownership_will_carry`
                    // answers for this target only, and answers `false` unless
                    // the carry is guaranteed -- it has to be decided here,
                    // ahead of `prepare`, because `prepare` appends and flushes
                    // the `Chown` intent before `copy_up` runs and a failure
                    // after that would leave a durable record of an ownership
                    // change that never happened, with the session poisoned and
                    // neither Commit nor Abort written. Refusing at `resolve`,
                    // before any journal record exists, is the same discipline
                    // this arm has always applied; only the condition narrowed.
                    //
                    // Once the object is in the shadow copy-up is a no-op and
                    // the sentinel is safe, and a chown that sets both IDs
                    // explicitly inherits nothing from the copy.
                    if (uid.is_none() || gid.is_none())
                        && !self.ownership_will_carry(stat, &path)?
                    {
                        return Err(unsupported(
                            "unchanged-ID chown of a base object umbra cannot take ownership of",
                        ));
                    }
                }
            }
            // The same shape as the `Fchownat` arm above, and refused here for
            // the same reason: `prepare` appends and flushes the `SetTimes`
            // intent before `copy_up` runs, so a copy-up that cannot succeed
            // must be found *now*, while no durable record of a time change
            // that never happened exists. `copy_up` rejects a base-only
            // directory, and this condition mirrors its own; `prepare` keeps its
            // call as the backstop.
            //
            // Unlike the chown arm there is no privilege question to answer.
            // `SetMetadata` carries the times explicitly, and `prepare` fills in
            // the host file's modification time where the call leaves it out, so
            // there is no unchanged-ID sentinel whose honesty depends on ownership
            // having carried. A shadow object needs no copy-up at all.
            FsOp::SetTimes { .. } => {
                let (stat, shadow) = existing
                    .as_ref()
                    .ok_or_else(|| error(ErrorKind::NotFound, "set-times target absent"))?;
                if !shadow && !matches!(stat.kind, ObjectKind::File | ObjectKind::LogicalSymlink) {
                    return Err(unsupported(
                        "directory set-times requires recursive copy-up",
                    ));
                }
                // **A backend that cannot set times is refused here, to the
                // tracee, and the placement is the whole point.** Three of the
                // four storage backends refuse a timestamp `SetMetadata`
                // outright -- deliberately, and each says so in its own
                // `check_update` -- so `prepare` would reach that refusal as an
                // `UnsupportedCapability` **after** appending and flushing the
                // `SetTimes` intent. That is a durable record of a time change
                // that never happened, with the session poisoned and neither
                // `Commit` nor `Abort` written: a stopped run where POSIX has an
                // errno. The same discipline the two guards above keep.
                //
                // `ENOTSUP` is 45 on Darwin and 95 on Linux, so unlike
                // `Errno::ENOENT` it is not ABI-stable. Naming it is safe for
                // the same reason the routed arm below names it: `FsOp::SetTimes`
                // is produced by one decoder, `umbra-platform-macos`'s, because
                // `setattrlistat`(524) is the only syscall that reaches it. A
                // second platform decoding a `utimensat` must supply this value
                // rather than inherit it.
                if !self
                    .storage
                    .capabilities()
                    .features
                    .contains(capabilities::STORAGE_TIMESTAMP_FIDELITY_V1)
                {
                    return Ok(ResolvedAction::Deny(Errno(45)));
                }
            }
            FsOp::Rename { to_dir, to, .. } => {
                let (stat, _) = existing
                    .as_ref()
                    .ok_or_else(|| error(ErrorKind::NotFound, "rename source absent"))?;
                if !matches!(stat.kind, ObjectKind::File | ObjectKind::LogicalSymlink) {
                    return Err(unsupported(
                        "directory rename requires subtree materialisation",
                    ));
                }
                let resolved_destination = match self.resolved_local_destination.take() {
                    Some(path) => path.and_then(|path| {
                        self.resolve_path_follow(context, DirRef::Cwd, &path, true, false)
                    }),
                    None => self.resolve_path_follow(context, *to_dir, to, true, false),
                };
                let dest = match resolved_destination {
                    Ok(dest) => dest,
                    Err(e) => return self.hidden_or(e, mutation),
                };
                if dest.as_bytes().is_empty() {
                    return Err(error(ErrorKind::Denied, "cannot replace root"));
                }
                let target = absent(self.lookup(&dest))?;
                if target.as_ref().is_some_and(|(s, _)| {
                    !matches!(s.kind, ObjectKind::File | ObjectKind::LogicalSymlink)
                }) {
                    return Err(error(
                        ErrorKind::InvalidPath,
                        "rename destination is not a file",
                    ));
                }
                target_binding = target;
                destination = Some(dest);
            }
            _ => {
                if existing.is_none() {
                    return self.hidden_or(error(ErrorKind::NotFound, "target absent"), mutation);
                }
            }
        }
        let action = match operation {
            // `SetTimes` joins these three, and the reason is the one that makes
            // a routed run work at all: there is no kernel object behind a
            // userspace-backed shadow, so the answer cannot be a rewrite. The
            // effect is `prepare`'s `SetMetadata`, and the tracee's answer is the
            // zero POSIX specifies for a successful `utimensat`.
            FsOp::Symlink { .. }
            | FsOp::Mkdir { .. }
            | FsOp::Unlink { .. }
            | FsOp::SetTimes { .. } => success(),
            FsOp::ReadLink { .. } => {
                let (stat, shadow) = existing.as_ref().expect("validated existence");
                if stat.kind != ObjectKind::LogicalSymlink {
                    return Ok(ResolvedAction::Deny(Errno(22)));
                }
                let target = self.target(&path, stat, *shadow)?;
                let (address, len) = readlink_buffer.ok_or_else(|| {
                    unsupported(
                        "ReadLink requires set_readlink_buffer; typed read_link is available",
                    )
                })?;
                let bytes = target.as_bytes()[..target.as_bytes().len().min(len as usize)].to_vec();
                ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success {
                        return_value: bytes.len() as u64,
                    },
                    memory_writes: if bytes.is_empty() {
                        Vec::new()
                    } else {
                        vec![MemoryWrite { address, bytes }]
                    },
                })
            }
            FsOp::Stat { .. }
                if existing
                    .as_ref()
                    .is_some_and(|(s, _)| s.kind == ObjectKind::LogicalSymlink) =>
            {
                let stat = &existing.as_ref().unwrap().0;
                let encoded = self
                    .stat_encoder
                    .as_mut()
                    .ok_or_else(|| {
                        unsupported(
                    "logical symlink stat requires native stat encoder; typed stat is available")
                    })?
                    .encode(context, operation, stat)?;
                let total = encoded.memory_writes.iter().try_fold(0usize, |n, w| {
                    w.address.checked_add(w.bytes.len() as u64)?;
                    n.checked_add(w.bytes.len())
                });
                if total.is_none_or(|n| n == 0 || n > MAX_IO_BYTES)
                    || encoded.outcome != (OperationOutcome::Success { return_value: 0 })
                {
                    return Err(error(ErrorKind::ProtocolMismatch, "invalid stat encoding"));
                }
                ResolvedAction::Emulate(encoded)
            }
            FsOp::Rename { .. } if destination.as_ref() == Some(&path) => success(),
            // A logical symlink is a placeholder regular file in the shadow, so
            // a non-following probe must never reach it: the kernel would answer
            // from the placeholder's own mode instead of the 0o777 `logical_stat`
            // substitutes for every logical symlink. At that mode every requested
            // mode bit is granted, whichever identity the check uses, so this
            // answer is also what a native `faccessat` on an `lrwxrwxrwx` link
            // returns. `!flags.follow` is spelled out rather than left to the
            // fact that a following probe resolves past the link: the guard
            // should not depend on that invariant holding elsewhere.
            FsOp::Access { flags, .. }
                if !flags.follow
                    && existing
                        .as_ref()
                        .is_some_and(|(s, _)| s.kind == ObjectKind::LogicalSymlink) =>
            {
                success()
            }
            // An existence check (`F_OK`) asks only whether the walk finds the object,
            // and here it did. The answer depends on neither the identity flag nor the
            // object's mode, so it needs no kernel path. Read, write and execute checks
            // on stored files and directories are refused below. The walk skips search
            // permission on a folder it leaves through `.` or `..`, so this can answer
            // 0 where macOS gives `EACCES`.
            FsOp::Access { mode, .. }
                if !(mode.read || mode.write || mode.execute)
                    && self.routed()?
                    && existing.as_ref().is_some_and(|(_, shadow)| *shadow) =>
            {
                success()
            }
            // A routed open, and the branch is **forced rather than chosen**:
            // `rewrite` reaches `physical()`, which answers
            // `UnsupportedCapability` ("backend has no kernel path binding")
            // whenever the run's root binding carries no `physical_path` -- and
            // for a userspace client it never will. There is no rewrite for this
            // backend to produce, so the only way to answer the call is to answer
            // it ourselves.
            //
            // The descriptor number comes from the caller, not from here: it owns
            // `ProcessContext::fds` and it is the caller that fenced the kernel's
            // own allocation range below it.
            FsOp::Open { flags, .. } if self.routed()? => {
                let descriptor = match routed.as_ref().and_then(|routed| routed.descriptor) {
                    // The fenced descriptor range is full. `EMFILE` is what POSIX
                    // answers, and answering it here is the only place that can:
                    // the binding is built before `resolve`, and `resolve` is the
                    // only producer of a tracee-visible refusal.
                    Some(Err(errno)) => return Ok(ResolvedAction::Deny(errno)),
                    Some(Ok(descriptor)) => descriptor,
                    None => {
                        return Err(unsupported(
                            "a routed open needs a descriptor from set_routed_request; this \
                             backend has no kernel path for a rewrite to target",
                        ))
                    }
                };
                if descriptor.0 < 0 {
                    return Err(error(
                        ErrorKind::InvalidInput,
                        "a routed descriptor must be nonnegative",
                    ));
                }
                if context.fds.contains_key(&descriptor) {
                    return Err(error(
                        ErrorKind::InvalidState,
                        "the supplied routed descriptor is already bound in this process",
                    ));
                }
                // Recorded, not completed: the object's identity is read by
                // `prepare`, after any `create` this open performs. A creating
                // open has no object to identify yet, and inventing one here
                // would put a fabricated identity into the caller's process
                // context.
                self.routed_open = Some((descriptor, *flags, logical(&path)?));
                ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success {
                        return_value: descriptor.0 as u64,
                    },
                    memory_writes: vec![],
                })
            }
            // A routed store has no kernel path. Refuse operations that reach
            // this point and need one: mutations (`renameat`, `fchownat`) even
            // on base objects, and path stat and permission checks on stored
            // files and directories. Path stat and access checks on ordinary
            // base-only files and directories still rewrite to the base path.
            // The arms above already handled logical link stat and access,
            // same-path rename and stored existence checks.
            // Measured before this arm existed: `create a file, then
            // fstatat it` -- what `cp`, `install`, and both the Rust and Go
            // standard libraries do -- ended the run with an internal
            // `UnsupportedCapability`, where the same program on `local` exits 0.
            // Failing closed was never in doubt; answering an errno is the
            // discipline every other unsupported routed operation already holds
            // (`EBADF` for a descriptor umbra never issued, `EFAULT` for a bad
            // pointer, `EMFILE` for an exhausted range).
            //
            // **`ENOTSUP` is 45 on Darwin and 95 on Linux**, so unlike `EBADF`,
            // `EFAULT` and `EMFILE` it is *not* ABI-stable, and naming it here is
            // safe only because routing exists on Darwin alone -- `LaunchPolicy`
            // is honoured by `umbra-platform-macos` and by nothing else. A second
            // routed platform must supply this value rather than inherit it.
            //
            // Routing these operations properly means answering them the way
            // `ReadLink` and the logical-symlink `Stat` already are, through an
            // ABI encoder. `Fstat` has since been routed exactly that way --
            // `resolve_routed_fstat` plus `routed_stat`, which is why `touch`
            // reports an honest exit code -- and it deliberately did **not**
            // widen this arm: `Fstat` names a descriptor, so it never reaches
            // the path resolution above, and `Stat` and an `Access` with a read,
            // write or execute bit on a stored file or directory are still refused here.
            // Routing those is a further slice,
            // and until it happens this keeps the limit visible instead of
            // fatal.
            _ if self.routed()?
                && (mutation || existing.as_ref().is_some_and(|(_, shadow)| *shadow)) =>
            {
                return Ok(ResolvedAction::Deny(Errno(45)));
            }
            _ => self.rewrite(
                operation,
                &path,
                destination.as_ref(),
                mutation || existing.as_ref().is_some_and(|(_, shadow)| *shadow),
            )?,
        };
        // A routed rewrite names a base object, which no call of the run
        // changes: the kernel answers it and there is nothing to prepare,
        // observe or commit, so no plan is kept, as for a denial.
        if self.routed_chdir && self.routed()? && matches!(action, ResolvedAction::Rewrite(_)) {
            return Ok(action);
        }
        let local_open = if self.local_descriptors && matches!(operation, FsOp::Open { .. }) {
            Some(umbra_core::PreparedOpen {
                logical_path: logical(&path)?,
                directory: existing
                    .as_ref()
                    .filter(|(stat, _)| stat.kind == ObjectKind::Directory)
                    .map(|(stat, _)| stat.object_id),
            })
        } else {
            None
        };
        self.planned = Some(Plan {
            bindings: guard.then_some(CopyBindings {
                source: existing,
                destination: target_binding,
            }),
            local_open,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination,
            mutation,
            directory_next: None,
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }
}

/// Whether an operation a reopen finds prepared-but-unfinished must poison the
/// session rather than be discarded.
///
/// This is the durable half of the rule `Pending.rollback` states in memory, and
/// the reason it needs no journal record of its own is an ordering that has
/// always held: `prepare` appends and *fsyncs* its `Prepare` record before any
/// arm below it creates anything. There is therefore no window in which a
/// prepare-time creation is durable and its intent is not, and the durable
/// pre-image [#65](https://github.com/invakid404/umbra/issues/65) asks for is
/// that record. What was missing was a reader for it -- this function -- and an
/// `abort` ordering under which an operation *absent* from `pending` says
/// something. It now says: every removal that transaction recorded was performed
/// and reached the store's durability boundary, because `abort` unwinds, flushes
/// the shadow and only then writes the record -- `commit`'s own sequence. Two
/// limits, stated because this whole function exists to stop such things being
/// silent. The flush is skipped when the rollback is empty, where the claim is
/// vacuous because nothing was removed. And the claim is about *this*
/// transaction's recorded removals, not about the tree: an ancestor `copy_up`
/// materialised was never on the list and is not covered, which is the residue
/// `overlay/README.md` has accepted since #56. See `abort`.
///
/// So a `Prepare` with neither a `Commit` nor an `Abort` behind it means: this
/// transaction may have materialised something, and the list that would take it
/// back died with the process that built it. `bind` answers that by poisoning,
/// which is positive evidence acting on a record that is present, never an
/// inference from one that is missing.
///
/// **This function is one half of the test, not the test.** It answers a question
/// about the *intent* -- would a completed `prepare` under this intent have
/// materialised something whose undo is gone -- and that is not sufficient to
/// discard a transaction. `reconcilable_on_reopen` is the whole rule and this is
/// its first conjunct; the second is about the transaction's *stage*, which no
/// intent carries. A third ground sits beside both in `bind`: a session that
/// stopped deliberately, on `abort`'s uncorroborated path, writes a terminal
/// record that removes the transaction from the inventory before any reader sees
/// it, and journals `JournalLifecycle::RecoveryRequired` instead.
///
/// Do not widen an arm here to cover any of that. The intent is not the missing
/// information in any of the three cases, and an arm that tried would be
/// answering a question this function is not asked.
///
/// **The match is exhaustive and has no wildcard arm, deliberately.** The one
/// real hazard here is drift: this is a restatement of which `prepare` arms push
/// to `Pending.rollback`, and a wildcard would let a future `JournalIntent`
/// variant silently inherit a verdict nobody chose -- a false invariant, made
/// durable, which is the failure mode a new record would not have prevented
/// either. Adding a variant is instead a compile error here, at the one site
/// obliged to answer for it. `Overlay::intent`, which produces these, is the
/// other half of any such change.
///
/// **That mechanism rests on `JournalIntent` not being `#[non_exhaustive]`**, and
/// it is worth saying so because nothing else in the tree does. It is declared in
/// `umbra-core` and this crate is a downstream consumer; marking it
/// `#[non_exhaustive]` would force a wildcard arm here and destroy the compile
/// error *silently* -- the code would keep building, and every future variant
/// would inherit whatever that wildcard said. Adding the attribute is therefore a
/// decision about this function, not only about the enum, and the two must be
/// revisited together.
///
/// The hazard the compiler does **not** cover is an existing arm of `prepare`
/// starting to record an undo under an intent this function calls reconcilable:
/// `Overlay::intent` maps several `FsOp`s onto one intent, so no type links the
/// two. A `debug_assert!` at the end of `prepare`'s closure guards that
/// direction.
fn replay_must_poison(intent: &JournalIntent) -> bool {
    match intent {
        // Two `prepare` arms produce this one and both create: the creating
        // `FsOp::Open` and `FsOp::Mkdir`. Each materialises the object plus
        // every ancestor `parents` had to make over nothing, and records them as
        // `RollbackEntry::File`/`Directory`. Nothing durable names those paths
        // as *created by this transaction*, which is the property the undo
        // needs -- a shadow path that exists says nothing about who made it.
        JournalIntent::Create { .. } => true,
        // `FsOp::Symlink` materialises four objects and records three of them as
        // one `RollbackEntry::Symlink`. This arm is the one that could not be
        // reconciled from durable state even in principle, and saying so is the
        // point: the backing index is named `symlinks/objects/<backend object
        // id>`, the shadow assigns that ID to the placeholder, and the intent
        // carries the link path and the *logical* identity but never the
        // backend's. A record rich enough to rebuild the undo could only be
        // written after the placeholder existed, so a crash in that window would
        // land back here regardless. The poison is the only reachable answer,
        // not a conservative default.
        JournalIntent::Symlink { .. } => true,
        // The cross-path `FsOp::Rename` arm materialises the destination's
        // ancestors over nothing and records them. The same-path case creates
        // nothing at all -- `prepare` guards the whole arm on `destination !=
        // plan.path` -- and is poisoned here anyway, deliberately. `from` and
        // `to` are logical paths; proving the guard took the no-op branch would
        // mean re-deriving the plan against a tree this session has not looked
        // at, and being wrong about it publishes a phantom path that answers
        // `AlreadyExists` forever. Failing closed over a transaction that
        // happened to create nothing costs a run that has already crashed.
        JournalIntent::Rename { .. } => true,
        // An interrupted fchmod may have copied the file or changed its mode.
        // The intent alone cannot establish which effects reached the store.
        JournalIntent::Chmod { .. } => true,
        // This engine does not prepare links; their effects are unknown.
        JournalIntent::Link { .. } => true,
        // The reconcilable half, and the only thing this widening lets a run
        // survive that it could not before. Every one of these arms creates
        // nothing during `prepare`:
        //
        // - `Unlink` records a plan and performs nothing (#66); the removal
        //   belongs to `commit` alone.
        // - `Chown`, `SetTimes` and the non-creating `Open` arms (`CopyUp`,
        //   `Truncate`, `Write`) reach `copy_up`, which deliberately keeps its
        //   own object and its ancestors off `Pending.rollback`: copy-up is not
        //   a creation (#53/#55), and counting it would poison a run on the
        //   first write into any not-yet-shadowed base subdirectory.
        //   `SetTimes` does one thing more than `Chown` -- it issues the
        //   `SetMetadata` itself, because `resolve` answered `Emulate` and there
        //   is no kernel call behind it -- and that changes nothing here: a
        //   metadata update creates no object, so a `prepare` that stopped
        //   before it, during it or after it leaves nothing this function would
        //   have to name an undo for. What it can leave is the copy-up residue
        //   already covered above, plus times that did or did not move; neither
        //   is a created object, and a reopen resolves both by reading the
        //   shadow.
        //
        // "Nothing was created" is a *positive* property of those arms rather
        // than an inference from a missing record. It is still not sufficient on
        // its own, and twice over -- both times because it describes the arms'
        // *completed* behaviour and says nothing about where the transaction
        // stopped. `reconcilable_on_reopen` supplies the stage; this verdict is
        // only its intent half.
        //
        // **Before `prepare` finished.** The copy-up justification above -- that
        // its residue is the divergence a *committed* copy-up leaves anyway --
        // holds only once `copy_up` has run to the end. `copy_up` is `create`,
        // then a `write_at` loop, then `carry_ownership`; `create_symlink` is
        // the target blob, then the placeholder, then the backing index. Stop in
        // the middle of either and the shadow holds a truncated copy of a base
        // file, or a `0o444` placeholder with no `symlinks/objects/` entry --
        // which `logical_stat` reports as an empty *regular file*, not a logical
        // symlink. `lookup` prefers the shadow, so that is wrong content served
        // at a path the run already exposed, which no committed copy-up ever
        // produces.
        //
        // **After `commit` started.** `whiteouts`, `retired_index` and `destroy`
        // have `commit` as their only consumer, but `commit` applies all of them
        // *before* its terminal record, so "no `Commit` on disk" means "commit
        // may not have finished", not "commit never started". `FsOp::Unlink`'s
        // arm is the one reconcilable intent that populates any of them.
        //
        // Both windows are closed by the same observation, and it is the
        // transaction's stage rather than its intent that closes them. See
        // `reconcilable_on_reopen`.
        JournalIntent::Unlink { .. }
        | JournalIntent::Chown { .. }
        | JournalIntent::SetTimes { .. }
        | JournalIntent::CopyUp { .. }
        | JournalIntent::Truncate { .. }
        | JournalIntent::Write { .. } => false,
    }
}
/// Whether a prepared-but-unfinished operation can be discarded by a reopen
/// rather than poisoning it.
///
/// The whole rule, in the positive form, because the positive form is what is
/// actually being asserted: **a pending entry is reconcilable only if its intent
/// implies no creation *and* its observed outcome is a failure.** Everything else
/// poisons. Written as one predicate rather than a list of poison cases because
/// the three ways to be unreconcilable are not independent special cases -- they
/// are the complement of a single narrow window, and enumerating them invited
/// exactly the two escapes that were found after this was first written.
///
/// The second conjunct is the transaction's **stage**, and `observed_result` is a
/// complete discriminator for it:
///
/// - `None` -- `prepare` may not have finished. `observe_result` goes through
///   `pending_for`, which refuses a poisoned session, and `prepare` poisons on
///   any error inside its closure, `copy_up`'s included. So a durable
///   `ObservedResult` *proves* `prepare` returned; its absence proves nothing,
///   and a half-run `copy_up` or `create_symlink` leaves the shadow holding
///   truncated content, or a placeholder with no backing index that reads as an
///   empty regular file. `lookup` prefers the shadow, so that is wrong content at
///   a path the run already exposed.
/// - `Some(Success)` -- `commit`'s precondition was met ("commit requires
///   observed success; abort failures"), so `commit` may have started, and it
///   applies the retired index, the whiteout markers and the `destroy` removal
///   *before* it writes `Commit`.
/// - `Some(Failure)` -- `prepare` completed, and `commit` can never have run for
///   it. This is the only stage at which the intent alone decides anything, and
///   it is the ordinary refused syscall #53 exists to let a run survive.
///
/// Keyed on the stage rather than on which intents happen to materialise, and
/// that is deliberate: a rule naming `CopyUp` and `Chown { copy_up: true }` would
/// be exact today and would be a restatement of which arm calls `copy_up`, with
/// no compiler behind it. "`prepare` may not have finished" is a property of the
/// transaction, not of its intent, and the arm list would drift away from it.
fn reconcilable_on_reopen(operation: &JournalPendingOperation) -> bool {
    !replay_must_poison(&operation.intent)
        && matches!(
            operation.observed_result,
            Some(OperationOutcome::Failure(_))
        )
}
impl NamespaceSession for Overlay {
    fn lock_origin(&self, state: &FdState) -> (ObjectId, Option<OperationId>) {
        let Some(path) = state
            .logical_path
            .as_ref()
            .and_then(|path| path.as_bytes().strip_prefix(b"/"))
        else {
            return (state.object, None);
        };
        let origin = self
            .routed_copies
            .get(path)
            .filter(|(_, copy)| *copy == state.object && !state.directory)
            .map_or(state.object, |(base, _)| *base);
        (origin, self.routed_creations.get(path).copied())
    }

    fn set_mapped_views(&mut self, folder: std::path::PathBuf) {
        self.keep_views_in(folder);
    }
    fn lend_mapping(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        shared: bool,
    ) -> Result<std::result::Result<Lent, Errno>> {
        self.lend(context, fd, shared)
    }
    fn mapping_reported(
        &mut self,
        context: &ProcessContext,
        fd: TracedFd,
        worked: bool,
    ) -> Result<bool> {
        self.reported(context, fd, worked)
    }
    fn mapping_to_move(&mut self) -> Result<Option<(MappedFile, BytePath)>> {
        self.wanted_move()
    }
    fn mapping_moved(&mut self) -> Result<()> {
        self.moved()
    }
    fn mapped_views(&self) -> Result<Vec<BytePath>> {
        self.due_views()
    }
    fn sync_mapped(&mut self, ranges: &[(BytePath, u64, u64)]) -> Result<Option<Errno>> {
        self.sync_ranges(ranges)
    }

    fn query_routed_cwd(
        &mut self,
        context: &ProcessContext,
        request: RoutedRequest,
    ) -> Result<ResolvedAction> {
        self.idle()?;
        self.routed_request = None;
        if !self.routed()? || self.routed_start.is_none() {
            return Err(unsupported("logical getcwd needs a routed launch"));
        }
        // Consume the null sizing query immediately so it cannot reach read(2).
        self.routed_request = Some(request);
        self.resolve(context, &FsOp::GetCwd)
    }

    fn set_routed_chdir(&mut self, enabled: bool) {
        self.last_base_read = None;
        self.planned_base_read = None;
        self.clear_prefixes();
        self.routed_chdir = enabled;
    }

    fn install_routed_directory(
        &mut self,
        task: TaskId,
        start: &crate::StartingDirectory,
    ) -> Result<()> {
        self.idle()?;
        if !self.routed_chdir || !self.routed()? || self.routed_start.is_none() {
            return Err(unsupported("unverified routed starting directory"));
        }
        let pin = DirectoryIdentity::from_start(start)?;
        self.verified_directory(&pin)?
            .ok_or_else(|| error(ErrorKind::StaleHandle, "deleted starting directory"))?;
        self.working_directories.insert(task, pin);
        Ok(())
    }

    fn inherit_routed_directory(&mut self, task: TaskId, parent: Option<TaskId>) {
        let binding = match parent {
            Some(id) => self.working_directories.get(&id),
            None => self.routed_start.as_ref(),
        };
        if let Some(binding) = binding.cloned() {
            self.working_directories.insert(task, binding);
        }
    }

    fn release_routed_directory(&mut self, task: TaskId) {
        self.last_base_read = None;
        self.planned_base_read = None;
        self.walks.retain(|(owner, ..), _| *owner != task);
        self.working_directories.remove(&task);
        self.directories.retain(|(owner, ..), _| *owner != task);
    }

    fn bind_routed_start(&mut self, cwd: &BytePath) -> Result<()> {
        self.clear_prefixes();
        self.routed_start = Some(self.directory_identity(cwd)?);
        Ok(())
    }
    fn set_local_descriptors(&mut self, enabled: bool) {
        self.local_descriptors = enabled;
    }
    fn query_custody(&mut self, run: RunId, generation: uuid::Uuid) -> Result<CustodyState> {
        if !self.custody_durable {
            return Err(error(
                ErrorKind::InvalidState,
                "custody durability requires disk replay",
            ));
        }
        self.custody
            .as_ref()
            .filter(|state| state.record.run_id == run && state.record.generation == generation)
            .cloned()
            .ok_or_else(|| error(ErrorKind::InvalidState, "custody generation not found"))
    }

    fn stop_providers(&mut self, ceiling: std::time::Instant) {
        // A panic while stopping one provider must not leave the other.
        let storage = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.storage.stop_provider(ceiling);
        }));
        self.journal.stop_provider(ceiling);
        if let Err(payload) = storage {
            std::panic::resume_unwind(payload);
        }
    }
    fn arm_custody(&mut self, record: &umbra_core::CustodyRecord) -> Result<umbra_core::Sequence> {
        Overlay::arm_custody(self, record.clone())
    }
    fn fail_custody(&mut self, record: &umbra_core::CustodyRecord) -> Result<umbra_core::Sequence> {
        Overlay::fail_custody(self, record.clone())
    }
    fn prepare_finish(
        &mut self,
        proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::Sequence> {
        Overlay::prepare_finish(self, proof.clone())
    }
    fn commit_custody(
        &mut self,
        proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::FinishRunReceipt> {
        Overlay::commit_custody(self, proof)
    }

    fn filesystem_metadata_capabilities(&self) -> &'static [&'static str] {
        &[umbra_core::capabilities::NAMESPACE_FILESYSTEM_METADATA_V1]
    }
    fn filesystem_metadata(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        token: umbra_core::FilesystemQueryToken,
    ) -> Result<std::result::Result<umbra_core::FilesystemReply, Errno>> {
        self.idle()?;
        if token.task != context.task || token.image_generation != context.exec_generation {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "filesystem query context mismatch",
            ));
        }
        let binding = match operation {
            FsOp::FstatFs { fd } => {
                let Some(state) = context.fds.get(fd) else {
                    return Ok(Err(Errno(9)));
                };
                let Some(binding) = &state.filesystem else {
                    return Ok(Err(Errno(45)));
                };
                // No pathname lookup: an open description retains its binding
                // through unlink, rename, copy-up and descriptor-number reuse.
                binding.clone()
            }
            _ => return Err(error(ErrorKind::ProtocolMismatch, "not a filesystem query")),
        };
        Ok(Ok(umbra_core::FilesystemReply {
            token,
            metadata: binding.metadata()?,
        }))
    }

    fn set_routed_request(&mut self, request: RoutedRequest) -> Result<()> {
        self.idle()?;
        self.routed_request = None;
        // A refusal is a value the caller is allowed to bind -- it is how an
        // `EFAULT` or an `EMFILE` reaches `resolve` -- so only a *bound* input has
        // to be well formed.
        if let Some(Ok(buffer)) = request.read_buffer {
            // The parts of a vector read are checked where they are filled.
            let one = request.write_extent != umbra_core::WriteExtent::Whole;
            if buffer.length == 0
                || (one && (buffer.length as usize > MAX_IO_BYTES || buffer.address == 0))
                || buffer.address.checked_add(buffer.length as u64).is_none()
            {
                return Err(error(ErrorKind::InvalidInput, "invalid routed read buffer"));
            }
        }
        if let Some(Ok(bytes)) = request.write_bytes.as_ref() {
            if bytes.len() > i32::MAX as usize {
                return Err(error(
                    ErrorKind::InvalidInput,
                    "routed write exceeds bounds",
                ));
            }
        }
        if let Some(Ok(descriptor)) = request.descriptor {
            if descriptor.0 < 0 {
                return Err(error(
                    ErrorKind::InvalidInput,
                    "a routed descriptor must be nonnegative",
                ));
            }
        }
        // Resolving takes the request. If a mapped file must move first, it is needed again.
        self.kept_request = self.maps_hosts().then(|| request.clone());
        self.routed_request = Some(request);
        Ok(())
    }
    fn routed_descriptor(&self) -> Result<Option<(TracedFd, FdState)>> {
        self.config()?;
        Ok(self.routed_descriptor.clone())
    }
    fn inherit_listings(&mut self, source: TaskId, generation: u64, survivors: &ProcessContext) {
        self.last_base_read = None;
        self.planned_base_read = None;
        let task = survivors.task;
        self.walks.retain(|(owner, ..), _| *owner != task);
        let mut groups = BTreeMap::<_, Listing>::new();
        let mut bindings = Vec::new();
        for (&fd, state) in &survivors.fds {
            if !state.directory {
                continue;
            }
            let Some(cursor) = self
                .directories
                .get(&(source, generation, fd, state.object))
            else {
                continue;
            };
            let listing = if task == source {
                // Exec preserves the open description, even at partial progress or EOF.
                cursor.clone()
            } else {
                // A child starts fresh (#194), but aliases inside it still agree.
                groups
                    .entry(std::sync::Arc::as_ptr(cursor))
                    .or_default()
                    .clone()
            };
            bindings.push(((task, survivors.exec_generation, fd, state.object), listing));
        }
        self.directories.retain(|(owner, ..), _| *owner != task);
        self.directories.extend(bindings);
    }

    fn descriptor_alias_changed(&mut self) {
        self.last_base_read = None;
        self.planned_base_read = None;
    }

    fn duplicate_listing(
        &mut self,
        context: &ProcessContext,
        source: TracedFd,
        target: TracedFd,
    ) -> Result<()> {
        self.idle()?;
        let task = context.task;
        let generation = context.exec_generation;
        self.walks.remove(&(task, generation, target));
        if let Some(old) = context.fds.get(&target) {
            self.directories
                .remove(&(task, generation, target, old.object));
        }
        let state = &context.fds[&source];
        if state.directory {
            let listing = self
                .directories
                .entry((task, generation, source, state.object))
                .or_default()
                .clone();
            self.directories
                .insert((task, generation, target, state.object), listing);
        }
        Ok(())
    }

    fn directory_page(&self, id: OperationId) -> Result<(u64, bool)> {
        let (key, next) = self
            .pending_for(id)?
            .plan
            .directory_next
            .as_ref()
            .ok_or_else(|| error(ErrorKind::InvalidState, "no pending directory page"))?;
        let start = self.listing(key, |c| c.consumed)?.unwrap_or(0);
        Ok((start, next.remaining.is_empty()))
    }

    fn routed_stat(&self) -> Result<Option<BlobStat>> {
        self.config()?;
        Ok(self.routed_stat.clone())
    }
    fn routed_end(&self) -> Option<u64> {
        self.routed_end
    }
    fn routed_bound(&self) -> Result<u64> {
        self.transfer_bound()
    }
    fn routed_cwd(&self) -> Result<Option<BytePath>> {
        self.config()?;
        Ok(self.routed_cwd.clone())
    }
    fn set_readlink_buffer(&mut self, address: u64, len: u32) -> Result<()> {
        self.idle()?;
        self.readlink_buffer = None;
        if len as usize > MAX_IO_BYTES || address.checked_add(len as u64).is_none() {
            return Err(error(ErrorKind::InvalidInput, "invalid readlink buffer"));
        }
        self.readlink_buffer = Some((address, len));
        Ok(())
    }
    fn set_stat_encoder(&mut self, encoder: Box<dyn StatEncoder>) -> Result<()> {
        self.idle()?;
        self.stat_encoder = Some(encoder);
        Ok(())
    }
    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        let path = self.typed_path(path, false)?;
        let (stat, shadow) = self.lookup(&path)?;
        self.target(&path, &stat, shadow)
    }
    fn stat(&mut self, path: &StoragePath, follow: bool) -> Result<BlobStat> {
        let path = self.typed_path(path, follow)?;
        Ok(self.lookup(&path)?.0)
    }

    fn set_directory_encoder(&mut self, encoder: Box<dyn DirectoryEncoder>) -> Result<()> {
        if self.pending.is_some() || self.poisoned {
            return Err(error(
                ErrorKind::InvalidState,
                "transaction pending or recovery required",
            ));
        }
        self.directory_encoder = Some(encoder);
        Ok(())
    }
    fn bind(&mut self, config: SessionConfig, base: Box<dyn Base>) -> Result<()> {
        if self.config.is_some() || self.poisoned {
            return Err(error(
                ErrorKind::InvalidState,
                "namespace already bound or poisoned",
            ));
        }
        if config.binding.run_id != config.context.run_id
            || config.recovery.run_id != config.context.run_id
            || config.context.writer_epoch.is_none()
            || config.lease.run_id != config.context.run_id
            || Some(config.lease.epoch) != config.context.writer_epoch
        {
            return Err(error(
                ErrorKind::InvalidInput,
                "run binding, recovery and writer authority must match",
            ));
        }
        // Two of the four predicates that stood here are gone
        // ([#65](https://github.com/invakid404/umbra/issues/65)), and the premise
        // behind them is retired rather than relaxed. It used to read: the
        // rollback list dies with the process, so a journal carrying a durable
        // `Prepare` must not be reopened at all. `prepare` has always fsynced
        // that `Prepare` *before* its creating arms, so the durable evidence was
        // never the missing piece; a reader for it was, and so was an `abort`
        // ordering under which an operation absent from `pending` asserts its
        // undo's recorded removals are durable instead of merely attempted.
        // `abort` supplies the second -- unwind, flush the shadow, then record --
        // and `replay_must_poison` the first.
        //
        // `last_valid_sequence` goes with it and not as an afterthought: it is
        // non-zero for *every* run that journaled anything at all, cleanly
        // finished ones included, so leaving it would have made the widening
        // vacuous — nothing reaching the classification could ever pass it.
        //
        // The other two keep refusing, for reasons that were never the retired
        // premise. Checkpoint-based recovery -- reconstructing logical state from
        // a published checkpoint -- is unimplemented; `Supervisor::resume` reopens
        // a run and classifies it, and refuses a checkpoint-bearing recovery for
        // exactly this reason rather than despite it. A torn tail may have eaten the very terminal
        // record this classification reads, and `open` has already physically
        // truncated those bytes under writer authority, so they cannot be
        // re-examined. Both are "don't know", and poisoning is not how to say
        // that: poisoning claims a *specific* transaction was left unreconciled,
        // which is a stronger statement than the evidence supports.
        if config.recovery.checkpoint.is_some()
            || config.recovery.tail != JournalTailRecovery::Intact
        {
            return Err(unsupported(
                "journal recovery with a checkpoint or a torn tail requires M1.5 reconciliation",
            ));
        }
        // Poison, do not refuse. `poisoned` already means "this session requires
        // recovery" and every operation refuses through `idle()`/`pending_for`,
        // so the run is as finished as a refused `bind` would have left it — but
        // it is *open*, and an operator holds a bound session whose recovery
        // state can be read, rather than an error and no handle. That difference
        // lets the supervisor reopen path report recovery requirements without
        // treating classification as permission to resume mutations.
        //
        // `any` rather than a per-operation verdict: one unreconcilable
        // transaction condemns the session, and the classification is not
        // recorded anywhere a later caller could mistake for a repair plan.
        //
        // "Inspected" is narrower than it may sound, and saying so plainly is
        // the point. It does *not* mean the session still serves reads: every
        // `NamespaceSession` entry point gates on `poisoned`, `stat` and
        // `read_link` included -- they reach `idle()` through `typed_path`,
        // which calls it on its first line. Nothing can be read or changed
        // through a poisoned session.
        //
        // What returning `Ok` rather than `Err` buys is therefore about the
        // *caller*, not the tree: the owner ends up holding a bound session
        // whose state is a structured verdict it can act on, instead of an
        // error that leaves it with no session at all and nothing to
        // distinguish "this journal is unreconcilable" from "binding failed".
        // Exposing a read surface on a poisoned session would be a separate
        // decision, and #65 does not make it.
        // Three independent grounds, ORed, and they answer different questions.
        //
        // `recovery_required` is a *declaration*: a previous session journaled
        // `JournalLifecycle::RecoveryRequired` because it aborted a transaction it
        // could not account for and did not undo. It is honoured unconditionally
        // rather than re-derived per intent, and that is the point -- the session
        // that wrote it held the transaction's actual state, while everything
        // available here is the intent alone. A reader with strictly less evidence
        // overruling a writer's explicit verdict is the inversion this whole
        // change exists to remove. It also cannot be recovered from `pending`: the
        // same session wrote the terminal record that empties it.
        //
        // `reconcilable_on_reopen` is an *inference* over what the inventory
        // still shows, for sessions that stopped without declaring anything -- a
        // crash, or a `prepare` that failed part-way and poisoned only itself. It
        // is stated positively, as the one narrow window in which a transaction
        // can be discarded: its intent implies no creation **and** its kernel
        // outcome was an observed failure. See that function for why the stage is
        // half the test and why `observed_result` is a complete discriminator
        // for it.
        //
        // Mapped stores that no record settled are the third: the store may have older
        // bytes than the view, and nothing here can say which are wanted.
        //
        // No ground subsumes another, and each poisons rather than refuses.
        // `all`, so an inventory with nothing in it is vacuously reconcilable --
        // which is right, and is the E6 case.
        let poisoned = config.recovery.recovery_required
            || !config.recovery.mapped_stores.is_empty()
            || config
                .recovery
                .custody
                .as_ref()
                .is_some_and(|state| state.recovery_only())
            || !config.recovery.pending.iter().all(reconcilable_on_reopen);
        // Seed the session from the inventory it just accepted. On master the two
        // predicates dropped above made a non-pristine state unbindable, so both
        // fields could start at their empty values and be right by construction;
        // widening is what makes them reachable, so the seeding belongs here
        // rather than in a later issue.
        //
        // `last_committed` feeds the run's terminal evidence. `finish_run` writes
        // `Lifecycle(RunCompleted { through: self.last_committed })` -- the
        // repo's "this run completed cleanly, through here" record -- and
        // `commit`'s non-mutating early return hands the same value back as a
        // receipt. Left at zero, a clean reopen of a journal holding N records
        // would journal a durable claim to have finished through sequence 0.
        // That is a false statement made durable, which is the class of defect
        // this whole change exists to remove, not one to leave behind it.
        //
        // `last_valid_sequence` rather than `durable` is the right source: this
        // is a position in the log, and `durable` is an `Option` naming a
        // *receipt* boundary that may legitimately be absent for a log that was
        // written and never acknowledged. A reopen inherits the log's extent.
        //
        // And "extent" is the precise word, not a loose one for "commit
        // boundary". The last valid frame may be a `Prepare` whose transaction
        // this very `bind` is about to discard, or one it is about to poison
        // over, so `last_committed` here can name a sequence no `Commit` ever
        // reached. That is still the right seed for what reads it -- `finish_run`
        // asks "how far does this run's log go", and `commit`'s non-mutating
        // early return wants the same -- but it is not a durability claim, and
        // nothing should start treating it as one. The field is named for its
        // in-session meaning, where every write to it *is* a commit; a reopen is
        // the one caller for which those two readings come apart.
        self.last_committed = config.recovery.last_valid_sequence;
        // And the operation IDs the inventory still carries. `prepare` refuses a
        // reused ID (`used_operations`), which exists so one ID cannot carry two
        // `Prepare` records; a reopen that forgot the unfinished ones would let a
        // caller spend an ID that already has a durable `Prepare` behind it.
        // `apply_recovery` `insert`s by operation ID, so a duplicate would not
        // corrupt the replay -- it would silently overwrite the older intent,
        // which is worse than refusing.
        //
        // **Only the pending ones, and that is short of what the log spent.**
        // `apply_recovery` drops an operation on either terminal record, so a
        // committed or aborted ID never reaches this function and stays
        // re-spendable across a reopen. Two consequences, neither reached from
        // the binary today: a second `Prepare` under a committed ID would be
        // accepted, and -- because `NEXT_SESSION` restarts at 1 in each process
        // -- the reused seed derives the *same* storage operation ID for the same
        // `(session, serial)` pair as the earlier run while carrying a different
        // idempotency key, which is the collision `OperationId::derive` warns
        // about. Closing it needs `RecoveryState` to carry the spent IDs, which
        // is a wider change than the widening that exposed it; it is recorded as
        // a follow-up rather than guessed at here.
        self.used_operations
            .extend(config.recovery.pending.iter().map(|p| p.operation_id));
        self.custody = config.recovery.custody.clone();
        self.custody_durable = self.custody.is_some();
        self.clear_prefixes();
        self.config = Some(config);
        self.renewed_at = Some(clock_now());
        self.base = Some(base);
        self.poisoned = poisoned;
        Ok(())
    }
    /// `poisoned` is the whole answer, and reading it needs no gate of its own:
    /// this is the one question a session that cannot serve is still able to
    /// answer, which is what `bind` returning `Ok` on a poison verdict was for.
    fn requires_recovery(&self) -> Result<bool> {
        self.config()?;
        Ok(self.poisoned)
    }
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        self.idle()?;
        let resolved = self.typed_path(path, true)?;
        let path = &resolved;
        let (stat, shadow) = self.lookup(path)?;
        if stat.kind != ObjectKind::File {
            return Err(error(ErrorKind::InvalidPath, "read target is not a file"));
        }
        if out.len() > MAX_IO_BYTES || offset.checked_add(out.len() as u64).is_none() {
            return Err(error(ErrorKind::InvalidInput, "read exceeds bounds"));
        }
        self.read_file(path, shadow, offset, out)
    }
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage> {
        self.idle()?;
        if limit == 0 || limit > MAX_DIRECTORY_ENTRIES {
            return Err(error(
                ErrorKind::InvalidInput,
                "invalid directory page limit",
            ));
        }
        let mut entries = if let Some(cursor) = cursor {
            let (owner, entries) = self
                .pages
                .get(&cursor.0)
                .ok_or_else(|| error(ErrorKind::StaleHandle, "unknown directory cursor"))?;
            if owner != path {
                return Err(error(
                    ErrorKind::StaleHandle,
                    "cursor belongs to another directory",
                ));
            }
            entries.clone()
        } else {
            let resolved = self.typed_path(path, true)?;
            self.merged(&resolved, false)?
        };
        let next = if entries.len() > limit as usize {
            let remainder = entries.split_off(limit as usize);
            self.serial += 1;
            let token = format!("{}/{}", self.session, self.serial).into_bytes();
            self.pages.insert(token.clone(), (path.clone(), remainder));
            Some(ListCursor(token))
        } else {
            None
        };
        Ok(DirectoryPage { entries, next })
    }
    fn prepare(
        &mut self,
        operation: OperationId,
        action: &ResolvedAction,
    ) -> Result<PreparedAction> {
        let prefix_open = std::mem::take(&mut self.planned_prefix_open);
        let candidate = self.planned_base_read.take();
        self.idle()?;
        if matches!(action, ResolvedAction::LocalHost(_)) {
            return Err(error(
                ErrorKind::InvalidState,
                "local host operations cannot be prepared",
            ));
        }
        if self.used_operations.contains(&operation) {
            return Err(error(
                ErrorKind::InvalidState,
                "operation ID has already been used",
            ));
        }
        let plan = self
            .planned
            .take()
            .ok_or_else(|| error(ErrorKind::InvalidState, "resolve must precede prepare"))?;
        if &plan.action != action {
            return Err(error(
                ErrorKind::InvalidInput,
                "action differs from resolved plan",
            ));
        }
        let local_open = plan.local_open.clone();
        // Do all potentially slow host reads before authorizing a durable
        // intent, then recheck both names. Use that very binding for intent.
        let mut staged = None;
        // Invalidate before any possible name change, including copy-up
        // and changes rolled back on abort. No resolution overlaps prepare.
        if plan.mutation {
            self.last_base_read = None;
            self.clear_prefixes();
            self.name_generation = self.name_generation.wrapping_add(1);
            if self.name_generation == 0 {
                self.walks.clear();
            }
        }
        let intent = if plan.mutation {
            let existing = if let Some(bindings) = &plan.bindings {
                self.verify_copy_names(&plan, bindings)?;
                if let Some((stat, false)) = &bindings.source {
                    if stat.kind == ObjectKind::File
                        && plan.destination.as_ref() != Some(&plan.path)
                    {
                        let copy = match self.views.copy(&plan.path) {
                            Some(view) => view,
                            None => self.base().stage_copy(&plan.path, stat),
                        };
                        // Prefer the mapped-object refusal even if a swap also
                        // made the checked open or read fail.
                        self.verify_copy_names(&plan, bindings)?;
                        staged = Some(copy?);
                    }
                }
                bindings.source.clone()
            } else {
                absent(self.lookup(&plan.path))?
            };
            Some(Self::intent(&plan, operation, existing)?)
        } else {
            None
        };
        // Read here, while `intent` is still owned, for the drift guard at the
        // end of this closure. See that assertion for what it is guarding.
        let must_poison = intent.as_ref().map(replay_must_poison);
        self.used_operations.insert(operation);
        self.pending = Some(Pending {
            id: operation,
            plan: plan.clone(),
            outcome: None,
            whiteouts: vec![],
            retired_index: None,
            destroy: None,
            rollback: vec![],
        });
        // Any failure after append may have left durable intent or storage effects.
        // Keep the session stopped for explicit recovery instead of guessing rollback.
        let result = (|| {
            if let Some(intent) = intent {
                self.record(operation, JournalPayload::Prepare { intent }, true)?;
            }
            let mut executable = plan.action.clone();
            match &plan.operation {
                FsOp::Open { flags, mode, .. } if plan.mutation => {
                    let exists = match &plan.bindings {
                        Some(verified) => verified.source.is_some(),
                        None => absent(self.lookup(&plan.path))?.is_some(),
                    };
                    if exists {
                        self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                    } else {
                        // The object itself is a file, so `abort` can unlink it;
                        // the ancestors materialised over nothing are
                        // directories `abort` can now `rmdir`. Ancestors first
                        // and in walk order, object last, so the reverse walk
                        // empties each directory before removing it. Nothing
                        // latches here any more.
                        let ancestors = self.create(&plan.path, CreateKind::File, *mode)?;
                        self.queue_ancestors(ancestors);
                        let pending = self.pending.as_mut().unwrap();
                        pending
                            .rollback
                            .push(RollbackEntry::File(plan.path.clone()));
                        pending.whiteouts.push((plan.path.clone(), false));
                    }
                    // A routed open has no kernel call behind it, so anything
                    // the flags asked the kernel to do has to be done here.
                    // `O_TRUNC` is the only one: `O_CREAT`/`O_EXCL` were
                    // discharged by the `create` above, and the `Rewrite` branch
                    // below clears them for the same reason.
                    //
                    // Ordered after the create/copy-up, because truncating
                    // requires the object to exist in the shadow -- and it is a
                    // `Truncate` request rather than a zero-length write because
                    // `WriteAt` cannot shorten an object.
                    if flags.truncate && matches!(executable, ResolvedAction::Emulate(_)) {
                        let length = self.lookup(&plan.path)?.0.len;
                        if length != 0 {
                            let context = self.context()?;
                            match self.storage.execute(&StorageRequest {
                                context,
                                operation: StorageOperation::Truncate {
                                    path: plan.path.clone(),
                                    len: 0,
                                },
                            })? {
                                StorageResponse::Truncated(_) => {}
                                _ => {
                                    return Err(error(
                                        ErrorKind::ProtocolMismatch,
                                        "storage answered a truncate with something else",
                                    ))
                                }
                            }
                            let cut = self.views.resized(&plan.path, 0);
                            self.keep_step(cut)?;
                        }
                    }
                    // Creation was executed through Storage, so O_EXCL must not run twice.
                    if let ResolvedAction::Rewrite(physical) = &mut executable {
                        if let FsOp::Open {
                            flags: prepared, ..
                        } = &mut physical.operation
                        {
                            prepared.create = false;
                            prepared.exclusive = false;
                            prepared.truncate = flags.truncate;
                        }
                    }
                }
                // Four objects, not the three the placeholder-plus-blobs framing
                // names. `create_symlink` writes the target blob, the placeholder
                // and the backing index — and reaching the placeholder through
                // `create` also materialises its shadow ancestors over nothing,
                // exactly as the creating-`Open` arm's do. So the ancestors are
                // queued first, as ordinary `Directory` entries, and the reverse
                // walk in `abort` unwinds them leaf-first like every other
                // materialised ancestor; the other three go in one
                // `RollbackEntry::Symlink`, because they are not independently
                // reachable — the index's *name* is derived from the
                // placeholder's backend object ID, so removing the placeholder
                // first leaves the index underivable and stranded.
                //
                // This arm latched `Pending.created` until
                // [#69](https://github.com/invakid404/umbra/issues/69), on the
                // premise that undoing the set was its own problem. It is this
                // entry now, and there is no latch left to fall back on — see
                // `Pending.rollback`.
                FsOp::Symlink { target, .. } => {
                    let created = self.create_symlink(&plan.path, target, ObjectId(operation.0))?;
                    self.queue_ancestors(created.ancestors);
                    let pending = self.pending.as_mut().unwrap();
                    pending.rollback.push(RollbackEntry::Symlink {
                        backing_index: created.backing_index,
                        target_blob: created.target_blob,
                        placeholder: plan.path.clone(),
                    });
                    pending.whiteouts.push((plan.path.clone(), false));
                }
                // The creating-`Open` arm with `CreateKind::Directory`: the
                // directory this makes and every ancestor materialised over
                // nothing are all removable through `remove_directory`, so the
                // arm records an undo instead of latching. It latched
                // `Pending.created` unconditionally until #64, on the premise that
                // `LocalStorage` could not remove a directory at all — that
                // premise is now false, and after #69 the latch itself is gone.
                //
                // `resolve` answers `Emulate` for `Mkdir` (see the
                // `Symlink | Mkdir | Unlink` arm), so the supervisor's
                // `syscall_exit` never drives a `KernelRefused` abort here today.
                // Wired anyway: leaving a latch standing on a dead premise is
                // worse than either alternative, and `Overlay::abort` is callable
                // directly, so the rule is pinned at the layer that owns it.
                FsOp::Mkdir { mode, .. } => {
                    let ancestors = self.create(&plan.path, CreateKind::Directory, *mode)?;
                    self.queue_ancestors(ancestors);
                    self.pending
                        .as_mut()
                        .unwrap()
                        .rollback
                        .push(RollbackEntry::Directory(plan.path.clone()));
                    // Keep an existing directory whiteout as an opaque-base marker.
                }
                // Nothing is destroyed here, deliberately. This arm used to
                // call `remove_symlink_index` and `storage.unlink` inline, which
                // made an `Unlink` the one `Whiteout`-class transaction with an
                // effect outside `commit`, so any abort of one arrived after the
                // shadow object was already gone. An abort was the *lucky* case
                // and not the reachable one: the supervisor's entry path refuses
                // an `Emulate` only after `prepare` has run, so on the path an
                // intercepted `unlink(2)` actually took, the run was abandoned
                // into recovery with `pending` still set, a dangling `Prepare`
                // record and no `Abort` record at all -- and the object went with
                // it whenever the target had been materialised in the shadow,
                // both steps here having been gated on `shadow_stat`.
                // It is a plan now, consumed in `commit` beside the whiteout it
                // belongs to. See `Pending.destroy`, and `Pending.rollback` for
                // why this needs no entry: there is nothing created to roll
                // back.
                //
                // The discriminant comes straight off the `FsOp` the tracee
                // supplied, which `resolve` has already validated against
                // `stat.kind`, so the plan and the object can never disagree.
                FsOp::Unlink { directory, .. } => {
                    let pending = self.pending.as_mut().unwrap();
                    pending.destroy = Some(if *directory {
                        Destroy::Directory(plan.path.clone())
                    } else {
                        Destroy::File(plan.path.clone())
                    });
                    pending.whiteouts.push((plan.path.clone(), true));
                }
                // The routed write: the one arm that performs a data mutation
                // itself rather than preparing one for the kernel.
                //
                // Order is the same discipline every other arm follows, and each
                // step depends on the one before it. The `Prepare` record is
                // already appended *and flushed* above, so the durable intent
                // exists before any byte lands. `copy_up` then makes sure the
                // object is in the shadow: without it a write to a base-only
                // object would mutate the immutable base in place, which is the
                // one thing this engine must never do. Only then do the bytes go
                // out, and `commit` records that they did.
                //
                // The loop is `copy_up`'s, for the same reason: `Storage::write_at`
                // may answer short, and `resolve` already promised the tracee the
                // whole count. A backend that makes no progress is an error rather
                // than an infinite retry.
                FsOp::Sync { .. } if !plan.path.as_bytes().is_empty() => {}
                FsOp::Sync { .. } => {
                    let context = self.context()?;
                    let receipt = self.storage.flush(&FlushRequest {
                        context,
                        scope: FlushScope::EntireRun,
                    })?;
                    self.stable(&receipt)?;
                }
                FsOp::Write { .. } if plan.mutation => {
                    let (offset, bytes) = plan.routed_write.clone().ok_or_else(|| {
                        error(
                            ErrorKind::InvalidState,
                            "a routed write reached prepare with no bytes",
                        )
                    })?;
                    self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                    // MUTATION PROBE B -- write routing. Compiled out of every
                    // build that does not ask for it.
                    //
                    // The bytes are dropped and the transaction still reports the
                    // success `resolve` planned, which is the whole point: a probe
                    // that returned an error would only prove that errors
                    // propagate. The tracee is told its write landed, so the
                    // end-to-end toy fails at its *read-back* -- a different exit
                    // code from probe A's -- and the object in the store is absent
                    // or zero-length, which is the assertion a read fault could
                    // not also produce.
                    #[cfg(feature = "mutation-probe-write")]
                    let _ = (offset, bytes);
                    #[cfg(not(feature = "mutation-probe-write"))]
                    {
                        if plan.routed_grows {
                            let context = self.context()?;
                            match self.storage.execute(&StorageRequest {
                                context,
                                operation: StorageOperation::Truncate {
                                    path: plan.path.clone(),
                                    len: offset,
                                },
                            })? {
                                StorageResponse::Truncated(_) => {}
                                _ => {
                                    return Err(error(ErrorKind::ProtocolMismatch, "growth reply"))
                                }
                            }
                            let grown = self.views.resized(&plan.path, offset);
                            self.keep_step(grown)?;
                        }
                        let mut written = 0usize;
                        let bound = self.transfer_bound()? as usize;
                        while written < bytes.len() {
                            if written > 0 || plan.routed_grows {
                                self.renew_between_pieces()?;
                            }
                            let context = self.context()?;
                            let until = bytes.len().min(written + bound);
                            let count = self.storage.write_at(
                                &context,
                                &plan.path,
                                offset + written as u64,
                                &bytes[written..until],
                            )?;
                            if count == 0 {
                                return Err(error(ErrorKind::Io, "routed write made no progress"));
                            }
                            let taken = &bytes[written..written + count];
                            let at = offset + written as u64;
                            let wrote = self.views.wrote(&plan.path, at, taken);
                            self.keep_step(wrote)?;
                            written += count;
                        }
                    }
                }
                // Ownership is changed by the kernel against the rewritten
                // shadow path, so the object has to be in the shadow first;
                // otherwise the immutable base would be mutated in place.
                FsOp::Fchownat { .. } => {
                    self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                }
                FsOp::Ftruncate { length, .. } => {
                    self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                    let context = self.context()?;
                    match self.storage.execute(&StorageRequest {
                        context,
                        operation: StorageOperation::Truncate {
                            path: plan.path.clone(),
                            len: *length,
                        },
                    })? {
                        StorageResponse::Truncated(_) => {}
                        _ => return Err(error(ErrorKind::ProtocolMismatch, "ftruncate reply")),
                    }
                    let resized = self.views.resized(&plan.path, *length);
                    self.keep_step(resized)?;
                }
                FsOp::Fchmod { mode, .. } => {
                    self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                    let context = self.context()?;
                    let response = self.storage.execute(&StorageRequest {
                        context,
                        operation: StorageOperation::SetMetadata {
                            path: plan.path.clone(),
                            update: MetadataUpdate {
                                mode: Some(*mode),
                                uid: None,
                                gid: None,
                                accessed_nanos: None,
                                modified_nanos: None,
                            },
                        },
                    })?;
                    if !matches!(response, StorageResponse::MetadataSet(stat) if stat.mode & 0o7777 == *mode)
                    {
                        return Err(error(
                            ErrorKind::ProtocolMismatch,
                            "store did not confirm fchmod mode",
                        ));
                    }
                }
                // Same first step as the chown above and for the same reason,
                // then the effect itself -- because unlike a chown there is no
                // kernel call behind this one. `resolve` answered `Emulate`, so
                // if the times are not set here they are not set at all, and the
                // tracee would have been told a successful `utimensat` that did
                // nothing. That is the silent wrong answer this engine refuses,
                // which is why the storage request is made here rather than left
                // to a rewrite that does not exist.
                //
                // Ordered after the copy-up: a base-only object has no shadow
                // path to set metadata on until `copy_up` has made one. And
                // after the `Prepare` record, which the closure above this match
                // has already appended and flushed -- the durable intent lands
                // before the effect, the rule every arm here keeps.
                //
                // Nothing is queued for rollback. `copy_up` records nothing (see
                // `Pending.rollback`), and a metadata change creates no object,
                // so there is no undo for this arm to lose -- which is the
                // classification `replay_must_poison` restates for
                // `JournalIntent::SetTimes`.
                FsOp::SetTimes {
                    accessed_nanos,
                    modified_nanos,
                    ..
                }
                | FsOp::SetDescriptorTimes {
                    accessed_nanos,
                    modified_nanos,
                    ..
                } => {
                    // The copy has the time of the copying. Where the call leaves the
                    // modification time out, the program still has to find the host
                    // file's. The storage contract reports no access time.
                    let copied = self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                    let modified_nanos = modified_nanos.or(copied.map(|host| host.modified_nanos));
                    let context = self.context()?;
                    match self.storage.execute(&StorageRequest {
                        context,
                        operation: StorageOperation::SetMetadata {
                            path: plan.path.clone(),
                            update: MetadataUpdate {
                                mode: None,
                                uid: None,
                                gid: None,
                                accessed_nanos: *accessed_nanos,
                                modified_nanos,
                            },
                        },
                    })? {
                        StorageResponse::MetadataSet(_) => {}
                        // Not tolerated the way `carry_ownership` tolerates a
                        // refusal, and the difference is whose request it is. A
                        // carried owner is umbra's own fidelity improvement on
                        // top of an operation that already succeeded; this *is*
                        // the operation the tracee asked for, and a backend that
                        // will not perform it has not performed it.
                        _ => {
                            return Err(error(
                                ErrorKind::ProtocolMismatch,
                                "storage answered a set_metadata with something else",
                            ))
                        }
                    }
                }
                FsOp::Rename { .. } => {
                    let destination = plan.destination.as_ref().unwrap();
                    if destination != &plan.path {
                        self.copy_up(&plan.path, plan.bindings.as_ref(), staged.take())?;
                        // Only parents this call had to create over *nothing*
                        // count. Renaming into a directory already in the shadow
                        // materialises nothing; renaming into one the base holds
                        // but has not been copied up yet materialises a shadow of
                        // a directory the run already exposes, which is equally
                        // reconcilable now that `parents` answers logically. The
                        // destination object itself is not created here - the
                        // kernel's own rename would have made it - so there is
                        // nothing to roll back for the object itself. The
                        // ancestors created over nothing *are* rolled back, in
                        // walk order so the reverse walk unwinds leaf-first.
                        //
                        // `copy_up` above contributes no entry, and the reason
                        // no directory queued here can be non-empty because of it
                        // is **statement order**, not path shape. It is not that
                        // the source lies outside the destination's subtree --
                        // it frequently does not: `rename("d/a", "d/target")`
                        // puts the copied-up source directly inside the
                        // destination's own parent. What holds is that `copy_up`
                        // runs *first*, so every ancestor it had to materialise
                        // already answers `shadow_stat` by the time `parents`
                        // walks, and `parents` only returns ancestors it created
                        // itself. A shared ancestor is therefore excluded from
                        // this list and stays standing, which is also the right
                        // answer: the copied-up file inside it is not ours to
                        // remove. The exclusion therefore depends on this order;
                        // treat the two statements as ordered rather than
                        // independent.
                        let ancestors = self.parents(destination)?;
                        self.queue_ancestors(ancestors);
                        if let Some(stat) = self.shadow_stat(destination)? {
                            let index = symlink_index(stat.object_id)?;
                            if self.shadow_stat(&index)?.is_some() {
                                self.pending.as_mut().unwrap().retired_index = Some(index);
                            }
                        }
                        self.pending.as_mut().unwrap().whiteouts =
                            vec![(plan.path.clone(), true), (destination.clone(), false)];
                    }
                }
                // Every arm above that materialises anything records its undo;
                // every arm that falls through here materialises nothing. That
                // split is restated durably, one file down, by
                // `replay_must_poison`, which a reopen consults for exactly this
                // question -- and an arm that changes its answer has to carry
                // the change across by hand. The compiler catches only the other
                // direction: a new `JournalIntent` variant.
                _ => {}
            }
            // Complete a routed `Open`'s descriptor binding, now that the object
            // exists. Outside the match above because both an open that
            // materialised something and one that only resolved an existing
            // object need it, and the arm above runs only for the first.
            //
            // The identity is read from the tree rather than derived: a created
            // object's is whatever the shadow assigned it, and a copied-up one's
            // is the copy's, not the base's.
            if let Some((descriptor, flags, logical_path)) = self.routed_open.take() {
                self.checking_prefixes =
                    prefix_open && !plan.mutation && self.prefix_writer_matches();
                let found = self.lookup(&plan.path);
                self.checking_prefixes = false;
                let (stat, _) = found?;
                self.routed_descriptor = Some((
                    descriptor,
                    FdState {
                        filesystem: Some(umbra_core::FilesystemBinding::overlay(
                            self.config()?.context.run_id,
                        )),
                        object: stat.object_id,
                        logical_path: Some(logical_path),
                        // **What the object is, not what the caller asked for.**
                        // This was a hardcoded `false`, which was accurate while
                        // a routed open of a directory was refused outright: no
                        // routed descriptor could name one. Now that directory
                        // reads are served it has to be the truth, and the truth
                        // is the object's kind -- `fts` opens the directory it
                        // reads with `O_DIRECTORY` but saves its working
                        // directory with a bare `open(".")`, measured, so a flag
                        // would answer `false` for a descriptor that is very
                        // much a directory and `fchdir` would refuse it.
                        directory: stat.kind == ObjectKind::Directory,
                        flags,
                        // Always zero, including for a descriptor opened onto an
                        // object that already had content: POSIX starts every
                        // `open` at offset zero, and `O_APPEND` -- the one flag
                        // that would not -- is refused for a routed open.
                        offset: 0,
                    },
                ));
            }
            // The drift guard, and the one hazard `replay_must_poison`'s
            // exhaustiveness does *not* cover. The compiler catches a new
            // `JournalIntent` variant; it cannot catch an arm above that starts
            // recording an undo under an intent the classifier already calls
            // reconcilable, because `Overlay::intent` maps several `FsOp`s onto
            // the same intent and nothing links the two sites. That drift would
            // be silent in exactly the way a false invariant is: the run would
            // reopen clean over a creation whose undo list died with the process.
            //
            // **The safe implication only, never the biconditional.** "Recorded
            // an undo => poisons" is what has to hold. The converse must not be
            // asserted: `Rename` poisons and legitimately records nothing when
            // its destination parents already existed, and `Rename { from == to }`
            // poisons while creating nothing at all -- both are deliberate
            // fail-closed choices, and an `if and only if` here would call them
            // defects.
            //
            // `debug_assert!` because it is a statement about this file's own
            // consistency, checkable by the test suite, not a runtime condition a
            // release build should pay for or a caller can provoke.
            debug_assert!(
                self.pending.as_ref().unwrap().rollback.is_empty() || must_poison == Some(true),
                "an arm recorded an undo under an intent replay_must_poison calls reconcilable"
            );
            self.pending.as_mut().unwrap().plan.action = executable.clone();
            Ok(PreparedAction {
                operation_id: operation,
                action: executable,
                local_open,
            })
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        if result.is_ok() {
            self.planned_base_read = candidate;
        }
        result
    }
    fn observe_result(&mut self, operation: OperationId, result: &OperationOutcome) -> Result<()> {
        let candidate = self.planned_base_read.take();
        let routed = self.routed_chdir;
        let pending = self.pending_for(operation)?;
        if pending.outcome.is_some() {
            return Err(error(ErrorKind::InvalidState, "result already observed"));
        }
        if let ResolvedAction::Emulate(expected) = &pending.plan.action {
            // A positional read can still fail while copying its resolved
            // bytes to the caller, and so can a routed sequential one. Only
            // these non-mutating replies admit that failure; the observed errno
            // then corroborates the normal abort.
            let copy_fault = !pending.plan.mutation
                && match pending.plan.operation {
                    FsOp::Read { offset, .. } => offset.is_some() || routed,
                    _ => false,
                }
                && !expected.memory_writes.is_empty()
                && matches!(result, OperationOutcome::Failure(Errno(14)));
            if &expected.outcome != result && !copy_fault {
                return Err(error(
                    ErrorKind::InvalidInput,
                    "outcome differs from executed emulation",
                ));
            }
        }
        if pending.plan.mutation {
            if let Err(e) = self.record(
                operation,
                JournalPayload::ObservedResult {
                    outcome: result.clone(),
                },
                true,
            ) {
                self.poisoned = true;
                return Err(e);
            }
        }
        self.pending.as_mut().unwrap().outcome = Some(result.clone());
        self.planned_base_read = candidate;
        Ok(())
    }
    fn commit(&mut self, operation: OperationId) -> Result<CommitReceipt> {
        let candidate = self.planned_base_read.take();
        let pending = self.pending_for(operation)?;
        if !matches!(pending.outcome, Some(OperationOutcome::Success { .. })) {
            return Err(error(
                ErrorKind::InvalidState,
                "commit requires observed success; abort failures",
            ));
        }
        let closed = pending.plan.directory_closed;
        if !pending.plan.mutation {
            if let Some((key, entries)) = pending.plan.directory_next.clone() {
                *self
                    .directories
                    .entry(key)
                    .or_default()
                    .lock()
                    .map_err(|_| error(ErrorKind::InvalidState, "directory cursor poisoned"))? =
                    Some(entries);
            }
            // The other half of the same cache, applied in the same place and
            // under the same guard: observed success, nothing journalled. A
            // descriptor that really closed cannot answer another `ReadDir`, and
            // its number is about to be reissued.
            //
            // Close detaches this binding only. Replacement detaches its target
            // in duplicate_listing; exec rebinds survivors in inherit_listings.
            if let Some((task, generation, fd)) = closed {
                self.walks.remove(&(task, generation, fd));
                // MUTATION PROBE G -- the eviction itself. Compiled out of every
                // build that does not ask for it, so no product binary contains
                // this branch.
                //
                // It removes *only* the eviction, and that is what makes it a
                // probe rather than a break: the insert above still happens, the
                // close is still routed and still journalled, and the tracee
                // still sees a successful `close`. What survives is the entry
                // this line exists to delete -- a completed enumeration's empty
                // remainder, under a key whose `fd` is about to be reissued.
                //
                // The behaviour it restores is measured, not imagined, and the
                // measurement is recorded at `resolve_routed_close` above: a
                // program that listed a directory, closed it and listed it
                // again got three names then *nothing*, exit 0, because
                // `resolve_directory` prefers this cache over `merged`. So a
                // test that passes with this enabled is a test whose second
                // enumeration never depended on the eviction, and the
                // discriminator is the one an exit code cannot carry: the second
                // listing's *names*.
                #[cfg(not(feature = "mutation-probe-dircache"))]
                self.directories
                    .retain(|(t, g, f, _), _| (*t, *g, *f) != (task, generation, fd));
                #[cfg(feature = "mutation-probe-dircache")]
                let _ = (task, generation, fd);
            }
            self.pending = None;
            self.last_base_read = candidate;
            return Ok(CommitReceipt {
                operation_id: operation,
                sequence: self.last_committed,
            });
        }
        // Only a new file, not O_CREAT on an existing file or copy-up,
        // queues a whiteout clear for a routed Open.
        let creating =
            self.routed_descriptor.is_some() && matches!(pending.plan.operation, FsOp::Open { .. });
        let whiteouts = pending.whiteouts.clone();
        let retired_index = pending.retired_index.clone();
        let destroy = pending.destroy.clone();
        let result = (|| {
            // Resolve the visible identity before the whiteout hides a base
            // directory or removal discards a materialized directory's origin.
            let removed = match &destroy {
                Some(Destroy::Directory(path)) if self.routed_start.is_some() => {
                    Some(self.removal_identity(path)?)
                }
                _ => None,
            };
            if let Some(index) = retired_index {
                let context = self.context()?;
                self.storage.unlink(&context, &index)?;
            }
            for (path, present) in whiteouts {
                self.set_whiteout(&path, present)?;
                // Unlink, creation and both sides of rename retire the old name.
                self.routed_copies.remove(path.as_bytes());
                self.views.forget(path.as_bytes());
                if creating && !present {
                    self.routed_creations
                        .insert(path.as_bytes().to_vec(), operation);
                } else {
                    self.routed_creations.remove(path.as_bytes());
                }
            }
            // After the markers and before the flush. A shadow object outranks
            // its own whiteout, so a destruction that fails here leaves the path
            // visible -- the pre-transaction view plus an inert marker -- and the
            // session poisons with the object still standing for recovery to
            // find. The other order would leave the object gone and nothing
            // hiding the base, resurrecting a base object at a path the tracee
            // was told is deleted.
            //
            // For a directory that residue argument does **not** transfer
            // verbatim, and inheriting it silently would be wrong. A failed
            // `remove_directory` leaves the shadow directory standing, so
            // `lookup` still resolves it -- but the marker *was* written, so
            // `merged` now short-circuits its base enumeration and the base
            // children are hidden. The residue is "the directory is still there,
            // but its base children are not", which is not the pre-transaction
            // view. The order stays anyway: reversing it makes a *successful*
            // destroy followed by a failed `set_whiteout` expose the whole base
            // directory and every child at a path the tracee was told it had
            // removed, and lying to a live tracee about a completed `rmdir` is
            // worse than an imperfect residue in a session that has already
            // poisoned and whose only reader is recovery.
            match destroy {
                // Index before placeholder, transcribing #69's rule rather than
                // restating it: `remove_symlink_index` derives the index name
                // from a live `shadow_stat` of the placeholder, so the
                // placeholder has to outlive it.
                Some(Destroy::File(path)) => {
                    self.remove_symlink_index(&path)?;
                    if self.shadow_stat(&path)?.is_some() {
                        let context = self.context()?;
                        self.storage.unlink(&context, &path)?;
                    }
                }
                // No `remove_symlink_index`: a directory's object ID never keys
                // a `symlinks/objects/` entry, so the call could only ever be a
                // stat that misses. The `shadow_stat` re-probe is the same one
                // the file arm does and for the same reason (#66) -- a base-only
                // directory has nothing in the shadow to remove, and the marker
                // alone is the whole effect.
                Some(Destroy::Directory(path)) => {
                    // Bound rather than inlined into the `if`: the probe is
                    // fallible, so it cannot be a match guard, and clippy reads
                    // a bare `if` as the sole arm body as one that should have
                    // been.
                    if let Some(directory) = self.shadow_stat(&path)? {
                        let context = self.context()?;
                        self.storage.remove_directory(&context, &path)?;
                        self.local_directory_origins.remove(&directory.object_id);
                    }
                }
                None => {}
            }
            let context = self.context()?;
            let receipt = self.storage.flush(&FlushRequest {
                context,
                scope: FlushScope::EntireRun,
            })?;
            if receipt.run_id != self.config()?.context.run_id
                || Some(receipt.writer_epoch) != self.config()?.context.writer_epoch
                || receipt.durability == Durability::None
            {
                return Err(error(
                    ErrorKind::ProtocolMismatch,
                    "invalid storage durability receipt",
                ));
            }
            // One Rename intent + Commit defines both whiteout changes. The engine
            // blocks readers throughout; crash recovery must replay the pair.
            let sequence = self.record(operation, JournalPayload::Commit, true)?;
            if let Some(object) = removed {
                self.mark_removed(object);
            }
            self.last_committed = sequence;
            Ok(CommitReceipt {
                operation_id: operation,
                sequence,
            })
        })();
        match result {
            Ok(receipt) => {
                self.pending = None;
                Ok(receipt)
            }
            Err(e) => {
                self.poisoned = true;
                Err(e)
            }
        }
    }
    fn abort(&mut self, operation: OperationId, reason: &AbortReason) -> Result<()> {
        self.planned_base_read = None;
        let pending = self.pending_for(operation)?;
        // Materialisation may already have effects. We do not clear a mutated
        // session or claim those effects were rolled back. An emulated `Unlink`
        // used to belong in that sentence and no longer does: its `prepare`
        // records a plan and performs nothing (#66).
        let mutation = pending.plan.mutation;
        // A kernel refusal is the one abort whose effects are fully accounted
        // for: `prepare` journaled them, `observe_result` journaled the kernel's
        // verdict, and nothing else ran. Reconciling it and letting the tracee
        // see its errno is the contract the supervisor's `syscall_exit` states;
        // poisoning here would kill the run over an ordinary `EPERM`, which is
        // the defect in [#53](https://github.com/invakid404/umbra/issues/53).
        //
        // `reason` is only a claim by the caller, so it is honoured only when
        // the outcome this session itself recorded corroborates it. An abort
        // claiming a refusal for a transaction whose kernel verdict was never
        // observed, or whose observed errno differs from the claimed one, is an
        // interception inconsistency, not a refused syscall: it falls through to
        // the poison path below. Every other reason means the interception broke
        // down and keeps the poison-and-error behaviour unchanged; the two modes
        // never merge.
        // Reconciling undoes what `prepare` created: `rollback` carries every
        // prepare-time logical creation, each entry naming the removal(s) that
        // undo it. There is no second conjunct here any more. A `Pending.created`
        // latch used to stand beside the corroboration for whatever the storage
        // surface could not take back, and
        // [#69](https://github.com/invakid404/umbra/issues/69) retired it with the
        // last arm that set it: what an arm cannot undo is now a missing entry
        // rather than a flag, and a flag no arm sets cannot fail closed. The gate
        // is corroboration alone; the undo's own failure is what poisons below.
        // See `Pending.rollback` for the rule that replaced the latch, and
        // `copy_up` for why copy-up records nothing.
        let rollback = pending.rollback.clone();
        let kernel_refused = matches!(
            (reason, &pending.outcome),
            (AbortReason::KernelRefused(claimed), Some(OperationOutcome::Failure(observed)))
                if claimed == observed
        );
        // The uncorroborated path keeps its `Abort` record exactly where it always
        // has, and the reordering below does not reach it. This abort runs no
        // unwind at all -- it poisons unconditionally, because a session that
        // cannot account for a transaction's effects must not undo them on a
        // guess -- so there is no undo whose completion the record could assert,
        // and #53's guarantee that a mutating abort journals its reason is
        // unqualified here.
        //
        // What that `Abort` record must NOT be allowed to mean is "this
        // transaction is settled". It is terminal to `apply_recovery`, which
        // removes the operation from `RecoveryState.pending` on either terminal
        // record -- so without the record written first below, a reopen would
        // never see the `Prepare` intent, `replay_must_poison` would never run on
        // it, and the session would bind **clean** over a shadow tree still
        // holding everything `prepare` materialised and this path declined to
        // take back. No crash is needed for that: the abort completes, writes its
        // record, poisons in process, and the journal it leaves behind reads as
        // finished. It is the one path in this engine that could answer
        // "definitely not undone" with "proceed"
        // ([#65](https://github.com/invakid404/umbra/issues/65), waiver (viii)).
        //
        // So the poison is made durable. `JournalLifecycle::RecoveryRequired` is
        // an existing variant that had no writer until now; this is it. **Before**
        // the `Abort` record, and that order is the safety property, not a
        // preference: a crash between the two leaves a `Prepare` with no terminal
        // record, which the classifier already poisons on, so every interleaving
        // fails closed. The reverse order would leave exactly the hole this
        // closes.
        //
        // Unconditional on this path, deliberately -- not gated on a non-empty
        // `rollback` the way the flush below is. The gate there is a cost
        // argument about an undo that demonstrably happened; here the session is
        // saying it could not account for the transaction at all, and a writer
        // with more information than any future reader should not be pre-filtering
        // that verdict on the reader's behalf.
        if mutation && !kernel_refused {
            if let Err(e) = self.record(
                operation,
                JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired),
                true,
            ) {
                self.poisoned = true;
                return Err(e);
            }
            if let Err(e) = self.record(
                operation,
                JournalPayload::Abort {
                    reason: format!("{reason:?}"),
                },
                true,
            ) {
                self.poisoned = true;
                return Err(e);
            }
            self.pending = None;
            self.poisoned = true;
            return Err(error(
                ErrorKind::InvalidState,
                "aborted effects require reconciliation",
            ));
        }
        // Before the `Abort` record, not after, and the ordering is the whole of
        // what this transaction means durably
        // ([#65](https://github.com/invakid404/umbra/issues/65)). `apply_recovery`
        // drops an operation from `RecoveryState.pending` on either a `Commit` or
        // an `Abort`, so writing the record first made a crash mid-unwind
        // indistinguishable from a clean finish: the log said "aborted", the
        // shadow tree was half-undone, and a reopen could only infer
        // reconcilability from the *absence* of a pending entry. Running the
        // unwind first inverts that. A crash here leaves `Prepare` with no
        // terminal record, `replay_must_poison` answers for the intent, and the
        // session poisons by construction rather than by a mechanism that had to
        // be remembered.
        //
        // The cost is deliberate and narrows #53: an abort whose unwind *fails*
        // -- or whose durability cannot be certified, see the flush below --
        // journals no reason at all, because the record is an assertion that the
        // undo's recorded removals are durable, and writing one after a failed
        // undo is a false invariant made durable, the worst form, since the next
        // reader has no way to doubt it. The failure is not silent; it poisons
        // this session and it poisons the next reopen. `overlay/README.md` states
        // the narrowed guarantee.
        //
        // Reverse creation order, so a nested object is gone before anything
        // that might contain it - which is what makes every `remove_directory`
        // below meet an empty directory without this loop tracking depth. See
        // `Pending.rollback` for the insertion-order invariant that guarantees
        // it. Nothing here restores whiteouts or the symlink index: both are
        // `commit`-only plans a reconciled abort never applied, and the marker a
        // removed object was hiding regains its rank by itself.
        //
        // `pending` is still live here, and deliberately: `context()` stamps each
        // request with the *transaction's* operation ID, and the undo of a
        // journaled `Prepare` is the one storage request whose attribution a
        // backend log most needs to be right. Clearing it first would have
        // charged these unlinks to the run-level context instead.
        //
        // `RollbackEntry::Symlink`'s three paths are removed in the variant's own
        // field order, which the arm below transcribes rather than restates: the
        // backing index first because its name is derived from the placeholder's
        // backend object ID, then the target blob, then the placeholder. No step
        // tolerates `ENOENT` — a missing piece is not a tidier world, it is
        // evidence that something outside this transaction is writing the control
        // tree — so all three go through this same closure and poison on failure
        // with the backend's own kind. Deliberately not `remove_symlink_index`:
        // that helper re-derives the index from a live `shadow_stat` of the
        // placeholder and silently skips when absent, and both behaviours are
        // wrong here — the recorded path is authoritative, and silence is the
        // opposite of what this path wants.
        let rolled_back = (|| {
            for entry in rollback.iter().rev() {
                match entry {
                    RollbackEntry::File(path) => {
                        let context = self.context()?;
                        self.storage.unlink(&context, path)?;
                    }
                    RollbackEntry::Directory(path) => {
                        // Only new directories and ancestors over nothing are queued.
                        // Neither has a base directory record to retire.
                        let context = self.context()?;
                        self.storage.remove_directory(&context, path)?;
                    }
                    RollbackEntry::Symlink {
                        backing_index,
                        target_blob,
                        placeholder,
                    } => {
                        for path in [backing_index, target_blob, placeholder] {
                            let context = self.context()?;
                            self.storage.unlink(&context, path)?;
                        }
                    }
                }
            }
            Ok(())
        })();
        // --- #65 S1 BEGIN: the flush that lets the record below assert something
        // --- about the *store* and not merely about this process. Reverting this
        // --- change means deleting this block and restoring `rolled_back` in the
        // --- `if let Err(e) = unwound` below.
        //
        // `record(.., true)` fsyncs the journal; it says nothing about the shadow.
        // `LocalStorage::unlink` is a bare `remove_file` with no parent-directory
        // sync, and the NFS backends are the entire reason #107/#109's barrier
        // machinery exists. Without this, a crash between the last removal
        // returning and the `Abort` reaching the platter leaves a journal whose
        // inventory is empty -- so a clean, *unpoisoned* reopen -- over a shadow
        // tree that still holds the object. That is the phantom path the
        // `Rename { from == to }` arm poisons to avoid, reached by another route,
        // and "never silently accepts" does not admit it.
        //
        // Exactly what `commit` does for its own terminal record:
        // `storage.flush(EntireRun)`, validate the receipt, refuse
        // `Durability::None`, then record. The two records now make the same kind
        // of claim, so they earn it the same way.
        //
        // **Gated on a non-empty rollback**, and the gate is the whole of the cost
        // argument. An abort with nothing recorded removed nothing, so there is
        // nothing to make durable and a flush would be a pure tax on #53's hot
        // path -- the refused `chown`, the refused write-open onto a base file,
        // the ordinary `EPERM`/`ENOSPC` that has to reach a tracee cheaply. What
        // does pay is a refused creating `Open`, `Mkdir` or `Symlink`, which is
        // symmetric: `commit` already pays a flush for those same transactions
        // when they stand.
        //
        // Before `self.pending = None`, like the unwind above and for the same
        // reason: `context()` seeds from the live transaction, so the flush is
        // attributed to the operation whose undo it certifies.
        let unwound = rolled_back.and_then(|()| {
            if rollback.is_empty() {
                return Ok(());
            }
            let context = self.context()?;
            let receipt = self.storage.flush(&FlushRequest {
                context,
                scope: FlushScope::EntireRun,
            })?;
            if receipt.run_id != self.config()?.context.run_id
                || Some(receipt.writer_epoch) != self.config()?.context.writer_epoch
                || receipt.durability == Durability::None
            {
                return Err(error(
                    ErrorKind::ProtocolMismatch,
                    "invalid storage durability receipt",
                ));
            }
            Ok(())
        });
        // --- #65 S1 END.
        self.pending = None;
        // A rollback that fails leaves exactly the divergence the gate exists to
        // prevent, so it poisons rather than reporting a reconciliation it did
        // not perform. This is the one `abort` path whose error is the storage
        // backend's own kind rather than `InvalidState`, and it needs no
        // per-kind branch: a non-empty `remove_directory` lands here like any
        // other failure, as `ENOTEMPTY`-shaped `Io` from `LocalStorage`,
        // `InvalidState` from tar, the kernel's errno from the NFS backends.
        // Matching on the kind would make the engine backend-aware for no gain.
        //
        // One kind here is *not* the backend's, and it arrives from the flush
        // above rather than the unwind: a receipt that fails validation is the
        // engine's own `ProtocolMismatch`, exactly as in `commit`. A failing
        // `Storage::flush` still reports the backend's kind. So the rule is "the
        // backend's kind, except where this engine rejected a receipt", which
        // `an_abort_that_removed_something_refuses_an_invalid_durability_receipt`
        // pins on both halves.
        //
        // Deliberately not a best-effort recursive remove: a shadow directory
        // that is non-empty here is non-empty because of something *this*
        // prepare did not create, so emptying it would delete committed state to
        // undo an uncommitted one. Nor a best-effort skip, which reintroduces
        // exactly the phantom path the gate exists to prevent.
        if let Err(e) = unwound {
            self.poisoned = true;
            return Err(e);
        }
        // Neither of the two failure paths above journals a
        // `JournalLifecycle::RecoveryRequired`, and that is a decision rather than
        // an omission. Both are already covered, exactly, by h1 -- a `Prepare`
        // with no terminal record -- and the proof is the drift guard at the end
        // of `prepare`: an unwind or a flush only runs at all when `rollback` is
        // non-empty, and a non-empty `rollback` implies `replay_must_poison` is
        // true for this transaction's intent. So the `Prepare` that stays in the
        // inventory is always one the classifier poisons on. Adding a second
        // durable assertion of the same fact would be redundant, and redundant
        // durable claims are how two records start disagreeing.
        //
        // The uncorroborated path is different precisely because it writes a
        // terminal record, which erases the `Prepare` h1 would have caught.
        //
        // The third path -- this record's own append failing (see
        // `an_abort_whose_record_cannot_be_written_poisons_and_the_next_reopen_poisons_too`)
        // -- gets no declaration for a stronger reason than redundancy: the
        // journal has just refused a write, so there is nothing to write it with.
        // It too leaves a `Prepare` with no terminal record, so h1 covers it.
        //
        // The record, now, and only now. It says the undo named by every
        // `RollbackEntry` this transaction recorded was performed *and* reached
        // the store's own durability boundary -- a claim the two steps above have
        // just earned, rather than one this ordering merely hopes for.
        //
        // The residual, stated because it is the kind of thing this change exists
        // to stop being silent about: the flush is skipped when nothing was
        // recorded, so what an `Abort` record asserts is "every removal this
        // transaction recorded is durable". For an empty rollback that is
        // vacuously true and no removal happened. Whiteouts, `retired_index` and
        // `destroy` are `commit`-only plans a reconciled abort never applied, so
        // they need no boundary either.
        if mutation {
            if let Err(e) = self.record(
                operation,
                JournalPayload::Abort {
                    reason: format!("{reason:?}"),
                },
                true,
            ) {
                self.poisoned = true;
                return Err(e);
            }
        }
        Ok(())
    }
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint> {
        self.idle()?;
        let context = self.context()?;
        self.storage.flush(&FlushRequest {
            context,
            scope: FlushScope::EntireRun,
        })?;
        let durable = self.flush_journal(self.last_committed)?;
        let mut state = request.state.clone();
        // Caller state cannot override authoritative control whiteouts.
        state.whiteouts = self.whiteout_inventory()?;
        let config = self.config()?;
        let checkpoint = Checkpoint {
            format_version: 1,
            id: request.id,
            run_id: config.context.run_id,
            writer_epoch: config.context.writer_epoch.unwrap(),
            last_committed: durable,
            fingerprints: request.fingerprints.clone(),
            state,
            clean: false,
        };
        if self.journal.write_checkpoint(&checkpoint)? != checkpoint.id {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "checkpoint identity mismatch",
            ));
        }
        Ok(checkpoint)
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        let started = clock_now();
        // Renewal is allowed during a transaction, but never after poisoning.
        if self.poisoned {
            return Err(error(
                ErrorKind::InvalidState,
                "cannot renew a poisoned session",
            ));
        }
        let result = (|| {
            let lease = self.config()?.lease.clone();
            let renewed = self.storage.renew_writer(&lease)?;
            if renewed.run_id != lease.run_id
                || renewed.writer_id != lease.writer_id
                || renewed.epoch != lease.epoch
            {
                return Err(error(ErrorKind::LeaseLost, "invalid lease renewal"));
            }
            self.config.as_mut().expect("bound").lease = renewed.clone();
            self.renewed_at = Some(started);
            Ok(renewed)
        })();
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
    fn finish_run(&mut self, request: &FinishRunRequest) -> Result<FinishRunReceipt> {
        self.idle()?;
        if self
            .custody
            .as_ref()
            .is_some_and(CustodyState::recovery_only)
        {
            return Err(error(
                ErrorKind::InvalidState,
                "armed custody requires prepare/commit",
            ));
        }
        let config = self.config()?;
        if config.context.run_id != request.run_id {
            return Err(error(ErrorKind::InvalidInput, "finish targets another run"));
        }
        let lease = config.lease.clone();
        // Session-level operation identity, distinct from the per-syscall IDs the
        // supervisor allocates for transactions.
        let session_operation = config.context.operation_id;
        // Tracee-written data first: a completion record that outlives its data
        // would describe a run that does not exist on the backing store.
        self.send_all()?;
        let context = self.context()?;
        let durability = self.storage.flush(&FlushRequest {
            context,
            scope: FlushScope::EntireRun,
        })?;
        if durability.run_id != request.run_id
            || durability.writer_epoch != lease.epoch
            || durability.durability == Durability::None
        {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid storage durability receipt",
            ));
        }
        self.sent_all()?;
        let completed_through = self.record(
            session_operation,
            JournalPayload::Lifecycle(JournalLifecycle::RunCompleted {
                through: self.last_committed,
            }),
            true,
        )?;
        // A durable completion record is terminal. Attempt each cleanup stage
        // once, retaining every error; fail_run must not repeat closed stages.
        self.poisoned = true;
        self.completed_run = Some(request.run_id);
        let mut cleanup: Result<()> = Ok(());
        for (stage, result) in [
            ("removal of the mapped files' views", self.views.remove()),
            (
                "journal close after durable completion",
                self.journal.close(),
            ),
            (
                "writer release after journal close",
                self.storage.release_writer(&lease),
            ),
            (
                "storage close after writer release",
                self.storage.close_run(),
            ),
        ] {
            if let Err(mut e) = result {
                e.context = format!("{stage}: {}", e.context);
                match &mut cleanup {
                    Ok(()) => cleanup = Err(e),
                    Err(primary) => primary.context.push_str(&format!("; {e}")),
                }
            }
        }
        self.clear_prefixes();
        self.config = None;
        self.base = None;
        cleanup?;
        Ok(FinishRunReceipt {
            run_id: request.run_id,
            durability,
            completed_through,
        })
    }
    fn fail_run(&mut self, request: &FailedRunRequest) -> Result<()> {
        // finish_run already attempted every terminal cleanup stage and returned
        // their errors to the caller. Do not close or release those resources twice.
        if self.completed_run == Some(request.run_id) {
            return Ok(());
        }
        let config = self.config()?;
        if config.context.run_id != request.run_id {
            return Err(error(
                ErrorKind::InvalidInput,
                "failure targets another run",
            ));
        }
        let lease = config.lease.clone();
        // No completion record, no checkpoint: a failed run must not look clean.
        // Close the journal so its accepted records are not silently discarded,
        // but keep its error rather than reporting a tidy shutdown.
        let closed = self.journal.close();
        let unresolved_custody = self.custody.as_ref().is_some_and(|c| c.recovery_only());
        if !request.tree_terminated || unresolved_custody {
            // Something may still hold a writable descriptor into this run.
            // Retaining the writer marker blocks takeover; storage stays open
            // because closing it would invalidate that evidence for this session.
            self.poisoned = true;
            return closed.and(Err(error(
                ErrorKind::LeaseLost,
                if unresolved_custody {
                    "run left recovery-required: managed custody unresolved"
                } else {
                    "run left recovery-required: supervised tree termination unproven"
                },
            )));
        }
        let released = self.storage.release_writer(&lease);
        let closed_run = self.storage.close_run();
        self.clear_prefixes();
        self.config = None;
        self.base = None;
        self.poisoned = true;
        closed.and(released).and(closed_run)
    }
}
impl Overlay {
    fn listing<T>(
        &self,
        key: &DirectoryKey,
        read: impl FnOnce(&DirectoryCursor) -> T,
    ) -> Result<Option<T>> {
        match self.directories.get(key) {
            None => Ok(None),
            Some(cell) => Ok(cell
                .lock()
                .map_err(|_| error(ErrorKind::InvalidState, "directory cursor poisoned"))?
                .as_ref()
                .map(read)),
        }
    }

    fn resolve_directory(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
        fd: TracedFd,
        max_bytes: u32,
    ) -> Result<ResolvedAction> {
        // **Through `routed_binding`, like every other descriptor operation.**
        //
        // This resolved the descriptor itself, with a raw `context.fds.get` and a
        // `StaleHandle` on miss -- and a `StaleHandle` is an `Err`, which stops
        // the run. Measured on one unbound virtual descriptor: `fstat`, `fchdir`
        // and `close` each answered the tracee `EBADF` and the run finished
        // `Code(0)`, while `getattrlistbulk` ended it with `errno: None`. A
        // program holding a stale or bogus descriptor took the whole run down,
        // where on master the call reached the kernel and got `EBADF`.
        //
        // `routed_binding` is what the three siblings use and what
        // `resolve_routed_fchdir` twenty lines up already uses: `EBADF` for a
        // descriptor that is not bound or carries no logical path, `ENOENT` for
        // one whose name no longer resolves, both as a `Deny` the tracee sees.
        #[cfg(feature = "descriptor-work")]
        crate::descriptor_mark("binding");
        let (state, path) = match self.routed_binding(context, fd, false)? {
            Ok(binding) => binding,
            Err(denied) => return Ok(denied),
        };
        // A descriptor that is not a directory cannot answer a directory read,
        // and `ENOTDIR` is what the kernel says so with. Refused here rather
        // than left to `merged`, which would fail on a file path with an `Err`
        // that ends the run -- the same asymmetry this function just stopped
        // having for an unbound descriptor.
        let (stat, _) = self.lookup(&path)?;
        if !state.directory || stat.kind != ObjectKind::Directory {
            return Ok(ResolvedAction::Deny(Errno(20)));
        }
        // **The output bound, checked here rather than first, and answered
        // rather than raised.**
        //
        // This was the function's opening statement and an errno-less `Err`, so
        // it ended the run -- and it was ahead of the descriptor check, which is
        // the wrong order as well as the wrong disposition. Measured, the kernel
        // decides the descriptor first: an unbound descriptor with a zero-length
        // buffer answers `EBADF`, and only a *valid* descriptor with a
        // zero-length buffer answers `EINVAL`. Both orders are now the kernel's.
        //
        // **It was unreachable, then it was not, and that is the reason it is
        // hardened rather than deleted.** `io_buffer` refuses a zero-length
        // buffer with `EINVAL` before `resolve` is ever called, which shadowed
        // this check completely -- until the guard that skips the buffer binding
        // for an unbound descriptor removed the shadow and exposed it. A check
        // that is unreachable today is one edit away from being the next
        // run-ender, so this one now answers the tracee on its own account
        // instead of relying on something upstream to get there first.
        //
        // The upper half is genuinely unreachable and stays as an assertion of
        // that: `directory_bytes` clamps x3 to `MAX_IO_BYTES` before the
        // operation is built, so a larger bound cannot be expressed. `EINVAL` is
        // 22 on Darwin and Linux alike, which is what makes naming it here safe
        // -- the argument `routed_binding` makes about `EBADF`.
        if max_bytes == 0 || max_bytes as usize > MAX_IO_BYTES {
            return Ok(ResolvedAction::Deny(Errno(22)));
        }
        let key = (context.task, context.exec_generation, fd, state.object);
        let refill = self
            .directory_encoder
            .as_ref()
            .ok_or_else(|| unsupported("missing native directory encoder"))?
            .dirent_refill()?;
        let cursor = self.listing(&key, Clone::clone)?;
        let consumed = cursor.as_ref().map_or(0, |c| c.consumed);
        let entries = if let Some(cursor) = cursor {
            #[cfg(feature = "descriptor-work")]
            crate::descriptor_mark("continuation");
            cursor.remaining
        } else {
            if self.routed()?
                && state.object != stat.object_id
                && self.directory_identity(&logical(&path)?)?.object != state.object
            {
                return Err(error(
                    ErrorKind::StaleHandle,
                    "directory replaced before refill",
                ));
            }
            let mut entries = self.merged(&path, refill && self.routed_chdir && self.routed()?)?;
            if refill {
                let parent = Self::parent_of(&path)?.unwrap_or_else(|| path.clone());
                let parent_stat = self.lookup(&parent)?.0;
                entries.insert(
                    0,
                    DirectoryEntry {
                        name: BytePath::new(b"..".to_vec())?,
                        stat: parent_stat,
                    },
                );
                entries.insert(
                    0,
                    DirectoryEntry {
                        name: BytePath::new(b".".to_vec())?,
                        stat,
                    },
                );
            }
            entries
        };
        // A refill may have returned only `.`. Bulk never exposes dot entries.
        // Skip them in this view only: an encoder failure must not advance any
        // alias. Count both implicit dots when bulk starts a fresh listing.
        let skip = if refill {
            0
        } else {
            entries
                .iter()
                .take_while(|entry| matches!(entry.name.as_bytes(), b"." | b".."))
                .count()
        };
        let entries = &entries[skip..];
        let consumed = if refill { consumed } else { consumed.max(2) };
        let encoded = match self
            .directory_encoder
            .as_mut()
            .ok_or_else(|| {
                unsupported(
                    "ReadDir requires injected native directory encoder; typed list is available",
                )
            })?
            .encode(context, operation, entries)
        {
            Ok(encoded) => encoded,
            // **An errno on an encoder error means the tracee caused it, and the
            // tracee gets it back.**
            //
            // The supervisor does *not* unwrap errnos from a `resolve` failure --
            // its arm is `Err(e) => return Err(e)` -- so attaching one to an
            // error is not by itself enough to answer a program. Inside this
            // engine the idiom for a tracee-visible refusal is `Deny`, and that
            // is what the errno has to become before it leaves. The marker is
            // the errno itself, exactly as `io_binding` and
            // `unserved_directory_request` use it one layer up.
            //
            // The split matters both ways. `dirents::encode` refuses a caller's
            // output buffer that cannot hold one whole record -- the tracee's
            // own `max_bytes`, which Darwin answers `ERANGE` -- and that is a
            // `Deny`. Its other failures are the encoder contradicting itself:
            // no bound buffer, a length disagreeing with the operation, a
            // re-walk finding a different record count. Those carry no errno,
            // there is no program at fault to answer, and they still stop the
            // run.
            //
            // Returning here is before `self.planned` is set, so no `Plan`
            // exists and nothing is journalled -- the rule the routed-open
            // refusals state about a dangling `Prepare`.
            Err(e) => match e.errno {
                Some(errno) => return Ok(ResolvedAction::Deny(errno)),
                None => return Err(e),
            },
        };
        let total = encoded
            .result
            .memory_writes
            .iter()
            .try_fold(0usize, |n, write| {
                write.address.checked_add(write.bytes.len() as u64)?;
                n.checked_add(write.bytes.len())
            })
            .ok_or_else(|| error(ErrorKind::ProtocolMismatch, "directory output overflows"))?;
        if encoded.consumed > entries.len()
            || (encoded.consumed == 0 && !entries.is_empty())
            || (encoded.consumed > 0 && total == 0)
            || total > max_bytes as usize
            // Both page by whole records, but only getdirentries64 returns bytes.
            || encoded.result.outcome
                != (OperationOutcome::Success {
                    return_value: if refill { total } else { encoded.consumed } as u64,
                })
        {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "invalid directory encoding or no progress",
            ));
        }
        let action = ResolvedAction::Emulate(encoded.result);
        self.planned = Some(Plan {
            bindings: None,
            local_open: None,
            action: action.clone(),
            operation: operation.clone(),
            path,
            destination: None,
            mutation: false,
            directory_next: Some((
                key,
                DirectoryCursor {
                    consumed: consumed + encoded.consumed as u64,
                    remaining: entries[encoded.consumed..].to_vec(),
                },
            )),
            routed_write: None,
            routed_grows: false,
            directory_closed: None,
        });
        Ok(action)
    }
    fn pending_for(&self, id: OperationId) -> Result<&Pending> {
        if self.poisoned {
            return Err(error(ErrorKind::InvalidState, "session requires recovery"));
        }
        self.pending
            .as_ref()
            .filter(|p| p.id == id)
            .ok_or_else(|| error(ErrorKind::InvalidState, "operation is not pending"))
    }
    fn intent(
        plan: &Plan,
        operation: OperationId,
        existing: Option<CopyEntry>,
    ) -> Result<JournalIntent> {
        let object = existing
            .as_ref()
            .map_or(ObjectId(operation.0), |(s, _)| s.object_id);
        let path = logical(&plan.path)?;
        Ok(match &plan.operation {
            FsOp::Open { flags, mode, .. } => match existing {
                None => JournalIntent::Create {
                    object,
                    path,
                    directory: false,
                    mode: *mode,
                },
                Some((_, false)) => JournalIntent::CopyUp { object, path },
                Some(_) if flags.truncate => JournalIntent::Truncate { object, length: 0 },
                Some(_) => JournalIntent::Write {
                    object,
                    offset: None,
                    length: 0,
                },
            },
            FsOp::Ftruncate { length, .. } => JournalIntent::Truncate {
                object,
                length: *length,
            },
            FsOp::Fchmod { mode, .. } => JournalIntent::Chmod {
                object,
                mode: *mode,
            },
            // A routed write. The offset is the resolved one -- the descriptor's
            // position, not the operation's `Option` -- because that is the
            // position the bytes actually went to, and a recovery reading
            // `None` here would have nothing to place them at.
            // `length` is what the tracee *asked* for; on a routed write
            // `resolve_routed_write` has already shortened the bytes to the
            // backend's `transfer_bound()` and answered the tracee the shorter
            // count. Journalling the request would describe a write that never
            // happened, and recovery reads this record as the effect to replay --
            // so it is the bound count or nothing.
            FsOp::Write { .. } if plan.routed_grows => JournalIntent::Truncate {
                object,
                length: plan.routed_write.as_ref().map_or(0, |(offset, _)| *offset),
            },
            FsOp::Write { length, .. } => JournalIntent::Write {
                object,
                offset: plan.routed_write.as_ref().map(|(offset, _)| *offset),
                length: plan
                    .routed_write
                    .as_ref()
                    .map_or(*length, |(_, bytes)| bytes.len() as u64),
            },
            FsOp::Symlink { target, .. } => JournalIntent::Symlink {
                object,
                path,
                target: target.clone(),
            },
            FsOp::Mkdir { mode, .. } => JournalIntent::Create {
                object,
                path,
                directory: true,
                mode: *mode,
            },
            FsOp::Unlink { directory, .. } => JournalIntent::Unlink {
                object,
                path,
                directory: *directory,
            },
            FsOp::Rename { .. } => JournalIntent::Rename {
                object,
                from: path,
                to: logical(plan.destination.as_ref().unwrap())?,
            },
            // `object` is read before `prepare` copies up, so for a base-only
            // target it is the base identity and the kernel may chown a shadow
            // object with a different one — a copied-up file does get a new id,
            // while a copied-up logical symlink keeps the base's. `path` is what
            // stays resolvable either way, and `copy_up` records that the
            // materialisation happened at all: `Fchownat` is the only operation
            // that both materialises and reports something other than `CopyUp`.
            FsOp::Fchownat { uid, gid, .. } => JournalIntent::Chown {
                object,
                path,
                uid: *uid,
                gid: *gid,
                copy_up: matches!(existing, Some((_, false))),
            },
            // `object` and `copy_up` carry the chown arm's meaning exactly: both
            // are read before `prepare` copies up, so for a base-only target
            // this is the base identity and the shadow object the times land on
            // may have a different one. `path` is what stays resolvable.
            FsOp::SetTimes {
                accessed_nanos,
                modified_nanos,
                ..
            }
            | FsOp::SetDescriptorTimes {
                accessed_nanos,
                modified_nanos,
                ..
            } => JournalIntent::SetTimes {
                object,
                path,
                accessed_nanos: *accessed_nanos,
                modified_nanos: *modified_nanos,
                copy_up: matches!(existing, Some((_, false))),
            },
            _ => return Err(unsupported("journal intent for this operation")),
        })
    }
    fn whiteout_inventory(&mut self) -> Result<Vec<BytePath>> {
        // Traverse the control marker tree, decoding component boundaries.
        let start = StoragePath::new(StorageAnchor::Control, b"whiteouts".to_vec())?;
        if self.shadow_stat(&start)?.is_none() {
            return Ok(vec![]);
        }
        let mut pending = vec![(start, Vec::<Vec<u8>>::new())];
        let mut found = BTreeSet::new();
        while let Some((path, encoded)) = pending.pop() {
            let mut cursor = None;
            loop {
                let context = self.context()?;
                let page = self.storage.list(
                    &context,
                    &path,
                    cursor.as_ref(),
                    self.storage
                        .capabilities()
                        .max_directory_entries
                        .min(MAX_DIRECTORY_ENTRIES),
                )?;
                for entry in page.entries {
                    let mut encoded = encoded.clone();
                    encoded.push(entry.name.as_bytes().to_vec());
                    if entry.stat.kind == ObjectKind::Directory {
                        pending.push((join(&path, entry.name.as_bytes())?, encoded));
                    } else if entry.name.as_bytes() == b".wh" {
                        let mut components: Vec<Vec<u8>> = vec![];
                        for chunk in &encoded[..encoded.len() - 1] {
                            if chunk == b"c" {
                                components.push(vec![]);
                            } else {
                                if chunk.len() % 2 != 0 {
                                    return Err(error(
                                        ErrorKind::CorruptJournal,
                                        "invalid whiteout marker",
                                    ));
                                }
                                let target = components.last_mut().ok_or_else(|| {
                                    error(ErrorKind::CorruptJournal, "missing whiteout component")
                                })?;
                                for pair in chunk.as_chunks::<2>().0.iter() {
                                    let text = std::str::from_utf8(pair).map_err(|_| {
                                        error(
                                            ErrorKind::CorruptJournal,
                                            "invalid whiteout encoding",
                                        )
                                    })?;
                                    target.push(u8::from_str_radix(text, 16).map_err(|_| {
                                        error(
                                            ErrorKind::CorruptJournal,
                                            "invalid whiteout encoding",
                                        )
                                    })?);
                                }
                            }
                        }
                        found.insert(logical(&root(&components.join(&b'/'))?)?);
                    }
                }
                if page.next.is_none() {
                    break;
                }
                cursor = page.next;
            }
        }
        Ok(found.into_iter().collect())
    }
}

#[cfg(test)]
mod tests;
