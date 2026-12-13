use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::MetadataExt;

#[derive(Debug, PartialEq)]
pub(super) enum Entry {
    Directory,
    Link(PathBuf),
    File(Vec<u8>),
}

pub(super) type Snapshot = BTreeMap<PathBuf, (u32, u64, i64, i64, Entry)>;

pub(super) fn snapshot(root: &Path) -> Snapshot {
    fn walk(path: &Path, entries: &mut Snapshot) {
        let meta = fs::symlink_metadata(path).unwrap();
        let kind = if meta.is_symlink() {
            Entry::Link(fs::read_link(path).unwrap())
        } else if meta.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                walk(&entry.unwrap().path(), entries);
            }
            Entry::Directory
        } else {
            assert!(meta.is_file());
            Entry::File(fs::read(path).unwrap())
        };
        // A temporary addition changes the parent ctime even if removed.
        entries.insert(
            path.into(),
            (
                meta.mode(),
                meta.ino(),
                meta.ctime(),
                meta.ctime_nsec(),
                kind,
            ),
        );
    }
    let mut entries = BTreeMap::new();
    walk(root, &mut entries);
    entries
}

#[test]
fn routed_storage_controls() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("ignored");
    fs::write(&file, b"seed").unwrap();
    let before = snapshot(tmp.path());
    fs::write(file, b"edit").unwrap();
    eprintln!("routed: checking same-length overwrite and failed LOOKUP controls");
    assert_ne!(before, snapshot(tmp.path()));
    let before = snapshot(tmp.path());
    let transient = tmp.path().join("transient");
    fs::write(&transient, b"temporary").unwrap();
    fs::remove_file(transient).unwrap();
    assert_ne!(before, snapshot(tmp.path()));
    slate_c15_absence_oracle_rejects_observation_failures();
}

fn seed(root: &Path, case: &str) {
    fs::create_dir(root).unwrap();
    fs::write(root.join("seed.txt"), b"seed\n").unwrap();
    fs::write(root.join(".ignored"), b"sentinel").unwrap();
    if matches!(case, "deleted" | "recreated") {
        fs::create_dir(root.join("empty")).unwrap();
    }
    if case == "list" {
        fs::write(root.join("hidden"), b"hidden").unwrap();
        for i in 0..96 {
            fs::write(
                root.join(format!("entry-{i:03}-{}", "x".repeat(96))),
                b"base",
            )
            .unwrap();
        }
    }
}

fn answers(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("routed:"))
        .collect()
}

pub(super) fn check_report(run: &Run, files: &[&Path], case: &str) {
    use umbra_core::JournalIntent;
    let (state, records) = journal_records(run);
    assert!(state.clean);
    assert!(journal_records_completion(run));
    let mut created = Vec::new();
    let mut removed = Vec::new();
    let mut writes = 0;
    let mut pending = std::collections::HashSet::new();
    for record in records {
        match record.payload {
            JournalPayload::Prepare { intent } => {
                assert!(pending.insert(record.operation_id));
                match intent {
                    JournalIntent::Create {
                        path,
                        directory: false,
                        ..
                    } => {
                        created.push(path.as_bytes().to_vec());
                    }
                    JournalIntent::Create {
                        directory: true, ..
                    } if matches!(case, "long" | "list" | "shadow" | "recreated") => {}
                    JournalIntent::Unlink { path, .. } => removed.push(path.as_bytes().to_vec()),
                    JournalIntent::Write { length, .. } if length > 0 => writes += 1,
                    other => panic!("unexpected startup mutation {other:?}"),
                }
            }
            JournalPayload::Commit => assert!(pending.remove(&record.operation_id)),
            JournalPayload::Abort { .. } => panic!("unexpected aborted mutation"),
            _ => {}
        }
    }
    let mut expected = files
        .iter()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect::<Vec<_>>();
    created.sort();
    expected.sort();
    eprintln!(
        "routed: {case} journal creates={} writes={writes} removals={}",
        created.len(),
        removed.len()
    );
    assert_eq!(created, expected);
    assert!(writes >= files.len());
    let removed_name = match case {
        "deleted" | "recreated" => Some("empty"),
        "list" => Some("hidden"),
        _ => None,
    };
    let expected_removed = removed_name
        .into_iter()
        .map(|name| run.workspace.join(name).as_os_str().as_bytes().to_vec())
        .collect::<Vec<_>>();
    assert_eq!(removed, expected_removed);
    assert!(pending.is_empty());
}

fn compare(case: &str) {
    // Proof 1 uses the production binaries. The later mutation steps run
    // this same test target with deliberately broken reads or writes.
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let scratch = tmp.path().canonicalize().unwrap();
    let binary = rust_fixture_binary(
        &scratch,
        "umbra-routed-startup",
        "UMBRA_ROUTED_STARTUP_PATH",
    );
    let root = scratch.join("workspace");
    seed(&root, case);
    let native = Command::new(&binary)
        .current_dir(&root)
        .arg(case)
        .arg(root.join("out.txt"))
        .output()
        .unwrap();
    let reference = String::from_utf8(native.stderr).unwrap();
    eprintln!("routed: {case} native {} {reference}", native.status);
    if matches!(case, "overflow" | "unmapped" | "readonly" | "straddle") {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            native.status.signal(),
            Some(if matches!(case, "overflow" | "unmapped") {
                11
            } else {
                10
            })
        );
        let before = snapshot(&root);
        let run = launch_seeded(&scratch, &host, port, &binary, &[case], &[]);
        eprintln!("routed: {case} wrapper {:?} {}", run.status, run.stderr);
        assert_eq!(before, snapshot(&root));
        assert_host_write_root_empty(&run);
        assert_eq!(run.status, Some(1));
        assert!(run.stderr.contains("routed: fault"));
        assert!(!run.stderr.contains("unexpected return"));
        assert!(run.stderr.contains("invalid routed getcwd output"));
        assert!(!run.stderr.contains("cleanup also failed"));
        assert!(f302_shadow_is_absent(&host, port, &shadow_path(&run)));
        let (_, records) = journal_records(&run);
        assert!(!records
            .iter()
            .any(|r| matches!(r.payload, JournalPayload::Prepare { .. })));
        return;
    }
    assert!(native.status.success() && !answers(&reference).is_empty());
    if case == "cwd" {
        let inactive = Command::new(&binary)
            .current_dir(&root)
            .arg(case)
            .arg(root.join("out.txt"))
            .env(
                "DYLD_INSERT_LIBRARIES",
                input("UMBRA_FIX_227_INTERPOSER_PATH").expect("unarmed interposer"),
            )
            .env("DYLD_PRINT_LIBRARIES", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8(inactive.stderr).unwrap();
        eprintln!(
            "routed: inactive cwd {} {:?}",
            inactive.status,
            answers(&stderr)
        );
        assert!(stderr.contains("libumbra_interpose.dylib"));
        assert!(inactive.status.success());
        assert_eq!(answers(&stderr), answers(&reference));
    }
    fs::rename(&root, scratch.join("native")).unwrap();
    seed(&root, case);
    let before = snapshot(&root);
    let mut run = launch_seeded(&scratch, &host, port, &binary, &[case], &[]);
    eprintln!("routed: {case} wrapper {:?} {}", run.status, run.stderr);
    assert_eq!(before, snapshot(&root));
    assert_host_write_root_empty(&run);
    assert_eq!(answers(&run.stderr), answers(&reference));
    for line in answers(&run.stderr) {
        if line.starts_with("routed: getcwd size=") {
            assert!(line.ends_with("guard=true"), "{line}");
        }
    }
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    let mut expected = vec![("out.txt", b"complete".as_slice())];
    if case == "shadow" {
        expected.push(("child/first", b"child bytes"));
    }
    if case == "list" {
        expected.push(("added", b"added bytes"));
    }
    let files: Vec<_> = expected.iter().map(|(name, _)| root.join(name)).collect();
    check_report(
        &run,
        &files.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
        case,
    );
    for (name, bytes) in expected {
        run.destination = root.join(name);
        assert_eq!(
            read_whole_object_through_client(&host, port, &shadow_path(&run)).as_deref(),
            Some(bytes)
        );
    }
    run.destination = root.join("first");
    c15_assert_output_absent(&host, port, &shadow_path(&run), &scratch.join("wrong-cwd"));
}

#[test]
fn routed_getcwd_logical() {
    compare("cwd");
}

#[test]
fn routed_getcwd_long() {
    compare("long");
}
#[test]
fn routed_getcwd_deleted() {
    compare("deleted");
}
#[test]
fn routed_getcwd_recreated() {
    compare("recreated");
}
#[test]
fn routed_getcwd_overflow() {
    compare("overflow");
}
#[test]
fn routed_getcwd_unmapped() {
    compare("unmapped");
}
#[test]
fn routed_getcwd_readonly() {
    compare("readonly");
}
#[test]
fn routed_getcwd_straddle() {
    compare("straddle");
}
#[test]
fn routed_rust_current_dir() {
    compare("rust");
}
#[test]
fn routed_getcwd_shadow() {
    compare("shadow");
}
#[test]
fn routed_directory_iteration() {
    compare("list");
}
#[test]
fn routed_shared_flock() {
    compare("lock");
}
