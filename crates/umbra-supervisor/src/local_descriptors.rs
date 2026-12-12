//! Local directory records are usable only against a live kernel identity.
use std::collections::BTreeMap;
use umbra_core::{FdState, TracedFd};

use umbra_core::DescriptorIdentity as Identity;

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub identity: Identity,
    pub descriptor: FdState,
}

/// The kernel identity may select only a path already recorded by Umbra.
/// Conflicting paths are refused, including a conflict at the original number.
pub(crate) fn select(
    records: &BTreeMap<TracedFd, Record>,
    _fd: TracedFd,
    live: Identity,
) -> Option<FdState> {
    let mut matching = records.values().filter(|record| record.identity == live);
    let first = matching.next()?;
    if matching.any(|record| record.descriptor.logical_path != first.descriptor.logical_path) {
        return None;
    }
    Some(first.descriptor.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_identity_never_uses_old_directory() {
        let identity = Identity {
            device: 1,
            inode: 2,
            birth_seconds: 3,
            birth_nanoseconds: 4,
            file_type: 0o040000,
        };
        let descriptor = FdState {
            filesystem: None,
            object: umbra_core::ObjectId(uuid::Uuid::from_u128(1)),
            logical_path: Some(umbra_core::BytePath::new(b"/old".to_vec()).unwrap()),
            directory: true,
            flags: Default::default(),
            offset: 0,
        };
        let records = BTreeMap::from([(
            TracedFd(8),
            Record {
                identity,
                descriptor,
            },
        )]);
        let replacement = Identity {
            inode: 9,
            ..identity
        };
        assert!(select(&records, TracedFd(8), replacement).is_none());
        assert!(select(&records, TracedFd(9), identity).is_some());
        let mut aliases = records.clone();
        let mut alias = aliases[&TracedFd(8)].clone();
        alias.descriptor.logical_path =
            Some(umbra_core::BytePath::new(b"/alias".to_vec()).unwrap());
        aliases.insert(TracedFd(9), alias);
        assert!(
            select(&aliases, TracedFd(8), identity).is_none(),
            "ambiguous identity must not use the old logical directory"
        );
    }
}

pub(crate) fn operands(operation: &umbra_core::FsOp) -> Vec<TracedFd> {
    use umbra_core::{DirRef, FsOp};
    let mut result = Vec::new();
    let mut add = |dir: &DirRef, path: &umbra_core::BytePath| {
        if !path.as_bytes().starts_with(b"/") {
            if let DirRef::Fd(fd) = dir {
                result.push(*fd);
            }
        }
    };
    match operation {
        FsOp::Open { dir, path, .. }
        | FsOp::Stat { dir, path, .. }
        | FsOp::Access { dir, path, .. }
        | FsOp::Unlink { dir, path, .. }
        | FsOp::Mkdir { dir, path, .. }
        | FsOp::Chdir { dir, path, .. }
        | FsOp::ReadLink { dir, path, .. }
        | FsOp::Truncate { dir, path, .. }
        | FsOp::Chmod { dir, path, .. }
        | FsOp::Fchownat { dir, path, .. }
        | FsOp::SetTimes { dir, path, .. } => add(dir, path),
        FsOp::Rename {
            from_dir,
            from,
            to_dir,
            to,
        }
        | FsOp::Link {
            from_dir,
            from,
            to_dir,
            to,
            ..
        } => {
            add(from_dir, from);
            add(to_dir, to);
        }
        FsOp::Symlink {
            link_dir,
            link_name,
            ..
        } => add(link_dir, link_name),
        _ => {}
    }
    result
}

#[cfg(target_os = "macos")]
pub(crate) fn uses_cwd(operation: &umbra_core::FsOp) -> bool {
    use umbra_core::{DirRef, FsOp};
    let relative =
        |dir: &DirRef, path: &umbra_core::BytePath| *dir == DirRef::Cwd && !path.is_absolute();
    match operation {
        FsOp::Open { dir, path, .. }
        | FsOp::Stat { dir, path, .. }
        | FsOp::Access { dir, path, .. }
        | FsOp::Unlink { dir, path, .. }
        | FsOp::Mkdir { dir, path, .. }
        | FsOp::Chdir { dir, path, .. }
        | FsOp::ReadLink { dir, path, .. }
        | FsOp::Truncate { dir, path, .. }
        | FsOp::Chmod { dir, path, .. }
        | FsOp::Fchownat { dir, path, .. }
        | FsOp::SetTimes { dir, path, .. } => relative(dir, path),
        FsOp::Rename {
            from_dir,
            from,
            to_dir,
            to,
        }
        | FsOp::Link {
            from_dir,
            from,
            to_dir,
            to,
            ..
        } => relative(from_dir, from) || relative(to_dir, to),
        FsOp::Symlink {
            link_dir,
            link_name,
            ..
        } => relative(link_dir, link_name),
        _ => false,
    }
}

/// Provenance belongs to the prepared operation until its native return.
pub(crate) struct PendingOpen {
    pub task: umbra_core::TaskId,
    pub operation: umbra_core::OperationId,
    pub provenance: umbra_core::PreparedOpen,
    pub flags: umbra_core::OpenFlags,
}

pub(crate) struct PendingCwd {
    pub task: umbra_core::TaskId,
    pub logical: Option<umbra_core::BytePath>,
    pub descriptor: Option<(TracedFd, Identity)>,
}
