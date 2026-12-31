//! Open file descriptions for routed descriptors.
//!
//! POSIX puts a descriptor's file position in its *open file description*, which
//! `fork` and `posix_spawn` share between parent and child. Only the descriptor
//! number and its close-on-exec bit belong to the descriptor itself (XBD 3.241;
//! XNU `struct fileproc` / `struct fileglob`). `ProcessContext::fds` is a
//! per-process map of values, so cloning it on fork copied every position, and
//! the parent's next write landed where its own last write ended (#172, #190).
//!
//! This table is what the processes share. It is runtime-only, like
//! `ProcessTree`, and holds the position, the shared lock state and the status
//! flags, all of which can change after open. Every other per-OFD field (`object`,
//! `logical_path`, `directory`, the access mode) is fixed at the open, because no
//! routed operation rewrites it. Those fields can therefore stay copied in each
//! process's [`umbra_core::FdState`] view without any observable difference. The
//! views' `offset` and `append` are kept equal to the description's by the
//! supervisor, which writes every change through to every bound view.
//!
//! The table changes only where the supervisor applies an *observed* outcome,
//! which is the rule `FdState::offset` states, and only while no other routed
//! operation is in flight (`Supervisor::admit_during_routed_effect`).
//!
//! **What this shares, and what it does not.** It shares the regular-file
//! position and the status flags. It is not the whole of a POSIX open file
//! description:
//! - a routed directory's enumeration cursor is still kept per process by the
//!   overlay. Within a process duplicates share it, including EOF (#194);
//! - `O_CLOFORK` in an open is not decoded, so such a descriptor is still
//!   inherited (#195). `F_SETFD` with `FD_CLOFORK` is served;
//! - `dup`, `dup2` and the fcntl duplication commands share the description,
//!   with separate close-on-exec and close-on-fork flags.
use std::collections::{BTreeMap, BTreeSet};

use umbra_core::{ObjectId, OperationId, TaskId, TracedFd};

/// One routed descriptor: a process and the number it holds.
pub(crate) type Binding = (TaskId, TracedFd);

/// The identity of one open file description, unique for the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct OfdId(u64);

#[test]
fn routed_shared_lock_lifetime() {
    let task = |native_id| {
        TaskId(umbra_core::TaskIdentity {
            native_id,
            generation: 1,
        })
    };
    let object = ObjectId(uuid::Uuid::new_v4());
    let parent = (task(1), TracedFd(4096));
    let child = (task(2), parent.1);
    let second = (parent.0, TracedFd(4097));
    let mut table = OfdTable::default();
    table.open(parent, 0, object, (object, None)).unwrap();
    table.open(second, 0, object, (object, None)).unwrap();
    assert!(table.flock(parent, 1).unwrap());
    table.share(parent, child).unwrap();
    assert!(table.flock(second, 1).unwrap());
    table.release(parent).unwrap();
    eprintln!(
        "routed: shared owners after parent close {:?}",
        table.owners
    );
    assert_eq!(table.owners[&object].len(), 2);
    assert!(table.flock(child, 8).unwrap());
    assert!(table.flock(child, 8).unwrap());
    assert_eq!(table.owners[&object].len(), 1);
    table.release(second).unwrap();
    assert!(table.owners.is_empty());
    table.open(parent, 0, object, (object, None)).unwrap();
    assert!(table.flock(parent, 1).unwrap());
    table.release_task(parent.0);
    assert!(table.owners.is_empty());
}

#[test]
fn writer_identity_retirement() {
    let task = TaskId(umbra_core::TaskIdentity {
        native_id: 1,
        generation: 1,
    });
    let mut table = OfdTable::default();
    let original = ObjectId(uuid::Uuid::new_v4());
    let copy = ObjectId(uuid::Uuid::new_v4());
    let old = (task, TracedFd(4096));
    let alias = (task, TracedFd(30));
    let fresh = (task, TracedFd(4097));
    table.open(old, 0, copy, (original, None)).unwrap();
    table.share(old, alias).unwrap();
    table.release(old).unwrap();
    // Force recycling of the retired copy ID without relying on server timing.
    table.open(fresh, 0, copy, (copy, None)).unwrap();
    for binding in [alias, fresh] {
        assert_eq!(
            table.flock(binding, 6),
            Err("ambiguous routed file identity")
        );
    }
    assert!(table.owners.is_empty() && table.writers.is_empty());
    table.release(alias).unwrap();
    assert!(table.flock(fresh, 6).unwrap());
    assert!(table.writers.contains_key(&copy));
}

#[test]
fn writer_recycled_creation() {
    let task = TaskId(umbra_core::TaskIdentity {
        native_id: 1,
        generation: 1,
    });
    let mut table = OfdTable::default();
    let object = ObjectId(uuid::Uuid::new_v4());
    let old = (task, TracedFd(4096));
    let peer = (task, TracedFd(4097));
    let alias = (task, TracedFd(30));
    let creation = (object, Some(OperationId(uuid::Uuid::new_v4())));
    table.open(old, 0, object, creation).unwrap();
    table.share(old, alias).unwrap();
    assert!(table.flock(old, 1).unwrap());
    table.open(peer, 0, object, creation).unwrap();
    assert!(!table.flock(peer, 6).unwrap());
    table.release(peer).unwrap();
    table.release(old).unwrap();
    // The old name was removed. Its last alias still owns the shared lock.
    let replacement = (object, Some(OperationId(uuid::Uuid::new_v4())));
    table.open(peer, 0, object, replacement).unwrap();
    for binding in [alias, peer] {
        for op in [6, 5, 2] {
            assert_eq!(
                table.flock(binding, op),
                Err("ambiguous routed file identity")
            );
        }
    }
    assert_eq!(table.owners[&object].len(), 1);
    assert!(table.writers.is_empty());
    table.release(alias).unwrap();
    assert!(table.flock(peer, 6).unwrap());
}

#[derive(Clone, Debug)]
struct Ofd {
    // Both identities live exactly as long as this open description.
    object: ObjectId,
    origin: ObjectId,
    creation: Option<OperationId>,
    locked: bool,
    /// What F_GETFL shows besides the access mode.
    status: u32,
    /// Bytes from the start of the object, advanced by observed transfers.
    position: u64,
    /// Every descriptor that refers to this description. The last one released
    /// frees it.
    references: BTreeSet<Binding>,
}

/// The run's open file descriptions and the descriptors bound to them.
#[derive(Clone, Debug, Default)]
pub(crate) struct OfdTable {
    writers: BTreeMap<ObjectId, OfdId>,
    owners: BTreeMap<ObjectId, BTreeSet<OfdId>>,
    next: u64,
    ofds: BTreeMap<OfdId, Ofd>,
    bindings: BTreeMap<Binding, OfdId>,
}

impl OfdTable {
    /// All owners, including the writer, count against an upgrade. Check
    /// conflicts before changing anything: a failed upgrade keeps its share.
    pub(crate) fn flock(&mut self, binding: Binding, op: u64) -> Result<bool, &'static str> {
        let id = *self
            .bindings
            .get(&binding)
            .ok_or("lock without open description")?;
        let ofd = &self.ofds[&id];
        let origin = ofd.origin;
        if matches!(op, 8 | 12) {
            if ofd.locked {
                self.release_lock(id, origin)?;
            }
            return Ok(true);
        }
        // A retired file's number can be observed again while an old
        // description survives. Neither view can safely grant a new lock.
        if self.ofds.values().any(|other| {
            other.object == ofd.object && (other.origin != origin || other.creation != ofd.creation)
        }) {
            return Err("ambiguous routed file identity");
        }
        let exclusive = matches!(op, 2 | 6);
        if self
            .writers
            .get(&origin)
            .is_some_and(|writer| *writer != id)
            || (exclusive
                && self
                    .owners
                    .get(&origin)
                    .is_some_and(|owners| owners.iter().any(|owner| *owner != id)))
        {
            return Ok(false);
        }
        self.owners.entry(origin).or_default().insert(id);
        self.ofds.get_mut(&id).unwrap().locked = true;
        if exclusive {
            self.writers.insert(origin, id);
        } else {
            self.writers.remove(&origin);
        }
        Ok(true)
    }

    fn release_lock(&mut self, id: OfdId, origin: ObjectId) -> Result<(), &'static str> {
        let owners = self.owners.get_mut(&origin).ok_or("missing lock")?;
        if !owners.remove(&id) {
            return Err("missing lock owner");
        }
        if owners.is_empty() {
            self.owners.remove(&origin);
        }
        self.writers.remove(&origin);
        self.ofds.get_mut(&id).unwrap().locked = false;
        Ok(())
    }

    /// A routed `open` succeeded: a new description, referred to by `binding`.
    pub(crate) fn open(
        &mut self,
        binding: Binding,
        position: u64,
        object: ObjectId,
        (origin, creation): (ObjectId, Option<OperationId>),
    ) -> Result<(), &'static str> {
        if self.bindings.contains_key(&binding) {
            return Err(
                "a routed open bound a descriptor that already has an open file description",
            );
        }
        let id = OfdId(self.next);
        self.next += 1;
        self.ofds.insert(
            id,
            Ofd {
                object,
                origin,
                creation,
                locked: false,
                status: 0,
                position,
                references: BTreeSet::from([binding]),
            },
        );
        self.bindings.insert(binding, id);
        Ok(())
    }

    /// `to` now refers to the description `from` refers to (fork, spawn, dup and dup2).
    pub(crate) fn share(&mut self, from: Binding, to: Binding) -> Result<(), &'static str> {
        let id = *self
            .bindings
            .get(&from)
            .ok_or("an inherited routed descriptor has no open file description")?;
        if self.bindings.contains_key(&to) {
            return Err("an inheriting descriptor already has an open file description");
        }
        self.ofds
            .get_mut(&id)
            .expect("a binding names a live description")
            .references
            .insert(to);
        self.bindings.insert(to, id);
        Ok(())
    }

    /// `binding` no longer refers to its description (close, exec sweep).
    pub(crate) fn release(&mut self, binding: Binding) -> Result<(), &'static str> {
        let id = self
            .bindings
            .remove(&binding)
            .ok_or("a released routed descriptor has no open file description")?;
        let ofd = self
            .ofds
            .get_mut(&id)
            .expect("a binding names a live description");
        ofd.references.remove(&binding);
        if ofd.references.is_empty() {
            if ofd.locked {
                let origin = ofd.origin;
                self.release_lock(id, origin)?;
            }
            self.ofds.remove(&id);
        }
        Ok(())
    }

    /// Every descriptor `task` holds is released (process exit).
    pub(crate) fn release_task(&mut self, task: TaskId) {
        let held = self
            .bindings
            .keys()
            .filter(|(t, _)| *t == task)
            .copied()
            .collect::<Vec<_>>();
        for binding in held {
            self.release(binding)
                .expect("collected from the bindings map");
        }
    }

    /// An observed transfer of `count` bytes on `binding`'s description. Returns
    /// the new position and every descriptor whose view must be set to it.
    pub(crate) fn advance(
        &mut self,
        binding: Binding,
        count: u64,
    ) -> Result<(u64, Vec<Binding>), &'static str> {
        self.update_position(binding, |position| position.saturating_add(count))
    }

    pub(crate) fn seek(
        &mut self,
        binding: Binding,
        position: u64,
    ) -> Result<(u64, Vec<Binding>), &'static str> {
        self.update_position(binding, |_| position)
    }

    fn update_position(
        &mut self,
        binding: Binding,
        update: impl FnOnce(u64) -> u64,
    ) -> Result<(u64, Vec<Binding>), &'static str> {
        let id = self
            .bindings
            .get(&binding)
            .ok_or("a routed transfer advanced a descriptor with no open file description")?;
        let ofd = self
            .ofds
            .get_mut(id)
            .expect("a binding names a live description");
        ofd.position = update(ofd.position);
        Ok((ofd.position, ofd.references.iter().copied().collect()))
    }

    /// Change the status bits; every descriptor of the description is returned.
    pub(crate) fn status(
        &mut self,
        binding: Binding,
        change: impl FnOnce(u32) -> u32,
    ) -> Result<(u32, Vec<Binding>), &'static str> {
        let id = self
            .bindings
            .get(&binding)
            .ok_or("a status change names no open file description")?;
        let ofd = self
            .ofds
            .get_mut(id)
            .expect("a binding names a live description");
        ofd.status = change(ofd.status);
        Ok((ofd.status, ofd.references.iter().copied().collect()))
    }

    /// Whether two descriptors name one open file description.
    pub(crate) fn same(&self, one: Binding, other: Binding) -> bool {
        self.bindings.contains_key(&one) && self.bindings.get(&one) == self.bindings.get(&other)
    }

    #[cfg(test)]
    pub(crate) fn references(&self, binding: Binding) -> Option<usize> {
        let id = self.bindings.get(&binding)?;
        Some(self.ofds[id].references.len())
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.ofds.is_empty() && self.bindings.is_empty()
    }
}
