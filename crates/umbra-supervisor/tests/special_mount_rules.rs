use umbra_supervisor::special_mount::{is_special, Mount, Rule, SPECIAL_RULES};

#[test]
fn devfs_mount_matches() {
    assert!(is_special(
        &Mount {
            fs_type: b"devfs".to_vec(),
            flags: 0,
            mount_point: b"/dev".to_vec()
        },
        SPECIAL_RULES
    ));
}

#[test]
fn ordinary_volume_does_not_match() {
    assert!(!is_special(
        &Mount {
            fs_type: b"apfs".to_vec(),
            flags: 0,
            mount_point: b"/".to_vec()
        },
        SPECIAL_RULES
    ));
}

#[test]
fn one_line_rule_addition_matches() {
    let rules = &[Rule::FsType(b"devfs"), Rule::MountPoint(b"/fixture")];
    assert!(is_special(
        &Mount {
            fs_type: b"apfs".to_vec(),
            flags: 0,
            mount_point: b"/fixture".to_vec()
        },
        rules
    ));
}
