#[path = "support/special_mount.rs"]
mod support;
use support::{open, Fixture};
use umbra_core::*;
fn mounts() -> Vec<special_mount::Mount> {
    vec![special_mount::Mount {
        fs_type: b"devfs".to_vec(),
        flags: 0,
        mount_point: b"/dev".to_vec(),
    }]
}
#[test]
fn missing_ordinary_parent_after_dev_traversal() {
    let flags = OpenFlags {
        write: true,
        create: true,
        ..Default::default()
    };
    let mut baseline = Fixture::new(vec![]);
    let mut selected = Fixture::new(mounts());
    let op = open(b"/dev/../ordinary/missing/new", flags);
    let before = baseline.resolve(&op);
    let after = selected.resolve(&op);
    eprintln!("BASELINE={before:?}\nSELECTED={after:?}");
    assert!(matches!(before, Ok(ResolvedAction::Rewrite(_))));
    assert!(
        matches!(after, Ok(ResolvedAction::Rewrite(_))),
        "ordinary create semantics changed"
    );
}

#[test]
fn mutating_whiteout_ancestor_after_dev_traversal() {
    use umbra_overlay::NamespaceSession;
    fn whiteout(f: &mut Fixture) {
        let op = FsOp::Unlink {
            dir: DirRef::Cwd,
            path: BytePath::new(b"/ordinary/file".to_vec()).unwrap(),
            directory: false,
        };
        let action = f.resolve(&op).unwrap();
        let prepared = f
            .overlay
            .prepare(OperationId(uuid::Uuid::new_v4()), &action)
            .unwrap();
        f.overlay
            .observe_result(
                prepared.operation_id,
                &OperationOutcome::Success { return_value: 0 },
            )
            .unwrap();
        f.overlay.commit(prepared.operation_id).unwrap();
    }
    let mut baseline = Fixture::new(vec![]);
    let mut selected = Fixture::new(mounts());
    whiteout(&mut baseline);
    whiteout(&mut selected);
    let op = open(
        b"/dev/../ordinary/file/child",
        OpenFlags {
            write: true,
            ..Default::default()
        },
    );
    let before = baseline.resolve(&op);
    let after = selected.resolve(&op);
    eprintln!("WHITEOUT BASELINE={before:?}\nWHITEOUT SELECTED={after:?}");
    let before = before.unwrap_err();
    let after = after.unwrap_err();
    assert_eq!(before.kind, after.kind);
    assert_eq!(before.errno, after.errno);
    assert_eq!(before.context, after.context);
}

#[test]
fn final_audit_baseline_missing_parent_prepare() {
    use umbra_overlay::NamespaceSession;
    for snapshot in [vec![], mounts()] {
        let mut f = Fixture::new(snapshot);
        let op = open(
            b"/dev/../ordinary/missing/new",
            OpenFlags {
                write: true,
                create: true,
                ..Default::default()
            },
        );
        let action = f.resolve(&op).unwrap();
        let prepared = f
            .overlay
            .prepare(OperationId(uuid::Uuid::new_v4()), &action);
        eprintln!("BASELINE PREPARE={prepared:?}");
        assert!(prepared.is_ok());
        let target = f.shadow_root.join("ordinary/missing/new");
        assert!(target.is_file());
        std::fs::write(&target, b"written").unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"written");
    }
}

fn path(s: &[u8]) -> BytePath {
    BytePath::new(s.to_vec()).unwrap()
}

#[test]
fn ordinary_fallback_operands_match_control() {
    let missing = path(b"/dev/../ordinary/missing/new");
    let file = path(b"/ordinary/file");
    let operations = [
        FsOp::Mkdir {
            dir: DirRef::Cwd,
            path: missing.clone(),
            mode: 0o755,
        },
        FsOp::Rename {
            from_dir: DirRef::Cwd,
            from: file.clone(),
            to_dir: DirRef::Cwd,
            to: missing.clone(),
        },
        FsOp::Rename {
            from_dir: DirRef::Cwd,
            from: missing.clone(),
            to_dir: DirRef::Cwd,
            to: file,
        },
        FsOp::Symlink {
            link_dir: DirRef::Cwd,
            link_name: missing,
            target: path(b"target"),
        },
    ];
    for op in operations {
        let mut baseline = Fixture::new(vec![]);
        let mut selected = Fixture::new(mounts());
        assert_same(&mut baseline, &mut selected, &op, &op);
    }
}

fn assert_same(baseline: &mut Fixture, selected: &mut Fixture, control: &FsOp, op: &FsOp) {
    match (baseline.resolve(control), selected.resolve(op)) {
        (Err(a), Err(b)) => {
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.errno, b.errno);
            assert_eq!(a.context, b.context);
            assert_eq!(a.operation, b.operation);
        }
        (Ok(ResolvedAction::Rewrite(_)), Ok(ResolvedAction::Rewrite(_))) => {}
        (Ok(ResolvedAction::Deny(a)), Ok(ResolvedAction::Deny(b))) => assert_eq!(a, b),
        (a, b) => panic!("control={a:?}, selected={b:?}"),
    }
}

#[test]
fn devfs_link_to_missing_ordinary_parent_matches_control() {
    let mut baseline = Fixture::new(vec![]);
    let mut selected = Fixture::new(mounts());
    std::os::unix::fs::symlink("/ordinary/missing", selected.base_root.join("dev/out")).unwrap();
    let flags = OpenFlags {
        write: true,
        create: true,
        ..Default::default()
    };
    assert_same(
        &mut baseline,
        &mut selected,
        &open(b"/ordinary/missing/new", flags),
        &open(b"/dev/out/new", flags),
    );
}
