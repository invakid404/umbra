// Routed readlink fixture: both path and descriptor-relative forms must return
// the created symlink's exact target and length. A regular file answers EINVAL.
// Each case continues to completion and preserves the original target bytes.
// Direct C declarations keep readlink and readlinkat symmetric without a libc
// dependency: this fixture is built with bare rustc, outside the workspace.
// The live sentinel precedes tree creation; done follows the target comparison
// and read-back. The fixture writes no stdio; its exit status names the stage:
// 160 arguments, 161 setup/sentinel, 162 ENOTSUP, 163 other read error,
// 164 returned target mismatch, 165 original target changed or lost.
// Build: rustc --edition 2021 -O <source> -o <binary>.


use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

extern "C" {
    fn open(path: *const u8, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn symlink(target: *const u8, link: *const u8) -> i32;
    fn readlink(path: *const u8, buffer: *mut u8, size: usize) -> isize;
    fn readlinkat(dirfd: i32, path: *const u8, buffer: *mut u8, size: usize) -> isize;
    fn __error() -> *mut i32;
}

/// `errno`, read through libc's own accessor rather than a global.
fn errno() -> i32 {
    unsafe { *__error() }
}

// Flag values measured on this host (`<fcntl.h>`, Darwin arm64) rather than
// recalled. `O_SEARCH` is not an independent bit: it is `O_EXEC | O_DIRECTORY`,
// and it is the spelling `readlinkat`'s dirfd needs -- search on the directory,
// no read of it.
const O_DIRECTORY: i32 = 0x0010_0000;
const O_CLOEXEC: i32 = 0x0100_0000;
const O_EXEC: i32 = 0x4000_0000;
const O_SEARCH: i32 = O_EXEC | O_DIRECTORY;

/// The bytes the link's target holds, and which no case here may change.
const ORIGINAL: &[u8] = b"original bytes\n";

/// The link's target, as the string `readlink` must hand back.
///
/// Relative on purpose: the link and its target are siblings, so this resolves
/// the same way wherever the workspace is rooted, and the bytes a correct
/// `readlink` returns are exactly these and nothing longer.
const TARGET: &str = "target.txt";

/// The leaf name the symlink is created under, in every case.
const LINK: &str = "link";

/// A NUL-terminated copy of a path, for the `extern "C"` calls above.
fn cstr(path: &Path) -> Vec<u8> {
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    bytes.push(0);
    bytes
}

/// A NUL-terminated copy of one path component.
fn cname(name: &str) -> Vec<u8> {
    let mut bytes = name.as_bytes().to_vec();
    bytes.push(0);
    bytes
}

/// One sentinel beside the destination leaf, named by suffix.
///
/// The harness reads these back out of the export by the same suffix, so the
/// spelling here is load-bearing: `<destination><suffix>`, with no separator of
/// its own beyond the one the suffix carries.
fn sentinel(destination: &Path, suffix: &str) -> PathBuf {
    let mut bytes = destination.as_os_str().as_bytes().to_vec();
    bytes.extend_from_slice(suffix.as_bytes());
    PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

/// Everything one case needs, built in-run.
struct Tree {
    /// The directory holding both the link and its target.
    parent: PathBuf,
    /// The symlink itself, named by whole path.
    link: PathBuf,
    /// The real file holding `ORIGINAL`, named WITHOUT going through the link,
    /// so a read-back proves the bytes rather than the link.
    verify: PathBuf,
}

/// Build this case's tree inside the routed run.
///
/// Every case gets its own subtree, so no case can see another's leftovers even
/// if the harness ever shares one workspace between two of them. `create_dir`
/// and the target write go through `std::fs` -- both are routed -- while the
/// symlink goes through `symlink`(57) directly, because
/// `std::os::unix::fs::symlink` is the same call and the direct spelling keeps
/// the errno readable.
///
/// **The tree is built IN-RUN and could not be seeded instead.** The supervisor
/// walks the approved workspace before the tracee exists and refuses any entry
/// that is not a regular file or a directory, so a host-seeded symlink stops the
/// run before it launches -- asserted by
/// `a_host_seeded_symlink_in_the_approved_workspace_stops_the_run_before_it_launches`.
/// In-run is the only construction this fixture has.
fn build(case: &str, root: &Path) -> Option<Tree> {
    let base = root.join(case);
    if std::fs::create_dir(&base).is_err() {
        return None;
    }
    let parent = base.join("parent");
    if std::fs::create_dir(&parent).is_err() {
        return None;
    }
    let verify = parent.join(TARGET);
    if std::fs::write(&verify, ORIGINAL).is_err() {
        return None;
    }
    let link = parent.join(LINK);
    if unsafe { symlink(cstr(Path::new(TARGET)).as_ptr(), cstr(&link).as_ptr()) } != 0 {
        return None;
    }
    Some(Tree {
        parent,
        link,
        verify,
    })
}

/// Has the link's target changed although reading the link refused?
///
/// A read error is NOT a mutation: a refused sequence can leave a name that does
/// not resolve, and reporting that as a mutated object would be a wrong answer
/// that looks like a right one. Only bytes that are present AND different count.
fn mutated(verify: &Path) -> bool {
    match std::fs::read(verify) {
        Ok(bytes) => bytes != ORIGINAL,
        Err(_) => false,
    }
}

/// `ENOTSUP` on this host, measured from `<sys/errno.h>` rather than recalled.
///
/// The number #152's refusal arm answers, and the one a softened `ReadLink`
/// refusal would most likely carry -- which is why stage (a) splits on it rather
/// than reporting "failed".
const ENOTSUP: i32 = 45;

/// Stage (a) and (b) for one case, given what the call reported.
///
/// `count` is the syscall's own return: negative is stage (a) failing, and any
/// non-negative value is a length into `buffer` that stage (b) then compares
/// against `TARGET`. The comparison is byte-exact and length-exact on purpose --
/// a short answer, a padded answer and an answer about a different object are
/// three different defects and all three are wrong here.
///
/// **Stage (a) splits on the errno and that is the non-vacuity gate.** "Refused"
/// is not the claim; "refused with THIS errno" is. A code that said only
/// "stage (a) failed" would be satisfied by every errno equally, so the day the
/// run-ending refusal softens into an answer the fixture could not say whether
/// it had softened into #152's `ENOTSUP` or into something else entirely -- and
/// those are different defects with different fixes.
fn verdict(count: isize, buffer: &[u8], tree: &Tree) -> i32 {
    if count < 0 {
        let failure = errno();
        // Stage (a). This is the arm a SOFTENED refusal would reach: an errno
        // answered to the tracee rather than an error that ends the run.
        if mutated(&tree.verify) {
            return 165;
        }
        return if failure == ENOTSUP { 162 } else { 163 };
    }
    let count = count as usize;
    if count > buffer.len() || &buffer[..count] != TARGET.as_bytes() {
        return if mutated(&tree.verify) { 165 } else { 164 };
    }
    // Reading a link is read-only on its target, so the check applies on the
    // success path too: the bytes must still be there and still be `ORIGINAL`.
    match std::fs::read(&tree.verify) {
        Ok(bytes) if bytes == ORIGINAL => 0,
        _ => 165,
    }
}

/// `readlink`(58) on the whole path of the shadow symlink.
fn case_readlink(tree: &Tree) -> i32 {
    let path = cstr(&tree.link);
    let mut buffer = [0u8; 256];
    let count = unsafe { readlink(path.as_ptr(), buffer.as_mut_ptr(), buffer.len()) };
    verdict(count, &buffer, tree)
}

/// `readlinkat`(473) on the link's name, relative to a descriptor for its parent.
///
/// The other decoder arm, and the reason this fixture declares its calls rather
/// than using `std`: `std::fs::read_link` reaches `readlink`(58), but `std`
/// offers no `readlinkat` at all, so 473 has no Rust call site without this
/// declaration. `O_SEARCH` rather than `O_RDONLY` because search is all a dirfd
/// operand needs, and because it is the spelling the walk fixture measured as
/// served.
fn case_readlinkat(tree: &Tree) -> i32 {
    let dirfd = unsafe { open(cstr(&tree.parent).as_ptr(), O_SEARCH | O_CLOEXEC) };
    if dirfd < 0 {
        // The directory open is not this fixture's subject -- it is the walk
        // fixture's measured stage (a) -- so its failure reports as the tree
        // not having been buildable rather than as a `readlinkat` verdict.
        return 161;
    }
    let name = cname(LINK);
    let mut buffer = [0u8; 256];
    let count = unsafe { readlinkat(dirfd, name.as_ptr(), buffer.as_mut_ptr(), buffer.len()) };
    // The errno belongs to `readlinkat`, so the `close` must not run before the
    // verdict is computed from it.
    let code = verdict(count, &buffer, tree);
    unsafe { close(dirfd) };
    code
}

/// One case, end to end.
fn case(case: &str, destination: &Path, root: &Path) -> i32 {
    // The pre-sequence sentinel. It is written FIRST, before any tree exists,
    // because its whole job is to prove this run was routing at all -- and a run
    // that an internal error ends never gets to write anything later.
    if std::fs::write(sentinel(destination, &format!(".{case}live")), case.as_bytes()).is_err() {
        return 161;
    }
    let tree = match build(case, root) {
        Some(tree) => tree,
        None => return 161,
    };
    let code = match case {
        "readlink-file" => {
            let path = cstr(&tree.verify);
            let mut buffer = [0u8; 256];
            let count = unsafe { readlink(path.as_ptr(), buffer.as_mut_ptr(), buffer.len()) };
            if count == -1 && errno() == 22 { 0 } else { 166 }
        },
        "readlink-shadow" => case_readlink(&tree),
        "readlinkat-shadow" => case_readlinkat(&tree),
        _ => return 160,
    };
    if code != 0 {
        return code;
    }
    if std::fs::write(sentinel(destination, &format!(".{case}done")), case.as_bytes()).is_err() {
        return 161;
    }
    0
}

fn dispatch() -> i32 {
    let mut arguments = std::env::args_os().skip(1);
    let name = match arguments.next() {
        Some(name) => name,
        None => return 160,
    };
    let destination = match arguments.next() {
        Some(destination) => PathBuf::from(destination),
        None => return 160,
    };
    if arguments.next().is_some() {
        return 160;
    }
    let root = match destination.parent() {
        Some(root) => root.to_path_buf(),
        None => return 160,
    };
    let name = name.to_string_lossy().into_owned();
    if name != "readlink-shadow" && name != "readlinkat-shadow" && name != "readlink-file" {
        return 160;
    }
    case(&name, &destination, &root)
}

fn main() {
    // `dispatch` has returned, so every handle it opened is closed -- which
    // matters, because the close is itself a routed call this fixture crosses.
    // `process::exit` runs no destructors, so it must come after.
    std::process::exit(dispatch());
}
