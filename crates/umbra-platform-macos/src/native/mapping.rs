//! Map routed files into programs: lend a local file for the program's own `mmap`, and
//! move live mappings of a file to the run's view of it.
use super::*;
use mach2::boolean::boolean_t;
use mach2::vm::{mach_vm_protect, mach_vm_region_recurse, mach_vm_remap};
use mach2::vm_inherit::{VM_INHERIT_COPY, VM_INHERIT_SHARE};
use mach2::vm_region::vm_region_submap_info_64;
use mach2::vm_statistics::{VM_FLAGS_ANYWHERE, VM_FLAGS_FIXED, VM_FLAGS_OVERWRITE};
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use umbra_core::MappedFile;

/// The largest file that is moved. Comparing it takes about 0.3 s of the hold.
const MOVE_BYTES: u64 = 4 << 30;
/// How long the programs of a run may be held for one move.
const MOVE_TIME: Duration = Duration::from_secs(5);
/// The bytes compared, copied or corrected at once.
const PIECE: usize = 1 << 20;

/// A file whose mappings were moved, and the view they show now. It holds no open file: a
/// run can move more files than Umbra may have open.
pub(super) struct Moved {
    /// The kernel's number for the file's memory, and the mapping that keeps it the file's.
    object: u64,
    _host: Own,
    view: PathBuf,
}

/// One range of a program.
#[derive(Clone, Copy)]
struct Range {
    at: u64,
    size: u64,
    offset: u64,
    rights: i32,
    most: i32,
    /// The kernel's number for the memory behind it. Every shared mapping of one open
    /// file has the same one; a private mapping has its own.
    object: u64,
}

/// A mapping in Umbra's own process.
struct Own(*mut libc::c_void, usize);
// SAFETY: a mapping belongs to the process, and every thread may use and end it.
unsafe impl Send for Own {}
impl Own {
    fn new(file: &File, len: usize, rights: i32, flags: i32, offset: i64) -> std::io::Result<Self> {
        // SAFETY: a new range at an address the kernel picks, from a live descriptor.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                rights,
                flags,
                file.as_raw_fd(),
                offset,
            )
        };
        if at == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(at, len))
    }
}
impl Drop for Own {
    fn drop(&mut self) {
        // SAFETY: the range this value mapped, used by nothing after it.
        unsafe { libc::munmap(self.0, self.1) };
    }
}

/// The failure of a kernel call: its name, what it was for and the kernel's own reason.
fn kernel(code: i32, call: &str, purpose: &str) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    // SAFETY: the library answers a terminated text that is never freed.
    let reason = unsafe {
        std::ffi::CStr::from_ptr(mach2::mach_error::mach_error_string(code)).to_string_lossy()
    };
    Err(error(
        "mmap",
        format!("{call}, to {purpose}: {reason} (Mach status {code})"),
    ))
}

/// Whether a program has ended. While the port of an ended one goes, the kernel's reply can be
/// lost with it, which is MIG_SERVER_DIED.
fn gone(task: u32) -> Result<bool> {
    gone_answer(park::hold_count(task))
}
fn gone_answer((code, holds): (i32, i32)) -> Result<bool> {
    Ok(code == -308 || park::hold_answer(code, holds)?.is_none())
}

/// The answer of a call on a program that is held for a move. A program can end although it
/// is held. Its mappings ended with it, so what the call was for no longer matters.
fn unless_ended(task: u32, done: Result<()>) -> Result<()> {
    match done {
        Err(_) if gone(task)? => Ok(()),
        done => done,
    }
}

fn open(file: &MappedFile) -> Result<File> {
    if !file.path.as_bytes().starts_with(b"/") {
        return Err(unsupported("mmap: the file has no absolute name"));
    }
    let opened = File::options()
        .read(file.read)
        .write(file.write)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(OsStr::from_bytes(file.path.as_bytes()))
        .map_err(|e| error("mmap open", e))?;
    if let Some(object) = file.object {
        // Compare the open handle, not a second lookup of the name. The supervisor
        // encodes the host device and inode in that order, both big endian.
        let meta = opened.metadata().map_err(|e| error("mmap stat", e))?;
        let identity = (u128::from(meta.dev()) << 64) | u128::from(meta.ino());
        if !meta.is_file() || object.0.as_u128() != identity {
            return Err(unsupported(
                "mmap of a routed file: its name shows another file than a moment ago, when \
                 Umbra looked it up for this call, so Umbra cannot open the file that was meant",
            ));
        }
    }
    Ok(opened)
}

/// The first range at or after `at`, or `None` after the last one.
fn range(task: u32, at: u64) -> Result<Option<Range>> {
    let (mut at, mut size, mut depth) = (at, 0, 0);
    let mut info = vm_region_submap_info_64::default();
    let mut count = vm_region_submap_info_64::count();
    // SAFETY: writable places of the sizes given; the task right is held by the caller.
    let code = unsafe {
        mach_vm_region_recurse(
            task,
            &mut at,
            &mut size,
            &mut depth,
            (&raw mut info).cast(),
            &mut count,
        )
    };
    if code == mach2::kern_return::KERN_INVALID_ADDRESS {
        return Ok(None);
    }
    kernel(code, "mach_vm_region_recurse", "list a program's ranges")?;
    Ok(Some(Range {
        at,
        size,
        offset: info.offset,
        rights: info.protection,
        most: info.max_protection,
        // A shared system region holds no mapping of a lent file.
        object: if info.is_submap != 0 {
            0
        } else {
            info.object_id_full
        },
    }))
}

/// The ranges between two addresses whose memory `wanted` names.
fn ranges(task: u32, wanted: impl Fn(u64) -> bool, from: u64, end: u64) -> Result<Vec<Range>> {
    let (mut at, mut found) = (from, Vec::new());
    while let Some(next) = range(task, at)?.filter(|r| r.at < end) {
        if wanted(next.object) {
            found.push(next);
        }
        at = next.at + next.size;
    }
    Ok(found)
}

/// Umbra's own shared mapping of a file, and the kernel's number for its memory. The
/// number stays the file's while the mapping lives. It loads nothing, so an empty file
/// has one too.
fn object(file: &File) -> Result<(Own, u64)> {
    let own = Own::new(file, 1, libc::PROT_READ, libc::MAP_SHARED, 0)
        .map_err(|e| error("mmap: identify file", e))?;
    // SAFETY: the call returns this process's own task right.
    let found = range(unsafe { mach_task_self() }, own.0 as u64)?
        .filter(|r| r.at == own.0 as u64 && r.object != 0)
        .ok_or_else(|| unsupported("mmap: the kernel names no memory for the file"))?;
    Ok((own, found.object))
}

/// Give the program a send right for the file, and return the right's name there.
pub(super) fn lend(task: &Task, file: &MappedFile) -> Result<u64> {
    unsafe extern "C" {
        fn fileport_makeport(fd: i32, port: *mut u32) -> i32;
    }
    let file = open(file)?;
    let mut port = 0;
    // SAFETY: a live descriptor and a writable place for the port's name.
    if unsafe { fileport_makeport(file.as_raw_fd(), &mut port) } != 0 {
        let reason = std::io::Error::last_os_error();
        return Err(error("mmap", format!("fileport_makeport: {reason}")));
    }
    // A name is a slot of the program's table, and a generation in the low 8 bits. The
    // search goes up slot by slot and ends at the first free one, or where the kernel
    // allows no more slots.
    use mach2::kern_return::{KERN_FAILURE, KERN_NAME_EXISTS};
    let mut name = 0x7a03;
    // SAFETY: this process owns the right it copies, and drops its own copy once.
    let code = unsafe {
        let copy = mach2::message::MACH_MSG_TYPE_COPY_SEND;
        let mut code = mach2::mach_port::mach_port_insert_right(task.0, name, port, copy);
        // The slot is in use, under this generation or under another one.
        while matches!(code, KERN_NAME_EXISTS | KERN_FAILURE) {
            name += 0x100;
            code = mach2::mach_port::mach_port_insert_right(task.0, name, port, copy);
        }
        mach2::mach_port::mach_port_deallocate(mach_task_self(), port);
        code
    };
    kernel(code, "mach_port_insert_right", "lend the file")?;
    Ok(u64::from(name))
}

/// The parts of the files that the range shows.
pub(super) fn shown(task: &Task, files: &[BytePath], at: u64, length: u64) -> Result<Vec<u64>> {
    let end = at.saturating_add(length);
    let mut found = Vec::new();
    for (position, path) in files.iter().enumerate() {
        let view = open(&MappedFile {
            path: path.clone(),
            object: None,
            read: true,
            write: false,
        })?;
        let (_own, object) = object(&view)?;
        for r in ranges(task.0, |o| o == object, at, end)? {
            let (from, until) = (r.at.max(at), end.min(r.at + r.size));
            let start = r.offset + (from - r.at);
            found.extend([position as u64, start, start + (until - from)]);
        }
    }
    Ok(found)
}

/// A length, offset or fixed address that `mmap` answers with `EINVAL`, whatever the file,
/// the protection and the other flags are.
fn invalid([to, length, _, flags, offset]: [u64; 5]) -> bool {
    // SAFETY: sysconf takes a scalar selector, no pointers.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    let fixed = flags as i32 & libc::MAP_FIXED != 0;
    length == 0 || offset % page != 0 || (fixed && to % page != 0)
}

/// `MAP_TRANSLATED_ALLOW_EXECUTE` and `MAP_TPRO`.
const TRANSLATED: i32 = 0x2_0000;
const TPRO: i32 = 0x8_0000;

/// The errno the kernel gives an executable form with these `flags`, when the same form with
/// read rights, and without the two flags above, gives `errno`. `None`: it depends on the
/// program's right to run code.
///
/// Compared with the kernel for every set of three flags, each with none, one and both of the
/// two flags above, every protection and read, write and read-write descriptors.
fn code_errno(errno: i32, flags: i32) -> Option<i32> {
    // MAP_RESILIENT_CODESIGN, which no executable form may have, and MAP_RESILIENT_MEDIA.
    let (codesign, media) = (flags & 0x2000 != 0, flags & 0x4000 != 0);
    match errno {
        libc::EINVAL => Some(errno),
        _ if flags & TPRO != 0 => (codesign || media).then_some(libc::EINVAL),
        libc::EACCES if !codesign => Some(errno),
        _ => None,
    }
}

/// The errno `mmap` gives the program for these arguments, or 0. Nothing stays mapped.
/// Without a file, only what is not valid for any file.
pub(super) fn check(task: &Task, file: Option<&MappedFile>, form: [u64; 5]) -> Result<u64> {
    if invalid(form) {
        return Ok(libc::EINVAL as u64);
    }
    let Some(file) = file else {
        return Ok(0);
    };
    let [to, length, rights, flags, offset] = form;
    let (rights, flags) = (rights as i32, flags as i32);
    let file = open(file)?;
    let plain = flags & !libc::MAP_FIXED;
    if let Err(e) = Own::new(&file, length as usize, rights, plain, offset as i64) {
        return Ok(e.raw_os_error().unwrap_or(0) as u64);
    }
    if flags & libc::MAP_FIXED != 0 {
        use mach2::vm::{mach_vm_allocate, mach_vm_deallocate};
        let mut at = to;
        // Is the address one a program can have? This never replaces a range that is there.
        // SAFETY: scalars, and a task right the caller holds. Only a new range is removed.
        let code = unsafe { mach_vm_allocate(task.0, &mut at, length, VM_FLAGS_FIXED) };
        if code == mach2::kern_return::KERN_INVALID_ADDRESS {
            return Ok(libc::ENOMEM as u64);
        }
        if code == 0 {
            // SAFETY: as above.
            let code = unsafe { mach_vm_deallocate(task.0, at, length) };
            kernel(code, "mach_vm_deallocate", "end the check of an address")?;
        }
    }
    Ok(0)
}

/// `mmap` for a program that has no number for a descriptor: the same call here, then
/// the range is shared into it. Answers an errno, or 0 and the address.
pub(super) fn place(task: &Task, file: &MappedFile, form: [u64; 5]) -> Result<Vec<u64>> {
    let [mut to, length, rights, flags, offset] = form;
    let (rights, flags) = (rights as i32, flags as i32);
    let (fixed, shared) = (flags & libc::MAP_FIXED != 0, flags & libc::MAP_SHARED != 0);
    let refused = || {
        unsupported(format!(
            "mmap of routed file with protection {rights:#x} and flags {flags:#x}: an executable \
             mapping with every descriptor below the hard limit in use. Umbra maps the file for \
             the program then, and its own right to run code can differ"
        ))
    };
    if invalid(form) {
        return Ok(vec![libc::EINVAL as u64]);
    }
    let code = rights & libc::PROT_EXEC != 0;
    // An anonymous form never comes here. Its errno would depend on Umbra's descriptor number.
    if code && flags & libc::MAP_ANON != 0 {
        return Err(refused());
    }
    // For an executable form, ask for the same one with read rights, and without the two flags
    // for code of other kinds. That call cannot fail for a right to run code.
    let (asked, plain) = if code {
        let rights = (rights & !libc::PROT_EXEC) | libc::PROT_READ;
        (rights, flags & !(libc::MAP_FIXED | TRANSLATED | TPRO))
    } else {
        (rights, flags & !libc::MAP_FIXED)
    };
    let file = open(file)?;
    let own = Own::new(&file, length as usize, asked, plain, offset as i64);
    if code {
        let errno = own.err().and_then(|e| e.raw_os_error()).unwrap_or(0);
        return code_errno(errno, flags)
            .map(|errno| vec![errno as u64])
            .ok_or_else(refused);
    }
    let own = match own {
        Ok(own) => own,
        Err(e) => return Ok(vec![e.raw_os_error().unwrap_or(0) as u64]),
    };
    let inherit = if shared {
        VM_INHERIT_SHARE
    } else {
        VM_INHERIT_COPY
    };
    let result = if fixed {
        share(
            task.0,
            &mut to,
            length,
            VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE,
            &own,
            inherit,
        )
    } else if to != 0 && share(task.0, &mut to, length, VM_FLAGS_FIXED, &own, inherit) == 0 {
        0
    } else {
        share(task.0, &mut to, length, VM_FLAGS_ANYWHERE, &own, inherit)
    };
    // The errno `mmap` gives for the same answer of the kernel's map.
    use mach2::kern_return::{KERN_INVALID_ADDRESS, KERN_NO_SPACE, KERN_PROTECTION_FAILURE};
    match result {
        0 => Ok(vec![0, to]),
        KERN_INVALID_ADDRESS | KERN_NO_SPACE => Ok(vec![libc::ENOMEM as u64]),
        KERN_PROTECTION_FAILURE => Ok(vec![libc::EACCES as u64]),
        code => kernel(code, "mach_vm_remap", "place the mapping").map(|()| vec![]),
    }
}

/// Share a range of this process into a program, with the same pages behind it.
fn share(task: u32, to: &mut u64, size: u64, flags: i32, own: &Own, inherit: u32) -> i32 {
    let (mut rights, mut most) = (0, 0);
    // SAFETY: `own` is mapped for at least `size` bytes; the caller holds the task right.
    unsafe {
        mach_vm_remap(
            task,
            to,
            size,
            0,
            flags,
            mach_task_self(),
            own.0 as u64,
            0,
            &mut rights,
            &mut most,
            inherit,
        )
    }
}

/// Every program of a run, held still. The holds end with this value on every path, and
/// the kernel ends them if this process ends.
struct Held(Vec<u32>);
impl Held {
    fn take(&mut self, task: u32) -> Result<()> {
        let mut token = 0;
        // SAFETY: a task right the backend owns, and a writable token.
        let code = unsafe { mach2::task::task_suspend2(task, &mut token) };
        if code != 0 && gone(task)? {
            // The process ended. Its mappings ended with it.
            return Ok(());
        }
        kernel(code, "task_suspend2", "hold a program for a move")?;
        self.0.push(token);
        Ok(())
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        for &token in &self.0 {
            // SAFETY: a hold this value took, ended once.
            unsafe { mach2::task::task_resume2(token) };
        }
    }
}

/// Replace the listed ranges by the view. First all of them lose every right, the right to
/// ask for access again included; then each one shows the view with its old rights. So
/// wherever this stops, no two ranges show different files.
fn replace(
    list: &[(u32, Range)],
    view: &File,
    step: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<()> {
    let mut sources = Vec::new();
    for (_, r) in list {
        sources.push(
            Own::new(
                view,
                r.size as usize,
                libc::PROT_READ,
                libc::MAP_SHARED,
                r.offset as i64,
            )
            .map_err(|e| error("mmap: map the view", e))?,
        );
    }
    let protect = |task, r: &Range, most: bool, rights| {
        // SAFETY: scalars only, on a task the caller holds.
        let code = unsafe { mach_vm_protect(task, r.at, r.size, boolean_t::from(most), rights) };
        let changed = kernel(
            code,
            "mach_vm_protect",
            "change the rights of a moved range",
        );
        unless_ended(task, changed)
    };
    step("before the block")?;
    for (task, r) in list {
        protect(*task, r, true, 0)?;
    }
    step("after the block")?;
    for (k, ((task, r), own)) in list.iter().zip(&sources).enumerate() {
        let mut to = r.at;
        let flags = VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE;
        let code = share(*task, &mut to, r.size, flags, own, VM_INHERIT_SHARE);
        let replaced = kernel(code, "mach_vm_remap", "replace a range by the view");
        unless_ended(*task, replaced)?;
        protect(*task, r, true, r.most)?;
        protect(*task, r, false, r.rights)?;
        step(&format!("after {} of {} ranges", k + 1, list.len()))?;
    }
    Ok(())
}

/// A child that stood at its gate during a move, or a program that was mapping the file
/// then, still shows the old file. Its ranges follow before it runs.
pub(super) fn follow(task: &Task, moved: &[Moved]) -> Result<()> {
    if moved.is_empty() {
        return Ok(());
    }
    let found = ranges(task.0, |o| moved.iter().any(|m| m.object == o), 0, u64::MAX)?;
    for Moved { object, view, .. } in moved {
        let old = found.iter().filter(|r| r.object == *object);
        let list: Vec<_> = old.map(|r| (task.0, *r)).collect();
        if !list.is_empty() {
            let view = File::open(view).map_err(|e| error("mmap: open the view", e))?;
            replace(&list, &view, &mut |_| Ok(()))?;
        }
    }
    Ok(())
}

fn size(file: &File) -> Result<u64> {
    Ok(file.metadata().map_err(|e| error("mmap stat", e))?.len())
}

/// Writing the view failed, which ends the run. A full volume is named with its numbers,
/// taken without the unfinished view.
fn no_room(view: &Path, need: u64, failure: std::io::Error) -> UmbraError {
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    let folder = view.parent().map(|p| cstr(p.as_os_str().as_bytes()));
    if failure.raw_os_error() == Some(libc::ENOSPC) {
        // The view may still be open, so removing it alone frees nothing.
        let _ = File::options()
            .write(true)
            .open(view)
            .and_then(|view| view.set_len(0));
        let _ = std::fs::remove_file(view);
        if let Some(Ok(folder)) = folder {
            // SAFETY: a terminated name and a writable record.
            if unsafe { libc::statfs(folder.as_ptr(), &mut stat) } == 0 {
                let free = stat.f_bavail * u64::from(stat.f_bsize);
                return unsupported(format!(
                    "mmap of routed file: no room for Umbra's local copy: {need} bytes needed, {free} free"
                ));
            }
        }
    }
    error("mmap: write the view", failure)
}

/// The slow part of a move, while every program runs: a copy of the file, and the file's
/// pages in memory, so that the comparison under the hold is short. Returns the copy, and the
/// size up to which the file passed the last check.
fn prepare(
    host: &File,
    view: &Path,
    step: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<(File, u64)> {
    unsafe extern "C" {
        fn fclonefileat(fd: i32, dir: i32, name: *const libc::c_char, flags: u32) -> i32;
    }
    let first = size(host)?;
    fits(first)?;
    let options = |new| {
        let mut options = File::options();
        options.read(true).write(true).create_new(new).mode(0o600);
        options
    };
    let name = cstr(view.as_os_str().as_bytes())?;
    // SAFETY: a live descriptor and a terminated name.
    let cloned = unsafe { fclonefileat(host.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } == 0;
    // A clone has the file's flags and mode, which can deny a write.
    // SAFETY: a terminated name.
    let ready = cloned
        && unsafe { libc::chflags(name.as_ptr(), 0) } == 0
        && std::fs::set_permissions(view, std::fs::Permissions::from_mode(0o600)).is_ok();
    // Another volume, or a file system without clones: the comparison writes the copy.
    if cloned && !ready {
        std::fs::remove_file(view).map_err(|e| error("mmap: write the view", e))?;
    }
    let copy = options(!ready)
        .open(view)
        .map_err(|e| no_room(view, first, e))?;
    let mut piece = vec![0; PIECE];
    let mut at = 0;
    loop {
        let read = host
            .read_at(&mut piece, at)
            .map_err(|e| error("mmap: read the host file", e))?;
        if read == 0 {
            break;
        }
        if !ready {
            copy.write_all_at(&piece[..read], at)
                .map_err(|e| no_room(view, first, e))?;
        }
        at += read as u64;
        // A file that grows meanwhile must not extend the work.
        fits(at)?;
    }
    step("before the last check")?;
    Ok((copy, checked(host, 0)?))
}

/// The size of the file now, if so much can be compared under a hold: it is at most the cap,
/// and its pages are in memory. Up to `before` that is known.
fn checked(host: &File, before: u64) -> Result<u64> {
    // The size of now, not of the start: the file can have grown. After a cut the missing
    // pages say nothing, and each new turn is for a smaller file.
    let mut len = size(host)?;
    loop {
        fits(len)?;
        if len <= before || in_memory(host, len as usize)? {
            return Ok(len);
        }
        let now = size(host)?;
        if now >= len {
            return Err(unsupported(format!(
                "first change of a mapped routed file of {len} bytes: its pages do not stay in \
                 memory, so Umbra cannot compare its copy in the time it may hold the programs. \
                 At most {MOVE_BYTES} bytes fit that time, and only from memory"
            )));
        }
        len = now;
    }
}

fn fits(size: u64) -> Result<()> {
    if size <= MOVE_BYTES {
        return Ok(());
    }
    Err(unsupported(format!(
        "first change of a mapped routed file of {size} bytes: Umbra holds every program while \
         it compares its copy, and at most {MOVE_BYTES} bytes fit that time"
    )))
}

fn in_memory(file: &File, len: usize) -> Result<bool> {
    let failed = |e| error("mmap: pages in memory", e);
    let own = Own::new(file, len, libc::PROT_READ, libc::MAP_SHARED, 0).map_err(failed)?;
    // SAFETY: sysconf takes a scalar selector, no pointers.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let mut pages: Vec<libc::c_char> = vec![0; len.div_ceil(page)];
    // SAFETY: the range is mapped, and there is one byte for each of its pages.
    if unsafe { libc::mincore(own.0, len, pages.as_mut_ptr()) } != 0 {
        return Err(failed(std::io::Error::last_os_error()));
    }
    Ok(pages
        .iter()
        .all(|p| i32::from(*p) & libc::MINCORE_INCORE != 0))
}

/// Make the view equal to the file as it is now. The private mapping is that moment: later
/// changes by other programs do not reach it. The programs are held, so what the file grew
/// by since it was `known` to fit is checked before it is read.
fn correct(host: &File, view: &File, path: &Path, known: u64) -> Result<()> {
    let len = checked(host, known)?;
    let failed = |e| error("mmap: compare the view", e);
    let now = if len == 0 {
        None
    } else {
        let flags = libc::MAP_PRIVATE;
        Some(Own::new(host, len as usize, libc::PROT_READ, flags, 0).map_err(failed)?)
    };
    if size(host)? != len {
        return Err(unsupported(
            "first change of a mapped routed file: another program changed its size at that moment",
        ));
    }
    view.set_len(len).map_err(|e| no_room(path, len, e))?;
    let Some(now) = now else {
        return Ok(());
    };
    // SAFETY: `len` bytes are mapped and nobody writes to this private range. The file had
    // this size when it was mapped, and the private range keeps those pages.
    let now = unsafe { std::slice::from_raw_parts(now.0.cast::<u8>(), now.1) };
    let mut copy = vec![0; PIECE];
    for (k, piece) in now.chunks(PIECE).enumerate() {
        let (at, copy) = ((k * PIECE) as u64, &mut copy[..piece.len()]);
        view.read_exact_at(copy, at).map_err(failed)?;
        if copy != piece {
            view.write_all_at(piece, at)
                .map_err(|e| no_room(path, len, e))?;
        }
    }
    Ok(())
}

/// The first change of a file that programs map. `step` is asked between the parts; an
/// error there, as from any part, ends the run.
fn move_with(
    tasks: &[Arc<Task>],
    file: &MappedFile,
    path: &BytePath,
    step: &mut dyn FnMut(&str) -> Result<()>,
) -> Result<Moved> {
    let host = open(file)?;
    let (own, object) = object(&host)?;
    let path = Path::new(OsStr::from_bytes(path.as_bytes()));
    let (view, known) = prepare(&host, path, step)?;
    step("before the hold")?;
    let known = checked(&host, known)?;
    let mut held = Held(Vec::new());
    for task in tasks {
        held.take(task.0)?;
    }
    step("under the hold")?;
    correct(&host, &view, path, known)?;
    step("after the copy")?;
    let mut list = Vec::new();
    for task in tasks {
        if !gone(task.0)? {
            let found = ranges(task.0, |o| o == object, 0, u64::MAX).map(|found| {
                list.extend(found.into_iter().map(|r| (task.0, r)));
            });
            unless_ended(task.0, found)?;
        }
    }
    replace(&list, &view, step)?;
    drop(held);
    Ok(Moved {
        object,
        _host: own,
        view: path.to_owned(),
    })
}

/// Move every shared mapping of `file` to the new view at `path`.
pub(super) fn move_to(tasks: &[Arc<Task>], file: &MappedFile, path: &BytePath) -> Result<Moved> {
    let mut start = None;
    move_with(tasks, file, path, &mut |at| {
        // The copy before the hold keeps nobody waiting but the caller.
        let start = *start.get_or_insert_with(Instant::now);
        if start.elapsed() > MOVE_TIME {
            return Err(unsupported(format!(
                "first change of a mapped routed file: not finished in {} seconds, stopped {at}",
                MOVE_TIME.as_secs()
            )));
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::ManuallyDrop;

    const PAGE: u64 = 0x4000;

    struct Files {
        _dir: tempfile::TempDir,
        host: PathBuf,
        view: PathBuf,
    }
    fn files(bytes: &[u8]) -> Files {
        let dir = tempfile::tempdir().unwrap();
        let (host, view) = (dir.path().join("host"), dir.path().join("view"));
        std::fs::write(&host, bytes).unwrap();
        Files {
            _dir: dir,
            host,
            view,
        }
    }
    fn mapped(path: &Path, write: bool) -> MappedFile {
        MappedFile {
            path: BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap(),
            object: None,
            read: true,
            write,
        }
    }
    /// This process as the program. Its own right is never given back.
    fn own_task() -> ManuallyDrop<Task> {
        // SAFETY: the call returns this process's own task right.
        ManuallyDrop::new(Task(unsafe { mach_task_self() }, None, None))
    }
    fn share_of(file: &File, pages: u64, offset: u64) -> Own {
        let (len, offset) = ((pages * PAGE) as usize, (offset * PAGE) as i64);
        Own::new(file, len, libc::PROT_READ, libc::MAP_SHARED, offset).unwrap()
    }
    /// The first byte of a range, or `None` if it cannot be read. It asks for the right to
    /// read first, as a program can.
    fn byte(own: &Own) -> Option<u8> {
        // SAFETY: a range this test mapped. A refused request changes nothing.
        unsafe {
            if libc::mprotect(own.0, own.1, libc::PROT_READ) != 0 {
                return None;
            }
            Some(own.0.cast::<u8>().read_volatile())
        }
    }

    /// Wherever the move of several ranges stops, no two of them show different files,
    /// though every program then asks for its access again.
    #[test]
    fn mapped_block_then_replace() {
        let task = own_task();
        let mut steps = 1;
        let mut stop = 0;
        while stop < steps {
            let files = files(&vec![b'h'; 3 * PAGE as usize]);
            std::fs::write(&files.view, vec![b'v'; 3 * PAGE as usize]).unwrap();
            let host = File::open(&files.host).unwrap();
            let view = File::open(&files.view).unwrap();
            let programs = [
                share_of(&host, 3, 0),
                share_of(&host, 2, 1),
                share_of(&host, 1, 2),
            ];
            let (_own, object) = object(&host).unwrap();
            let list: Vec<_> = ranges(task.0, |o| o == object, 0, u64::MAX)
                .unwrap()
                .into_iter()
                .filter(|r| programs.iter().any(|p| p.0 as u64 == r.at))
                .map(|r| (task.0, r))
                .collect();
            assert_eq!(list.len(), 3);
            let mut at = 0;
            let result = replace(&list, &view, &mut |step| {
                at += 1;
                if at == stop + 1 {
                    return Err(unsupported(step));
                }
                Ok(())
            });
            if stop == 0 {
                // Before the block, two steps and one after each range.
                steps = 1 + 2 + 3;
            }
            assert_eq!(result.is_ok(), stop + 1 == steps);
            let shown: Vec<_> = programs.iter().filter_map(byte).collect();
            assert!(
                shown.windows(2).all(|two| two[0] == two[1]),
                "{stop}: {shown:?}"
            );
            let expected: &[u8] = match stop {
                0 => b"hhh",
                1 => b"",
                n => &b"vvv"[..(n - 1).min(3)],
            };
            assert_eq!(shown, expected, "after step {stop}");
            stop += 1;
        }
        eprintln!("routed: mapped_block_then_replace verified");
    }

    /// One port right in a message, as `mach/message.h` lays it out.
    #[repr(C)]
    struct RightMessage {
        head: mach2::message::mach_msg_header_t,
        rights: u32,
        right: mach2::message::mach_msg_port_descriptor_t,
        trailer: [u32; 16],
    }
    /// Send `right` to `to`, or receive one from there. A child's own task right comes this
    /// way: an ordinary program may not ask for it by process number.
    fn message(to: u32, right: Option<u32>) -> Result<u32> {
        use mach2::message::*;
        // SAFETY: plain data; zero is valid for every field.
        let mut m: RightMessage = unsafe { std::mem::zeroed() };
        let size = std::mem::offset_of!(RightMessage, trailer) as u32;
        let (option, send, receive, from) = match right {
            Some(right) => {
                m.head.msgh_bits = MACH_MSGH_BITS_COMPLEX | MACH_MSG_TYPE_COPY_SEND;
                m.head.msgh_size = size;
                m.head.msgh_remote_port = to;
                m.rights = 1;
                m.right = mach_msg_port_descriptor_t::new(right, MACH_MSG_TYPE_COPY_SEND);
                (MACH_SEND_MSG, size, 0, 0)
            }
            // The sender said that the message is there, so nothing waits.
            None => (
                MACH_RCV_MSG | MACH_RCV_TIMEOUT,
                0,
                size_of_val(&m) as u32,
                to,
            ),
        };
        // SAFETY: a live message of the sizes given.
        mach(
            unsafe { mach_msg(&mut m.head, option, send, receive, from, 0, 0) },
            "message with a right",
        )?;
        Ok(m.right.name)
    }

    /// A program that maps the file and answers each byte with the first byte it sees.
    struct Program {
        pid: i32,
        task: Arc<Task>,
        ask: File,
        answer: File,
    }
    impl Program {
        fn start(host: &File) -> Self {
            use mach2::task::{task_get_special_port, task_set_special_port};
            use std::os::fd::FromRawFd;
            let (mut ask, mut answer) = ([0; 2], [0; 2]);
            let (mut port, mut old) = (0, 0);
            // A child inherits this port, and no other: only the fork sees the change.
            let only = mach2::task_special_ports::TASK_BOOTSTRAP_PORT;
            // SAFETY: this process's own right, with a send right for the child.
            unsafe {
                let me = mach_task_self();
                let (receive, make) = (
                    mach2::port::MACH_PORT_RIGHT_RECEIVE,
                    mach2::message::MACH_MSG_TYPE_MAKE_SEND,
                );
                assert_eq!(
                    mach2::mach_port::mach_port_allocate(me, receive, &mut port),
                    0
                );
                assert_eq!(
                    mach2::mach_port::mach_port_insert_right(me, port, port, make),
                    0
                );
            }
            // SAFETY: two writable pairs. The child makes system calls only.
            let pid = unsafe {
                assert_eq!(libc::pipe(ask.as_mut_ptr()), 0);
                assert_eq!(libc::pipe(answer.as_mut_ptr()), 0);
                let me = mach_task_self();
                assert_eq!(task_get_special_port(me, only, &mut old), 0);
                assert_eq!(task_set_special_port(me, only, port), 0);
                let pid = libc::fork();
                if pid == 0 {
                    let (me, mut to) = (mach_task_self(), 0);
                    if task_get_special_port(me, only, &mut to) != 0
                        || message(to, Some(me)).is_err()
                    {
                        libc::_exit(1);
                    }
                    let sent = 0u8;
                    libc::write(answer[1], (&raw const sent).cast(), 1);
                    let (len, flags) = (PAGE as usize, libc::MAP_SHARED);
                    let nowhere = std::ptr::null_mut();
                    let at = libc::mmap(nowhere, len, libc::PROT_READ, flags, host.as_raw_fd(), 0);
                    libc::close(ask[1]);
                    let mut byte = 0u8;
                    while at != libc::MAP_FAILED
                        && libc::read(ask[0], (&raw mut byte).cast(), 1) == 1
                    {
                        byte = at.cast::<u8>().read_volatile();
                        libc::write(answer[1], (&raw const byte).cast(), 1);
                    }
                    libc::_exit(0);
                }
                assert_eq!(task_set_special_port(me, only, old), 0);
                libc::close(ask[0]);
                libc::close(answer[1]);
                pid
            };
            assert!(pid > 0);
            // SAFETY: the two ends this process keeps, each owned once.
            let (ask, answer) =
                unsafe { (File::from_raw_fd(ask[1]), File::from_raw_fd(answer[0])) };
            // A byte, or the end of the pipe if the child could not send its right.
            std::io::Read::read_exact(&mut &answer, &mut [0]).expect("the child's right");
            let task = Arc::new(Task(message(port, None).unwrap(), None, None));
            let program = Self {
                pid,
                task,
                ask,
                answer,
            };
            assert_eq!(program.sees(), b'h', "it has mapped the file");
            program
        }
        fn sees(&self) -> u8 {
            use std::io::{Read, Write};
            let mut byte = [0];
            (&self.ask).write_all(b"?").unwrap();
            (&self.answer).read_exact(&mut byte).unwrap();
            byte[0]
        }
        fn end(&self) {
            let mut status = 0;
            // SAFETY: this test's own child, collected once.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                assert_eq!(libc::waitpid(self.pid, &mut status, 0), self.pid);
            }
        }
    }

    /// Every answer the kernel gives for a program that has ended. The last one comes for a
    /// moment while its port goes: the reply is lost with the port.
    #[test]
    fn mapped_ended_program_answers() {
        assert_eq!(park::hold_answer(0, 2).unwrap(), Some(2));
        for code in [0x1000_0003, 4, 37] {
            assert_eq!(park::hold_answer(code, 0).unwrap(), None, "{code}");
        }
        // A parked wait does not take this answer for an end. A move does.
        assert!(park::hold_answer(-308, 0).is_err());
        assert!(gone_answer((-308, 0)).unwrap() && gone_answer((37, 0)).unwrap());
        assert!(!gone_answer((0, 2)).unwrap() && gone_answer((5, 0)).is_err());
        assert!(park::hold_answer(5, 0).is_err());
    }

    /// A program can end while the move holds it. Its mappings end with it, and the others
    /// are moved.
    ///
    /// The test runs in a process of its own. `Program::start` changes the bootstrap port of
    /// its process for a moment. A command that another test starts then would get that port.
    /// Signing commands of other tests timed out when they ran beside this one.
    #[test]
    fn mapped_move_program_ends() {
        const ALONE: &str = "UMBRA_TEST_MAPPED_MOVE_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let name = "native::mapping::tests::mapped_move_program_ends";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name, "--exact", "--nocapture", "--test-threads=1"])
                .env(ALONE, "1")
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            let errors = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success() && text.contains("test result: ok. 1 passed"),
                "{text}{errors}"
            );
            return;
        }
        let steps = [
            "before the hold",
            "under the hold",
            "after the copy",
            "before the block",
            "after the block",
            "after 1 of 2 ranges",
        ];
        let mut failed = Vec::new();
        for at in steps {
            let files = files(&vec![b'h'; PAGE as usize]);
            let host = File::open(&files.host).unwrap();
            let (stays, ends) = (Program::start(&host), Program::start(&host));
            let tasks = [stays.task.clone(), ends.task.clone()];
            let view = mapped(&files.view, true).path;
            let mut ended = false;
            let moved = move_with(&tasks, &mapped(&files.host, false), &view, &mut |step| {
                if step == at {
                    ends.end();
                    ended = true;
                }
                Ok(())
            });
            assert!(ended, "{at}: no such step");
            match moved {
                Ok(moved) => {
                    let view = File::options().write(true).open(&moved.view).unwrap();
                    view.write_all_at(b"v", 0).unwrap();
                    assert_eq!(stays.sees(), b'v', "{at}: the other program");
                }
                Err(e) => failed.push(format!("{at}: {e}")),
            }
            stays.end();
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    /// A file that grew while it was copied is checked at its new size before any program is
    /// held: its pages, and the most that is moved. The refusal names that bound.
    #[test]
    fn mapped_growth_before_the_hold() {
        let pages = "its pages do not stay in memory";
        for (bytes, now, reason) in [
            (&b""[..], 64 << 20, pages),
            (b"host", 64 << 20, pages),
            (b"host", MOVE_BYTES + 1, "at most 4294967296 bytes"),
        ] {
            let files = files(bytes);
            let view = mapped(&files.view, true).path;
            let mut steps = Vec::new();
            let result = move_with(&[], &mapped(&files.host, false), &view, &mut |step| {
                if step == "before the last check" {
                    let host = File::options().write(true).open(&files.host).unwrap();
                    host.set_len(now).unwrap();
                }
                steps.push(step.to_owned());
                Ok(())
            });
            assert_eq!(steps, ["before the last check"], "{now}: nobody is held");
            let refusal = result.err().expect("a refusal").context;
            assert!(refusal.contains(reason), "{refusal}");
            assert!(refusal.contains("4294967296 bytes"), "{refusal}");
        }
    }

    /// The same after the last check. What was not checked then is checked before the hold, and
    /// again under it. Growth whose pages are in memory is moved.
    #[test]
    fn mapped_growth_after_the_check() {
        let (cold, most) = ("its pages do not stay in memory", MOVE_BYTES + 1);
        let mut wrong = Vec::new();
        for (at, now, reason) in [
            ("before the hold", 64 << 20, cold),
            ("before the hold", most, "at most 4294967296 bytes"),
            ("under the hold", 64 << 20, cold),
            ("under the hold", most, "at most 4294967296 bytes"),
            ("before the hold", 0, ""),
            ("under the hold", 0, ""),
        ] {
            let files = files(b"host");
            let view = mapped(&files.view, true).path;
            let mut last = String::new();
            let result = move_with(&[], &mapped(&files.host, false), &view, &mut |step| {
                last = step.to_owned();
                if step == at {
                    let host = File::options().write(true).open(&files.host).unwrap();
                    if now > 0 {
                        host.set_len(now).unwrap();
                    } else {
                        host.write_all_at(&[b'w'; 0x8000], 0).unwrap();
                    }
                }
                Ok(())
            });
            let found = match result {
                Ok(_) if reason.is_empty() => {
                    (std::fs::read(&files.view).unwrap() == [b'w'; 0x8000]).then_some(())
                }
                Ok(_) => None,
                Err(e) => {
                    (!reason.is_empty() && e.context.contains(reason) && last == at).then_some(())
                }
            };
            if found.is_none() {
                wrong.push(format!("{now} bytes {at}: last step {last}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// A step that comes too late ends the move at that step, and the host file stays.
    #[test]
    fn mapped_move_late() {
        let steps = [
            "before the last check",
            "before the hold",
            "under the hold",
            "after the copy",
            "before the block",
            "after the block",
        ];
        for late in steps {
            let files = files(b"host");
            let view = mapped(&files.view, true).path;
            let result = move_with(&[], &mapped(&files.host, false), &view, &mut |step| {
                if step == late {
                    return Err(unsupported(step));
                }
                Ok(())
            });
            let Err(refusal) = result else {
                panic!("{late} did not stop the move")
            };
            assert_eq!(refusal.context, late);
            assert_eq!(std::fs::read(&files.host).unwrap(), b"host");
        }
    }

    /// The view is the file at one moment, whatever the copy before it caught, and it can
    /// be written though the host file cannot.
    #[test]
    fn mapped_view_is_corrected() {
        for now in [&b""[..], b"X", b"another and longer"] {
            let files = files(b"first bytes");
            let read_only = std::fs::Permissions::from_mode(0o444);
            std::fs::set_permissions(&files.host, read_only).unwrap();
            let host = File::open(&files.host).unwrap();
            let (view, known) = prepare(&host, &files.view, &mut |_| Ok(())).unwrap();
            let writable = std::fs::Permissions::from_mode(0o644);
            std::fs::set_permissions(&files.host, writable).unwrap();
            std::fs::write(&files.host, now).unwrap();
            correct(&host, &view, &files.view, known).unwrap();
            assert_eq!(std::fs::read(&files.view).unwrap(), now);
            view.write_all_at(b"!", 0).unwrap();
            assert_eq!(std::fs::read(&files.host).unwrap(), now);
        }
    }

    #[test]
    fn mapped_size_limit() {
        fits(MOVE_BYTES).unwrap();
        let refusal = fits(MOVE_BYTES + 1).unwrap_err();
        assert!(refusal.context.contains("at most 4294967296 bytes"));
    }

    /// The answer for a call that Umbra cannot serve: the kernel's, the address included,
    /// and no range of the program changes.
    #[test]
    fn mapped_check_forms() {
        let task = own_task();
        let files = files(&[b'p'; 0x8000]);
        let file = mapped(&files.host, false);
        let there = share_of(&File::open(&files.host).unwrap(), 1, 0);
        let (shared, fixed) = (1, 0x10);
        for (form, errno) in [
            ([0, PAGE, 1, shared, 0], 0),
            ([0, 0, 1, shared, 0], 22),
            ([0, PAGE, 3, shared, 0], 13),
            ([0, PAGE, 1, shared | fixed, 0], 12),
            ([there.0 as u64, PAGE, 1, shared | fixed, 0], 0),
        ] {
            assert_eq!(check(&task, Some(&file), form).unwrap(), errno, "{form:?}");
        }
        for (length, offset, errno) in [(0, 0, 22), (PAGE, 1, 22), (PAGE, 0, 0)] {
            let form = [0, length, 1, 2, offset];
            assert_eq!(check(&task, None, form).unwrap(), errno, "{form:?}");
        }
        assert_eq!(byte(&there), Some(b'p'));
    }

    /// The file behind the name changed since the program opened it.
    #[test]
    fn mapped_identity() {
        let files = files(b"host");
        let meta = std::fs::metadata(&files.host).unwrap();
        let identity = (u128::from(meta.dev()) << 64) | u128::from(meta.ino());
        let mut file = mapped(&files.host, false);
        file.object = Some(ObjectId(uuid::Uuid::from_u128(identity)));
        let _first = open(&file).unwrap();
        std::fs::remove_file(&files.host).unwrap();
        std::fs::write(&files.host, b"host").unwrap();
        let refusal = open(&file).unwrap_err();
        assert!(refusal.context.contains("its name shows another file"));
    }

    /// The parts of a file that a range of the program shows.
    #[test]
    fn mapped_shown_parts() {
        let task = own_task();
        let (one, two) = (files(&[b'1'; 0x10000]), files(&[b'2'; 0x10000]));
        let own = share_of(&File::open(&two.host).unwrap(), 3, 1);
        let names = [mapped(&one.host, false).path, mapped(&two.host, false).path];
        let at = own.0 as u64;
        let found = shown(&task, &names, at + PAGE, PAGE).unwrap();
        assert_eq!(found, [1, 2 * PAGE, 3 * PAGE]);
        assert!(shown(&task, &names[..1], at, 3 * PAGE).unwrap().is_empty());
    }

    /// With no number free, invalid calls get the kernel's errno, and only a valid
    /// executable one is refused.
    #[test]
    fn mapped_place_forms() {
        let task = own_task();
        let files = files(&[b'p'; 0x8000]);
        let file = mapped(&files.host, false);
        let answer = |form| place(&task, &file, form);
        let (read, private, shared) = (1, 2, 1);
        for (form, errno) in [
            ([0, 0, read, private, 0], 22),
            ([0, PAGE, read, private, 1], 22),
            ([1, PAGE, read, private | 0x10, 0], 22),
            ([0, PAGE, 3, shared, 0], 13),
            ([0, 0, 5, private, 0], 22),
            ([0, 0, 5, shared, 0], 22),
            ([0, PAGE, 5, shared | 0x20000, 1], 22),
            ([1, PAGE, 5, private | 0x80010, 0], 22),
            ([0, PAGE, 6, shared, 0], 13),
            // A flag that is not valid, and a right that the descriptor does not have, each
            // with a flag that changes what code may run.
            ([0, PAGE, 5, private | 0x80004, 0], 22),
            ([0, PAGE, 5, private | 0x20004, 0], 22),
            ([0, PAGE, 6, shared | 0x80004, 0], 22),
            ([0, PAGE, 6, shared | 0x20004, 0], 22),
            ([0, PAGE, 6, shared | 0x20000, 0], 13),
            ([0, PAGE, 5, private | 0x82000, 0], 22),
            ([0, PAGE, 5, private | 0x84000, 0], 22),
        ] {
            let found = answer(form).unwrap_or_else(|e| panic!("{form:x?}: {e}"));
            assert_eq!(found, [errno], "{form:x?}");
        }
        for (rights, flags) in [
            (5, private),
            (5, private | 0x1000),
            // The kernel answers these with errno 1, or with one that Umbra cannot learn.
            (5, private | 0x80000),
            (5, private | 0x20000),
            (6, shared | 0x80000),
            (6, shared | 0x2000),
            (5, shared),
        ] {
            let refusal = answer([0, PAGE, rights, flags, 0]).unwrap_err();
            assert!(refusal.context.contains("hard limit"));
            let asked = format!("protection {rights:#x} and flags {flags:#x}");
            assert!(refusal.context.contains(&asked), "{refusal}");
        }
        for flags in [private, shared] {
            let placed = answer([0, PAGE, read, flags, PAGE]).unwrap();
            let own = Own(placed[1] as *mut libc::c_void, PAGE as usize);
            assert_eq!((placed[0], byte(&own)), (0, Some(b'p')));
        }
    }
}
