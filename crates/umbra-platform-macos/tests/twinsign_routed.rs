#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "support/twinsign.rs"]
mod twinsign;
use std::{fs, os::unix::fs::symlink, path::Path};

#[test]
fn twinsign_routed_exec() {
    twinsign::check("exec", false, true);
}

#[test]
fn twinsign_routed_spawn() {
    twinsign::check("spawn", false, true);
}

#[test]
fn twinsign_routed_actions() {
    twinsign::check("action", false, true);
}

#[test]
fn twinsign_routed_link() {
    twinsign::check("exec", true, true);
}

#[test]
fn twinsign_routed_round1_control() {
    twinsign::view("control", true);
}

#[test]
fn twinsign_routed_round1_swap() {
    twinsign::view("overwrite", true);
}

#[test]
fn twinsign_routed_round1_link() {
    twinsign::view("through-link", true);
}

#[test]
fn twinsign_routed_round2_binary() {
    twinsign::view("binary", true);
}

#[test]
fn twinsign_routed_round3_interp_control() {
    twinsign::view("interp-control", true);
}

#[test]
fn twinsign_routed_round3_interp_edit() {
    twinsign::view("interp-edit", true);
}

#[test]
fn twinsign_routed_round3_interp_only() {
    twinsign::view("interp-only", true);
}

#[test]
fn twinsign_routed_round3_directory() {
    twinsign::view("directory", true);
}

fn launch(name: &str, setup: &str, call: &str) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    println!("routed: {name} starting");

    let bin = Path::new(env!("CARGO_BIN_EXE_umbra-platform-macos"))
        .parent()
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let cache = tempfile::tempdir_in(&root).unwrap();
    let empty = root.join("empty");
    fs::create_dir(&empty).unwrap();
    let dir = match setup {
        "searchable" | "refused" => work.join("new"),
        "workspace" => work.clone(),
        "parent" => work.join("absent"),
        "dangling" => {
            // Workspace admission excludes pre-existing symlinks.
            symlink("missing", empty.join("true")).unwrap();
            empty
        }
        _ => empty,
    };
    let out = twinsign::supervised(
        bin,
        &root,
        &work,
        &root.join("state"),
        cache.path(),
        true,
        [
            &bin.join("twinsign"),
            Path::new(&format!("launch-{call}")),
            &dir,
            Path::new(setup),
        ],
    );
    let errors = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<_> = errors
        .lines()
        .filter(|l| l.starts_with("routed:"))
        .collect();
    println!("routed: {setup} {call} {:?} {lines:?}", out.status.code());
    assert!(work.read_dir().unwrap().next().is_none());
    assert!(out.stdout.is_empty());
    let marker = format!("routed: launch {setup} {call}");
    let mut expected = vec![marker.as_str()];
    assert!(
        !errors.contains("twin source"),
        "{}",
        errors.lines().find(|l| l.contains("twin source")).unwrap()
    );
    if setup == "refused" {
        assert_eq!(out.status.code(), Some(1));
        assert!(
            errors
                .lines()
                .any(|l| l.contains("Denied during resolve: script lookup")
                    && l.contains("NFS4ERR 13 at Lookup")),
            "{errors}"
        );
        assert!(!errors.contains("finished:"));
    } else {
        assert!(out.status.success(), "{errors}");
        match call {
            "spawn" => expected.push("routed: spawn returned 2"),
            "exec" => expected.push("routed: exec returned -1 errno 2"),
            _ => {}
        }
        let exits = if matches!(call, "spawn" | "spawnp") {
            expected.extend([
                "routed: true spawn returned 0",
                "routed: true reaped 0, ECHILD",
            ]);
            2
        } else {
            1
        };
        assert!(
            errors.contains(&format!(
                "finished: Some(Code(0)) after {exits} process exits"
            )),
            "{errors}"
        );
    }
    assert_eq!(lines, expected);

    println!("routed: {name} verified");
}

#[test]
fn twinsign_routed_path_spawnp() {
    launch(stringify!(twinsign_routed_path_spawnp), "path", "spawnp");
}

#[test]
fn twinsign_routed_path_execvp() {
    launch(stringify!(twinsign_routed_path_execvp), "path", "execvp");
}

#[test]
fn twinsign_routed_missing_spawn() {
    launch(
        stringify!(twinsign_routed_missing_spawn),
        "outside",
        "spawn",
    );
}

#[test]
fn twinsign_routed_missing_exec() {
    launch(stringify!(twinsign_routed_missing_exec), "outside", "exec");
}

#[test]
fn twinsign_routed_missing_workspace() {
    launch(
        stringify!(twinsign_routed_missing_workspace),
        "workspace",
        "exec",
    );
}

#[test]
fn twinsign_routed_missing_control() {
    launch(
        stringify!(twinsign_routed_missing_control),
        "control",
        "control",
    );
}

#[test]
fn twinsign_routed_missing_parent_spawnp() {
    launch(
        stringify!(twinsign_routed_missing_parent_spawnp),
        "parent",
        "spawnp",
    );
}

#[test]
fn twinsign_routed_missing_dangling_spawnp() {
    launch(
        stringify!(twinsign_routed_missing_dangling_spawnp),
        "dangling",
        "spawnp",
    );
}

#[test]
fn twinsign_routed_created_searchable_spawn() {
    launch(
        stringify!(twinsign_routed_created_searchable_spawn),
        "searchable",
        "spawn",
    );
}

#[test]
fn twinsign_routed_created_searchable_exec() {
    launch(
        stringify!(twinsign_routed_created_searchable_exec),
        "searchable",
        "exec",
    );
}

#[test]
fn twinsign_routed_created_searchable_spawnp() {
    launch(
        stringify!(twinsign_routed_created_searchable_spawnp),
        "searchable",
        "spawnp",
    );
}

#[test]
fn twinsign_routed_created_searchable_execvp() {
    launch(
        stringify!(twinsign_routed_created_searchable_execvp),
        "searchable",
        "execvp",
    );
}

#[test]
fn twinsign_routed_created_refused_spawn() {
    launch(
        stringify!(twinsign_routed_created_refused_spawn),
        "refused",
        "spawn",
    );
}

#[test]
fn twinsign_routed_created_refused_exec() {
    launch(
        stringify!(twinsign_routed_created_refused_exec),
        "refused",
        "exec",
    );
}

#[test]
fn twinsign_routed_created_refused_spawnp() {
    launch(
        stringify!(twinsign_routed_created_refused_spawnp),
        "refused",
        "spawnp",
    );
}

#[test]
fn twinsign_routed_created_refused_execvp() {
    launch(
        stringify!(twinsign_routed_created_refused_execvp),
        "refused",
        "execvp",
    );
}
