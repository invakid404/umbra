#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::{os::unix::ffi::OsStrExt, path::Path, process::Command};

fn special_mount(case: &str) {
    let check_resume = case == "lifecycle";
    let case = if check_resume { "io" } else { case };
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!(
            "SKIP: special_mount requires UMBRA_INTEGRATION_REQUIRED and debugger permission"
        );
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra"));
    let program = root.join("special-mount");
    assert!(Command::new("cc")
        .args(["-O2", "-o"])
        .arg(&program)
        .arg(repo.join("experiments/fixtures/umbra-special-mount.c"))
        .status()
        .unwrap()
        .success());
    let workspace = root.join("workspace");
    let store = root.join("store");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&store).unwrap();
    let ordinary = workspace.join("ordinary");
    std::fs::write(&ordinary, b"unchanged").unwrap();
    // A unique absent name: these boundary tests never target a real device node.
    let special = format!("/dev/umbra-boundary-{}", uuid::Uuid::new_v4());
    assert!(!Path::new(&special).exists());
    let control = if matches!(case, "access" | "listing" | "create" | "unlink") {
        let output = Command::new(&program)
            .arg(case)
            .arg(&ordinary)
            .arg(&special)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(!Path::new(&special).exists());
        Some(output.stdout)
    } else {
        None
    };
    let descriptor = |name: &str, capabilities: &[&str], options: Vec<u8>| {
        let mut d: Value = serde_json::from_slice(
            &std::fs::read(repo.join("crates").join(name).join("provider.json")).unwrap(),
        )
        .unwrap();
        let executable = bin.parent().unwrap().join(name);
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
    let registry = json!({"providers": {
        "platform": descriptor("umbra-platform-macos", &["sandboxed-stopped-launch-v1", "experimental-syscall-rewrite-v1"], serde_json::to_vec(&json!({"timeout_ms":60000})).unwrap()),
        "journal": descriptor("umbra-journal-file", &[], vec![]),
        "storage": descriptor("umbra-storage-local", &["local-development-v1", "experimental-open-rewrite-v1"], serde_json::to_vec(store.as_os_str().as_bytes()).unwrap())
    }});
    let path = root.join("registry.json");
    std::fs::write(&path, serde_json::to_vec_pretty(&registry).unwrap()).unwrap();
    let out = Command::new(bin)
        .args(["run", "--registry"])
        .arg(path)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(root.join("state"))
        .args(["--experimental", "--local-dev", "--"])
        .arg(program)
        .arg(case)
        .arg(&ordinary)
        .arg(&special)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprintln!("supervised special mount: {}\n{stderr}", out.status);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("special-mount-continued"));
    if case == "io" {
        assert!(
            String::from_utf8_lossy(&out.stdout)
                .contains("native-failure-shadow-link-ordinary-write"),
            "native completion did not reach the following ordinary I/O"
        );
    }
    if let Some(expected) = control {
        assert_eq!(out.stdout, expected, "native control differs");
    }
    if case.starts_with("rename-") || case.starts_with("link-") {
        assert!(String::from_utf8_lossy(&out.stdout).contains("boundary-exdev"));
    }
    assert_eq!(std::fs::read(&ordinary).unwrap(), b"unchanged");
    assert!(!Path::new(&special).exists());
    if check_resume {
        let id = stderr
            .lines()
            .find_map(|line| {
                line.strip_prefix("umbra: run ")
                    .and_then(|line| line.strip_suffix(" prepared"))
            })
            .expect("fresh run reports its prepared identity");
        let outcome = umbra_supervisor::run::resume(umbra_supervisor::run::ResumeSpec {
            registry: serde_json::from_value(registry).unwrap(),
            run_id: umbra_core::RunId(uuid::Uuid::parse_str(id).unwrap()),
            // Match the CLI's workspace identity, including temporary-directory aliases.
            workspace: std::fs::canonicalize(workspace).unwrap(),
            persistence: umbra_supervisor::run::RunPersistence::LocalDevelopment,
            state_root: root.join("state"),
        })
        .unwrap();
        assert!(
            outcome.captured_mount_count > 0,
            "resume did not capture mounts"
        );
        assert!(!outcome.recovery_required);
        assert_eq!(std::fs::read(&ordinary).unwrap(), b"unchanged");
    }
}

#[test]
fn fresh_and_resumed_runs_capture_mount_table() {
    special_mount("lifecycle");
}

#[test]
fn special_mount_local_io_continues() {
    special_mount("io");
}

#[test]
fn rename_ordinary_into_dev_exdev_continues() {
    special_mount("rename-to-dev");
}

#[test]
fn rename_dev_into_ordinary_exdev_continues() {
    special_mount("rename-from-dev");
}

#[test]
fn link_ordinary_into_dev_exdev_continues() {
    special_mount("link-to-dev");
}

#[test]
fn link_dev_into_ordinary_exdev_continues() {
    special_mount("link-from-dev");
}

#[test]
fn special_mount_access_matches_host() {
    special_mount("access");
}

#[test]
fn special_mount_directory_listing_matches_host() {
    special_mount("listing");
}

#[test]
fn special_mount_descriptor_aliases() {
    special_mount("aliases");
}

#[test]
fn special_mount_create_errno_matches_host() {
    special_mount("create");
}

#[test]
fn special_mount_unlink_errno_matches_host() {
    special_mount("unlink");
}

// These run the fixture directly under the rendered policy. No overlay
// interception can turn the ordinary-host denial into a successful shadow write.
fn native_policy_write(ordinary_denial: bool) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("SKIP: native policy qualification requires UMBRA_INTEGRATION_REQUIRED");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let run_root = root.join("run-root");
    std::fs::create_dir(&run_root).unwrap();
    let ordinary = root.join("ordinary");
    let writable = run_root.join("writable");
    std::fs::write(&ordinary, b"unchanged").unwrap();
    std::fs::write(&writable, b"before").unwrap();
    let program = root.join("policy-fixture");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../experiments/fixtures/umbra-special-mount.c");
    assert!(Command::new("cc")
        .args(["-O2", "-o"])
        .arg(&program)
        .arg(source)
        .status()
        .unwrap()
        .success());
    let profile = umbra_supervisor::sandbox::render(&umbra_supervisor::sandbox::SandboxSpec {
        write_root: umbra_core::BytePath::new(run_root.as_os_str().as_bytes().to_vec()).unwrap(),
    })
    .unwrap();
    let policy = root.join("policy.sb");
    std::fs::write(&policy, profile.source()).unwrap();
    let run = |mode: &str, path: &Path| {
        let output = Command::new("/usr/bin/sandbox-exec")
            .arg("-f")
            .arg(&policy)
            .arg(&program)
            .arg(mode)
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "native policy {mode} {}: {} {}",
            path.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    };
    if ordinary_denial {
        let control = root.join("ordinary-control");
        std::fs::write(&control, b"unchanged").unwrap();
        assert!(Command::new(&program)
            .arg("write")
            .arg(&control)
            .status()
            .unwrap()
            .success());
        assert_eq!(std::fs::read(&control).unwrap(), b"xnchanged");
        run("denied", &ordinary);
        assert_eq!(std::fs::read(&ordinary).unwrap(), b"unchanged");
    } else {
        run("write", &writable);
        assert_eq!(std::fs::read(&writable).unwrap(), b"xefore");
        run("write", Path::new("/dev/null"));
    }
}

#[test]
fn write_policy_run_root_and_null_succeed() {
    native_policy_write(false);
}

#[test]
fn write_policy_ordinary_host_path_refused() {
    native_policy_write(true);
}

#[test]
fn ordinary_fifo_socket_refusal_retained() {
    use umbra_core::{ErrorKind, StorageAnchor, StoragePath};
    use umbra_overlay::Base;
    use umbra_supervisor::base::{HostReadOnlyBase, WorkspaceInventory};
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("SKIP: native ordinary-entry qualification requires UMBRA_INTEGRATION_REQUIRED");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let mut base = HostReadOnlyBase::new(WorkspaceInventory::capture(&root).unwrap());
    let fifo = root.join("fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let socket = root.join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::fs::write(root.join("regular"), b"content").unwrap();
    let storage_path = |p: &Path| {
        StoragePath::new(
            StorageAnchor::Root,
            p.strip_prefix("/").unwrap().as_os_str().as_bytes().to_vec(),
        )
        .unwrap()
    };
    for p in [&fifo, &socket] {
        let error = base.stat(&storage_path(p)).unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnsupportedCapability);
        assert!(error.to_string().contains(p.to_str().unwrap()), "{error}");
    }
    let page = base.list(&storage_path(&root), None, 100).unwrap();
    let names: Vec<_> = page.entries.iter().map(|e| e.name.as_bytes()).collect();
    assert_eq!(names, [b"regular".as_slice()]);
}
