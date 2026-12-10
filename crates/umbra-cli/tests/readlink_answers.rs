#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::{os::unix::ffi::OsStrExt, path::Path, process::Command};

fn readlink_case() {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("SKIP: readlink requires UMBRA_INTEGRATION_REQUIRED and debugger permission");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra"));
    let program = root.join("readlink-answers");
    assert!(Command::new("cc")
        .args(["-O2", "-o"])
        .arg(&program)
        .arg(repo.join("experiments/fixtures/umbra-readlink-answers.c"))
        .status()
        .unwrap()
        .success());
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
    std::fs::write(workspace.join("file"), b"content").unwrap();
    std::fs::create_dir(workspace.join("directory")).unwrap();
    let mut command = Command::new(bin);
    command
        .args(["run", "--registry"])
        .arg(path)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(root.join("state"))
        .args(["--experimental", "--local-dev", "--"]);
    let targets = ["/etc", "/private/var/select/sh"].map(|path| std::fs::read_link(path).unwrap());
    let native = root.join("native");
    std::fs::create_dir(&native).unwrap();
    std::fs::write(native.join("file"), b"content").unwrap();
    std::fs::create_dir(native.join("directory")).unwrap();
    let control = Command::new(&program)
        .current_dir(&native)
        .args(&targets)
        .arg("/private/tmp")
        .output()
        .unwrap();
    assert!(
        control.status.success(),
        "native readlink control: {:?}",
        control
    );
    command.arg(program).args(&targets).arg("/tmp");
    let out = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("readlink-continued"));
}

#[test]
fn local_readlink_answers_and_continues() {
    readlink_case();
}
