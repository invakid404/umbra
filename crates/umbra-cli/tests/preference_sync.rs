#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::{os::unix::ffi::OsStrExt, path::Path, process::Command};

fn run_case() {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!(
            "SKIP: preference_sync requires UMBRA_INTEGRATION_REQUIRED and debugger permission"
        );
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra"));
    let program = root.join("check-program");
    assert!(Command::new("cc")
        .args(["-O2", "-framework", "CoreFoundation", "-o"])
        .arg(&program)
        .arg(repo.join("experiments/fixtures/umbra-preference-sync.c"))
        .status()
        .unwrap()
        .success());
    let native = Command::new(&program).output().unwrap();
    let native_stdout = String::from_utf8_lossy(&native.stdout);
    println!("{native_stdout}");
    assert!(native.status.success(), "{native_stdout}");
    assert!(
        native_stdout.contains("prefs: sync answer 1"),
        "{native_stdout}"
    );
    let workspace = root.join("workspace");
    let store = root.join("store");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&store).unwrap();
    let descriptor = |name: &str, capabilities: &[&str], options: Vec<u8>| {
        let mut d: Value = serde_json::from_slice(
            &std::fs::read(repo.join("crates").join(name).join("provider.json")).unwrap(),
        )
        .unwrap();
        let executable = repo.join("target/release").join(name);
        assert!(
            executable.is_file(),
            "build provider: {}",
            executable.display()
        );
        d["executable"] = json!(executable.as_os_str().as_bytes());
        d["capabilities"] = json!(capabilities);
        d["options"] = json!(options);
        d
    };
    let registry = json!({"timeout_ms":29999,"providers": {
        "platform": descriptor("umbra-platform-macos", &["sandboxed-stopped-launch-v1", "experimental-syscall-rewrite-v1"], serde_json::to_vec(&json!({"twin_cache":root.join("twins")})).unwrap()),
        "journal": descriptor("umbra-journal-file", &[], vec![]),
        "storage": descriptor("umbra-storage-local", &["local-development-v1", "experimental-open-rewrite-v1"], serde_json::to_vec(store.as_os_str().as_bytes()).unwrap())
    }});
    let path = root.join("registry.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    let mut command = Command::new(bin);
    command
        .args(["run", "--registry"])
        .arg(path)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(root.join("state"))
        .args([
            "--inherit-env",
            "HOME",
            "--inherit-env",
            "PATH",
            "--experimental",
            "--local-dev",
            "--",
        ])
        .arg(&program);
    let out = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("{stdout}");
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
    assert!(stdout.contains("prefs: sync answer 1"), "{stdout}");
}

#[test]
fn local_preference_sync_matches_native() {
    run_case();
}
