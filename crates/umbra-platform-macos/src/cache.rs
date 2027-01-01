//! Content-addressed, verified ad-hoc signed twins; originals are never modified.
use crate::{error, Options};
use std::{
    ffi::CString,
    fs,
    os::unix::ffi::OsStrExt,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};
use umbra_core::Result;
pub const ENTITLEMENTS: &str = include_str!("../ent.plist");
// A policy version is part of both lookup identity and self-exec metadata.
const TWIN_POLICY: &str = "trace-v2";

/// Private tracing twins omit `com.apple.quarantine`. Copying and signing
/// may drop ACLs or file flags. The original executable is never modified.
fn download_origin_policy(twin: &Path, creating: bool) -> Result<()> {
    let path = CString::new(twin.as_os_str().as_bytes()).map_err(|e| {
        error(
            "twin attribute",
            format!("com.apple.quarantine on {}: {e}", twin.display()),
        )
    })?;
    let result = if creating {
        unsafe { libc::removexattr(path.as_ptr(), c"com.apple.quarantine".as_ptr(), 0) as isize }
    } else {
        let size = unsafe {
            libc::getxattr(
                path.as_ptr(),
                c"com.apple.quarantine".as_ptr(),
                std::ptr::null_mut(),
                0,
                0,
                0,
            )
        };
        if size >= 0 {
            return Err(error(
                "twin attribute",
                format!("com.apple.quarantine remains on {}", twin.display()),
            ));
        }
        size
    };
    if result != 0 {
        let failure = std::io::Error::last_os_error();
        if failure.raw_os_error() != Some(libc::ENOATTR) {
            return Err(error(
                "twin attribute",
                format!("com.apple.quarantine on {}: {failure}", twin.display()),
            ));
        }
    }
    Ok(())
}

/// Orders that `tests/own_path_order.rs` forces. Absent from normal builds.
#[cfg(feature = "read-path-witness")]
pub(crate) mod order {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    static TAKEN: AtomicBool = AtomicBool::new(false);
    pub fn is(name: &str) -> bool {
        std::env::var("UMBRA_OWN_PATH_ORDER").as_deref() == Ok(name)
    }
    /// The order is forced here, once.
    pub fn take(name: &str) -> bool {
        let now = is(name) && !TAKEN.swap(true, SeqCst);
        if now {
            eprintln!("routed: own path order {name}");
        }
        now
    }
    pub fn taken() -> bool {
        TAKEN.load(SeqCst)
    }
}

/// The program a launch was asked for: the caller's spelling and the one open file
/// that was hashed, copied and named to the loader.
#[derive(Debug)]
pub(crate) struct Origin {
    pub given: Vec<u8>,
    pub file: fs::File,
    pub dev: u64,
    pub ino: u64,
}
impl Origin {
    fn open(source: &Path, given: &[u8]) -> Result<Self> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let fail = |e: std::io::Error| {
            error(
                "own path",
                format!(
                    "{}: cannot open the program to keep its place: {e}",
                    given.escape_ascii()
                ),
            )
        };
        // The open must not wait for another process, and it must get the file that was
        // looked at.
        let before = fs::metadata(source).map_err(fail)?;
        let other = || fail(std::io::Error::other("it is not a regular file"));
        if !before.is_file() {
            return Err(other());
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(source)
            .map_err(fail)?;
        let meta = file.metadata().map_err(fail)?;
        if !meta.is_file() {
            return Err(other());
        }
        if (before.dev(), before.ino()) != (meta.dev(), meta.ino()) {
            return Err(fail(std::io::Error::other(
                "another file took its name meanwhile",
            )));
        }
        Ok(Self {
            given: given.to_vec(),
            file,
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }
    /// Why the program cannot be told its own path.
    pub fn untold(&self, why: &str) -> umbra_core::UmbraError {
        let given = self.given.escape_ascii();
        error(
            "own path",
            format!("{given}: {why}, so the program would be told its copy's path"),
        )
    }
    /// The program is gone and its process went on to something else.
    pub fn moved(&self) -> umbra_core::UmbraError {
        moved(Path::new(std::ffi::OsStr::from_bytes(&self.given)))
    }
    /// The two startup entries that tell the loader which file it starts: the index of the
    /// path, and the index and new text of the file's volume and number.
    pub fn startup_entries<'a>(
        &self,
        exec: &[u8],
        entries: impl Iterator<Item = &'a [u8]>,
    ) -> Result<(usize, (usize, Vec<u8>))> {
        let (mut path, mut file) = (None, None);
        for (i, entry) in entries.enumerate() {
            if entry.strip_prefix(b"executable_path=") == Some(exec) {
                path = Some(i);
            } else if let Some(old) = entry.strip_prefix(b"executable_file=") {
                let volume = std::str::from_utf8(old)
                    .ok()
                    .and_then(|o| o.strip_prefix("0x")?.split_once(','))
                    .and_then(|(v, _)| u64::from_str_radix(v, 16).ok())
                    .ok_or_else(|| {
                        self.untold("the startup entry executable_file has another form")
                    })?;
                let volume = volume >> 32 << 32 | self.dev;
                let text = format!("executable_file=0x{volume:x},0x{:x}\0", self.ino);
                file = Some((i, text.into_bytes()));
            }
        }
        let path =
            path.ok_or_else(|| self.untold("the startup entry executable_path is missing"))?;
        let file =
            file.ok_or_else(|| self.untold("the startup entry executable_file is missing"))?;
        Ok((path, file))
    }
    /// The held file's present name. A removed file keeps its last one.
    pub fn name(&self) -> std::io::Result<Vec<u8>> {
        use std::os::fd::AsRawFd;
        let mut b = [0u8; libc::PATH_MAX as usize];
        // SAFETY: the descriptor is open, and F_GETPATH writes at most PATH_MAX bytes.
        if unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_GETPATH, b.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(b.split(|c| *c == 0).next().unwrap_or_default().to_vec())
    }
    /// The name the kernel gives for a program that runs from this file, or `None` if it
    /// gives none: the file was removed and no other file has taken its name. Each step is
    /// true of the moment of the one before, whatever happens between them. A file that
    /// still has a link had one when its name was read. The name of a file without a link
    /// does not change any more.
    pub fn now(&self) -> std::io::Result<Option<Vec<u8>>> {
        use std::os::unix::fs::MetadataExt;
        let name = self.name()?;
        #[cfg(feature = "read-path-witness")]
        if order::take("renamed-between") {
            let given = Path::new(std::ffi::OsStr::from_bytes(&name));
            fs::rename(given, given.with_extension("new"))?;
        }
        if self.file.metadata()?.nlink() > 0 {
            return Ok(Some(name));
        }
        let last = self.name()?;
        match fs::symlink_metadata(std::ffi::OsStr::from_bytes(&last)) {
            Ok(_) => Ok(Some(last)),
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }
}
/// A prepared twin and the program it stands for.
#[derive(Clone, Default, Debug)]
pub(crate) struct Launch {
    pub path: PathBuf,
    pub origin: Option<std::sync::Arc<Origin>>,
    /// The sandbox helper set the first argument to the exec string.
    pub handoff: bool,
}
impl std::ops::Deref for Launch {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}
pub(crate) fn moved(program: &Path) -> umbra_core::UmbraError {
    error("own path", format!("{}: the program's file is gone, and its process ended or started another program while it was asked about, so the path it had is not known", program.display()))
}
impl Launch {
    pub fn same_launch(&self, other: &Self) -> bool {
        match (&self.origin, &other.origin) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        }
    }
    /// The name that a refusal gives for the program.
    pub fn program(&self) -> String {
        let given = match &self.origin {
            Some(origin) => &origin.given[..],
            None => self.path.as_os_str().as_bytes(),
        };
        given.escape_ascii().to_string()
    }
    /// The sandbox helper started something else.
    pub fn mismatch(&self, started: &[u8]) -> umbra_core::UmbraError {
        let given = self
            .origin
            .as_ref()
            .map_or(&b"the program"[..], |o| &o.given);
        error(
            "own path",
            format!(
                "{}: the sandbox helper started {} instead of this program",
                given.escape_ascii(),
                started.escape_ascii()
            ),
        )
    }
    /// The twin's path, with room for the caller's spelling.
    pub fn exec_string(&self) -> Vec<u8> {
        let path = self.path.as_os_str().as_bytes();
        let want = self.origin.as_ref().map_or(0, |o| o.given.len());
        let Some(slash) = path.iter().rposition(|b| *b == b'/') else {
            return path.to_vec();
        };
        let mut out = path[..slash].to_vec();
        out.resize(slash + want.saturating_sub(path.len()), b'/');
        out.extend(&path[slash..]);
        out
    }
}
fn hash_open(
    file: &fs::File,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    (&*file)
        .seek(SeekFrom::Start(0))
        .map_err(|e| error("sha256", e))?;
    let input = file.try_clone().map_err(|e| error("sha256", e))?;
    let out = command_with_ledger(
        Command::new("/usr/bin/shasum")
            .args(["-a", "256", "-"])
            .stdin(input),
        deadline,
        ledger,
    )?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace()
        .next()
        .filter(|d| d.len() == 64)
        .map(str::to_owned)
        .ok_or_else(|| error("sha256", "no digest"))
}
fn copy_open(file: &fs::File, to: &Path) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let name = CString::new(to.as_os_str().as_bytes())?;
    if unsafe { libc::fclonefileat(file.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let out = fs::File::create_new(to)?;
    if unsafe { libc::lseek(file.as_raw_fd(), 0, libc::SEEK_SET) } < 0
        || unsafe {
            libc::fcopyfile(
                file.as_raw_fd(),
                out.as_raw_fd(),
                std::ptr::null_mut(),
                libc::COPYFILE_ACL
                    | libc::COPYFILE_STAT
                    | libc::COPYFILE_XATTR
                    | libc::COPYFILE_DATA,
            )
        } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
/// A twin's record. A program can have any file name, so records are never
/// beside programs.
fn record_of(twin: &Path) -> Option<PathBuf> {
    let (folder, name) = (twin.parent()?, twin.file_name()?);
    let mut records = folder.file_name()?.to_os_string();
    records.push(".records");
    let mut name = name.to_os_string();
    name.push(".sha256");
    Some(folder.with_file_name(records).join(name))
}
/// Put a file in place only if the name is free.
fn publish_new(from: &Path, to: &Path) -> std::io::Result<()> {
    let (a, b) = (
        CString::new(from.as_os_str().as_bytes())?,
        CString::new(to.as_os_str().as_bytes())?,
    );
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn policy_digest(metadata: &str) -> Option<&str> {
    metadata.strip_prefix(TWIN_POLICY)?.strip_prefix(' ')
}

pub fn cached<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.operation == "admission" || error.operation == "platform.shutdown" => {
            Err(error)
        }
        Err(_) => Ok(None),
    }
}
pub fn command_with_ledger(
    command: &mut Command,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
) -> Result<Output> {
    use umbra_core::shutdown::{Identity, Proof, ResourceKind};
    let slot = ledger
        .map(|ledger| ledger.reserve(ResourceKind::Tracee, None, 1, 0))
        .transpose()?;
    umbra_core::cost_snapshot!("preparation-command-before", None, &[]);
    let mut child = match command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(e) => {
            if let Some(slot) = &slot {
                slot.creation_failed();
            }
            return Err(error("signing command", e));
        }
    };
    umbra_core::cost_snapshot!("preparation-command-after", Some(child.id()), &[]);
    if let Some(slot) = &slot {
        #[cfg(feature = "shutdown-witness")]
        umbra_platform::shutdown::witness(serde_json::json!({
            "event": "acquired",
            "kind": "Tracee",
            "pid": child.id(),
            "preparation_helper": true,
        }));
        if let Err(error) = slot.acquired(Identity {
            pid: Some(child.id() as i32),
            birth: crate::native::bsd_info(child.id() as i32)
                .map(|info| (info.pbi_start_tvsec, info.pbi_start_tvusec)),
        }) {
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                let _ = slot.confirm(Proof::Accounted {
                    evidence: format!("helper wait after registration failure: {status}"),
                    root_owned: true,
                    root_collected: true,
                });
            }
            return Err(error);
        }
    }
    let confirm = |status: std::process::ExitStatus| -> Result<()> {
        umbra_core::cost_snapshot!("preparation-command-collected", None, &[]);
        if let Some(slot) = &slot {
            slot.confirm(Proof::Accounted {
                evidence: format!("preparation helper parent wait: {status}"),
                root_owned: true,
                root_collected: true,
            })?;
        }
        Ok(())
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(cause) => {
                let _ = child.kill();
                if let Ok(status) = child.wait() {
                    confirm(status)?;
                }
                return Err(error("signing command wait", cause));
            }
        }
        let expired = (|| -> Result<bool> {
            if Instant::now() >= deadline {
                return Ok(true);
            }
            let cutoff = ledger
                .map(|ledger| ledger.admission_cutoff())
                .transpose()?
                .flatten();
            match cutoff {
                Some(cutoff) => Ok(crate::clock::boot_nanos()? >= cutoff),
                None => Ok(false),
            }
        })();
        if !matches!(expired, Ok(false)) {
            let _ = child.kill();
            if let Ok(status) = child.wait() {
                confirm(status)?;
            }
            expired?;
            return Err(error("watchdog", "signing command timed out"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // The parent wait is the terminal evidence. Preserve it even when reading
    // the helper's captured output subsequently fails.
    confirm(status)?;
    let output = child
        .wait_with_output()
        .map_err(|e| error("signing command", e))?;
    if !output.status.success() {
        return Err(error(
            "signing command",
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    Ok(output)
}
fn hash(
    path: &Path,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
) -> Result<String> {
    let out = command_with_ledger(
        Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(path),
        deadline,
        ledger,
    )?;
    let text = String::from_utf8_lossy(&out.stdout);
    let digest = text
        .split_whitespace()
        .next()
        .ok_or_else(|| error("sha256", "no digest"))?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(error("sha256", "invalid digest"));
    }
    Ok(digest.to_owned())
}
fn verify(
    path: &Path,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
) -> Result<()> {
    download_origin_policy(path, false)?;
    command_with_ledger(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(path),
        deadline,
        ledger,
    )?;
    let out = command_with_ledger(
        Command::new("/usr/bin/codesign")
            .args(["-d", "--verbose=4", "--entitlements", ":-"])
            .arg(path),
        deadline,
        ledger,
    )?;
    let signature = String::from_utf8_lossy(&out.stderr);
    let flags = signature.split_whitespace().find_map(|field| {
        let hex = field.strip_prefix("flags=0x")?.split('(').next()?;
        u32::from_str_radix(hex, 16).ok()
    });
    if flags.is_none_or(|flags| flags & !0x2 != 0) {
        return Err(error(
            "codesign",
            "twin signing options do not match current policy",
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<String>();
    for key in [
        "com.apple.security.get-task-allow",
        "com.apple.security.cs.allow-jit",
        "com.apple.security.cs.allow-unsigned-executable-memory",
    ] {
        if !text.contains(&format!("<key>{key}</key><true/>")) {
            return Err(error("codesign", "missing twin entitlement"));
        }
    }
    Ok(())
}
pub fn resign(
    source: &Path,
    options: &Options,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
) -> Result<PathBuf> {
    launch_path(source, options, deadline, ledger, false).map(|l| l.path)
}

pub(crate) fn launch_path(
    given: &Path,
    options: &Options,
    deadline: Instant,
    ledger: Option<&umbra_platform::shutdown::Ledger>,
    local_caller: bool,
) -> Result<Launch> {
    let source = match fs::canonicalize(given) {
        Ok(source) => source,
        // Local callers let the kernel return ENOENT. Routed launches
        // answer unchanged misses in script lookup, before preparation.
        // Never retry the original name or translate a later cache error.
        Err(e) if local_caller && e.raw_os_error() == Some(libc::ENOENT) => {
            return Ok(Launch::default());
        }
        Err(e) => return Err(error("twin source", e)),
    };
    let root = match &options.twin_cache {
        Some(p) => p.clone(),
        None => PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| error("twin cache", "HOME unset"))?,
        )
        .join("Library/Caches/umbra/twins"),
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
        .map_err(|e| error("twin cache", e))?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
        .map_err(|e| error("twin cache", e))?;
    let root = fs::canonicalize(&root).map_err(|e| error("twin cache", e))?;
    let origin = Origin::open(&source, given.as_os_str().as_bytes())?;
    let digest = hash_open(&origin.file, deadline, ledger)?;
    let origin = std::sync::Arc::new(origin);
    let done = |path: PathBuf| -> Result<Launch> {
        Ok(Launch {
            path,
            origin: Some(origin.clone()),
            handoff: false,
        })
    };
    // Executables may exec/spawn their already resigned self; avoid chains of twins.
    if source.starts_with(&root) {
        let meta = record_of(&source).unwrap_or_default();
        if fs::read_to_string(meta).is_ok_and(|s| policy_digest(s.trim()) == Some(digest.as_str()))
            && cached(verify(&source, deadline, ledger))?.is_some()
        {
            return done(source);
        }
    }
    let folder = root.join(format!("{TWIN_POLICY}-{digest}"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .map_err(|e| error("twin cache", e))?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))
        .map_err(|e| error("twin cache", e))?;
    let name = source
        .file_name()
        .ok_or_else(|| error("twin", "missing basename"))?;
    let twin = folder.join(name);
    // A record and a file that agree are used. Besides the main folder, a folder
    // named by its own signed bytes may hold the twin (see below).
    let usable = |folder: &Path| -> Result<bool> {
        let twin = folder.join(name);
        let Some(Ok(saved)) = record_of(&twin).map(fs::read_to_string) else {
            return Ok(false);
        };
        Ok(cached(hash(&twin, deadline, ledger))?
            .is_some_and(|h| policy_digest(saved.trim()) == Some(h.as_str()))
            && cached(verify(&twin, deadline, ledger))?.is_some())
    };
    if usable(&folder)? {
        return done(twin);
    }
    let prefix = format!("{TWIN_POLICY}-{digest}-");
    if let Ok(all) = fs::read_dir(&root) {
        for other in all
            .flatten()
            .filter(|e| e.file_name().as_bytes().starts_with(prefix.as_bytes()))
        {
            if usable(&other.path())? {
                return done(other.path().join(name));
            }
        }
    }
    let staging = folder.join(format!(
        ".sign-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&staging).map_err(|e| error("twin stage", e))?;
    let result = (|| {
        let candidate = staging.join(name);
        copy_open(&origin.file, &candidate).map_err(|e| error("twin copy", e))?;
        // Removal checks write permission even when quarantine is absent.
        // Only the fresh staged copy needs to be writable through signing.
        let permissions = fs::metadata(&candidate)
            .map_err(|e| error("twin mode", e))?
            .permissions();
        let mode = permissions.mode();
        if mode & 0o200 == 0 {
            fs::set_permissions(&candidate, fs::Permissions::from_mode(mode | 0o200))
                .map_err(|e| error("twin writable mode", e))?;
        }
        download_origin_policy(&candidate, true)?;
        if hash(&candidate, deadline, ledger)? != digest {
            return Err(error("twin", "source changed while copying"));
        }
        let ent = staging.join("ent.plist");
        fs::write(&ent, ENTITLEMENTS).map_err(|e| error("entitlements", e))?;
        command_with_ledger(
            Command::new("/usr/bin/codesign")
                .args(["-f", "-s", "-", "--entitlements"])
                .arg(&ent)
                .arg("--preserve-metadata=identifier")
                .args(["--options", "0"])
                .arg(&candidate),
            deadline,
            ledger,
        )?;
        if mode & 0o200 == 0 {
            fs::set_permissions(&candidate, permissions)
                .map_err(|e| error("twin restore mode", e))?;
        }
        verify(&candidate, deadline, ledger)?;
        let signed_hash = hash(&candidate, deadline, ledger)?;
        // A published twin may be in use: it is never replaced. Signing gives the same
        // bytes again, so a twin whose record is missing is checked and adopted. Other
        // bytes under this name stay, and this twin goes to a folder of its own.
        for place in [folder.clone(), root.join(format!("{prefix}{signed_hash}"))] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&place)
                .map_err(|e| error("twin cache", e))?;
            let there = place.join(name);
            match publish_new(&candidate, &there) {
                Ok(()) => (),
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                    if cached(hash(&there, deadline, ledger))?.as_deref()
                        != Some(signed_hash.as_str())
                        || cached(verify(&there, deadline, ledger))?.is_none()
                    {
                        continue;
                    }
                }
                Err(e) => return Err(error("twin publish", e)),
            }
            let record = record_of(&there).ok_or_else(|| error("twin", "no record name"))?;
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(record.parent().unwrap())
                .map_err(|e| error("twin cache", e))?;
            fs::write(
                staging.join("metadata"),
                format!("{TWIN_POLICY} {signed_hash}"),
            )
            .map_err(|e| error("twin metadata", e))?;
            fs::rename(staging.join("metadata"), &record).map_err(|e| error("twin metadata", e))?;
            return Ok(there);
        }
        Err(error("twin publish", format!("{}: both cache folders for its copy hold other bytes under this name, and a running program may use them, so Umbra does not replace them", given.display())))
    })();
    let _ = fs::remove_dir_all(staging);
    done(result?)
}

#[cfg(test)]
mod admission_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use umbra_core::shutdown::Nonce;
    use umbra_core::{
        AdmissionError, AdmissionLedger, AdmissionOperation, AdmissionRequest, AdmissionTransport,
    };
    struct Transport {
        ledger: Arc<Mutex<AdmissionLedger>>,
        sequence: u64,
    }
    #[test]
    fn helper_wait_obeys_managed_cutoff_before_local_timeout() {
        let authority = Arc::new(Mutex::new(
            AdmissionLedger::new(Nonce::from_u128(1), 1, 1).unwrap(),
        ));
        let ledger = umbra_platform::shutdown::Ledger::new();
        let cutoff = crate::clock::boot_nanos().unwrap() + 50_000_000;
        ledger
            .install_admission(
                umbra_platform::admission::Admission::new(Box::new(Transport {
                    ledger: authority.clone(),
                    sequence: 0,
                })),
                Box::new(move || Ok(cutoff)),
            )
            .unwrap();
        let started = Instant::now();
        let result = command_with_ledger(
            Command::new("/bin/sleep").arg("2"),
            started + Duration::from_secs(5),
            Some(&ledger),
        );
        assert!(result.is_err(), "managed cutoff must interrupt the helper");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            authority.lock().unwrap().current(),
            0,
            "parent wait must retire the interrupted helper"
        );
    }
    impl AdmissionTransport for Transport {
        fn exchange(
            &mut self,
            operation: AdmissionOperation,
            _: u64,
        ) -> std::io::Result<std::result::Result<u64, AdmissionError>> {
            self.sequence += 1;
            Ok(self.ledger.lock().unwrap().apply(AdmissionRequest {
                nonce: Nonce::from_u128(1),
                generation: 1,
                sequence: self.sequence,
                operation,
            }))
        }
    }
    fn ledger() -> (
        umbra_platform::shutdown::Ledger,
        Arc<Mutex<AdmissionLedger>>,
    ) {
        let authority = Arc::new(Mutex::new(
            AdmissionLedger::new(Nonce::from_u128(1), 1, 1).unwrap(),
        ));
        let ledger = umbra_platform::shutdown::Ledger::new();
        ledger
            .install_admission(
                umbra_platform::admission::Admission::new(Box::new(Transport {
                    ledger: authority.clone(),
                    sequence: 0,
                })),
                Box::new(|| Ok(u64::MAX)),
            )
            .unwrap();
        (ledger, authority)
    }
    #[test]
    fn helper_charge_recycles_after_real_parent_wait() {
        let (ledger, authority) = ledger();
        for executable in ["/usr/bin/false", "/umbra/nonexistent/helper"] {
            assert!(command_with_ledger(
                &mut Command::new(executable),
                Instant::now() + Duration::from_secs(2),
                Some(&ledger),
            )
            .is_err());
            assert_eq!(authority.lock().unwrap().current(), 0);
        }
        for _ in 0..3 {
            command_with_ledger(
                &mut Command::new("/usr/bin/true"),
                Instant::now() + Duration::from_secs(2),
                Some(&ledger),
            )
            .unwrap();
            assert_eq!(authority.lock().unwrap().current(), 0);
        }
        assert!(command_with_ledger(
            Command::new("/bin/sleep").arg("2"),
            Instant::now() + Duration::from_millis(20),
            Some(&ledger)
        )
        .is_err());
        assert_eq!(authority.lock().unwrap().current(), 0);
        let accepted = ledger.freeze(Nonce::new_v4(), Duration::ZERO).unwrap();
        assert!(accepted
            .confirms(&ledger.final_snapshot().unwrap())
            .unwrap());
    }
    #[test]
    fn helper_refusal_precedes_spawn_side_effect() {
        let (ledger, authority) = ledger();
        authority.lock().unwrap().freeze();
        let path = std::env::temp_dir().join(format!("umbra-refused-helper-{}", Nonce::new_v4()));
        let result = command_with_ledger(
            Command::new("/usr/bin/touch").arg(&path),
            Instant::now() + Duration::from_secs(2),
            Some(&ledger),
        );
        let exists = path.exists();
        if exists {
            let _ = std::fs::remove_file(&path);
        }
        assert!(result.is_err());
        assert!(!exists, "refused helper must not execute");
        assert_eq!(authority.lock().unwrap().current(), 0);
    }
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn twin_readonly_attribute_matrix() {
        let mut failures = Vec::new();
        for mode in [0o555, 0o755] {
            for quarantine in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let source = root.path().join("program");
                fs::copy("/usr/bin/true", &source).unwrap();
                fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
                let attr = |path: &Path, args: &[&str]| {
                    Command::new("/usr/bin/xattr")
                        .args(args)
                        .arg(path)
                        .output()
                        .unwrap()
                };
                let extra = "com.umbra.test-metadata";
                let origin = "com.apple.quarantine";
                assert!(attr(&source, &["-w", extra, "keep"]).status.success());
                if quarantine {
                    assert!(attr(&source, &["-w", origin, "0181;67500000;UmbraTest;"])
                        .status
                        .success());
                }
                fs::set_permissions(&source, fs::Permissions::from_mode(mode)).unwrap();
                let before = fs::read(&source).unwrap();
                let options = Options {
                    twin_cache: Some(root.path().join("cache")),
                    ..Options::default()
                };
                let deadline = Instant::now() + Duration::from_secs(10);
                let result = resign(&source, &options, deadline, None);
                println!(
                    "twin: mode {mode:o} quarantine {quarantine}: {:?}",
                    result.as_ref().map(|_| ())
                );
                assert_eq!(fs::read(&source).unwrap(), before);
                assert_eq!(
                    fs::metadata(&source).unwrap().permissions().mode() & 0o7777,
                    mode
                );
                assert_eq!(attr(&source, &["-p", origin]).status.success(), quarantine);
                assert_eq!(attr(&source, &["-p", extra]).stdout, b"keep\n");
                let twin = match result {
                    Ok(twin) => twin,
                    Err(err) => {
                        failures.push(err);
                        continue;
                    }
                };
                assert_eq!(
                    fs::metadata(&twin).unwrap().permissions().mode() & 0o7777,
                    mode
                );
                assert_eq!(attr(&twin, &["-p", extra]).stdout, b"keep\n");
                verify(&twin, deadline, None).unwrap();
                assert_eq!(resign(&source, &options, deadline, None).unwrap(), twin);
                assert_eq!(resign(&twin, &options, deadline, None).unwrap(), twin);
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    fn twin_cache_error_is_fatal() {
        let root = tempfile::tempdir().unwrap();
        // A file stands where the program's folder belongs.
        let source = root.path().join("program");
        fs::copy("/usr/bin/true", &source).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let options = Options {
            twin_cache: Some(root.path().join("cache")),
            ..Options::default()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let digest = hash(&source, deadline, None).unwrap();
        fs::create_dir(root.path().join("cache")).unwrap();
        fs::write(root.path().join(format!("cache/trace-v2-{digest}")), "").unwrap();
        let result = launch_path(&source, &options, deadline, None, true);
        println!("twin: cache publication {result:?}");
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("twin cache") && error.contains("os error 17"),
            "{error}"
        );
    }

    /// The time the product gives each launch.
    fn limit() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }
    /// A program copy and its cache options.
    fn program(root: &Path, name: &str) -> (PathBuf, Options) {
        let source = root.canonicalize().unwrap().join(name);
        fs::copy("/usr/bin/true", &source).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let options = Options {
            twin_cache: Some(root.join("cache")),
            ..Options::default()
        };
        (source, options)
    }
    fn number(file: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(file).unwrap().ino()
    }

    #[test]
    fn publish_takes_only_a_free_name() {
        let root = tempfile::tempdir().unwrap();
        let (new, old) = (root.path().join("new"), root.path().join("old"));
        fs::write(&new, "new").unwrap();
        fs::write(&old, "old").unwrap();
        let taken = publish_new(&new, &old).unwrap_err();
        assert_eq!(taken.raw_os_error(), Some(libc::EEXIST));
        assert_eq!(fs::read(&old).unwrap(), b"old");
        publish_new(&new, &root.path().join("free")).unwrap();
        assert_eq!(fs::read(root.path().join("free")).unwrap(), b"new");
    }

    #[test]
    fn an_unrecorded_twin_is_adopted() {
        let root = tempfile::tempdir().unwrap();
        let (source, options) = program(root.path(), "program");
        let twin = resign(&source, &options, limit(), None).unwrap();
        let before = number(&twin);
        fs::remove_file(record_of(&twin).unwrap()).unwrap();
        assert_eq!(resign(&source, &options, limit(), None).unwrap(), twin);
        assert_eq!(number(&twin), before);
        assert!(record_of(&twin).unwrap().is_file());
    }

    #[test]
    fn other_bytes_go_to_the_second_folder() {
        let root = tempfile::tempdir().unwrap();
        let (source, options) = program(root.path(), "program");
        let twin = resign(&source, &options, limit(), None).unwrap();
        fs::remove_file(record_of(&twin).unwrap()).unwrap();
        fs::write(&twin, "other bytes").unwrap();
        let before = number(&twin);
        let second = resign(&source, &options, limit(), None).unwrap();
        assert_ne!(second, twin);
        verify(&second, limit(), None).unwrap();
        // The next launch finds the second folder without signing again.
        let made = number(&second);
        assert_eq!(resign(&source, &options, limit(), None).unwrap(), second);
        assert_eq!(number(&second), made);
        assert_eq!(number(&twin), before);
        assert_eq!(fs::read(&twin).unwrap(), b"other bytes");
    }

    #[test]
    fn a_bad_second_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (source, options) = program(root.path(), "program");
        let twin = resign(&source, &options, limit(), None).unwrap();
        fs::remove_file(record_of(&twin).unwrap()).unwrap();
        fs::write(&twin, "other bytes").unwrap();
        let second = resign(&source, &options, limit(), None).unwrap();
        fs::remove_file(record_of(&second).unwrap()).unwrap();
        fs::write(&second, "more bytes").unwrap();
        let refusal = resign(&source, &options, limit(), None)
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains(&format!("{}: both cache folders", source.display())),
            "{refusal}"
        );
        assert_eq!(fs::read(&twin).unwrap(), b"other bytes");
        assert_eq!(fs::read(&second).unwrap(), b"more bytes");
    }

    #[test]
    fn a_record_has_no_program_name() {
        let twin = Path::new("/c/trace-v2-0/app.sha256");
        assert_eq!(
            record_of(twin).unwrap(),
            Path::new("/c/trace-v2-0.records/app.sha256.sha256")
        );
        assert_ne!(
            record_of(Path::new("/c/trace-v2-0/app")).unwrap().parent(),
            twin.parent()
        );
    }

    #[test]
    fn exec_string_has_room() {
        let root = tempfile::tempdir().unwrap();
        let (source, options) = program(root.path(), "program");
        let launch = launch_path(&source, &options, limit(), None, true).unwrap();
        let path = launch.path.as_os_str().as_bytes();
        assert_eq!(launch.exec_string(), path);
        // A spelling longer than the twin's path gets slashes, and names the same file.
        let mut dots = source.parent().unwrap().as_os_str().as_bytes().to_vec();
        dots.extend(b"/.".repeat(path.len()));
        dots.extend(b"/program");
        let long = PathBuf::from(std::ffi::OsStr::from_bytes(&dots));
        let launch = launch_path(&long, &options, limit(), None, true).unwrap();
        let string = launch.exec_string();
        assert_eq!(string.len(), dots.len());
        let named = Path::new(std::ffi::OsStr::from_bytes(&string));
        assert_eq!(number(named), number(&launch.path));
    }

    fn origin(root: &Path) -> (PathBuf, Origin) {
        let source = root.canonicalize().unwrap().join("program");
        fs::write(&source, "program").unwrap();
        let origin = Origin::open(&source, source.as_os_str().as_bytes()).unwrap();
        (source, origin)
    }

    #[test]
    fn startup_entries_are_found_or_named() {
        let root = tempfile::tempdir().unwrap();
        let (source, origin) = origin(root.path());
        let ask = |all: &[&[u8]]| origin.startup_entries(b"/twin", all.iter().copied());
        let (path, (file, text)) = ask(&[
            b"stack_guard=1",
            b"executable_path=/twin",
            b"executable_file=0xa00000001,0x22",
        ])
        .unwrap();
        assert_eq!((path, file), (1, 2));
        let want = format!(
            "executable_file=0x{:x},0x{:x}\0",
            0xa_0000_0000 | origin.dev,
            origin.ino
        );
        assert_eq!(text, want.as_bytes());
        for (entries, why) in [
            (
                &[&b"executable_file=0x1,0x2"[..]][..],
                "executable_path is missing",
            ),
            (&[b"executable_path=/twin"], "executable_file is missing"),
            (
                &[b"executable_path=/twin", b"executable_file=7"],
                "executable_file has another form",
            ),
        ] {
            let refusal = ask(entries).unwrap_err().to_string();
            assert!(
                refusal.contains(why) && refusal.contains(source.to_str().unwrap()),
                "{refusal}"
            );
        }
    }

    #[test]
    fn a_wrong_helper_names_the_original() {
        let root = tempfile::tempdir().unwrap();
        let (source, origin) = origin(root.path());
        let launch = Launch {
            path: "/twin".into(),
            origin: Some(origin.into()),
            handoff: true,
        };
        let refusal = launch.mismatch(b"/other").to_string();
        assert!(
            refusal.contains(&format!(
                "{}: the sandbox helper started /other",
                source.display()
            )),
            "{refusal}"
        );
    }

    /// Only a regular file is opened, and the refusal has the caller's spelling.
    #[test]
    fn a_program_is_a_regular_file() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().canonicalize().unwrap().join("fifo");
        let name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the name is a live string.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o700) }, 0);
        // With a writer present an open for reading does not wait.
        let _writer = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap();
        let refusal = Origin::open(&fifo, b"/given/name").unwrap_err().to_string();
        assert!(
            refusal.contains("/given/name: ") && refusal.contains("not a regular file"),
            "{refusal}"
        );
    }

    /// The held file's answer beside the kernel's rule for a running program.
    #[test]
    fn a_held_file_has_its_present_name() {
        let root = tempfile::tempdir().unwrap();
        let (source, origin) = origin(root.path());
        let name = |p: &Path| Some(p.as_os_str().as_bytes().to_vec());
        assert_eq!(origin.now().unwrap(), name(&source));
        let moved = source.with_file_name("moved");
        fs::rename(&source, &moved).unwrap();
        assert_eq!(origin.now().unwrap(), name(&moved));
        // Another file under the old name is not this program.
        fs::write(&source, "another").unwrap();
        assert_eq!(origin.now().unwrap(), name(&moved));
        fs::remove_file(&moved).unwrap();
        assert_eq!(origin.now().unwrap(), None);
        // The kernel gives the last name again once any file has it.
        fs::write(&moved, "another").unwrap();
        assert_eq!(origin.now().unwrap(), name(&moved));
    }

    #[test]
    fn download_origin_policy_preserves_other_metadata() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("program");
        fs::write(&file, b"fixture").unwrap();
        for (name, value) in [
            ("com.apple.quarantine", "0181;67500000;UmbraTest;"),
            ("com.umbra.test-metadata", "preserved"),
        ] {
            assert!(Command::new("/usr/bin/xattr")
                .args(["-w", name, value])
                .arg(&file)
                .status()
                .unwrap()
                .success());
        }
        assert!(download_origin_policy(&file, false).is_err());
        download_origin_policy(&file, true).unwrap();
        download_origin_policy(&file, false).unwrap();
        let value = Command::new("/usr/bin/xattr")
            .args(["-p", "com.umbra.test-metadata"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(value.status.success());
        assert_eq!(String::from_utf8(value.stdout).unwrap().trim(), "preserved");
        // Missing attributes are harmless, missing files are not.
        download_origin_policy(&file, true).unwrap();
        fs::remove_file(&file).unwrap();
        let failure = download_origin_policy(&file, true).unwrap_err().to_string();
        assert!(
            failure.contains("com.apple.quarantine") && failure.contains(file.to_str().unwrap())
        );
    }

    #[test]
    fn current_policy_twins_reuse_both_cache_entry_paths() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("hello.c");
        let program = root.path().join("hello");
        fs::write(&source, "int main(void) { return 0; }\n").unwrap();
        assert!(Command::new("/usr/bin/clang")
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success());
        let options = Options {
            twin_cache: Some(root.path().join("twins")),
            ..Options::default()
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let twin = resign(&program, &options, deadline, None).unwrap();
        let modified = fs::metadata(&twin).unwrap().modified().unwrap();
        assert_eq!(resign(&program, &options, deadline, None).unwrap(), twin);
        assert_eq!(resign(&twin, &options, deadline, None).unwrap(), twin);
        assert_eq!(fs::metadata(&twin).unwrap().modified().unwrap(), modified);
        assert!(policy_digest("legacy-digest").is_none());
    }
}
