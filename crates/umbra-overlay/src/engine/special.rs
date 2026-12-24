//! Read-only operand probing before local dispatch and routed device opens.

use super::*;
use umbra_core::special_mount::{is_special, mount_for_path, SPECIAL_RULES};

enum Probe {
    MissingDevice,
    Ordinary(Result<BytePath>, bool),
    Special(BytePath),
    Existing,
}

impl Overlay {
    pub(super) fn routed_device(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
    ) -> Result<Option<ResolvedAction>> {
        let FsOp::Open {
            dir,
            path: original,
            ..
        } = operation
        else {
            return Ok(None);
        };
        let probe =
            self.probe_operand_inner(context, *dir, original, Self::follow_final(operation), true)?;
        if matches!(probe, Probe::MissingDevice) {
            return Ok(Some(ResolvedAction::Deny(Errno(2))));
        }
        let Probe::Special(path) = probe else {
            return Ok(None);
        };
        let bytes = path.as_bytes();
        let mount = mount_for_path(self.base().mounts(), bytes)
            .filter(|m| is_special(m, SPECIAL_RULES))
            .ok_or_else(|| error(ErrorKind::UnsupportedCapability, "unverified routed mount"))?;
        let leaf = bytes[mount.mount_point.len()..]
            .strip_prefix(b"/")
            .unwrap_or_default();
        if let Some(name) = bytes.strip_prefix(b"/dev/fd/") {
            let refuse = |why| error(ErrorKind::UnsupportedCapability, why);
            if original.as_bytes() != bytes {
                return Err(refuse("routed descriptor open requires literal /dev/fd/N"));
            }
            if *dir != DirRef::Cwd {
                return Err(refuse("routed descriptor openat requires AT_FDCWD"));
            }
            let fd = std::str::from_utf8(name)
                .ok()
                .and_then(|n| n.parse::<i32>().ok())
                .filter(|n| *n >= 0 && name == n.to_string().as_bytes())
                .ok_or_else(|| refuse("routed descriptor open requires canonical decimal"))?;
            if context.fds.contains_key(&TracedFd(fd)) {
                return Err(refuse(
                    "cannot open a routed descriptor binding through /dev/fd",
                ));
            }
        } else if leaf.is_empty() || leaf.contains(&b'/') || matches!(leaf, b"." | b"..") {
            return Err(error(
                ErrorKind::UnsupportedCapability,
                "routed device requires one leaf",
            ));
        }
        Ok(Some(ResolvedAction::LocalHost(PhysicalOperation {
            operation: operation.clone(),
            paths: vec![PathRewrite {
                operand: PathOperand::Path,
                path: PhysicalPath(path),
            }],
        })))
    }

    pub(super) fn resolve_special(
        &mut self,
        context: &ProcessContext,
        operation: &FsOp,
    ) -> Result<Option<ResolvedAction>> {
        if self.base().mounts().is_empty() {
            return Ok(None);
        }
        let native = |paths: Vec<(PathOperand, BytePath)>| {
            Some(ResolvedAction::LocalHost(PhysicalOperation {
                operation: operation.clone(),
                paths: paths
                    .into_iter()
                    .map(|(operand, path)| PathRewrite {
                        operand,
                        path: PhysicalPath(path),
                    })
                    .collect(),
            }))
        };
        if let FsOp::Rename {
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
        } = operation
        {
            let follow = matches!(operation, FsOp::Link { follow: true, .. });
            let source = self.probe_operand(context, *from_dir, from, follow)?;
            let destination = self.probe_operand(context, *to_dir, to, false)?;
            let result = (|| match (source, destination) {
                (Probe::Special(from), Probe::Special(to)) => Ok(native(vec![
                    (PathOperand::Source, from),
                    (PathOperand::Destination, to),
                ])),
                (Probe::Ordinary(resolved, traversed), Probe::Special(_)) => {
                    let source = if traversed {
                        self.resolve_path_follow(context, DirRef::Cwd, &resolved?, false, follow)?
                    } else {
                        self.resolve_path_follow(context, *from_dir, from, false, follow)?
                    };
                    absent(self.lookup(&source))?
                        .ok_or_else(|| error(ErrorKind::NotFound, "rename source absent"))?;
                    Ok(Some(ResolvedAction::Deny(Errno(18))))
                }
                (Probe::Special(_), Probe::Ordinary(resolved, traversed)) => {
                    // A missing destination leaf is legal, but its parent and
                    // every earlier component must pass the ordinary resolver.
                    let destination = if traversed {
                        self.resolve_path_follow(context, DirRef::Cwd, &resolved?, false, false)?
                    } else {
                        self.resolve_path_follow(context, *to_dir, to, false, false)?
                    };
                    let parent = Self::parent_of(&destination)?.ok_or_else(|| {
                        error(ErrorKind::InvalidPath, "destination has no parent")
                    })?;
                    self.directory(&parent)?;
                    absent(self.lookup(&destination))?;
                    Ok(Some(ResolvedAction::Deny(Errno(18))))
                }
                (
                    Probe::Ordinary(source, source_traversed),
                    Probe::Ordinary(destination, destination_traversed),
                ) if matches!(operation, FsOp::Rename { .. }) => {
                    if source_traversed {
                        self.resolved_local_path = Some(self.resolve_path_follow(
                            context,
                            DirRef::Cwd,
                            &source?,
                            false,
                            follow,
                        )?);
                    }
                    if destination_traversed {
                        self.resolved_local_destination = Some(destination);
                    }
                    Ok(None)
                }
                _ => Ok(None),
            })();
            return match result {
                Ok(action) => Ok(action),
                Err(error) => self.hidden_or(error, true).map(Some),
            };
        }
        let (dir, path) = match operation {
            FsOp::Open { dir, path, .. }
            | FsOp::Stat { dir, path, .. }
            | FsOp::Chmod { dir, path, .. }
            | FsOp::SetTimes { dir, path, .. }
            | FsOp::Access { dir, path, .. }
            | FsOp::Fchownat { dir, path, .. }
            | FsOp::Unlink { dir, path, .. }
            | FsOp::Mkdir { dir, path, .. }
            | FsOp::ReadLink { dir, path } => (*dir, path),
            FsOp::Symlink {
                link_dir,
                link_name,
                ..
            } => (*link_dir, link_name),
            _ => return Ok(None),
        };
        let follow = Self::follow_final(operation);
        let mutation = matches!(
            super::super::dispatch(operation),
            super::super::Dispatch::Materialise | super::super::Dispatch::Whiteout
        );
        match self.probe_operand(context, dir, path, follow)? {
            Probe::Special(path) => Ok(native(vec![(PathOperand::Path, path)])),
            Probe::Ordinary(Ok(path), true) => {
                let create_parents = match operation {
                    FsOp::Open { flags, .. } => flags.create,
                    FsOp::Mkdir { .. } | FsOp::Symlink { .. } => true,
                    _ => false,
                };
                match self.resolve_path_follow(context, DirRef::Cwd, &path, create_parents, follow)
                {
                    Ok(path) => {
                        self.resolved_local_path = Some(path);
                        Ok(None)
                    }
                    Err(error) => self.hidden_or(error, mutation).map(Some),
                }
            }
            Probe::Ordinary(Err(error), true) => self.hidden_or(error, mutation).map(Some),
            _ => Ok(None),
        }
    }

    fn special_path(&mut self, path: &StoragePath) -> Result<bool> {
        let absolute = logical(path)?;
        Ok(mount_for_path(self.base().mounts(), absolute.as_bytes())
            .is_some_and(|mount| is_special(mount, SPECIAL_RULES)))
    }

    fn probe_operand(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        path: &BytePath,
        follow_final: bool,
    ) -> Result<Probe> {
        // If ownership cannot be established, retain the original resolver's
        // path and error handling rather than manufacturing a new outcome.
        Ok(self
            .probe_operand_inner(context, dir, path, follow_final, false)
            .unwrap_or(Probe::Existing))
    }

    fn probe_operand_inner(
        &mut self,
        context: &ProcessContext,
        dir: DirRef,
        path: &BytePath,
        follow_final: bool,
        device: bool,
    ) -> Result<Probe> {
        if self.base().mounts().is_empty() || path.as_bytes().is_empty() {
            return Ok(Probe::Existing);
        }
        let logical_root = absolute_components(&context.root)?;
        let mut parts = if path.as_bytes().starts_with(b"/") {
            logical_root.clone()
        } else {
            match dir {
                DirRef::Cwd => absolute_components(&context.cwd)?,
                // Native directory acquisition remains outside this contract.
                DirRef::Fd(_) => return Ok(Probe::Existing),
            }
        };
        if !parts.starts_with(&logical_root) {
            return Ok(Probe::Existing);
        }
        let mut queue: VecDeque<Vec<u8>> = path
            .as_bytes()
            .split(|byte| *byte == b'/')
            .map(<[u8]>::to_vec)
            .collect();
        let mut expansions = 0;
        let mut followed_special_link = false;
        while let Some(component) = queue.pop_front() {
            match component.as_slice() {
                b"" | b"." => {}
                b".." => {
                    // As in `walk`: a routed operand's `..` stays at `/`. `device`
                    // is set only for the routed device check on opens.
                    let stays = device && logical_root.is_empty();
                    if parts.len() == logical_root.len() && !stays {
                        return Ok(Probe::Existing);
                    }
                    parts.pop();
                }
                name => parts.push(name.to_vec()),
            }
            let prefix = root(&parts.join(&b'/'))?;
            let selected = self.special_path(&prefix)?;
            // A terminal descriptor alias is interpreted by the program's
            // kernel. Any suffix must retain the existing resolver.
            if selected
                && parts.len() == 3
                && parts[0] == b"dev"
                && parts[1] == b"fd"
                && !parts[2].is_empty()
                && parts[2].iter().all(u8::is_ascii_digit)
            {
                return if queue.is_empty() {
                    Ok(Probe::Special(logical(&prefix)?))
                } else {
                    Ok(Probe::Existing)
                };
            }
            let entry = if selected {
                self.base().host_entry(&prefix)
            } else {
                self.lookup(&prefix).and_then(|(stat, shadow)| {
                    let link = if stat.kind == ObjectKind::LogicalSymlink {
                        Some(self.target(&prefix, &stat, shadow)?)
                    } else {
                        None
                    };
                    Ok(HostEntry {
                        directory: stat.kind == ObjectKind::Directory,
                        link,
                    })
                })
            };
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) if selected && device => {
                    if e.kind == ErrorKind::NotFound {
                        return Ok(Probe::MissingDevice);
                    }
                    return Err(e);
                }
                Err(_) if selected => {
                    return Self::native_suffix(prefix, queue);
                }
                Err(_) if followed_special_link => {
                    return Self::ordinary_suffix(&parts, &logical_root, queue, true);
                }
                Err(e) => return Ok(Probe::Ordinary(Err(e), false)),
            };
            // A directory on devfs is still an ordinary routed directory.
            // Only a terminal device leaf needs the kernel handoff.
            if device && selected && entry.directory && queue.is_empty() {
                return Ok(Probe::Existing);
            }
            if let Some(target) = entry.link {
                if follow_final || !queue.is_empty() {
                    followed_special_link |= selected;
                    expansions += 1;
                    if expansions > MAX_SYMLINK_EXPANSIONS {
                        return Ok(Probe::Ordinary(
                            Err(
                                error(ErrorKind::SymlinkLoop, "symlink expansion limit exceeded")
                                    .with_errno(Errno(62)),
                            ),
                            followed_special_link,
                        ));
                    }
                    if target.as_bytes().is_empty() {
                        return Ok(Probe::Ordinary(
                            Err(error(ErrorKind::NotFound, "empty symlink target")),
                            followed_special_link,
                        ));
                    }
                    parts.pop();
                    if target.as_bytes().starts_with(b"/") {
                        parts = logical_root.clone();
                    }
                    for part in target.as_bytes().split(|byte| *byte == b'/').rev() {
                        queue.push_front(part.to_vec());
                    }
                    continue;
                }
            }
            if !queue.is_empty() && !entry.directory {
                if selected && device {
                    return Err(error(
                        ErrorKind::UnsupportedCapability,
                        "routed device suffix",
                    ));
                }
                return if selected {
                    Self::native_suffix(prefix, queue)
                } else {
                    Self::ordinary_suffix(&parts, &logical_root, queue, followed_special_link)
                };
            }
        }
        let resolved = root(&parts.join(&b'/'))?;
        if self.special_path(&resolved)? {
            let mut native = logical(&resolved)?.as_bytes().to_vec();
            if path.as_bytes().ends_with(b"/") && !native.ends_with(b"/") {
                native.push(b'/');
            }
            Ok(Probe::Special(BytePath::new(native)?))
        } else {
            Self::ordinary_suffix(
                &parts,
                &logical_root,
                VecDeque::new(),
                followed_special_link,
            )
        }
    }

    // Preserve unprocessed components for the ordinary resolver, including
    // missing parents and dot components. Its absolute operands are relative
    // to the process root, whereas the probe walks namespace-root paths.
    fn ordinary_suffix(
        parts: &[Vec<u8>],
        logical_root: &[Vec<u8>],
        queue: VecDeque<Vec<u8>>,
        followed_special_link: bool,
    ) -> Result<Probe> {
        let mut operand = vec![b'/'];
        operand.extend(parts[logical_root.len()..].join(&b'/'));
        for component in queue {
            operand.push(b'/');
            operand.extend(component);
        }
        Ok(Probe::Ordinary(
            BytePath::new(operand),
            followed_special_link,
        ))
    }

    fn native_suffix(prefix: StoragePath, queue: VecDeque<Vec<u8>>) -> Result<Probe> {
        let mut native = logical(&prefix)?.as_bytes().to_vec();
        for component in queue {
            native.push(b'/');
            native.extend_from_slice(&component);
        }
        Ok(Probe::Special(BytePath::new(native)?))
    }
}
