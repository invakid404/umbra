#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::{collections::BTreeSet, fs, os::unix::ffi::OsStrExt, path::Path, process::Command};

fn verify_resumes(log: &str, writers: usize) {
    let mut lines = log
        .lines()
        .filter_map(|line| line.strip_prefix("routed: resume "));
    let (connection, waiter) = lines
        .find_map(|l| l.split_once(" parked "))
        .expect("parked wait");
    let prefix = format!("{connection} ");
    let mut expected = None;
    let mut largest = 0;
    let mut probe = false;
    let mut window = None;
    // One window opens on the waiter: the question which signals are pending on it, at the
    // start of its wait, before anything else runs.
    let mut questions = 0;
    for event in lines.filter_map(|l| l.strip_prefix(&prefix)) {
        if event == "probe" {
            assert!(!probe && expected.is_none() && window.is_none());
            probe = true;
        } else if let Some(thread) = event.strip_prefix("window ") {
            assert!(!probe && expected.is_none() && window.is_none());
            if thread == waiter {
                questions += 1;
                assert_eq!(
                    (questions, largest),
                    (1, 0),
                    "a second window on the waiter"
                );
            }
            window = Some(thread);
        } else if event == "wake" {
            assert!(!probe && expected.is_none() && window.is_none());
            assert_eq!(largest > 1024, writers == 144);
            assert!(largest > 0);
            assert_eq!(questions, 1, "the question at the start of the wait");
            return;
        } else if let Some(list) = event.strip_prefix("list ") {
            let mut ids = list.split(',').collect::<BTreeSet<_>>();
            assert!(ids.remove(waiter));
            if std::mem::take(&mut probe) {
                continue;
            }
            assert!(window.is_none());
            if largest == 0 {
                assert!(ids.len() >= writers);
            }
            assert!(expected.replace(ids).is_none());
        } else {
            let cmd = event.strip_prefix("sent ").unwrap();
            if let Some(thread) = window.take() {
                assert_eq!(cmd, format!("vCont;c:{thread}"));
                continue;
            }
            let mut ids = expected.take().expect("one command per thread list");
            for (i, entry) in cmd
                .strip_prefix("vCont;")
                .expect("no general continue")
                .split(';')
                .enumerate()
            {
                let (action, thread) = entry.split_once(':').unwrap();
                assert!(
                    action == "c"
                        || (i == 0
                            && action.starts_with('C')
                            && action.len() == 3
                            && action[1..].bytes().all(|b| b.is_ascii_hexdigit()))
                );
                assert!(ids.remove(thread), "{entry}");
            }
            assert!(ids.is_empty(), "missing: {ids:?}");
            largest = largest.max(cmd.len());
        }
    }
    panic!("missing wake");
}

fn run(writers: usize, name: &str) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let fixture = std::env::var("UMBRA_NFS_RAW_FIXTURE").unwrap();
    let (host, port) = fixture.rsplit_once(':').unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let program = root.join("park-resume");
    assert!(Command::new("cc")
        .args(["-O2", "-o"])
        .arg(&program)
        .arg(repo.join("experiments/fixtures/park-resume.c"))
        .status()
        .unwrap()
        .success());
    let descriptor = |name: &str, caps: &[&str], options: Vec<u8>| {
        let mut d: Value = serde_json::from_slice(
            &fs::read(repo.join("crates").join(name).join("provider.json")).unwrap(),
        )
        .unwrap();
        d["executable"] = json!(repo.join("target/debug").join(name).as_os_str().as_bytes());
        d["capabilities"] = json!(caps);
        d["options"] = json!(options);
        d
    };
    let storage = json!({"host":host.as_bytes(),"port":port.parse::<u16>().unwrap(),"export":b"umbra","run_parent":b"runs","root_anchor":b"root","control_anchor":b"control","deadline":{"millis":10000}});
    let registry = json!({"timeout_ms":14999,"providers":{
        "platform":descriptor("umbra-platform-macos", &["sandboxed-stopped-launch-v1","experimental-syscall-rewrite-v1","experimental-userspace-interpose-v1"],serde_json::to_vec(&json!({"twin_cache":root.join("twins")})).unwrap()),
        "journal":descriptor("umbra-journal-file",&[],vec![]),
        "storage":descriptor("umbra-storage-nfs-userspace", &["userspace-nfsv4-v1","experimental-userspace-routing-v1"],serde_json::to_vec(&storage).unwrap())
    }});
    let path = root.join("registry.json");
    fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_umbra"))
        .env("UMBRA_PARK_HELPER", "park-resume")
        .args(["run", "--registry"])
        .arg(path)
        .arg("--workspace")
        .arg(workspace)
        .arg("--state-dir")
        .arg(root.join("state"))
        .args(["--experimental", "--"])
        .arg(program)
        .arg(writers.to_string())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    verify_resumes(&log, writers);
    eprintln!("routed: {name} verified");
}
#[test]
fn routed_park_large_resume() {
    run(144, "routed_park_large_resume");
}
#[test]
fn routed_park_small_resume() {
    run(3, "routed_park_small_resume");
}
