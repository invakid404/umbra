//! Every failure between the creation of a routed copy's stand-in and the
//! record of the copy closes the stand-in and keeps the cause.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::path::Path;
use std::process::Command;

#[test]
fn routed_copy_failures_leave_no_stand_in() {
    library_program(&[]);
}

/// A program's first call on a host number asks Umbra nothing, so it can also be
/// made by a signal handler that runs while another call is held.
#[test]
fn routed_host_numbers_are_settled_without_a_question() {
    library_program(&["numbers"]);
}

fn library_program(args: &[&str]) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let scratch = tempfile::tempdir().unwrap();
    let program = scratch.path().join("stand-in");
    let source = root.join("interpose/umbra_interpose.c");
    let built = Command::new("clang")
        .args(["-arch", "arm64", "-O1", "-Wno-unused-function"])
        .arg(format!("-DINTERPOSER=\"{}\"", source.display()))
        .arg(root.join("tests/support/stand_in.c"))
        .arg("-o")
        .arg(&program)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let ran = Command::new(&program).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&ran.stdout);
    println!("{text}");
    assert!(ran.status.success(), "{:?}\n{text}", ran.status);
}
