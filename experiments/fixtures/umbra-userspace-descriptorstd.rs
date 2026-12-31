// The descriptor fixture's Rust half: seek, metadata, set_permissions, clone,
// set_len and sync_all on a routed file. `umbra-userspace-descriptor.c` says
// what the sentinels, the check of the descriptor number and the exit codes
// mean. The two halves do not make the same calls:
//
//   seek       public lseek: END, EOF, rewind and CUR
//   try_clone  `fcntl(F_DUPFD_CLOEXEC)`; the C half asks for F_DUPFD
//   set_len    ftruncate, as in the C half
//   sync_all   `fcntl(F_FULLFSYNC)`; the C half calls fsync. `sync_data` makes
//              the same call, so it has no case of its own
//   metadata   fstat, the control: exit 141
//
// `std` offers no way to read a descriptor's flags, so 147 and the
// close-on-exec bit of a clone are checked by the C programs alone.
//
// This file is not a workspace member, so `cargo fmt` does not see it.
//
// Build: rustc --edition 2021 -O umbra-userspace-descriptorstd.rs -o umbra-userspace-descriptorstd

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// The fence umbra's descriptor numbers start at. See the C half.
const FENCE: i32 = 4096;

/// Build `<path><suffix>`.
///
/// The Rust half of the C file's `derive`. No truncation check is needed or
/// possible here -- `OsString` grows -- which is itself the reason the C side
/// has one and this does not.
fn derive(path: &Path, suffix: &str) -> PathBuf {
    let mut derived = path.as_os_str().to_owned();
    derived.push(suffix);
    PathBuf::from(derived)
}

/// One routed create-and-write, used only by the sentinels below.
fn routed_write(path: &Path, bytes: &[u8]) -> i32 {
    let file = match File::create(path) {
        Ok(file) => file,
        Err(_) => return 144,
    };
    let mut file = file;
    if file.write_all(bytes).is_err() {
        return 144;
    }
    // Taken through the `Result` rather than left to `Drop`, which discards it:
    // a sentinel whose close failed has not proven the bytes landed, and these
    // are the two calls in the file whose success the harness depends on.
    if file.flush().is_err() {
        return 144;
    }
    drop(file);
    0
}

/// Write one of the two liveness sentinels, at `<path>.<case><when>`.
///
/// Byte-identical in placement and payload to the C half's, so the harness
/// reads both halves of the pair the same way.
fn sentinel(path: &Path, case: &str, when: &str) -> i32 {
    routed_write(&derive(path, &format!(".{case}{when}")), case.as_bytes())
}

/// Write the second sentinel and read it back.
fn survived(path: &Path, case: &str) -> i32 {
    let failure = sentinel(path, case, "after");
    if failure != 0 {
        return failure;
    }
    let mut file = match File::open(derive(path, &format!(".{case}after"))) {
        Ok(file) => file,
        Err(_) => return 148,
    };
    let mut back = Vec::new();
    if file.read_to_end(&mut back).is_err() {
        return 148;
    }
    if back != case.as_bytes() {
        return 148;
    }
    0
}

fn code(error: &std::io::Error) -> i32 {
    error.raw_os_error().filter(|errno| *errno != 0).unwrap_or(143)
}

/// Lets the harness read the store before anything else happens.
fn stored_pause() -> std::io::Result<()> {
    let Ok(port) = std::env::var("UMBRA_STORED_PORT") else {
        return Ok(());
    };
    let mut peer = std::net::TcpStream::connect(format!("127.0.0.1:{port}"))?;
    peer.write_all(b"s")?;
    peer.read_exact(&mut [0])
}

/// A copy shares the position and outlives the first file.
fn check_clone(mut file: File) -> std::io::Result<bool> {
    let mut copy = file.try_clone()?;
    let mut bytes = [0; 2];
    file.read_exact(&mut bytes)?;
    let shared = bytes == *b"se" && copy.stream_position()? == 2;
    copy.rewind()?;
    let back = file.stream_position()? == 0;
    drop(file);
    copy.read_exact(&mut bytes)?;
    Ok(shared && back && bytes == *b"se")
}

/// Both directions of `set_len`, and the zeros a longer file ends with.
fn check_length(file: File) -> std::io::Result<bool> {
    file.set_len(2)?;
    let short = file.metadata()?.len() == 2;
    file.set_len(8)?;
    let mut bytes = Vec::new();
    (&file).read_to_end(&mut bytes)?;
    file.set_len(2)?;
    Ok(short && bytes == b"se\0\0\0\0\0\0")
}

fn check_sync(mut file: File) -> std::io::Result<bool> {
    file.write_all(b"S")?;
    file.sync_all()?;
    stored_pause()?;
    Ok(true)
}

/// What the cases share: the first sentinel, and a routed open of a file that
/// has content. `Err` carries the exit code.
fn prepare(destination: &Path, case: &str) -> Result<File, i32> {
    let failure = sentinel(destination, case, "live");
    if failure != 0 {
        return Err(failure);
    }
    let target = match destination.parent() {
        Some(parent) => parent.join("seed.txt"),
        None => return Err(142),
    };
    match std::fs::metadata(&target) {
        Ok(info) if info.len() > 0 => {}
        _ => return Err(142),
    }
    let file = match OpenOptions::new().read(true).write(true).open(&target) {
        Ok(file) => file,
        Err(_) => return Err(142),
    };
    if file.as_raw_fd() < FENCE {
        return Err(145);
    }
    Ok(file)
}

fn run_case(destination: &Path, case: &str) -> i32 {
    let mut file = match prepare(destination, case) {
        Ok(file) => file,
        Err(code) => return code,
    };
    let outcome = match case {
        "seek" => {
            let end = file.seek(SeekFrom::End(0));
            eprintln!("routed: Rust END {end:?}");
            match end {
                Ok(5) => {}
                Err(e) => return e.raw_os_error().unwrap_or(151),
                _ => return 152,
            }
            let mut byte = [0];
            assert_eq!(file.read(&mut byte).unwrap(), 0);
            assert_eq!(file.seek(SeekFrom::Start(0)).unwrap(), 0);
            file.read_exact(&mut byte).unwrap();
            assert_eq!(byte, [b's']);
            assert_eq!(file.stream_position().unwrap(), 1);
            eprintln!("routed: seek position checked");
            return survived(destination, case);
        }
        "try_clone" => check_clone(file),
        "set_len" => check_length(file),
        "sync_all" => check_sync(file),
        "metadata" => return file.metadata().map_or_else(|error| code(&error), |_| 141),
        _ => return 140,
    };
    match outcome {
        Ok(true) => survived(destination, case),
        Ok(false) => 151,
        Err(error) => code(&error),
    }
}

fn dispatch() -> i32 {
    let mut arguments = std::env::args_os().skip(1);
    let case = match arguments.next() {
        Some(case) => case,
        None => return 140,
    };
    let destination = match arguments.next() {
        Some(destination) => PathBuf::from(destination),
        None => return 140,
    };
    // Nothing may follow the destination. A fixture that ignored extra
    // arguments would silently accept a harness that had started passing it
    // something this file does not understand.
    if arguments.next().is_some() {
        return 140;
    }
    match case.to_str() {
        Some("chmod") => {
            use std::os::unix::fs::PermissionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .open(destination)
                .unwrap();
            for mode in [0o644, 0o600, 0o755] {
                let result = file.set_permissions(std::fs::Permissions::from_mode(mode));
                eprintln!(
                    "routed: Rust fchmod fd={} request={mode:04o} {result:?}",
                    file.as_raw_fd()
                );
                if let Err(e) = result {
                    return e.raw_os_error().unwrap_or(151);
                }
                assert_eq!(file.metadata().unwrap().permissions().mode() & 0o7777, mode);
            }
            0
        }
        Some(case @ ("seek" | "try_clone" | "set_len" | "sync_all" | "metadata")) => {
            run_case(&destination, case)
        }
        _ => 140,
    }
}

fn main() {
    // `dispatch` has returned, so every file it opened is closed -- and those
    // closes are themselves routed calls this fixture crosses.
    // `process::exit` runs no destructors, so it must come after.
    std::process::exit(dispatch());
}
