//! Native and routed answers for sequential reads and directory refills.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::{
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};
const EXPORT: &[u8] = b"umbra";
const RUN_PARENT: &[u8] = b"runs";
fn binaries() -> PathBuf {
    std::env::var_os("UMBRA_BIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_BIN_EXE_umbra"))
                .parent()
                .unwrap()
                .to_owned()
        })
}
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root")
}
fn registry(scratch: &Path, host: &str, port: u16) -> PathBuf {
    let repository = repository();
    let binaries = binaries();
    let bytes =
        |path: &Path| -> serde_json::Value { serde_json::json!(path.as_os_str().as_bytes()) };
    let descriptor = |package: &str, capabilities: &[&str], options: Vec<u8>| {
        let mut value: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                repository
                    .join("crates")
                    .join(package)
                    .join("provider.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let executable = binaries.join(package);
        assert!(
            executable.is_file(),
            "build the workspace binaries first: {}",
            executable.display()
        );
        value["executable"] = bytes(&executable);
        value["capabilities"] = serde_json::json!(capabilities);
        value["options"] = serde_json::json!(options);
        value
    };
    let configuration = serde_json::json!({
        "host": host.as_bytes(),
        "port": port,
        "export": EXPORT,
        "run_parent": RUN_PARENT,
        "root_anchor": b"root",
        "control_anchor": b"control",
        "deadline": {"millis": 10_000},
    });
    let registry = serde_json::json!({"timeout_ms": 12_000, "providers": {
        "platform": descriptor(
            "umbra-platform-macos",
            &[
                "sandboxed-stopped-launch-v1",
                "experimental-syscall-rewrite-v1",
                "experimental-userspace-interpose-v1",
            ],
            vec![],
        ),
        "journal": descriptor("umbra-journal-file", &[], vec![]),
        "storage": descriptor(
            "umbra-storage-nfs-userspace",
            &["userspace-nfsv4-v1", "experimental-userspace-routing-v1"],
            serde_json::to_vec(&configuration).unwrap(),
        ),
    }});
    let path = scratch.join("registry.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    path
}

fn compare(cases: &[&str], name: &str) {
    let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
        assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
        return;
    };
    let (host, port) = target.rsplit_once(':').unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let program = root.join("pace");
    assert!(Command::new("cc")
        .arg(repository().join("experiments/fixtures/routed-pace.c"))
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let registry = registry(&root, host, port.parse().unwrap());
    for &case in cases {
        for routed in [false, true] {
            let scratch = tempfile::tempdir_in(&root).unwrap();
            let workspace = scratch.path().join("workspace");
            let state = scratch.path().join("state");
            fs::create_dir(&workspace).unwrap();
            fs::create_dir(&state).unwrap();
            let seed: Vec<u8> = (0..5000).map(|i| (i % 251) as u8).collect();
            fs::write(workspace.join("seed"), &seed).unwrap();
            let entries = workspace.join("entries");
            if case == "pages" {
                fs::create_dir(&entries).unwrap();
                for i in 0..64 {
                    let path = entries.join(format!("e{i:03}"));
                    if i % 2 == 0 {
                        fs::write(path, b"base").unwrap();
                    } else {
                        fs::create_dir(path).unwrap();
                    }
                }
            }
            let mut cmd = if routed {
                let mut cmd = Command::new(binaries().join("umbra"));
                cmd.args(["run", "--registry"])
                    .arg(&registry)
                    .arg("--workspace")
                    .arg(&workspace)
                    .arg("--state-dir")
                    .arg(&state)
                    .args(["--experimental", "--"])
                    .arg(&program);
                cmd
            } else {
                let mut cmd = Command::new(&program);
                cmd.current_dir(&workspace);
                cmd
            };
            let output = cmd.arg(case).output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            println!(
                "routed: case={case} supervised={routed} status={} write_error={} success={}",
                output.status,
                stderr.contains("rsp") && stderr.contains(": E"),
                stderr.contains("finished: Some(Code(0))")
            );
            for line in stdout.lines().filter(|l| l.starts_with("routed:")) {
                println!("{line}");
            }
            if routed {
                assert_eq!(fs::read(workspace.join("seed")).unwrap(), seed);
                assert!(!workspace.join("created").exists());
                if case == "pages" {
                    assert_eq!(fs::read_dir(entries).unwrap().count(), 64);
                }
            }
            // The base ends the run at the failed write to an unmapped page.
            // No child answer is possible after that point.
            if routed && case == "missing" {
                assert_eq!(output.status.code(), Some(1));
                assert!(stderr.contains("rsp") && stderr.contains(": E"));
                assert!(stdout.lines().any(|l| l == "routed: destination=missing"));
                assert!(!stdout.contains("routed: n="));
                continue;
            }
            if !matches!(case, "read" | "pages") {
                let expected = match (routed, case) {
                    (true, _) => "routed: n=4097 errno=0 prefix=4097 pos=4098",
                    (false, "cross") => "routed: n=-1 errno=14 prefix=2048 pos=1",
                    _ => "routed: n=-1 errno=14 prefix=0 pos=1",
                };
                assert!(stdout.lines().any(|l| l == expected));
            }
            {
                assert!(
                    output.status.success()
                        && (!routed || stderr.contains("finished: Some(Code(0))"))
                );
            }
        }
    }
    println!("routed: {name} checked=1");
}
#[test]
fn routed_pace_directory_pages() {
    compare(&["pages"], "routed_pace_directory_pages");
}
#[test]
fn routed_pace_sequential_read() {
    compare(&["read"], "routed_pace_sequential_read");
}
#[test]
fn routed_pace_read_faults() {
    compare(
        &["missing", "protected", "cross"],
        "routed_pace_read_faults",
    );
}
