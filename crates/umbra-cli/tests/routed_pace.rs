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
    let descriptors = name.starts_with("routed_descriptor_");
    let source = if descriptors {
        "experiments/fixtures/routed-descriptors.c"
    } else {
        "experiments/fixtures/routed-pace.c"
    };
    assert!(Command::new("cc")
        .arg(repository().join(source))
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
            let listing = matches!(case, "markers" | "cont");
            if listing {
                for &n in if case == "markers" {
                    &[1, 16][..]
                } else {
                    &[128][..]
                } {
                    let dir = workspace.join(format!("base{n}"));
                    fs::create_dir(&dir).unwrap();
                    for i in 0..n {
                        fs::write(dir.join(format!("f{i:03}")), []).unwrap();
                    }
                }
            }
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
            if descriptors {
                fs::create_dir(&entries).unwrap();
            }
            let trace = scratch.path().join("work");
            let mut cmd = if routed {
                let mut cmd = Command::new(binaries().join("umbra"));
                if matches!(case, "work" | "markers" | "cont") {
                    fs::write(&trace, []).unwrap();
                    cmd.env("UMBRA_DESCRIPTOR_WORK", &trace);
                }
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
            cmd.arg(case);
            if listing {
                cmd.arg(&workspace);
            }
            let output = cmd.output().unwrap();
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
            if descriptors {
                let expected = if case == "handler" {
                    "routed: handler stat=5000 close=0 double=EBADF"
                } else {
                    "routed: matrix=8 double=EBADF alias=ab"
                };
                assert!(stdout.lines().any(|l| l == expected));
                if routed {
                    assert!(!workspace.join("directory").exists());
                }
            } else if !matches!(case, "read" | "pages" | "markers" | "cont") {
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
            #[cfg(feature = "descriptor-work")]
            if routed && matches!(case, "markers" | "cont") {
                let mut renewing = false;
                let mut count = 0usize;
                let mut counts = vec![];
                let mut active = false;
                for line in fs::read_to_string(&trace).unwrap().lines() {
                    match line {
                        "renew" => renewing = true,
                        "renewed" => renewing = false,
                        "binding" if case == "cont" => {
                            count = 0;
                            active = true;
                        }
                        "markers" => {
                            assert!(!active || counts.is_empty());
                            count = 0;
                            active = true;
                        }
                        "registration" if active && !renewing => count += 1,
                        "continuation" | "endmarkers" if active => {
                            counts.push(count);
                            active = false;
                        }
                        _ => {}
                    }
                }
                println!("routed: {case} {counts:?}");
                if case == "markers" {
                    assert_eq!(counts, [1, 16]);
                    assert_eq!(counts[1] - counts[0], 15, "marker delta {counts:?}");
                } else {
                    // One root check and two checks per component, then a fresh lookup.
                    let depth = workspace.components().count(); // replace leading slash with base128
                    let mut expected = [3 * depth + 2; 7];
                    expected[0] = 128;
                    assert_eq!(counts, expected);
                }
            }
            #[cfg(feature = "descriptor-work")]
            if routed && case == "work" {
                check_work(&fs::read_to_string(trace).unwrap());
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

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_descriptor_identity() {
    compare(&["identity", "handler"], "routed_descriptor_identity");
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_descriptor_work() {
    compare(&["work"], "routed_descriptor_work");
}

// The provider and supervisor append to the same file. Join the two stops
// by operation ID, leaving out writer renewals and work between stops.
#[cfg(feature = "descriptor-work")]
fn check_work(trace: &str) {
    let mut pending = std::collections::HashMap::new();
    let mut current = None;
    let mut renewing = false;
    let mut opens = Vec::new();
    let mut closes = Vec::new();
    let mut stable = Vec::new();
    for line in trace.lines() {
        let (mark, detail) = line.split_once(' ').unwrap_or((line, ""));
        match mark {
            "renew" => renewing = true,
            "renewed" => renewing = false,
            "entry" => current = Some((detail, 0usize, 0usize)),
            "registration" if !renewing => {
                if let Some((_, count, _)) = &mut current {
                    *count += 1;
                }
            }
            "walk" => current.as_mut().unwrap().2 += 1,
            "prepared" => {
                assert!(pending.insert(detail, current.take().unwrap()).is_none());
            }
            "exit" => current = pending.remove(detail),
            "commit" => {
                let Some((call, count, walks)) = current.take() else {
                    continue;
                };
                let (kind, number) = call.split_once(' ').unwrap();
                match kind {
                    "open" => opens.push(count),
                    "close" => closes.push((number, count)),
                    "stat" | "seek" | "read" if opens.len() < 10 => {
                        stable.push((kind, walks, count))
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }
    println!("routed: opens={opens:?} closes={closes:?}");
    println!("routed: stable={stable:?}");
    assert!(!renewing && pending.is_empty());
    assert_eq!(opens.len(), 10);
    assert!(opens.iter().all(|&n| n > 0));
    assert_eq!(closes.len(), 11);
    for (i, (number, _)) in closes.iter().enumerate() {
        assert_eq!(
            *number,
            if (5..9).contains(&i) {
                "399"
            } else {
                "interposer operation 4"
            }
        );
    }
    assert_eq!(stable.len(), 24);
    for group in stable.as_chunks::<6>().0 {
        for (i, (kind, walks, count)) in group.iter().enumerate() {
            assert_eq!(*kind, ["stat", "seek", "read"][i % 3]);
            assert!(*count > 0);
            assert_eq!(
                *walks,
                usize::from(i == 0),
                "{kind} repeated name resolution"
            );
        }
    }
    assert!(
        closes.iter().all(|&(_, count)| count == 0),
        "close submitted storage work"
    );
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_listing_marker_work() {
    compare(&["markers"], "routed_listing_marker_work");
}
#[cfg(feature = "descriptor-work")]
#[test]
fn routed_listing_continuation_work() {
    compare(&["cont"], "routed_listing_continuation_work");
}
