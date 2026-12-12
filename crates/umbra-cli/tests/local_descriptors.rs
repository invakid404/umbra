#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::{os::unix::ffi::OsStrExt, path::Path, process::Command};

fn run_case(mode: Option<&str>) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("dirfd: skipped; requires UMBRA_INTEGRATION_REQUIRED and debugger permission");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra"));
    let program = root.join("check-program");
    assert!(Command::new("cc")
        .args(["-O0", "-o"])
        .arg(&program)
        .arg(repo.join("experiments/fixtures/umbra-dirfd.c"))
        .status()
        .unwrap()
        .success());
    let native_workspace = root.join("native-workspace");
    let populate = |path: &Path| {
        std::fs::create_dir_all(path.join("src")).unwrap();
        if mode == Some("retired") {
            std::fs::create_dir(path.join("empty")).unwrap();
        }
        std::fs::write(path.join("Cargo.toml"), b"workspace fixture\n").unwrap();
        std::fs::write(path.join("src/lib.rs"), b"fixture contents\n").unwrap();
    };
    populate(&native_workspace);
    let mut native = Command::new(&program);
    native.current_dir(&native_workspace).arg(&native_workspace);
    if let Some(mode) = mode {
        native.arg(mode);
    }
    let native = native.output().unwrap();
    println!("{}", String::from_utf8_lossy(&native.stdout));
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    let workspace = root.join("workspace");
    let store = std::env::var_os("UMBRA_DESCRIPTOR_STORE_ROOT")
        .map(|path| Path::new(&path).join(mode.unwrap_or("full")))
        .unwrap_or_else(|| root.join("store"));
    populate(&workspace);
    std::fs::create_dir_all(&store).unwrap();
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
    command.current_dir(&workspace).arg(&workspace);
    if let Some(mode) = mode {
        command.arg(mode);
    }
    let out = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    println!("{stdout}");
    assert!(
        !workspace.join("umbra-dirfd-created").exists(),
        "dirfd: host target must stay absent"
    );
    if mode == Some("retired") {
        assert!(!workspace.join("empty/child").exists());
        assert!(stdout.contains("dirfd: old fchdir answer=0"), "{stderr}");
        assert!(!stdout.contains("dirfd: relative create"), "{stdout}");
        assert!(!out.status.success(), "{stderr}");
        assert!(stderr.contains("unverified working directory"), "{stderr}");
        return;
    }
    if matches!(mode, Some("dup-close" | "aliases")) {
        assert!(!out.status.success(), "{stderr}");
        assert!(
            stderr.contains("unverified directory descriptor"),
            "{stderr}"
        );
        assert!(!stderr.contains("unknown dirfd"), "{stderr}");
        return;
    }
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
    if mode == Some("kinds") {
        let native_stdout = String::from_utf8_lossy(&native.stdout);
        for line in native_stdout
            .lines()
            .filter(|line| line.contains(" openat answer=") || line.contains(" mkdirat answer="))
        {
            assert!(
                stdout.lines().any(|actual| actual == line),
                "missing native answer: {line}\n{stdout}"
            );
        }
        assert!(!workspace.join("dirfd-child").exists());
    }
    let completion = match mode {
        None => "dirfd: complete",
        Some("reuse" | "replace") => "dirfd: unrecorded complete",
        Some("chdir" | "fchdir") => "dirfd: cwd complete",
        Some("dup") => "dirfd: copy complete",
        Some("kinds") => "dirfd: kinds complete",
        _ => unreachable!(),
    };
    assert!(stdout.contains(completion), "{stdout}");
}

#[test]
fn workspace_and_host_create_host_unchanged() {
    run_case(None);
}

#[test]
fn reused_pipe() {
    run_case(Some("reuse"));
}

#[test]
fn replaced_pipe() {
    run_case(Some("replace"));
}

#[test]
fn relative_after_chdir() {
    run_case(Some("chdir"));
}

#[test]
fn relative_after_fchdir() {
    run_case(Some("fchdir"));
}

#[test]
fn retired_fchdir_cannot_create_in_replacement() {
    run_case(Some("retired"));
}

#[test]
fn dup_directory() {
    run_case(Some("dup"));
}

#[test]
fn dup_then_close_original() {
    run_case(Some("dup-close"));
}

#[test]
fn same_directory_two_logical_paths() {
    run_case(Some("aliases"));
}

#[test]
fn non_directory_descriptors_get_native_answers() {
    run_case(Some("kinds"));
}
