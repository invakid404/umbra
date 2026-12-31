// The append fixture's Rust half: the same three cases as
// `umbra-userspace-append.c`, through `std::fs::OpenOptions`. That file's
// header says what each case and each exit code means.
//
// `OpenOptions::append(true)` sets `O_APPEND` in the flag word it hands to
// `open`; the pair checks that both languages then get the same answers.
// `bare-existing` also asks for read access, as programs that keep a log do.
//
// Nothing here prints or panics on purpose: the harness reads the exit code
// and the stored bytes. This file is not a workspace member, so `cargo fmt`
// does not see it.
//
// Build: rustc --edition 2021 -O umbra-userspace-appendstd.rs -o umbra-userspace-appendstd

use std::fs::{File, OpenOptions};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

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

/// One routed create-and-write, used only by the sentinel below.
fn routed_write(path: &Path, bytes: &[u8]) -> i32 {
    let file = match File::create(path) {
        Ok(file) => file,
        Err(_) => return 134,
    };
    let mut file = file;
    if file.write_all(bytes).is_err() {
        return 134;
    }
    // Taken through the `Result` rather than left to `Drop`, which discards it:
    // a sentinel whose close failed has not proven the bytes landed, and this
    // is the one call in the file whose success the harness depends on.
    if file.flush().is_err() {
        return 134;
    }
    drop(file);
    0
}

/// Write the liveness sentinel at `<path>.<case>live`, payload the case name.
///
/// Byte-identical in placement and payload to the C half's, so the harness
/// reads both halves of the pair the same way.
fn sentinel(path: &Path, case: &str) -> i32 {
    routed_write(&derive(path, &format!(".{case}live")), case.as_bytes())
}

fn code(error: &std::io::Error) -> i32 {
    error.raw_os_error().filter(|errno| *errno != 0).unwrap_or(133)
}

/// Open for append, write twice, and check the offset after each write.
fn append_twice(options: &OpenOptions, path: &Path, mut end: u64) -> i32 {
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) => return code(&error),
    };
    for bytes in [b"one\n", b"two\n"] {
        end += 4;
        if !matches!(file.write(bytes), Ok(4)) || !matches!(file.stream_position(), Ok(at) if at == end) {
            return 135;
        }
    }
    0
}

/// The target must have content, or an append could not be told from a create.
fn case_bare_existing(destination: &Path) -> i32 {
    let target = match destination.parent() {
        Some(parent) => parent.join("seed.txt"),
        None => return 132,
    };
    let end = match std::fs::metadata(&target) {
        Ok(info) if info.len() > 0 => info.len(),
        _ => return 132,
    };
    let failure = sentinel(destination, "bare-existing");
    if failure != 0 {
        return failure;
    }
    append_twice(OpenOptions::new().read(true).append(true), &target, end)
}

/// No `create`, so the missing name is the answer.
fn case_bare_absent(destination: &Path) -> i32 {
    let target = derive(destination, ".ab");
    let answer = match OpenOptions::new().append(true).open(&target) {
        Ok(_) => return 131,
        Err(error) => code(&error),
    };
    let failure = sentinel(destination, "bare-absent");
    if failure != 0 {
        return failure;
    }
    answer
}

/// The target is deliberately not there before the open.
fn case_create_absent(destination: &Path) -> i32 {
    let target = derive(destination, ".ap");
    let failure = sentinel(destination, "create-absent");
    if failure != 0 {
        return failure;
    }
    append_twice(OpenOptions::new().append(true).create(true), &target, 0)
}

fn dispatch() -> i32 {
    let mut arguments = std::env::args_os().skip(1);
    let case = match arguments.next() {
        Some(case) => case,
        None => return 130,
    };
    let destination = match arguments.next() {
        Some(destination) => PathBuf::from(destination),
        None => return 130,
    };
    // Nothing may follow the destination. A fixture that ignored extra
    // arguments would silently accept a harness that had started passing it
    // something this file does not understand.
    if arguments.next().is_some() {
        return 130;
    }
    match case.to_str() {
        Some("bare-existing") => case_bare_existing(&destination),
        Some("bare-absent") => case_bare_absent(&destination),
        Some("create-absent") => case_create_absent(&destination),
        _ => 130,
    }
}

fn main() {
    // `dispatch` has returned, so every file it opened is closed -- and those
    // closes are themselves routed calls this fixture crosses.
    // `process::exit` runs no destructors, so it must come after.
    std::process::exit(dispatch());
}
