//! Mount facts captured by the platform for one run.

use serde::{Deserialize, Serialize};

/// A copied mount-table entry. Paths and filesystem names retain native bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    /// Native filesystem type name.
    pub fs_type: Vec<u8>,
    /// Native mount flags.
    pub flags: u64,
    /// Absolute mount point.
    pub mount_point: Vec<u8>,
}

/// One predicate selecting mounts whose operations stay on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    /// Exact filesystem type.
    FsType(&'static [u8]),
    /// Required native flag bits.
    Flags(u64),
    /// Exact mount point.
    MountPoint(&'static [u8]),
}

/// The only production selection is devfs.
pub const SPECIAL_RULES: &[Rule] = &[Rule::FsType(b"devfs")];

/// Whether any rule selects this mount.
pub fn is_special(mount: &Mount, rules: &[Rule]) -> bool {
    rules.iter().any(|rule| match rule {
        Rule::FsType(name) => mount.fs_type == *name,
        Rule::Flags(flags) => mount.flags & flags == *flags,
        Rule::MountPoint(path) => mount.mount_point == *path,
    })
}

/// Select the longest mount point on a component boundary, including ordinary
/// mounts nested beneath a selected mount. Callers resolve links and traversal.
pub fn mount_for_path<'a>(mounts: &'a [Mount], path: &[u8]) -> Option<&'a Mount> {
    mounts
        .iter()
        .filter(|mount| {
            let prefix = mount.mount_point.as_slice();
            (prefix == b"/" && path.starts_with(b"/"))
                || (path.starts_with(prefix)
                    && !prefix.is_empty()
                    && (path.len() == prefix.len() || path.get(prefix.len()) == Some(&b'/')))
        })
        .max_by_key(|mount| mount.mount_point.len())
}
