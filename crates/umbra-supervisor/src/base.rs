//! Read-only immutable base for one run, plus the approved workspace inventory.
//!
//! The overlay resolves reads that have no shadow entry against a [`Base`]. This
//! module supplies that base as a **frozen read-only view of the host
//! filesystem**: bounded `std::fs` reads, no writes, no symlink rewriting, and a
//! physical mapping that hands the kernel back the very path it was already
//! opening. The installed sandbox confines ordinary-volume writes to the run
//! root. It also permits writes to devfs objects by filesystem identity.
//!
//! Local resolution delegates selected mount operations before base conversion,
//! preparation, or journaling. The platform captures mounts at preparation and
//! again at local resume. Mount topology and devfs contents are assumed stable within
//! a run; root-level changes during the run are outside this contract.
//! Routed device and /dev/fd opens use the mount snapshot before conversion.
//! Special entries on ordinary volumes retain the base refusals. In local development mode, native chdir and fchdir failure keeps
//! the prior cwd state. Success publishes a verified logical cwd when available;
//! otherwise it marks cwd unverified and later cwd-relative access stops
//! (Refs #133). A directory
//! descriptor requires agreeing provenance from an observed local open.
//!
//! Separately, the *approved workspace* is inventoried before the run opens and
//! re-inventoried immediately before launch. That inventory supplies the run's
//! [`ImmutableBaseContract`] identity and fails the run if the workspace changed
//! underneath preparation. It deliberately does **not** snapshot content: this
//! detects change, it does not preserve the pre-run bytes. A content-addressed
//! snapshot under `control/base` remains unimplemented.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use umbra_core::{
    BlobStat, BytePath, DirectoryEntry, DirectoryPage, ErrorKind, ImmutableBaseContract,
    ListCursor, ObjectId, ObjectKind, PhysicalPath, Result, ScriptView, StorageAnchor, StoragePath,
    UmbraError, MAX_DIRECTORY_ENTRIES, MAX_IO_BYTES,
};
use umbra_overlay::{Base, StartEntry};
use uuid::Uuid;

/// Largest approved workspace inventory accepted before a run starts.
pub const MAX_INVENTORY_ENTRIES: usize = 4096;
/// Deepest directory nesting walked while inventorying the approved workspace.
pub const MAX_INVENTORY_DEPTH: usize = 32;
/// Identity scheme recorded in [`ImmutableBaseContract::identity`].
pub const INVENTORY_SCHEME: &str = "workspace-inventory-v1";

fn error(kind: ErrorKind, operation: &str, context: impl Into<String>) -> UmbraError {
    UmbraError::new(kind, operation, context)
}

fn io_error(operation: &str, path: &Path, e: std::io::Error) -> UmbraError {
    let mut error = UmbraError::new(ErrorKind::Io, operation, format!("{}: {e}", path.display()));
    if let Some(code) = e.raw_os_error() {
        error = error.with_errno(umbra_core::Errno(code));
    }
    error
}

/// One inventoried workspace entry. Content is identified by size and modified
/// time only; this is change detection, not a content hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryEntry {
    /// Workspace-relative byte path; the workspace root itself is empty.
    pub relative: Vec<u8>,
    /// Whether this entry is a directory.
    pub directory: bool,
    /// Length in bytes for files; zero for directories.
    pub len: u64,
    /// Permission bits.
    pub mode: u32,
    /// Modified time in nanoseconds.
    pub modified_nanos: i128,
}

/// Bounded, ordered inventory of the approved workspace at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceInventory {
    root: PathBuf,
    entries: Vec<InventoryEntry>,
}

impl WorkspaceInventory {
    /// Walk `root` with safe filesystem operations, refusing anything that cannot
    /// be represented exactly: symlinks, sockets, devices, and other non-regular
    /// entries, unreadable directories, and inventories past the bounds above.
    /// Nothing here follows a link out of the workspace, because links are not
    /// followed at all.
    pub fn capture(root: &Path) -> Result<Self> {
        if !root.is_absolute() {
            return Err(error(
                ErrorKind::InvalidPath,
                "run.workspace",
                "workspace must be an absolute path",
            ));
        }
        let mut entries = Vec::new();
        walk(root, Vec::new(), 0, &mut entries)?;
        entries.sort_by(|a, b| a.relative.cmp(&b.relative));
        Ok(Self {
            root: root.to_path_buf(),
            entries,
        })
    }

    /// Inventoried entries in stable order.
    pub fn entries(&self) -> &[InventoryEntry] {
        &self.entries
    }

    /// Logical base identity for this run. It contains a digest of the inventory
    /// and of the workspace path, never a storage mount root.
    pub fn contract(&self) -> ImmutableBaseContract {
        let digest = self.digest();
        ImmutableBaseContract {
            identity: format!("{INVENTORY_SCHEME}:{digest:032x}"),
            fingerprint: digest.to_be_bytes().to_vec(),
        }
    }

    /// Re-inventory the same workspace and fail unless it is byte-for-byte the
    /// inventory captured earlier. Called immediately before launch so a run
    /// never starts against a workspace that moved underneath preparation.
    pub fn verify_unchanged(&self) -> Result<()> {
        let current = Self::capture(&self.root)?;
        if current != *self {
            return Err(error(
                ErrorKind::InvalidState,
                "run.workspace",
                "approved workspace changed during preparation; rerun the command",
            ));
        }
        Ok(())
    }

    /// A 128-bit FNV-1a digest over the canonical inventory encoding.
    ///
    /// This is a change detector for one host, not a cryptographic content
    /// identity and not a cross-host compatibility fingerprint.
    fn digest(&self) -> u128 {
        const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
        const PRIME: u128 = 0x0000000001000000000000000000013b;
        let mut hash = OFFSET;
        let mut absorb = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= *byte as u128;
                hash = hash.wrapping_mul(PRIME);
            }
        };
        absorb(INVENTORY_SCHEME.as_bytes());
        absorb(self.root.as_os_str().as_bytes());
        for entry in &self.entries {
            absorb(&entry.relative);
            absorb(&[entry.directory as u8]);
            absorb(&entry.len.to_be_bytes());
            absorb(&entry.mode.to_be_bytes());
            absorb(&entry.modified_nanos.to_be_bytes());
        }
        hash
    }
}

fn walk(root: &Path, relative: Vec<u8>, depth: usize, out: &mut Vec<InventoryEntry>) -> Result<()> {
    if depth > MAX_INVENTORY_DEPTH {
        return Err(error(
            ErrorKind::InvalidInput,
            "run.workspace",
            format!("workspace nesting exceeds {MAX_INVENTORY_DEPTH} levels"),
        ));
    }
    let path = join_relative(root, &relative);
    let metadata = fs::symlink_metadata(&path).map_err(|e| io_error("run.workspace", &path, e))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return Err(error(
            ErrorKind::UnsupportedCapability,
            "run.workspace",
            format!(
                "{}: symbolic links in the approved workspace are not supported",
                path.display()
            ),
        ));
    }
    if !file_type.is_dir() && !file_type.is_file() {
        return Err(error(
            ErrorKind::UnsupportedCapability,
            "run.workspace",
            format!(
                "{}: only regular files and directories are supported",
                path.display()
            ),
        ));
    }
    if out.len() == MAX_INVENTORY_ENTRIES {
        return Err(error(
            ErrorKind::InvalidInput,
            "run.workspace",
            format!("approved workspace exceeds {MAX_INVENTORY_ENTRIES} entries"),
        ));
    }
    out.push(InventoryEntry {
        relative: relative.clone(),
        directory: file_type.is_dir(),
        len: if file_type.is_dir() {
            0
        } else {
            metadata.len()
        },
        mode: metadata.mode() & 0o7777,
        modified_nanos: metadata.mtime() as i128 * 1_000_000_000 + metadata.mtime_nsec() as i128,
    });
    if !file_type.is_dir() {
        return Ok(());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&path).map_err(|e| io_error("run.workspace", &path, e))? {
        let entry = entry.map_err(|e| io_error("run.workspace", &path, e))?;
        names.push(entry.file_name().as_bytes().to_vec());
    }
    names.sort();
    for name in names {
        let mut child = relative.clone();
        if !child.is_empty() {
            child.push(b'/');
        }
        child.extend_from_slice(&name);
        walk(root, child, depth + 1, out)?;
    }
    Ok(())
}

fn join_relative(root: &Path, relative: &[u8]) -> PathBuf {
    if relative.is_empty() {
        return root.to_path_buf();
    }
    root.join(std::ffi::OsStr::from_bytes(relative))
}

/// Frozen read-only view of the host filesystem used as the run's base layer.
///
/// Logical paths arrive anchored at the storage root, whose bytes are the
/// absolute logical path without its leading separator; this maps them straight
/// back to host paths. These methods do not mutate the host. The installed
/// sandbox confines the program's ordinary-volume writes to the run root;
/// it permits selected devfs writes and does not freeze other host processes.
pub struct HostReadOnlyBase {
    inventory: WorkspaceInventory,
    mounts: Vec<umbra_core::special_mount::Mount>,
}

impl HostReadOnlyBase {
    /// Wrap an already-captured approved workspace inventory. No I/O occurs here.
    pub fn new(inventory: WorkspaceInventory) -> Self {
        Self {
            inventory,
            mounts: Vec::new(),
        }
    }

    /// Attach the platform snapshot captured for this preparation or resume.
    pub fn with_mounts(mut self, mounts: Vec<umbra_core::special_mount::Mount>) -> Self {
        self.mounts = mounts;
        self
    }

    /// The inventory this base was frozen against.
    pub fn inventory(&self) -> &WorkspaceInventory {
        &self.inventory
    }

    fn host_path(&self, path: &StoragePath) -> Result<PathBuf> {
        if path.anchor() != StorageAnchor::Root {
            return Err(error(
                ErrorKind::InvalidPath,
                "base.path",
                "the immutable base has no control namespace",
            ));
        }
        let mut bytes = vec![b'/'];
        bytes.extend_from_slice(path.as_bytes());
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
    }
}

/// The refusal for a device, a pipe or a socket of the host.
fn special_entry(host: &Path, entry: fs::FileType) -> Option<UmbraError> {
    if entry.is_file() || entry.is_dir() || entry.is_symlink() {
        return None;
    }
    let kind = if entry.is_char_device() {
        "character device"
    } else if entry.is_block_device() {
        "block device"
    } else if entry.is_socket() {
        "socket"
    } else if entry.is_fifo() {
        "FIFO"
    } else {
        "unknown"
    };
    Some(error(
        ErrorKind::UnsupportedCapability,
        "base.stat",
        format!(
            "{}: special host entry ({kind}) is unsupported",
            host.display()
        ),
    ))
}

/// The run's view of a name whose lookup ended at a special entry of the host, which is how
/// `ended` came about. The lookup met no change of the run to that entry itself. If the name
/// leads the host to the same entry, the run's answer is the host's. Nothing is opened.
pub(crate) fn special_view(name: &BytePath, ended: &UmbraError) -> Option<ScriptView> {
    if ended.kind != ErrorKind::UnsupportedCapability || ended.operation != "base.stat" {
        return None;
    }
    // A name below a device ends at the device.
    let host = Path::new(std::ffi::OsStr::from_bytes(name.as_bytes()))
        .ancestors()
        .find_map(|p| fs::canonicalize(p).ok())?;
    let entry = fs::symlink_metadata(&host).ok()?.file_type();
    Some(match special_entry(&host, entry) {
        Some(same) if same == *ended => ScriptView::NotAFile,
        // Another entry, or the same one by another spelling.
        Some(_) => ScriptView::Unverified,
        None => ScriptView::ShadowNonScript,
    })
}

/// The end of a routed run at a library's plain name.
pub(crate) fn library_refusal(context: String) -> UmbraError {
    error(
        ErrorKind::UnsupportedCapability,
        "supervisor.library",
        context,
    )
}

/// Umbra does not know the folder that the loader looks in.
pub(crate) fn unknown_library_folder(library: &BytePath, cause: &str) -> UmbraError {
    library_refusal(format!(
        "relative library path {}: Umbra cannot yet tell which folder of the run it starts from: {cause}",
        library.as_bytes().escape_ascii()
    ))
}

/// The full name of a library that the loader looks for in the run's working folder.
pub(crate) fn plain_library(library: &BytePath, folder: &BytePath) -> Result<BytePath> {
    if !folder.is_absolute() || library.as_bytes().contains(&b'/') {
        return Err(unknown_library_folder(library, "no full name"));
    }
    let mut full = folder.as_bytes().to_vec();
    if full.last() != Some(&b'/') {
        full.push(b'/');
    }
    full.extend(library.as_bytes());
    // The kernel takes no longer name. It would report the file as missing, and the loader
    // could then take another one.
    if full.len() >= 1024 {
        return Err(library_refusal(format!(
            "cannot load library {}: its full name is too long",
            full.escape_ascii()
        )));
    }
    BytePath::new(full)
}

/// How the run's own file relates to the host's. Only a name that the host does not have was
/// added by the run.
fn run_file(host: &Path) -> String {
    match fs::symlink_metadata(host) {
        Ok(_) => "the run changed it".into(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => "the run added it".into(),
        Err(e) => {
            format!("the run has a file of its own there, and the host's cannot be looked at: {e}")
        }
    }
}

/// The folder that shows most of the host's files a second time, under longer names. Some
/// names below it are other files than the ones without it, such as `/usr`.
const DATA_VOLUME: &str = "/System/Volumes/Data";

/// Whether two names lead to one entry of the host. If neither is there, their folders are
/// compared.
fn same_entry(one: &Path, two: &Path) -> bool {
    for (one, two) in one.ancestors().zip(two.ancestors()) {
        match (fs::symlink_metadata(one), fs::symlink_metadata(two)) {
            (Ok(one), Ok(two)) => return (one.dev(), one.ino()) == (two.dev(), two.ino()),
            (Err(one), Err(two)) if one.raw_os_error() == two.raw_os_error() => (),
            _ => return false,
        }
    }
    false
}

/// The names by which the data volume also leads to the host's file `name`. The run keeps
/// its changes by name, so a change under one of them is not seen under `name`. A link on
/// the way has two names too, and so has the place it leads to.
pub(crate) fn other_names(name: &BytePath) -> Vec<BytePath> {
    use std::ffi::{OsStr, OsString};
    let parts = |text: &OsStr| -> Vec<OsString> {
        text.as_bytes()
            .split(|b| *b == b'/')
            .filter(|part| !part.is_empty() && *part != b".")
            .rev()
            .map(|part| OsStr::from_bytes(part).to_owned())
            .collect()
    };
    let volume = Path::new(DATA_VOLUME);
    let mut names: Vec<BytePath> = vec![];
    let mut add = |here: &Path, rest: &[OsString]| {
        let other = match here.strip_prefix(volume) {
            Ok(below) => Path::new("/").join(below),
            Err(_) => volume.join(here.strip_prefix("/").unwrap_or(here)),
        };
        if same_entry(here, &other) {
            let mut full = other;
            full.extend(rest.iter().rev());
            if let Ok(full) = BytePath::new(full.as_os_str().as_bytes().to_vec()) {
                if full != *name && !names.contains(&full) {
                    names.push(full);
                }
            }
        }
    };
    // The next part is the last one.
    let mut rest = parts(OsStr::from_bytes(name.as_bytes()));
    let mut here = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = rest.pop() {
        if part == ".." {
            here.pop();
            continue;
        }
        here.push(part);
        match fs::symlink_metadata(&here) {
            Ok(entry) if entry.is_symlink() => {
                add(&here, &rest);
                let Ok(target) = fs::read_link(&here) else {
                    break;
                };
                links += 1;
                if links > 32 {
                    break;
                }
                here.pop();
                if target.is_absolute() {
                    here = PathBuf::from("/");
                }
                rest.extend(parts(target.as_os_str()));
            }
            Ok(_) if !rest.is_empty() => (),
            // The end of the name, or the host has nothing more on the way.
            _ => {
                add(&here, &rest);
                break;
            }
        }
    }
    names
}

/// `view` is the run's answer for `name`, and `seen` its answer for another name of the same
/// file. If the run removed the file under one name and did not change it under the other,
/// the file is gone. If the run has a file of its own under the other name, the file is
/// changed, and the text says so for a question that needs the file. A change that Umbra
/// cannot rule out ends the run.
pub(crate) fn other_view(
    name: &BytePath,
    view: ScriptView,
    other: &BytePath,
    seen: Result<ScriptView>,
) -> Result<(ScriptView, Option<String>)> {
    let host = Path::new(std::ffi::OsStr::from_bytes(other.as_bytes()));
    let cause = |what: String| {
        format!(
            "cannot use the host's file {}: {what} under its other name {}",
            name.as_bytes().escape_ascii(),
            other.as_bytes().escape_ascii()
        )
    };
    let what = match seen {
        Ok(ScriptView::Base | ScriptView::NotAFile) => return Ok((view, None)),
        // The run has a file of its own under a third name.
        Ok(ScriptView::Removed) if view == ScriptView::Modified => return Ok((view, None)),
        Ok(ScriptView::Removed) => return Ok((ScriptView::Removed, None)),
        // The files in a folder are asked about by their own names.
        Ok(ScriptView::Unverified) if host.is_dir() => return Ok((view, None)),
        Ok(ScriptView::Modified | ScriptView::ShadowNonScript) => {
            return Ok((ScriptView::Modified, Some(cause(run_file(host)))))
        }
        Ok(ScriptView::Unverified) => "Umbra cannot tell whether the run changed it".into(),
        Err(e) => format!("Umbra could not look it up in the run: {e}"),
    };
    Err(library_refusal(cause(what)))
}

/// What the run's view of a library means for the loader: an unchanged name, also a
/// missing one, is the host's. One that the run removed is missing, and the platform tells
/// the loader so.
pub(crate) fn plain_library_view(full: &BytePath, view: Result<ScriptView>) -> Result<ScriptView> {
    let host = Path::new(std::ffi::OsStr::from_bytes(full.as_bytes()));
    let reason = match view {
        Ok(view @ (ScriptView::Base | ScriptView::NotAFile | ScriptView::Removed)) => return Ok(view),
        Ok(ScriptView::Unverified) => "Umbra cannot tell whether the run still has the host's file, so it does not use that one".into(),
        Ok(ScriptView::Modified | ScriptView::ShadowNonScript) => {
            format!("{}, and Umbra cannot yet give the loader the run's copy", run_file(host))
        }
        Err(e) => format!("Umbra could not look it up in the run: {e}"),
    };
    Err(library_refusal(format!(
        "cannot load library {}: {reason}",
        full.as_bytes().escape_ascii()
    )))
}

fn blob_stat(metadata: &fs::Metadata) -> Result<BlobStat> {
    let file_type = metadata.file_type();
    let kind = if file_type.is_dir() {
        ObjectKind::Directory
    } else if file_type.is_file() {
        ObjectKind::File
    } else if file_type.is_symlink() {
        ObjectKind::LogicalSymlink
    } else {
        return Err(error(
            ErrorKind::UnsupportedCapability,
            "base.stat",
            "special host entries (devices, sockets, FIFOs) are unsupported",
        ));
    };
    Ok(BlobStat {
        // Stable within this host: hard links share (device, inode) and so share
        // one object identity, as the storage contract requires.
        object_id: ObjectId(Uuid::from_bytes(host_object_bytes(metadata))),
        kind,
        len: metadata.len(),
        link_count: metadata.nlink(),
        mode: metadata.mode() & 0o7777,
        uid: metadata.uid(),
        gid: metadata.gid(),
        modified_nanos: metadata.mtime() as i128 * 1_000_000_000 + metadata.mtime_nsec() as i128,
    })
}

fn host_object_bytes(metadata: &fs::Metadata) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&metadata.dev().to_be_bytes());
    bytes[8..].copy_from_slice(&metadata.ino().to_be_bytes());
    bytes
}

fn not_found(operation: &str, path: &Path, e: std::io::Error) -> UmbraError {
    if e.kind() == std::io::ErrorKind::NotFound {
        return error(
            ErrorKind::NotFound,
            operation,
            format!("{}: not present in the immutable base", path.display()),
        );
    }
    io_error(operation, path, e)
}

impl Base for HostReadOnlyBase {
    fn start_entry(&mut self, path: &StoragePath) -> Result<StartEntry> {
        let host = self.host_path(path)?;
        let metadata =
            fs::symlink_metadata(&host).map_err(|e| not_found("base.start_entry", &host, e))?;
        if !metadata.is_dir() && !metadata.is_symlink() {
            return Ok(StartEntry::NotDirectory);
        }
        blob_stat(&metadata).map(StartEntry::Stat)
    }

    #[cfg(target_os = "macos")]
    fn start_name_too_long(&self, directory: &PhysicalPath, name: &[u8]) -> Result<bool> {
        use rustix::fs::{open, statat, AtFlags, Mode, OFlags};

        // Check before the store lookup: a materialized parent can otherwise
        // turn a bad caller name into a storage failure. Byte count alone
        // cannot decide whether the filesystem accepts a multibyte name.
        if name.len() <= 255 {
            return Ok(false);
        }
        // O_SEARCH needs no read permission. Only the relative lookup can
        // answer for the caller: a long physical prefix is our own error.
        let path = Path::new(std::ffi::OsStr::from_bytes(directory.0.as_bytes()));
        let flags = OFlags::from_bits_retain(libc::O_SEARCH as _) | OFlags::CLOEXEC;
        let parent = open(path, flags, Mode::empty())
            .map_err(|e| io_error("base.start_parent", path, e.into()))?;
        Ok(matches!(
            statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW),
            Err(rustix::io::Errno::NAMETOOLONG)
        ))
    }

    fn can_search(&self, directory: &PhysicalPath) -> Result<bool> {
        // Looking up the directory itself checks only its parent. Ask the
        // kernel to traverse it, including permission class and ACL checks.
        let path = Path::new(std::ffi::OsStr::from_bytes(directory.0.as_bytes())).join(".");
        match fs::metadata(&path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Ok(false),
            Err(e) => Err(io_error("base.search", &path, e)),
        }
    }

    fn mounts(&self) -> &[umbra_core::special_mount::Mount] {
        &self.mounts
    }

    fn host_entry(&mut self, path: &StoragePath) -> Result<umbra_overlay::HostEntry> {
        let host = self.host_path(path)?;
        let metadata =
            fs::symlink_metadata(&host).map_err(|e| not_found("base.host_entry", &host, e))?;
        let link = if metadata.is_symlink() {
            let target =
                fs::read_link(&host).map_err(|e| not_found("base.host_entry", &host, e))?;
            Some(BytePath::new(target.as_os_str().as_bytes().to_vec())?)
        } else {
            None
        };
        Ok(umbra_overlay::HostEntry {
            directory: metadata.is_dir(),
            link,
        })
    }
    fn stat(&mut self, path: &StoragePath) -> Result<BlobStat> {
        let host = self.host_path(path)?;
        let metadata = fs::symlink_metadata(&host).map_err(|e| not_found("base.stat", &host, e))?;
        if let Some(refusal) = special_entry(&host, metadata.file_type()) {
            return Err(refusal);
        }
        blob_stat(&metadata)
    }

    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        let host = self.host_path(path)?;
        let target = fs::read_link(&host).map_err(|e| not_found("base.read_link", &host, e))?;
        BytePath::new(target.as_os_str().as_bytes().to_vec())
    }

    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        if out.len() > MAX_IO_BYTES || offset.checked_add(out.len() as u64).is_none() {
            return Err(error(
                ErrorKind::InvalidInput,
                "base.read_at",
                "read exceeds the contract bounds",
            ));
        }
        let host = self.host_path(path)?;
        let mut file = fs::File::open(&host).map_err(|e| not_found("base.read_at", &host, e))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| io_error("base.read_at", &host, e))?;
        let mut read = 0;
        while read < out.len() {
            match file.read(&mut out[read..]) {
                Ok(0) => break,
                Ok(count) => read += count,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io_error("base.read_at", &host, e)),
            }
        }
        Ok(read)
    }

    fn stage_copy(&mut self, path: &StoragePath, expected: &BlobStat) -> Result<Box<dyn Read>> {
        use std::io::Write;
        let host = self.host_path(path)?;
        let mut options = fs::File::options();
        options.read(true);
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let mut file = options
            .open(&host)
            .map_err(|e| not_found("copy open", &host, e))?;
        let metadata = file
            .metadata()
            .map_err(|e| io_error("copy stat", &host, e))?;
        if !metadata.is_file()
            || metadata.len() != expected.len
            || blob_stat(&metadata)?.object_id != expected.object_id
        {
            return Err(error(
                ErrorKind::UnsupportedCapability,
                "copy open",
                "shared mapping binding changed",
            ));
        }
        // Bounded memory. Keep the staging file anonymous and outside both
        // namespaces; only the checked descriptor supplies the bytes.
        let io = |e| io_error("stage host copy", &host, e);
        let mut staged = tempfile::tempfile().map_err(io)?;
        let mut remaining = expected.len;
        let mut buffer = vec![0; remaining.min(MAX_IO_BYTES as u64) as usize];
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count]).map_err(io)?;
            #[cfg(feature = "probe-copy-swap")]
            if remaining == expected.len {
                copy_barrier(&host)?;
            }
            staged.write_all(&buffer[..count]).map_err(io)?;
            remaining -= count as u64;
        }
        staged.rewind().map_err(io)?;
        Ok(Box::new(staged))
    }

    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&ListCursor>,
        limit: u32,
    ) -> Result<DirectoryPage> {
        if limit == 0 || limit > MAX_DIRECTORY_ENTRIES {
            return Err(error(
                ErrorKind::InvalidInput,
                "base.list",
                "invalid page limit",
            ));
        }
        let start = match cursor {
            None => 0usize,
            Some(ListCursor(bytes)) => {
                let bytes: [u8; 8] = bytes.as_slice().try_into().map_err(|_| {
                    error(
                        ErrorKind::InvalidInput,
                        "base.list",
                        "cursor does not belong to this base session",
                    )
                })?;
                u64::from_be_bytes(bytes) as usize
            }
        };
        let host = self.host_path(path)?;
        // Read the whole directory and page over a stable ordering: a host
        // directory offset is not a durable cursor across mutations.
        let host = fs::canonicalize(&host).map_err(|e| not_found("base.list", &host, e))?;
        if host.starts_with("/dev") {
            return Err(error(
                ErrorKind::UnsupportedCapability,
                "base.list",
                "listing the host device namespace is unsupported",
            ));
        }
        let mut names = BTreeMap::new();
        for entry in fs::read_dir(&host).map_err(|e| not_found("base.list", &host, e))? {
            let entry = entry.map_err(|e| io_error("base.list", &host, e))?;
            names.insert(entry.file_name().as_bytes().to_vec(), entry.path());
        }
        let mut entries = Vec::new();
        let mut index = start;
        for (name, child) in names.iter().skip(start) {
            if entries.len() == limit as usize {
                break;
            }
            let metadata =
                fs::symlink_metadata(child).map_err(|e| io_error("base.list", child, e))?;
            // The cursor counts all names, including unsupported entries, so
            // a page containing only special files still makes progress.
            index += 1;
            let stat = match blob_stat(&metadata) {
                Ok(stat) => stat,
                Err(e) if e.kind == ErrorKind::UnsupportedCapability => continue,
                Err(e) => return Err(e),
            };
            entries.push(DirectoryEntry {
                name: BytePath::new(name.clone())?,
                stat,
            });
        }
        let next = (index < names.len()).then(|| ListCursor((index as u64).to_be_bytes().to_vec()));
        Ok(DirectoryPage { entries, next })
    }

    fn physical_path(&self, path: &StoragePath) -> Result<PhysicalPath> {
        let host = self.host_path(path)?;
        Ok(PhysicalPath(BytePath::new(
            host.as_os_str().as_bytes().to_vec(),
        )?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage_path(path: &Path) -> StoragePath {
        StoragePath::new(
            StorageAnchor::Root,
            path.strip_prefix("/")
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec(),
        )
        .unwrap()
    }

    /// The lookup of a name can end at a device, a pipe or a socket of the host. The answer
    /// for it opens nothing: an open of the pipe would wait.
    #[test]
    fn a_special_entry_is_unchanged_if_the_host_leads_there_too() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = scratch.path().canonicalize().unwrap();
        let mut base = HostReadOnlyBase::new(WorkspaceInventory::capture(&folder).unwrap());
        let (pipe, socket) = (folder.join("pipe"), folder.join("socket"));
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        for (link, target) in [
            ("to-pipe", pipe.as_path()),
            ("to-null", "/dev/null".as_ref()),
        ] {
            std::os::unix::fs::symlink(target, folder.join(link)).unwrap();
        }
        fs::write(folder.join("file"), b"regular").unwrap();
        let null = Path::new("/dev/null");
        for (name, end, view) in [
            ("to-null", null, ScriptView::NotAFile),
            ("to-pipe", &pipe, ScriptView::NotAFile),
            ("pipe", &pipe, ScriptView::NotAFile),
            ("socket", &socket, ScriptView::NotAFile),
            ("pipe/below", &pipe, ScriptView::NotAFile),
            // The run leads the name somewhere else than the host does.
            ("to-pipe", null, ScriptView::Unverified),
            ("file", null, ScriptView::ShadowNonScript),
            ("only-in-the-run", &pipe, ScriptView::ShadowNonScript),
        ] {
            let ended = base.stat(&storage_path(end)).unwrap_err();
            let asked = BytePath::new(folder.join(name).as_os_str().as_bytes().to_vec()).unwrap();
            assert_eq!(special_view(&asked, &ended), Some(view), "{name}");
        }
        let asked = BytePath::new(b"/dev/null".to_vec()).unwrap();
        let other = base.stat(&storage_path(&folder.join("none"))).unwrap_err();
        assert_eq!(special_view(&asked, &other), None);
    }

    /// The two names of one file are told by the entry they lead to, and not by their text.
    #[cfg(target_os = "macos")]
    #[test]
    fn other_names_lead_to_the_same_entry() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        fs::create_dir(root.join("in")).unwrap();
        fs::write(root.join("in/file"), b"host").unwrap();
        std::os::unix::fs::symlink("in", root.join("link")).unwrap();
        let root = root.to_str().unwrap();
        let names = |name: &str| -> Vec<String> {
            other_names(&BytePath::new(name.as_bytes().to_vec()).unwrap())
                .iter()
                .map(|n| String::from_utf8(n.as_bytes().to_vec()).unwrap())
                .collect()
        };
        let data = |name: &str| format!("{DATA_VOLUME}{root}/{name}");
        for file in ["in/file", "in/none", "in/none/../file"] {
            let usual = format!("{root}/{file}");
            assert_eq!(names(&usual), [data(file)]);
            assert_eq!(names(&data(file)), [usual]);
        }
        // The link has two names, and so has the file it leads to.
        let through = [data("link/file"), data("in/file")];
        assert_eq!(names(&format!("{root}/link/file")), through);
        // These are two folders, whatever their names say.
        for name in [
            "/usr/lib/none.dylib",
            "/System/Volumes/Data/usr/none.dylib",
            "/",
        ] {
            assert_eq!(names(name), [""; 0], "{name}");
        }
    }

    #[test]
    fn another_name_tells_a_change_or_ends_the_run() {
        let name = |t: &str| BytePath::new(t.as_bytes().to_vec()).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let there = scratch.path().join("there");
        fs::write(&there, b"host").unwrap();
        let there = name(there.to_str().unwrap());
        let folder = name(scratch.path().to_str().unwrap());
        let absent = name(scratch.path().join("absent").to_str().unwrap());
        let asked = name("/asked");
        use ScriptView::{Base, Modified, NotAFile, Removed, ShadowNonScript, Unverified};
        for (view, other, seen, answer) in [
            (Base, &there, Base, Base),
            (NotAFile, &there, Base, NotAFile),
            (Base, &there, NotAFile, Base),
            (NotAFile, &folder, Unverified, NotAFile),
            // Removed under one name, and not changed under the other.
            (Removed, &there, Base, Removed),
            (Base, &there, Removed, Removed),
            (NotAFile, &there, Removed, Removed),
            (Removed, &there, Removed, Removed),
            (Modified, &there, Base, Modified),
            (Modified, &there, Removed, Modified),
        ] {
            assert_eq!(
                other_view(&asked, view, other, Ok(seen)).unwrap(),
                (answer, None)
            );
        }
        let text = |what: &str, other: &BytePath| {
            let other = other.as_bytes().escape_ascii();
            format!("cannot use the host's file /asked: {what} under its other name {other}")
        };
        // The caller decides whether its question needs the file.
        for (view, other, seen, what) in [
            (Base, &there, Modified, "the run changed it"),
            (Removed, &there, Modified, "the run changed it"),
            (Base, &absent, ShadowNonScript, "the run added it"),
        ] {
            assert_eq!(
                other_view(&asked, view, other, Ok(seen)).unwrap(),
                (Modified, Some(text(what, other)))
            );
        }
        let failed = error(ErrorKind::Io, "lookup", "no answer");
        let looked = format!("Umbra could not look it up in the run: {failed}");
        let unknown = "Umbra cannot tell whether the run changed it";
        // A change that is known under one name does not make up for another name's answer.
        for view in [Base, Modified] {
            for (seen, what) in [
                (Ok(Unverified), unknown),
                (Err(failed.clone()), looked.as_str()),
            ] {
                let end = other_view(&asked, view, &there, seen).unwrap_err().context;
                assert_eq!(end, text(what, &there));
            }
        }
    }

    /// Only a file that is known to be absent on the host was added by the run.
    #[test]
    fn a_host_file_that_cannot_be_looked_at_is_not_an_addition() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("file");
        fs::write(&file, b"host").unwrap();
        assert_eq!(run_file(&file), "the run changed it");
        assert_eq!(run_file(&scratch.path().join("none")), "the run added it");
        let below = run_file(&file.join("none"));
        assert!(
            below.starts_with(
                "the run has a file of its own there, and the host's cannot be looked at: "
            ),
            "{below}"
        );
    }

    /// A library name without a folder begins at the run's working folder. Only an answer
    /// that is the host's goes on, and each other one has its own reason.
    #[test]
    fn a_plain_library_name_is_the_hosts_or_is_refused() {
        let name = |t: &[u8]| BytePath::new(t.to_vec()).unwrap();
        let library = name(b"lib.dylib");
        for (folder, full) in [
            ("/", "/lib.dylib"),
            ("/a/b", "/a/b/lib.dylib"),
            // The folder was checked by identity, so its name stays as it is.
            (
                "/System/Volumes/Data/a/b",
                "/System/Volumes/Data/a/b/lib.dylib",
            ),
        ] {
            let joined = plain_library(&library, &name(folder.as_bytes())).unwrap();
            assert_eq!(joined.as_bytes(), full.as_bytes());
        }
        let refused = plain_library(&library, &name(b"b")).unwrap_err();
        assert!(refused.context.starts_with("relative library path lib.dylib: Umbra cannot yet tell which folder of the run it starts from"), "{refused}");
        let long = name(&[b"/".as_slice(), &[b'a'; 1014]].concat());
        let refused = plain_library(&library, &long).unwrap_err();
        assert!(
            refused.context.starts_with("cannot load library /aaa"),
            "{refused}"
        );
        assert!(
            refused.context.ends_with(": its full name is too long"),
            "{refused}"
        );

        let scratch = tempfile::tempdir().unwrap();
        let there = scratch.path().join("there");
        fs::write(&there, b"host").unwrap();
        let there = name(there.as_os_str().as_bytes());
        let absent = name(scratch.path().join("absent").as_os_str().as_bytes());
        for view in [ScriptView::Base, ScriptView::NotAFile, ScriptView::Removed] {
            assert_eq!(plain_library_view(&there, Ok(view)), Ok(view));
        }
        let failed = error(ErrorKind::Io, "lookup", "no answer");
        let looked = format!("Umbra could not look it up in the run: {failed}");
        for (full, view, reason) in [
            (&there, Ok(ScriptView::Modified), "the run changed it, "),
            (
                &there,
                Ok(ScriptView::ShadowNonScript),
                "the run changed it, ",
            ),
            (
                &absent,
                Ok(ScriptView::ShadowNonScript),
                "the run added it, ",
            ),
            (
                &there,
                Ok(ScriptView::Unverified),
                "Umbra cannot tell whether ",
            ),
            (&there, Err(failed.clone()), looked.as_str()),
        ] {
            let refused = plain_library_view(full, view).unwrap_err().context;
            let start = format!(
                "cannot load library {}: {reason}",
                full.as_bytes().escape_ascii()
            );
            assert!(refused.starts_with(&start), "{refused}");
        }
    }

    #[test]
    fn listing_skips_special_entries_across_pages_and_refuses_device_aliases() {
        let scratch = tempfile::tempdir().unwrap();
        let mut base = HostReadOnlyBase::new(WorkspaceInventory::capture(scratch.path()).unwrap());
        let mut sockets = Vec::new();
        for name in ["a-socket", "c-socket", "e-socket"] {
            sockets
                .push(std::os::unix::net::UnixListener::bind(scratch.path().join(name)).unwrap());
        }
        for name in ["b-file", "d-file"] {
            fs::write(scratch.path().join(name), b"regular").unwrap();
        }
        let path = storage_path(scratch.path());
        let mut cursor = None;
        let mut names = Vec::new();
        for page_number in 0..4 {
            let page = base.list(&path, cursor.as_ref(), 1).unwrap();
            names.extend(page.entries.into_iter().map(|e| e.name.as_bytes().to_vec()));
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
            assert!(
                page_number < 3,
                "paging must terminate despite skipped entries"
            );
        }
        assert_eq!(names, [b"b-file".to_vec(), b"d-file".to_vec()]);
        let alias = scratch.path().join("devices");
        std::os::unix::fs::symlink("/dev", &alias).unwrap();
        for path in [Path::new("/dev"), alias.as_path()] {
            assert_eq!(
                base.list(&storage_path(path), None, 1).unwrap_err().kind,
                ErrorKind::UnsupportedCapability
            );
        }
    }

    #[test]
    fn stat_refusal_names_host_path_and_entry_type() {
        let scratch = tempfile::tempdir().unwrap();
        let mut base = HostReadOnlyBase::new(WorkspaceInventory::capture(scratch.path()).unwrap());
        let err = base
            .stat(&storage_path(Path::new("/dev/null")))
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::UnsupportedCapability);
        let message = err.to_string();
        assert!(message.contains("base.stat"));
        assert!(message.contains("/dev/null"));
        assert!(message.contains("character device"));
    }

    #[test]
    fn special_host_entries_are_not_reported_as_symlinks() {
        assert_eq!(
            blob_stat(&fs::symlink_metadata("/dev/null").unwrap())
                .unwrap_err()
                .kind,
            ErrorKind::UnsupportedCapability
        );
        let scratch = tempfile::tempdir().unwrap();
        let link = scratch.path().join("link");
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        assert_eq!(
            blob_stat(&fs::symlink_metadata(link).unwrap())
                .unwrap()
                .kind,
            ObjectKind::LogicalSymlink
        );
    }

    #[test]
    fn inventory_refuses_symlinks_and_detects_change() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/file"), b"one").unwrap();
        let inventory = WorkspaceInventory::capture(dir).unwrap();
        assert_eq!(inventory.entries().len(), 3);
        inventory.verify_unchanged().unwrap();

        fs::write(dir.join("nested/file"), b"two bytes longer").unwrap();
        assert_eq!(
            inventory.verify_unchanged().unwrap_err().kind,
            ErrorKind::InvalidState
        );

        std::os::unix::fs::symlink("/etc", dir.join("link")).unwrap();
        assert_eq!(
            WorkspaceInventory::capture(dir).unwrap_err().kind,
            ErrorKind::UnsupportedCapability
        );
    }

    #[test]
    fn base_paths_map_logical_roots_to_host_paths_without_a_control_namespace() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        fs::create_dir_all(dir).unwrap();
        let base = HostReadOnlyBase::new(WorkspaceInventory::capture(dir).unwrap());
        let path = StoragePath::new(StorageAnchor::Root, b"etc/hosts".to_vec()).unwrap();
        assert_eq!(
            base.physical_path(&path).unwrap().0.as_bytes(),
            b"/etc/hosts"
        );
        let control = StoragePath::new(StorageAnchor::Control, b"journal".to_vec()).unwrap();
        assert_eq!(
            base.physical_path(&control).unwrap_err().kind,
            ErrorKind::InvalidPath
        );
    }
}

// Enabled only for the routed proof. No file data crosses this barrier.
#[cfg(feature = "probe-copy-swap")]
fn copy_barrier(host: &Path) -> Result<()> {
    use std::io::Write;
    if std::env::var_os("UMBRA_COPY_INPUT").as_deref() != Some(host.as_os_str()) {
        return Ok(());
    }
    let sync = || -> std::io::Result<()> {
        let mut socket = std::os::unix::net::UnixStream::connect(host.with_extension("sock"))?;
        socket.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
        socket.write_all(b"R")?;
        socket.read_exact(&mut [0])
    };
    sync().map_err(|e| io_error("copy barrier", host, e))
}
