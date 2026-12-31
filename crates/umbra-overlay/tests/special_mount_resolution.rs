use std::os::unix::ffi::OsStrExt;
use umbra_core::special_mount::{is_special, mount_for_path, Mount, SPECIAL_RULES};
use umbra_core::{BytePath, OpenFlags, ResolvedAction};
#[path = "support/special_mount.rs"]
mod support;
use support::{open, Fixture};

fn read_flags() -> OpenFlags {
    OpenFlags {
        read: true,
        ..OpenFlags::default()
    }
}

fn host_path(action: ResolvedAction) -> Vec<u8> {
    match action {
        ResolvedAction::LocalHost(physical) => {
            assert_eq!(physical.paths.len(), 1);
            physical.paths[0].path.0.as_bytes().to_vec()
        }
        other => panic!("expected local host action, got {other:?}"),
    }
}

fn mounts() -> Vec<Mount> {
    vec![
        Mount {
            fs_type: b"apfs".to_vec(),
            flags: 0,
            mount_point: b"/".to_vec(),
        },
        Mount {
            fs_type: b"devfs".to_vec(),
            flags: 0,
            mount_point: b"/dev".to_vec(),
        },
        Mount {
            fs_type: b"apfs".to_vec(),
            flags: 0,
            mount_point: b"/dev/ordinary".to_vec(),
        },
    ]
}

#[test]
fn mount_prefix_component_boundary() {
    let mounts = mounts();
    for path in [b"/device".as_slice(), b"/devil/file", b"/de"] {
        let mount = mount_for_path(&mounts, path).unwrap();
        assert_eq!(mount.mount_point, b"/");
        assert!(!is_special(mount, SPECIAL_RULES));
    }
    for path in [b"/dev".as_slice(), b"/dev/urandom"] {
        assert!(is_special(
            mount_for_path(&mounts, path).unwrap(),
            SPECIAL_RULES
        ));
    }
}

#[test]
fn ordinary_nested_mount_overrides_special() {
    let mut mounts = mounts();
    // Ordering does not confer ownership: the longest boundary must win.
    for _ in 0..mounts.len() {
        for path in [b"/dev/ordinary".as_slice(), b"/dev/ordinary/file"] {
            let mount = mount_for_path(&mounts, path).unwrap();
            assert_eq!(mount.mount_point, b"/dev/ordinary");
            assert!(!is_special(mount, SPECIAL_RULES));
        }
        assert!(is_special(
            mount_for_path(&mounts, b"/dev/ordinary-sibling").unwrap(),
            SPECIAL_RULES
        ));
        mounts.rotate_left(1);
    }
}

#[test]
fn special_parent_traversal_returns_overlay() {
    let mut f = Fixture::new(mounts());
    let action = f
        .resolve(&open(b"/dev/../ordinary/file", read_flags()))
        .unwrap();
    assert!(matches!(action, ResolvedAction::Rewrite(_)));
}

#[test]
fn ordinary_shadow_link_enters_special() {
    let mut f = Fixture::new(mounts());
    f.shadow_link(b"/ordinary/link", b"/dev/urandom");
    let before = f.record_count();
    assert_eq!(
        host_path(f.resolve(&open(b"/ordinary/link", read_flags())).unwrap()),
        b"/dev/urandom"
    );
    assert_eq!(f.record_count(), before);
}

#[test]
fn tracked_cwd_relative_special_path() {
    let mut f = Fixture::new(mounts());
    f.process.cwd = BytePath::new(b"/dev".to_vec()).unwrap();
    assert_eq!(
        host_path(f.resolve(&open(b"urandom", read_flags())).unwrap()),
        b"/dev/urandom"
    );
}

#[test]
fn native_decision_has_no_operation_records() {
    let mut f = Fixture::new(mounts());
    let before = f.record_count();
    let flags = OpenFlags {
        write: true,
        ..OpenFlags::default()
    };
    assert_eq!(
        host_path(f.resolve(&open(b"/dev/null", flags)).unwrap()),
        b"/dev/null"
    );
    assert_eq!(f.record_count(), before);
}

#[test]
fn descriptor_alias_terminal_keeps_program_identity() {
    let mut f = Fixture::new(mounts());
    assert_eq!(
        host_path(f.resolve(&open(b"/dev/fd/12345", read_flags())).unwrap()),
        b"/dev/fd/12345"
    );
    assert!(f.process.fds.is_empty());
}

#[test]
fn descriptor_alias_suffix_uses_existing_resolution() {
    let paths = [
        b"/dev/fd/12345/child".as_slice(),
        b"/dev/fd/12345/../child",
        b"/dev/fd/12345/./child",
        b"/dev/fd/12345/",
    ];
    for path in paths {
        let mut selected = Fixture::new(mounts());
        let mut ordinary = Fixture::new(vec![]);
        let left = selected.resolve(&open(path, read_flags()));
        let right = ordinary.resolve(&open(path, read_flags()));
        assert!(!matches!(left, Ok(ResolvedAction::LocalHost(_))));
        match (left, right) {
            (Err(a), Err(b)) => {
                assert_eq!(a.kind, b.kind);
                assert_eq!(a.errno, b.errno);
            }
            (a, b) => panic!("expected baseline failure for descriptor suffix: {a:?} {b:?}"),
        }
    }
}

fn path(value: &[u8]) -> BytePath {
    BytePath::new(value.to_vec()).unwrap()
}
fn rename(from: &[u8], to: &[u8]) -> umbra_core::FsOp {
    umbra_core::FsOp::Rename {
        from_dir: umbra_core::DirRef::Cwd,
        from: path(from),
        to_dir: umbra_core::DirRef::Cwd,
        to: path(to),
    }
}
fn link(from: &[u8], to: &[u8]) -> umbra_core::FsOp {
    umbra_core::FsOp::Link {
        from_dir: umbra_core::DirRef::Cwd,
        from: path(from),
        to_dir: umbra_core::DirRef::Cwd,
        to: path(to),
        follow: false,
    }
}
fn assert_same_error(
    actual: umbra_core::Result<ResolvedAction>,
    baseline: umbra_core::Result<ResolvedAction>,
) {
    let actual = actual.unwrap_err();
    let baseline = baseline.unwrap_err();
    assert_eq!(actual.kind, baseline.kind);
    assert_eq!(actual.errno, baseline.errno);
}
#[test]
fn boundary_ordinary_source_error_before_special_destination_error() {
    let mut f = Fixture::new(mounts());
    let before = f.record_count();
    let baseline = f.resolve(&open(b"/ordinary/missing", read_flags()));
    let actual = f.resolve(&rename(b"/ordinary/missing", b"/dev/missing/child"));
    assert_same_error(actual, baseline);
    assert_eq!(f.record_count(), before);
}
#[test]
fn boundary_ordinary_destination_error_before_special_source_error() {
    let mut f = Fixture::new(mounts());
    let baseline = f.resolve(&open(b"/ordinary/missing/child", read_flags()));
    let actual = f.resolve(&rename(b"/dev/missing/child", b"/ordinary/missing/child"));
    assert_same_error(actual, baseline);
}
#[test]
fn boundary_rename_ordinary_error_precedes_exdev() {
    let mut f = Fixture::new(mounts());
    let baseline = f.resolve(&open(b"/ordinary/missing", read_flags()));
    let actual = f.resolve(&rename(b"/ordinary/missing", b"/dev/null"));
    assert_same_error(actual, baseline);
}
#[test]
fn boundary_link_minimal_lookup_and_ordinary_unsupported() {
    let mut f = Fixture::new(mounts());
    let baseline = f.resolve(&open(b"/ordinary/missing", read_flags()));
    let actual = f.resolve(&link(b"/ordinary/missing", b"/dev/missing/child"));
    assert_same_error(actual, baseline);
    let baseline = f.resolve(&open(b"/ordinary/missing/child", read_flags()));
    let actual = f.resolve(&link(b"/dev/missing/child", b"/ordinary/missing/child"));
    assert_same_error(actual, baseline);
    assert_eq!(
        f.resolve(&link(b"/ordinary/file", b"/ordinary/new"))
            .unwrap_err()
            .kind,
        umbra_core::ErrorKind::UnsupportedCapability
    );
}
#[test]
fn boundary_rename_link_no_records_or_shadow() {
    let mut f = Fixture::new(mounts());
    let before = f.snapshot();
    let mutations = f.mutation_count();
    let records = f.record_count();
    for op in [
        rename(b"/ordinary/file", b"/dev/missing/child"),
        rename(b"/dev/missing/child", b"/ordinary/new"),
        link(b"/ordinary/file", b"/dev/missing/child"),
        link(b"/dev/missing/child", b"/ordinary/new"),
    ] {
        assert_eq!(
            f.resolve(&op).unwrap(),
            ResolvedAction::Deny(umbra_core::Errno(18))
        );
        assert_eq!(f.snapshot(), before);
        assert_eq!(f.mutation_count(), mutations);
        assert_eq!(f.record_count(), records);
    }
}
#[test]
fn both_special_rename_link_two_operands() {
    let mut f = Fixture::new(mounts());
    for op in [
        rename(b"/dev/null", b"/dev/new"),
        link(b"/dev/null", b"/dev/new"),
    ] {
        match f.resolve(&op).unwrap() {
            ResolvedAction::LocalHost(physical) => {
                assert_eq!(physical.operation, op);
                assert_eq!(physical.paths.len(), 2);
                assert_eq!(physical.paths[0].operand, umbra_core::PathOperand::Source);
                assert_eq!(
                    physical.paths[1].operand,
                    umbra_core::PathOperand::Destination
                );
                assert_eq!(physical.paths[0].path.0.as_bytes(), b"/dev/null");
                assert_eq!(physical.paths[1].path.0.as_bytes(), b"/dev/new");
            }
            other => panic!("expected native pair, got {other:?}"),
        }
    }
}
#[test]
fn native_decision_has_no_shadow_effects() {
    let mut f = Fixture::new(mounts());
    let before = f.snapshot();
    let mutations = f.mutation_count();
    for op in [
        open(
            b"/dev/null",
            OpenFlags {
                write: true,
                ..OpenFlags::default()
            },
        ),
        open(
            b"/dev/new",
            OpenFlags {
                write: true,
                create: true,
                ..OpenFlags::default()
            },
        ),
    ] {
        assert!(matches!(
            f.resolve(&op).unwrap(),
            ResolvedAction::LocalHost(_)
        ));
        assert_eq!(f.snapshot(), before);
        assert_eq!(f.mutation_count(), mutations);
    }
}
#[test]
fn nofollow_and_exclusive_preserve_final_link() {
    let mut f = Fixture::new(mounts());
    f.shadow_link(b"/ordinary/link", b"/dev/urandom");
    let op = umbra_core::FsOp::Stat {
        dir: umbra_core::DirRef::Cwd,
        path: path(b"/ordinary/link"),
        follow: false,
    };
    assert!(!matches!(f.resolve(&op), Ok(ResolvedAction::LocalHost(_))));
    let flags = OpenFlags {
        read: true,
        create: true,
        exclusive: true,
        ..OpenFlags::default()
    };
    assert!(!matches!(
        f.resolve(&open(b"/ordinary/link", flags)),
        Ok(ResolvedAction::LocalHost(_))
    ));
}
#[test]
fn missing_leaf_and_trailing_directory() {
    let mut f = Fixture::new(mounts());
    for name in [
        b"/dev/new".as_slice(),
        b"/dev/missing/child",
        b"/dev/urandom/",
        b"/dev/urandom/..",
    ] {
        // Native execution must retain the invalid suffix so the kernel owns errno.
        assert_eq!(
            host_path(f.resolve(&open(name, read_flags())).unwrap()),
            name
        );
    }
}

#[test]
fn native_failure_then_ordinary_mutation() {
    let mut f = Fixture::new(mounts());
    let before = f.record_count();
    let action = f
        .resolve(&open(b"/dev/urandom/child", read_flags()))
        .unwrap();
    assert_eq!(host_path(action), b"/dev/urandom/child");
    // The supervisor sends this to the kernel without prepare/observe/commit.
    // After that native failure, the next ordinary transaction remains usable.
    assert_eq!(f.record_count(), before);
    f.ordinary_write(b"/ordinary/new", b"durable");
    assert_eq!(
        std::fs::read(f.shadow_root.join("ordinary/new")).unwrap(),
        b"durable"
    );
    assert!(f
        .operation_records()
        .iter()
        .any(|r| matches!(r, umbra_core::JournalPayload::Prepare { .. })));
    assert!(f
        .operation_records()
        .iter()
        .any(|r| matches!(r, umbra_core::JournalPayload::Commit)));
}
#[test]
fn special_link_returns_to_overlay() {
    let mut f = Fixture::new(mounts());
    std::os::unix::fs::symlink("/ordinary/file", f.base_root.join("dev/outside")).unwrap();
    f.ordinary_write(b"/ordinary/file", b"shadow");
    let action = f.resolve(&open(b"/dev/outside", read_flags())).unwrap();
    let ResolvedAction::Rewrite(physical) = action else {
        panic!("expected ordinary shadow")
    };
    assert_eq!(
        std::fs::read(std::path::Path::new(std::ffi::OsStr::from_bytes(
            physical.paths[0].path.0.as_bytes()
        )))
        .unwrap(),
        b"shadow"
    );
}

#[test]
fn boundary_uses_ordinary_path_after_special_link() {
    let mut f = Fixture::new(mounts());
    std::os::unix::fs::symlink("/ordinary", f.base_root.join("dev/outside")).unwrap();
    f.ordinary_write(b"/ordinary/file", b"shadow");
    for operation in [
        rename(b"/dev/outside/file", b"/dev/null"),
        rename(b"/dev/null", b"/dev/outside/new"),
        link(b"/dev/outside/file", b"/dev/null"),
        link(b"/dev/null", b"/dev/outside/new"),
    ] {
        assert!(matches!(
            f.resolve(&operation).unwrap(),
            ResolvedAction::Deny(umbra_core::Errno(18))
        ));
    }
}

#[test]
fn ordinary_rename_accepts_operands_after_special_link() {
    let mut f = Fixture::new(mounts());
    std::os::unix::fs::symlink("/ordinary", f.base_root.join("dev/outside")).unwrap();
    f.ordinary_write(b"/ordinary/file", b"shadow");
    let expected = f
        .resolve(&rename(b"/ordinary/file", b"/ordinary/new"))
        .unwrap();
    let actual = f
        .resolve(&rename(b"/dev/outside/file", b"/dev/outside/new"))
        .unwrap();
    let (ResolvedAction::Rewrite(actual), ResolvedAction::Rewrite(expected)) = (actual, expected)
    else {
        panic!("ordinary rename must prepare a shadow rewrite");
    };
    assert_eq!(actual.paths, expected.paths);
}

#[test]
fn special_link_loop_answers_eloop_without_effects() {
    let mut f = Fixture::new(mounts());
    std::os::unix::fs::symlink("/dev/loop", f.base_root.join("dev/loop")).unwrap();
    let records = f.record_count();
    let mutations = f.mutation_count();
    assert!(matches!(
        f.resolve(&open(b"/dev/loop", read_flags())).unwrap(),
        ResolvedAction::Deny(umbra_core::Errno(62))
    ));
    assert_eq!(f.record_count(), records);
    assert_eq!(f.mutation_count(), mutations);
}

#[test]
fn special_link_missing_ordinary_target_can_be_created_in_shadow() {
    let mut f = Fixture::new(mounts());
    std::os::unix::fs::symlink("/ordinary/new", f.base_root.join("dev/outside")).unwrap();
    let flags = OpenFlags {
        write: true,
        create: true,
        ..OpenFlags::default()
    };
    let ResolvedAction::Rewrite(physical) = f.resolve(&open(b"/dev/outside", flags)).unwrap()
    else {
        panic!("ordinary create must use the shadow");
    };
    assert!(physical.paths[0]
        .path
        .0
        .as_bytes()
        .ends_with(b"/ordinary/new"));
    assert!(!f.base_root.join("ordinary/new").exists());
}

#[test]
fn native_resume_replay_has_nothing_to_restore() {
    let mut f = Fixture::new(mounts());
    let records = f.record_count();
    let mutations = f.mutation_count();
    assert_eq!(
        host_path(f.resolve(&open(b"/dev/null", read_flags())).unwrap()),
        b"/dev/null"
    );
    assert_eq!(f.record_count(), records);
    assert_eq!(f.mutation_count(), mutations);
    f.ordinary_write(b"/ordinary/durable", b"kept");
    let before = f.snapshot();
    let records = f.record_count();
    let mut f = f.resume(mounts());
    assert_eq!(f.snapshot(), before);
    assert_eq!(f.record_count(), records);
    assert_eq!(
        std::fs::read(f.shadow_root.join("ordinary/durable")).unwrap(),
        b"kept"
    );
    assert_eq!(
        host_path(f.resolve(&open(b"/dev/null", read_flags())).unwrap()),
        b"/dev/null"
    );
    // A resumed session receives its new snapshot rather than persisting the old one.
    let mut f = f.resume(vec![]);
    assert!(matches!(
        f.resolve(&open(b"/dev/null", read_flags())).unwrap(),
        ResolvedAction::Rewrite(_)
    ));
}
#[test]
fn routed_device_freezes_relative_link_target_before_handoff() {
    use umbra_core::{RoutedRequest, TracedFd};
    use umbra_overlay::NamespaceSession;

    let mut f = Fixture::with_routing(mounts(), true);
    let link = f.base_root.join("dev/input");
    std::os::unix::fs::symlink("/dev/null", &link).unwrap();
    let before = f.record_count();
    f.overlay
        .set_routed_request(RoutedRequest {
            descriptor: Some(Ok(TracedFd(10000))),
            read_buffer: None,
            ..RoutedRequest::default()
        })
        .unwrap();
    let action = f.resolve(&open(b"dev/input", read_flags())).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink("/ordinary/file", &link).unwrap();
    assert_eq!(host_path(action), b"/dev/null");
    assert_eq!(f.record_count(), before);
    assert_eq!(f.mutation_count(), 0);
}

#[test]
fn local_only_gate_preserves_routed_behavior() {
    use umbra_core::{RoutedRequest, TracedFd};
    use umbra_overlay::NamespaceSession;
    let mut f = Fixture::new(mounts());
    f.overlay
        .set_routed_request(RoutedRequest {
            descriptor: Some(Ok(TracedFd(10000))),
            read_buffer: None,
            ..RoutedRequest::default()
        })
        .unwrap();
    let action = f.resolve(&open(b"/dev/null", read_flags())).unwrap();
    assert!(!matches!(action, ResolvedAction::LocalHost(_)));
}

#[test]
fn ordinary_notfound_and_special_entry_unchanged() {
    let mut selected = Fixture::new(mounts());
    let mut baseline = Fixture::new(vec![]);
    for name in [b"/ordinary/missing".as_slice(), b"/ordinary/socket"] {
        let op = open(name, read_flags());
        assert_same_error(selected.resolve(&op), baseline.resolve(&op));
    }
}
