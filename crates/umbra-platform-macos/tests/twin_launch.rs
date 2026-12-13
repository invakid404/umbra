#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use serde_json::{json, Value};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::{env, fs};

fn launch(case: &str, required: &[&str]) {
    if env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let workspace = dir.join("workspace");
    let store = dir.join("store");
    let cache = dir.join("cache");
    for path in [&workspace, &store, &cache] {
        fs::create_dir(path).unwrap();
    }
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let release = crates.parent().unwrap().join("target/release");
    let provider = |name: &str, caps: &[&str], options: Option<Value>| {
        let mut d: Value =
            serde_json::from_slice(&fs::read(crates.join(name).join("provider.json")).unwrap())
                .unwrap();
        d["executable"] = json!(release.join(name).as_os_str().as_bytes());
        d["capabilities"] = json!(caps);
        d["options"] = json!(options
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default());
        d
    };
    let registry = dir.join("registry.json");
    let config = json!({"timeout_ms":29999,"providers":{
        "platform": provider("umbra-platform-macos", &["sandboxed-stopped-launch-v1","experimental-syscall-rewrite-v1"],Some(json!({"twin_cache":cache}))),
        "storage": provider("umbra-storage-local", &["local-development-v1","experimental-open-rewrite-v1"],Some(json!(store.as_os_str().as_bytes()))),
        "journal": provider("umbra-journal-file", &[],None)
    }});
    fs::write(&registry, serde_json::to_vec(&config).unwrap()).unwrap();
    let mut cmd = Command::new(
        env::var_os("UMBRA_TWIN_CLI")
            .map(Into::into)
            .unwrap_or_else(|| release.with_file_name("debug").join("umbra")),
    );
    cmd.args(["run", "--registry"])
        .arg(registry)
        .arg("--workspace")
        .arg(workspace)
        .args([
            "--local-dev",
            "--experimental",
            "--inherit-env",
            "HOME",
            "--inherit-env",
            "PATH",
            "--",
        ]);
    if case == "bash" || case == "sh" {
        cmd.arg(format!("/bin/{case}"))
            .arg("-c")
            .arg(format!("echo twin: {case} ok"));
    } else {
        let target = dir.join("program");
        if case.starts_with("dangling") {
            symlink(dir.join("absent"), &target).unwrap();
        }
        if case.starts_with("denied") {
            fs::copy("/usr/bin/true", &target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        }
        cmd.arg(env::var_os("UMBRA_TWIN_FIXTURE").unwrap())
            .arg(case.rsplit('_').next().unwrap())
            .arg(target);
    }
    let output = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    println!("twin: {case} {}\n{stdout}", output.status);
    for line in String::from_utf8_lossy(&output.stderr).lines() {
        eprintln!("twin: {line}");
    }
    assert!(output.status.success());
    for line in required {
        assert!(stdout.lines().any(|s| s == *line), "missing {line}");
    }
}

#[test]
fn twin_bash_runs() {
    launch("bash", &["twin: bash ok"]);
}
#[test]
fn twin_sh_runs() {
    launch("sh", &["twin: sh ok"]);
}
#[test]
fn twin_missing_spawn_continues() {
    launch(
        "missing_spawn",
        &[
            "twin: spawn plain 2",
            "twin: spawn actions 2",
            "twin: next launch",
        ],
    );
}
#[test]
fn twin_missing_exec_continues() {
    launch("missing_exec", &["twin: exec 2", "twin: next launch"]);
}
#[test]
fn twin_dangling_spawn_continues() {
    launch(
        "dangling_spawn",
        &[
            "twin: spawn plain 2",
            "twin: spawn actions 2",
            "twin: next launch",
        ],
    );
}
#[test]
fn twin_dangling_exec_continues() {
    launch("dangling_exec", &["twin: exec 2", "twin: next launch"]);
}
#[test]
fn twin_spawnp_search_continues() {
    launch("spawnp", &["twin: next launch"]);
}
#[test]
fn twin_execvp_search_continues() {
    launch("execvp", &["twin: next launch"]);
}
#[test]
fn twin_nonexecutable_stays_denied() {
    launch(
        "denied_spawn13",
        &[
            "twin: spawn plain 13",
            "twin: spawn actions 13",
            "twin: next launch",
        ],
    );
    launch("denied_exec13", &["twin: exec 13", "twin: next launch"]);
}
