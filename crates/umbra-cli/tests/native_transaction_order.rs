//! Native compatibility coverage; deterministic collision order is tested in supervisor.
#![cfg(target_os = "macos")]
#![allow(dead_code)] // Shared performance helpers expose additional measurement entry points.
#[path = "cleanup_performance_support/child.rs"]
mod child;
#[path = "cleanup_performance_support/config.rs"]
mod config;
#[path = "cleanup_performance_support/manifest.rs"]
mod manifest;
#[path = "cleanup_performance_support/schedule.rs"]
mod schedule;
#[path = "cleanup_performance_support/tree.rs"]
mod tree;
#[path = "cleanup_performance_support/workload.rs"]
mod workload;

use std::os::unix::process::CommandExt;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn native_shape(parent_child: bool) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("SKIP: requires the qualified native runner");
        return;
    }
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let binaries = std::env::var_os("UMBRA_BIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("target/debug"));
    let scratch = tempfile::tempdir().unwrap();
    let fixture = scratch.path().join("tree");
    let source = workspace.join(if parent_child {
        "experiments/fixtures/umbra-fix-311-parent-child.c"
    } else {
        "experiments/fixtures/umbra-fix-299b-performance/tree5.c"
    });
    assert!(Command::new("cc")
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg(source)
        .arg("-o")
        .arg(&fixture)
        .status()
        .unwrap()
        .success());
    let mut artifacts = BTreeMap::new();
    for (role, binary) in [
        ("cli", "umbra"),
        ("platform", "umbra-platform-macos"),
        ("storage", "umbra-storage-local"),
        ("journal", "umbra-journal-file"),
    ] {
        let path = binaries.join(binary);
        assert!(
            path.is_file(),
            "required binary missing: {}",
            path.display()
        );
        artifacts.insert(role.into(), path);
    }
    artifacts.insert("tree5".into(), fixture);
    let selected = manifest::Manifest {
        digest: String::new(),
        artifacts,
    };
    let configuration = config::Config {
        base: scratch.path().join("unused"),
        head: None,
        evidence: scratch.path().to_owned(),
        registry: None,
        head_registry: None,
        workload: config::Workload::NativeTree5,
        session: config::Session::OwnSession,
    };
    let args = workload::prepare(
        &configuration,
        &selected,
        &scratch.path().join("setup"),
        schedule::Build::Head,
    )
    .unwrap();
    let stdout = scratch.path().join("stdout");
    let stderr = scratch.path().join("stderr");
    let mut command = Command::new(&selected.artifacts["cli"]);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::getsid(0) == 1 {
                return Err(std::io::Error::other("own session required"));
            }
            Ok(())
        });
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut owned = child::OwnedChild::new(command.spawn().unwrap(), deadline);
    let status = owned
        .collect_until(deadline)
        .unwrap()
        .expect("native collection deadline");
    let errors = std::fs::read_to_string(stderr).unwrap();
    assert!(status.success(), "CLI {status}: {errors}");
    let output = std::fs::read_to_string(stdout).unwrap();
    let mut records: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    records.sort_by_key(|row| row["root"] != true);
    if !parent_child {
        tree::validate(&records).unwrap();
    } else {
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["root"], true);
        assert_eq!(records[1]["root"], false);
        assert_ne!(records[0]["pid"], records[1]["pid"]);
        let waits = records[0]["collected"].as_array().unwrap();
        assert_eq!(waits.len(), 1);
        assert_eq!(waits[0]["pid"], records[1]["pid"]);
        assert_eq!(waits[0]["waited"], records[1]["pid"]);
        assert_eq!(waits[0]["status"], 0);
    }
    assert!(!errors.contains("transaction pending or recovery required"));
}

#[test]
fn f311_native_tree5() {
    native_shape(false);
}

#[test]
fn f311_native_parent_child() {
    native_shape(true);
}
