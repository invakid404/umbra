//! A single device acquisition inside one native return window. Only the
//! stopped stub's thread runs, from the pinned directory open through close.
use super::*;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use umbra_core::special_mount::{is_special, mount_for_path, SPECIAL_RULES};

enum Phase {
    Pin,
    MovePin(u64),
    ReleaseOther(u64),
    Acquire(u64),
    Release(RegisterSet),
}

pub(super) struct Open {
    owner: ThreadId,
    floor: u64,
    directory: u64,
    source: Option<u64>,
    leaf: u64,
    identity: (u32, u64),
    original: RegisterSet,
    phase: Phase,
}

impl Open {
    pub(super) fn prepare(
        s: &mut Session,
        thread: ThreadId,
        floor: u32,
        plan: &PreparedRewrite,
    ) -> Result<Self> {
        let [path] = plan.operation.paths.as_slice() else {
            return Err(unsupported("expected one device path"));
        };
        let bytes = path.path.0.as_bytes();
        let mounts = crate::mounts::snapshot()?;
        let mount = mount_for_path(&mounts, bytes)
            .filter(|m| is_special(m, SPECIAL_RULES))
            .ok_or_else(|| unsupported("routed device mount changed"))?;
        let (directory, leaf, source) = if let Some(name) = bytes.strip_prefix(b"/dev/fd/") {
            let fd = std::str::from_utf8(name)
                .ok()
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| name == n.to_string().as_bytes())
                .ok_or_else(|| unsupported("invalid descriptor leaf"))?;
            (b"/dev/fd".as_slice(), name, Some(u64::from(fd)))
        } else {
            let leaf = bytes[mount.mount_point.len()..]
                .strip_prefix(b"/")
                .unwrap_or_default();
            (mount.mount_point.as_slice(), leaf, None)
        };
        if s.device.is_some()
            || !matches!(plan.operation.operation, FsOp::Open { .. })
            || leaf.is_empty()
            || leaf.contains(&b'/')
            || matches!(leaf, b"." | b"..")
        {
            return Err(unsupported("ambiguous device operand"));
        }
        let stat = |name| {
            std::fs::symlink_metadata(OsStr::from_bytes(name))
                .map_err(|e| error("device metadata", e))
        };
        let dir = stat(directory)?;
        // A numeric leaf names the caller's descriptor. Never inspect it in
        // the provider, where the same number means something else.
        let target = stat(if source.is_some() {
            &mount.mount_point
        } else {
            bytes
        })?;
        if !dir.is_dir()
            || (source.is_none() && !target.file_type().is_char_device())
            || dir.dev() != target.dev()
        {
            return Err(unsupported("expected a direct devfs character device"));
        }
        Ok(Self {
            owner: thread,
            floor: floor.into(),
            source,
            directory: s.allocate(cstr(directory)?.as_bytes_with_nul())?,
            leaf: s.allocate(cstr(leaf)?.as_bytes_with_nul())?,
            // MetadataExt sign-extends Darwin's dev_t; vnode_info uses u32.
            identity: (dir.dev() as u32, dir.ino()),
            original: s.regs(thread)?,
            phase: Phase::Pin,
        })
    }

    pub(super) fn pin(&self, thread: ThreadId, mut regs: RegisterSet) -> Result<RegisterSet> {
        if thread != self.owner || !matches!(get(&regs, 16)?, 5 | 398 | 463 | 464) {
            return Err(unsupported("invalid device stub"));
        }
        set(&mut regs, 16, 398)?;
        set(&mut regs, 0, self.directory)?;
        set(
            &mut regs,
            1,
            (libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64,
        )?;
        set(&mut regs, 2, 0)?;
        Ok(regs)
    }

    // Keep the entry disabled and the same return gate armed throughout.
    // A protocol failure ends the run; never repeat an acquisition.
    pub(super) fn advance(
        mut self,
        s: &mut Session,
        thread: ThreadId,
        regs: &RegisterSet,
    ) -> Result<Option<RegisterSet>> {
        if self.owner != thread {
            return Err(unsupported("device completion owner changed"));
        }
        let outcome = abi::outcome(regs)?;
        let mut next = self.original.clone();
        match self.phase {
            Phase::Pin => {
                if matches!(
                    outcome,
                    OperationOutcome::Failure(Errno(libc::EMFILE | libc::ENFILE))
                ) {
                    return Ok(Some(regs.clone()));
                }
                let OperationOutcome::Success { return_value: fd } = outcome else {
                    return Err(unsupported(format!(
                        "device directory pin failed: {outcome:?}"
                    )));
                };
                if fd >= self.floor {
                    return Err(unsupported("device pin outside descriptor fence"));
                }
                let inspection = crate::local_descriptor::query(s.id, TracedFd(fd as i32))
                    .map_err(|e| error("device pin", e))?;
                if !matches!(inspection, DescriptorInspection::Directory(id)
                    if (id.device, id.inode) == self.identity)
                {
                    return Err(unsupported("device directory identity changed"));
                }
                // Leave the lowest free number for the caller. Move only the
                // directory, never the device (which may not be duplicable).
                set(&mut next, 16, 406)?; // fcntl_nocancel
                set(&mut next, 0, fd)?;
                set(&mut next, 1, libc::F_DUPFD_CLOEXEC as u64)?;
                set(&mut next, 2, fd + 1)?;
                self.phase = Phase::MovePin(fd);
            }
            Phase::MovePin(lowest) => {
                let OperationOutcome::Success { return_value: pin } = outcome else {
                    return Err(unsupported("cannot reserve temporary device directory"));
                };
                if pin <= lowest || pin >= self.floor {
                    return Err(unsupported("invalid temporary device directory"));
                }
                set(&mut next, 16, 399)?;
                // If the copy took N, N was closed. Free it before openat
                // so the kernel sees EBADF, not our temporary directory.
                let (release, keep) = if self.source == Some(pin) {
                    (pin, lowest)
                } else {
                    (lowest, pin)
                };
                set(&mut next, 0, release)?;
                self.phase = Phase::ReleaseOther(keep);
            }
            Phase::ReleaseOther(fd) => {
                if !matches!(outcome, OperationOutcome::Success { return_value: 0 }) {
                    return Err(unsupported("cannot release temporary directory number"));
                }
                let number = get(&self.original, 16)?;
                let slot = abi::path_slot(number)?;
                let flags = get(&self.original, slot + 1)?;
                let mode = get(&self.original, slot + 2)?;
                set(
                    &mut next,
                    16,
                    if matches!(number, 398 | 464) {
                        464
                    } else {
                        463
                    },
                )?;
                set(&mut next, 0, fd)?;
                set(&mut next, 1, self.leaf)?;
                set(&mut next, 2, flags | libc::O_NOFOLLOW as u64)?;
                set(&mut next, 3, mode)?;
                self.phase = Phase::Acquire(fd);
            }
            Phase::Acquire(pin) => {
                if matches!(outcome, OperationOutcome::Success {return_value} if return_value >= self.floor || return_value == pin)
                {
                    return Err(unsupported("invalid device descriptor"));
                }
                set(&mut next, 16, 399)?;
                set(&mut next, 0, pin)?;
                self.phase = Phase::Release(regs.clone());
            }
            Phase::Release(answer) => {
                if !matches!(outcome, OperationOutcome::Success { return_value: 0 }) {
                    return Err(unsupported("failed to release device directory"));
                }
                s.set_regs(thread, &answer)?;
                return Ok(Some(answer));
            }
        }
        s.set_regs(thread, &next)?;
        s.device = Some(self);
        s.continue_thread(thread)?;
        Ok(None)
    }
}
