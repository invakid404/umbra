//! One fresh local run per starting directory, including a later plain child.
#![cfg(target_os = "macos")]

use std::env;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};

fn provider(bin: &Path, name: &str, capabilities: &[&str], options: Option<Value>) -> Value {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(name)
        .join("provider.json");
    let mut desc: Value = serde_json::from_slice(&fs::read(source).unwrap()).unwrap();
    let executable = bin.join(name);
    assert!(executable.is_absolute() && executable.is_file());
    desc["executable"] = json!(executable.as_os_str().as_bytes());
    desc["capabilities"] = json!(capabilities);
    desc["options"] = json!(options
        .map(|o| serde_json::to_vec(&o).unwrap())
        .unwrap_or_default());
    desc
}

// Include directory change times to catch short-lived entries even when the
// child removes them before exit. Never walk the run's store.
fn host(work: &Path) -> Vec<String> {
    let mut state = Vec::new();
    for name in [
        "",
        "src",
        "src/base",
        "parent-only",
        "old",
        "../locked",
        "../host-link",
    ] {
        let path = work.join(name);
        let m = path.symlink_metadata().unwrap();
        let mut entries = Vec::new();
        if m.is_dir() && name != "../locked" {
            entries = fs::read_dir(path)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            entries.sort();
        }
        state.push(format!(
            "{name} {} {}.{} {}.{} {entries:?}",
            m.ino(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        ));
    }
    state
}

fn check(mode: &str) {
    if env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let bin = std::path::PathBuf::from(env::var_os("UMBRA_CHDIR_BIN").unwrap());
    let fixture = env::var_os("UMBRA_CHDIR_FIXTURE").unwrap();
    let temp = tempfile::tempdir_in(
        env::var_os("UMBRA_CHDIR_SCRATCH").unwrap_or_else(|| env::temp_dir().into_os_string()),
    )
    .unwrap();
    let root = temp.path().canonicalize().unwrap();
    let work = root.join("workspace");
    fs::create_dir_all(work.join("src")).unwrap();
    fs::create_dir(work.join("old")).unwrap();
    fs::create_dir(work.join("../locked")).unwrap();
    let mode_bits = if mode.starts_with("review_owner_") {
        fs::create_dir(work.join("../locked/child")).unwrap();
        0o401
    } else {
        0o000
    };
    fs::set_permissions(
        work.join("../locked"),
        fs::Permissions::from_mode(mode_bits),
    )
    .unwrap();
    fs::write(work.join("src/base"), "base").unwrap();
    fs::write(work.join("parent-only"), "parent").unwrap();
    symlink("workspace/src", work.join("../host-link")).unwrap();
    let runtime = env::var_os("UMBRA_CHDIR_RUNTIME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.clone())
        .canonicalize()
        .unwrap();
    let reading = format!(
        "{}-{mode}",
        env::var("UMBRA_CHDIR_READING").unwrap_or_else(|_| "ci".into())
    );
    let store = runtime.join("runtime-stores").join(&reading);
    let cache = runtime.join("runtime-caches").join(&reading);
    for dir in [&store, &cache] {
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        fs::create_dir(dir).unwrap();
    }
    let registry = root.join("registry.json");
    let providers = json!({"timeout_ms":29999,"providers":{
        "platform": provider(&bin,"umbra-platform-macos", &["sandboxed-stopped-launch-v1","experimental-syscall-rewrite-v1"],Some(json!({"twin_cache":cache}))),
        "storage": provider(&bin,"umbra-storage-local", &["local-development-v1","experimental-open-rewrite-v1"],Some(json!(store.as_os_str().as_bytes()))),
        "journal": provider(&bin,"umbra-journal-file", &[],None)
    }});
    fs::write(&registry, serde_json::to_vec(&providers).unwrap()).unwrap();
    let before = host(&work);
    let output = Command::new(bin.join("umbra"))
        .arg("run")
        .arg("--registry")
        .arg(registry)
        .arg("--workspace")
        .arg(&work)
        .args([
            "--local-dev",
            "--experimental",
            "--inherit-env",
            "HOME",
            "--inherit-env",
            "PATH",
            "--",
        ])
        .arg(fixture)
        .arg(mode)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let after = host(&work);
    println!(
        "chdir: {mode} exit={} before={before:?} after={after:?}",
        output.status
    );
    print!("{stdout}");
    for line in stderr.lines() {
        println!("chdir: {line}");
    }
    fs::set_permissions(work.join("../locked"), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(before, after);
    if mode == "fd" {
        assert!(!output.status.success() && stderr.contains("spawn unsupported action FCHDIR"));
        return;
    }
    assert!(output.status.success() && stdout.contains(&format!("chdir: PASS {mode}")));
    assert!(stderr.contains("after 3 process exits"));
    let children: Vec<_> = stdout
        .lines()
        .filter_map(|s| {
            s.strip_prefix("chdir: child kernel=")?
                .split_once(" getcwd=")
                .map(|(p, _)| p)
        })
        .collect();
    let run = stderr
        .lines()
        .find_map(|s| s.strip_prefix("umbra: run ")?.strip_suffix(" prepared"))
        .unwrap();
    let shadow = store
        .join(run)
        .join("root")
        .join(work.strip_prefix("/").unwrap());
    let expected = match mode {
        "plain_warm" | "two" => work.clone(),
        "made" | "made_absolute" => shadow.join("made"),
        "recreated" => shadow.join("old"),
        "long" => shadow.join(vec!["x".repeat(150); 5].join("/")),
        _ => work.join("src"),
    };
    assert_eq!(
        children,
        [expected.to_str().unwrap(), work.to_str().unwrap()]
    );
}

macro_rules! cases {
    ($($name:ident),*) => { $(#[test] fn $name(){check(stringify!($name).strip_prefix("chdir_").unwrap());})* };
}
cases!(
    chdir_existing_abs,
    chdir_existing_rel,
    chdir_existing_abs_warm,
    chdir_existing_rel_warm,
    chdir_plain_warm,
    chdir_made,
    chdir_made_absolute,
    chdir_missing,
    chdir_file,
    chdir_fd,
    chdir_hidden,
    chdir_recreated,
    chdir_empty,
    chdir_intermediate,
    chdir_denied,
    chdir_denied_store,
    chdir_denied_parent,
    chdir_link,
    chdir_host_link,
    chdir_loop,
    chdir_long,
    chdir_two,
    chdir_first_failure,
    chdir_second_failure,
    chdir_bad_dup_first,
    chdir_bad_dup_last,
    chdir_review_root,
    chdir_review_missing_parent,
    chdir_review_owner_parent,
    chdir_review_owner_child,
    chdir_review_device,
    chdir_review_device_child,
    chdir_review_device_dup,
    chdir_review_component,
    chdir_review_component_warm,
    chdir_component_1023,
    chdir_component_1023_warm
);
