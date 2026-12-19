use super::*;

/// Keep every ancestor, since replacing a parent invalidates a cached spelling
/// even if a lookup at the old leaf still succeeds.
#[derive(Clone)]
pub(super) struct DirectoryIdentity {
    name: BytePath,
    ancestors: Vec<ObjectId>,
    pub(super) object: ObjectId,
    deleted: bool,
}

impl DirectoryIdentity {
    pub(super) fn from_start(start: &crate::StartingDirectory) -> Result<Self> {
        let ancestors = start.ancestors.clone().ok_or_else(stale)?;
        if ancestors.len() != absolute_components(&start.logical)?.len() {
            return Err(stale());
        }
        Ok(Self {
            name: start.logical.clone(),
            ancestors,
            object: start.object,
            deleted: false,
        })
    }

    pub(super) fn chain(&self) -> Vec<ObjectId> {
        let mut chain = self.ancestors.clone();
        chain.push(self.object);
        chain
    }
}

impl Overlay {
    fn directory_object(&mut self, path: &StoragePath) -> Result<Option<ObjectId>> {
        let Some((stat, shadow)) = absent(self.lookup(path))? else {
            return Ok(None);
        };
        if stat.kind != ObjectKind::Directory {
            return Ok(None);
        }
        if shadow {
            if let Some(&origin) = self.local_directory_origins.get(&stat.object_id) {
                let base = self.base().stat(path)?;
                if base.kind != ObjectKind::Directory || base.object_id != origin {
                    return Err(error(ErrorKind::StaleHandle, "cwd base directory changed"));
                }
                return Ok(Some(origin));
            }
        }
        Ok(Some(stat.object_id))
    }

    pub(super) fn directory_identity(&mut self, name: &BytePath) -> Result<DirectoryIdentity> {
        let mut path = root(b"")?;
        let mut ancestors = Vec::new();
        let mut object = self.directory_object(&path)?.ok_or_else(stale)?;
        for component in absolute_components(name)? {
            ancestors.push(object);
            path = join(&path, &component)?;
            object = self.directory_object(&path)?.ok_or_else(stale)?;
        }
        Ok(DirectoryIdentity {
            name: name.clone(),
            ancestors,
            object,
            deleted: false,
        })
    }

    pub(super) fn removal_identity(&mut self, path: &StoragePath) -> Result<ObjectId> {
        self.directory_object(path)?.ok_or_else(stale)
    }

    pub(super) fn mark_removed(&mut self, removed: ObjectId) {
        for binding in self.working_directories.values_mut() {
            if binding.object == removed {
                binding.deleted = true;
            }
        }
    }

    pub(super) fn verified_directory(
        &mut self,
        binding: &DirectoryIdentity,
    ) -> Result<Option<StoragePath>> {
        if binding.deleted {
            return Ok(None);
        }
        let mut path = root(b"")?;
        let chain = binding.chain();
        if self.directory_object(&path)? != Some(chain[0]) {
            return Err(stale());
        }
        for (component, expected) in absolute_components(&binding.name)?.iter().zip(&chain[1..]) {
            let candidate = join(&path, component)?;
            if self.directory_object(&candidate)? == Some(*expected) {
                path = candidate;
                continue;
            }
            // A whiteout hides a spelling, possibly a replacement. Only a
            // committed removal of the pinned object proves deletion.
            let entries = self.merged(&path, false)?;
            let mut matching = entries.iter().filter(|entry| {
                entry.stat.kind == ObjectKind::Directory && entry.stat.object_id == *expected
            });
            let moved = matching.next().ok_or_else(stale)?;
            if matching.next().is_some() {
                return Err(stale());
            }
            path = join(&path, moved.name.as_bytes())?;
        }
        let checked = self.directory_identity(&logical(&path)?)?;
        if checked.ancestors != binding.ancestors || checked.object != binding.object {
            return Err(stale());
        }
        Ok(Some(path))
    }

    pub(super) fn resolve_getcwd(
        &mut self,
        context: &ProcessContext,
        request: Option<RoutedRequest>,
    ) -> Result<ResolvedAction> {
        let buffer = match request.and_then(|request| request.read_buffer) {
            Some(Ok(buffer)) => buffer,
            Some(Err(errno)) => return Ok(ResolvedAction::Deny(errno)),
            None => return Err(unsupported("missing routed getcwd buffer")),
        };
        let binding = self
            .working_directories
            .get(&context.task)
            .cloned()
            .ok_or_else(stale)?;
        if context.cwd != binding.name {
            return Err(stale());
        }
        let Some(path) = self.verified_directory(&binding)? else {
            return Ok(ResolvedAction::Deny(Errno(2)));
        };
        let mut bytes = logical(&path)?.as_bytes().to_vec();
        bytes.push(0);
        let length = bytes.len() as u64;
        let mut memory_writes = Vec::new();
        if buffer.address != 0 || buffer.length != 0 {
            if length > u64::from(buffer.length) {
                return Ok(ResolvedAction::Deny(Errno(34)));
            }
            if buffer.address == 0 || buffer.address.checked_add(length).is_none() {
                return Err(unsupported("invalid routed getcwd output range"));
            }
            memory_writes.push(MemoryWrite {
                address: buffer.address,
                bytes,
            });
        }
        Ok(ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success {
                return_value: length,
            },
            memory_writes,
        }))
    }
}

fn stale() -> UmbraError {
    error(
        ErrorKind::StaleHandle,
        "cannot verify the routed working directory",
    )
}
