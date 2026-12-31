//! Validate the frozen descriptor table before looking up starting directories.
use std::collections::BTreeMap;
use umbra_core::{
    ErrorKind, ProcessContext, Result, SpawnAction, SpawnAuthorization, SpawnPlan, SpawnToken,
    TaskId, UmbraError,
};

#[derive(Default)]
pub(crate) struct PendingSpawns {
    active: BTreeMap<
        TaskId,
        (
            SpawnAuthorization,
            SpawnPlan,
            Option<Box<umbra_overlay::StartingDirectory>>,
        ),
    >,
    last: BTreeMap<TaskId, u64>,
    epoch: u64,
}

fn invalid() -> UmbraError {
    UmbraError::new(
        ErrorKind::InvalidState,
        "supervisor.spawn",
        "stale or mismatched spawn token",
    )
}

impl PendingSpawns {
    pub(crate) fn prepare(
        &mut self,
        token: SpawnToken,
        plan: SpawnPlan,
        context: &ProcessContext,
        carried: &Carried,
    ) -> Result<SpawnAuthorization> {
        if token.parent != context.task
            || token.exec_generation != context.exec_generation
            || self.active.contains_key(&token.parent)
            || self
                .last
                .get(&token.parent)
                .is_some_and(|last| token.sequence <= *last)
        {
            return Err(invalid());
        }
        validate(&plan, context, carried)?;
        self.epoch = self.epoch.checked_add(1).ok_or_else(invalid)?;
        let authorization = SpawnAuthorization {
            token,
            digest: plan.digest,
            table_generation: self.epoch,
        };
        self.last.insert(token.parent, token.sequence);
        self.active
            .insert(token.parent, (authorization, plan, None));
        Ok(authorization)
    }

    pub(crate) fn directories(
        &mut self,
        authorization: SpawnAuthorization,
        context: &ProcessContext,
        verified: bool,
        namespace: &mut dyn umbra_overlay::NamespaceSession,
    ) -> Result<Option<umbra_core::SpawnDirectories>> {
        use umbra_overlay::StartLookup;
        let plan = self.plan(authorization)?;
        if !plan
            .actions
            .iter()
            .any(|a| matches!(a, SpawnAction::Chdir(_)))
        {
            return Ok(None);
        }
        let mut cursor = context.clone();
        let mut known = verified;
        let mut paths = Vec::new();
        let mut directory = None;
        let mut failed = false;
        for (index, action) in plan.actions.iter().enumerate() {
            let SpawnAction::Chdir(original) = action else {
                continue;
            };
            let mut path = umbra_core::SpawnPath {
                index: index as u8,
                original: original.clone(),
                target: Vec::new(),
                failure: None,
            };
            if !failed {
                let result = if original.is_empty() {
                    StartLookup::Missing
                } else {
                    let name = umbra_core::BytePath::new(original.clone())?;
                    if !known && !name.is_absolute() {
                        return Err(UmbraError::new(
                            ErrorKind::StaleHandle,
                            "supervisor.spawn",
                            "unverified relative starting directory",
                        ));
                    }
                    namespace.starting_directory(&cursor, &name, directory.as_deref())?
                };
                path.failure = match result {
                    StartLookup::Found(binding) => {
                        path.target = binding.physical.0.as_bytes().to_vec();
                        cursor.cwd = binding.logical.clone();
                        known = true;
                        directory = Some(Box::new(binding));
                        None
                    }
                    StartLookup::Missing => Some(2),
                    StartLookup::NotDirectory => Some(20),
                    StartLookup::Denied => Some(13),
                    StartLookup::Loop => Some(62),
                    StartLookup::NameTooLong => Some(63),
                };
                failed = path.failure.is_some();
                if failed {
                    directory = None;
                }
            }
            paths.push(path);
        }
        let expected = directory.as_ref().map(|d| *d.kernel_object.0.as_bytes());
        self.active
            .get_mut(&authorization.token.parent)
            .ok_or_else(invalid)?
            .2 = directory;
        Ok(Some(umbra_core::SpawnDirectories {
            authorization,
            paths,
            expected,
        }))
    }

    pub(crate) fn directory(
        &self,
        authorization: SpawnAuthorization,
    ) -> Result<Option<&umbra_overlay::StartingDirectory>> {
        self.plan(authorization)?;
        Ok(self.active[&authorization.token.parent].2.as_deref())
    }

    pub(crate) fn plan(&self, authorization: SpawnAuthorization) -> Result<&SpawnPlan> {
        let (stored, plan, _) = self
            .active
            .get(&authorization.token.parent)
            .ok_or_else(invalid)?;
        if *stored != authorization {
            return Err(invalid());
        }
        Ok(plan)
    }

    pub(crate) fn consume(&mut self, authorization: SpawnAuthorization) -> Result<SpawnPlan> {
        self.plan(authorization)?;
        Ok(self.active.remove(&authorization.token.parent).unwrap().1)
    }
}

/// Copies made by `F_DUPFD`, which a new image takes over.
pub(crate) type Carried = std::collections::BTreeSet<(TaskId, umbra_core::TracedFd)>;

pub(crate) fn validate(
    plan: &SpawnPlan,
    context: &ProcessContext,
    carried: &Carried,
) -> Result<()> {
    validate_references(
        plan,
        |number| number >= 0 && context.fds.contains_key(&umbra_core::TracedFd(number)),
        |number| carried.contains(&(context.task, umbra_core::TracedFd(number))),
    )
}

/// The routed numbers a spawned child has, each with the parent's number it
/// comes from.
pub(crate) struct ChildTable {
    pub(crate) routed: std::collections::BTreeMap<umbra_core::TracedFd, umbra_core::TracedFd>,
}

/// The kernel's order: close-on-fork, the actions, then close-on-exec, or
/// everything that no action named with close-by-default.
pub(crate) fn child_table(
    plan: &SpawnPlan,
    context: &ProcessContext,
    unforked: &Carried,
) -> ChildTable {
    let mut table: std::collections::BTreeMap<_, _> = context
        .fds
        .iter()
        .filter(|(fd, _)| !unforked.contains(&(context.task, **fd)))
        .map(|(fd, state)| (*fd, (*fd, state.flags.close_on_exec, false)))
        .collect();
    for action in &plan.actions {
        match *action {
            SpawnAction::Close(number) => {
                table.remove(&umbra_core::TracedFd(number));
            }
            SpawnAction::Dup2(source, target) => {
                let (source, target) = (umbra_core::TracedFd(source), umbra_core::TracedFd(target));
                match table.get(&source).copied() {
                    // A number copied onto itself keeps its close-on-exec flag.
                    Some((origin, exec, _)) => {
                        table.insert(target, (origin, exec && source == target, true));
                    }
                    None => {
                        table.remove(&target);
                    }
                }
            }
            SpawnAction::Inherit(number) => {
                if let Some(entry) = table.get_mut(&umbra_core::TracedFd(number)) {
                    (entry.1, entry.2) = (false, true);
                }
            }
            _ => {}
        }
    }
    let routed = table
        .into_iter()
        .filter(|(_, (_, exec, named))| {
            if plan.close_on_exec_default {
                *named
            } else {
                !exec
            }
        })
        .map(|(fd, (origin, ..))| (fd, origin))
        .collect();
    ChildTable { routed }
}

fn validate_references(
    plan: &SpawnPlan,
    mut virtual_fd: impl FnMut(i32) -> bool,
    carried: impl Fn(i32) -> bool,
) -> Result<()> {
    if plan.actions.len() > 64 {
        return Err(UmbraError::new(
            ErrorKind::InvalidState,
            "supervisor.spawn",
            "spawn malformed packed descriptor",
        ));
    }
    // A dup2 action can give the child a routed entry, but only from a carried
    // copy; `child_table` follows those. Any other virtual operand is refused here
    // against the frozen table, whatever the earlier actions did, so an action
    // cannot close a virtual slot and disguise a later collision.
    for action in &plan.actions {
        if let Some(diagnostic) = action.unsupported_diagnostic() {
            return Err(UmbraError::new(
                ErrorKind::UnsupportedCapability,
                "supervisor.spawn",
                diagnostic,
            ));
        }
        let collides = match *action {
            SpawnAction::Inherit(fd) => virtual_fd(fd) && !carried(fd),
            SpawnAction::Close(fd) => virtual_fd(fd) && !carried(fd),
            SpawnAction::Dup2(source, destination) => {
                (virtual_fd(source) && !carried(source))
                    || (virtual_fd(destination) && !carried(destination))
            }
            SpawnAction::Chdir(ref path) => {
                if path.len() >= 1024 || path.contains(&0) {
                    return Err(invalid());
                }
                false
            }
            SpawnAction::Unsupported(_) => unreachable!("refused above"),
        };
        if collides {
            return Err(UmbraError::new(
                ErrorKind::UnsupportedCapability,
                "supervisor.spawn",
                "spawn virtual descriptor action",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_action_refusals_follow_caller_order() {
        for (actions, diagnostic) in [
            (
                vec![SpawnAction::Dup2(4096, 100), SpawnAction::Unsupported(5)],
                "spawn virtual descriptor action",
            ),
            (
                vec![SpawnAction::Unsupported(5), SpawnAction::Dup2(4096, 100)],
                "spawn unsupported action CHDIR",
            ),
        ] {
            let plan = SpawnPlan {
                digest: [0; 32],
                actions,
                close_on_exec_default: false,
            };
            assert!(validate_references(&plan, |fd| fd == 4096, |_| false)
                .unwrap_err()
                .to_string()
                .contains(diagnostic));
        }
    }

    #[test]
    fn authorization_is_single_use_thread_bound_and_cleared_after_error() {
        use umbra_core::{Architecture, BytePath, TaskIdentity, ThreadId};
        let task = TaskId(TaskIdentity {
            native_id: 11,
            generation: 3,
        });
        let thread = ThreadId(TaskIdentity {
            native_id: 12,
            generation: 3,
        });
        let context = ProcessContext {
            task,
            parent: None,
            architecture: Architecture::Aarch64,
            abi: "test".into(),
            exec_generation: 7,
            cwd: BytePath::new(b"/".to_vec()).unwrap(),
            root: BytePath::new(b"/".to_vec()).unwrap(),
            fds: BTreeMap::new(),
        };
        let mut token = SpawnToken {
            run_generation: 1,
            parent: task,
            exec_generation: 7,
            thread,
            sequence: 1,
        };
        let plan = SpawnPlan {
            digest: [42; 32],
            actions: vec![SpawnAction::Close(-1)],
            close_on_exec_default: false,
        };
        let mut pending = PendingSpawns::default();
        let authorization = pending
            .prepare(token, plan.clone(), &context, &Carried::new())
            .unwrap();
        assert!(pending
            .prepare(token, plan.clone(), &context, &Carried::new())
            .is_err());
        for field in 0..6 {
            let mut wrong = authorization;
            match field {
                0 => wrong.token.thread.0.native_id += 1,
                1 => wrong.token.exec_generation += 1,
                2 => wrong.token.sequence += 1,
                3 => wrong.digest[0] ^= 1,
                4 => wrong.table_generation += 1,
                5 => wrong.token.run_generation += 1,
                _ => unreachable!(),
            }
            assert!(pending.consume(wrong).is_err());
            assert_eq!(pending.plan(authorization).unwrap(), &plan);
        }
        assert_eq!(pending.consume(authorization).unwrap(), plan);
        assert!(pending.consume(authorization).is_err());
        assert!(pending
            .prepare(token, plan.clone(), &context, &Carried::new())
            .is_err());
        token.sequence += 1;
        let next = pending
            .prepare(token, plan.clone(), &context, &Carried::new())
            .unwrap();
        assert_ne!(next.table_generation, authorization.table_generation);
        assert!(pending.plan(authorization).is_err());
        assert_eq!(pending.consume(next).unwrap(), plan);
        token.sequence += 1;
        token.exec_generation += 1;
        assert!(pending
            .prepare(token, plan, &context, &Carried::new())
            .is_err());
    }

    #[test]
    fn concurrent_parents_complete_out_of_order_without_crossing_policies() {
        use umbra_core::{Architecture, BytePath, TaskIdentity, ThreadId};
        let mut pending = PendingSpawns::default();
        let mut authorizations = Vec::new();
        for parent in 1..=16 {
            let task = TaskId(TaskIdentity {
                native_id: parent,
                generation: 1,
            });
            let context = ProcessContext {
                task,
                parent: None,
                architecture: Architecture::Aarch64,
                abi: "test".into(),
                exec_generation: 0,
                cwd: BytePath::new(b"/".to_vec()).unwrap(),
                root: BytePath::new(b"/".to_vec()).unwrap(),
                fds: BTreeMap::new(),
            };
            let token = SpawnToken {
                run_generation: 1,
                parent: task,
                exec_generation: 0,
                thread: ThreadId(TaskIdentity {
                    native_id: parent + 100,
                    generation: 1,
                }),
                sequence: 1,
            };
            let plan = SpawnPlan {
                digest: [parent as u8; 32],
                actions: vec![SpawnAction::Close(parent as i32)],
                close_on_exec_default: parent % 2 == 0,
            };
            let auth = pending
                .prepare(token, plan.clone(), &context, &Carried::new())
                .unwrap();
            let mut competing = token;
            competing.thread.0.native_id += 1000;
            competing.sequence += 1;
            assert!(pending
                .prepare(competing, plan.clone(), &context, &Carried::new())
                .is_err());
            assert_eq!(pending.plan(auth).unwrap(), &plan);
            authorizations.push((auth, plan));
        }
        let mut crossed = authorizations[0].0;
        crossed.token.parent = authorizations[1].0.token.parent;
        assert!(pending.consume(crossed).is_err());
        for (auth, plan) in authorizations.into_iter().rev() {
            assert_eq!(pending.consume(auth).unwrap(), plan);
            assert!(pending.consume(auth).is_err());
        }
        assert!(pending.active.is_empty());
    }

    #[test]
    fn every_source_destination_and_earlier_close_is_checked() {
        for actions in [
            vec![SpawnAction::Close(4096)],
            vec![SpawnAction::Inherit(4096)],
            vec![SpawnAction::Dup2(4096, 1)],
            vec![SpawnAction::Dup2(1, 4096)],
            vec![SpawnAction::Close(4096), SpawnAction::Dup2(1, 4096)],
            vec![SpawnAction::Dup2(4, 1), SpawnAction::Inherit(4096)],
        ] {
            let plan = SpawnPlan {
                digest: [0; 32],
                actions,
                close_on_exec_default: false,
            };
            assert!(validate_references(&plan, |fd| fd == 4096, |_| false)
                .unwrap_err()
                .to_string()
                .contains("spawn virtual descriptor action"));
        }
        let plan = SpawnPlan {
            digest: [0; 32],
            actions: vec![
                SpawnAction::Close(3),
                SpawnAction::Dup2(-1, 3),
                SpawnAction::Inherit(3),
            ],
            close_on_exec_default: true,
        };
        validate_references(&plan, |fd| fd == 4096, |_| false).unwrap();
    }

    fn table(
        fds: &[(i32, bool)],
        unforked: &[i32],
        actions: Vec<SpawnAction>,
        close_on_exec_default: bool,
    ) -> Vec<(i32, i32)> {
        let mut context = ProcessContext {
            task: TaskId(umbra_core::TaskIdentity {
                native_id: 1,
                generation: 1,
            }),
            parent: None,
            architecture: umbra_core::Architecture::Aarch64,
            abi: "test".into(),
            exec_generation: 0,
            cwd: umbra_core::BytePath::new(b"/".to_vec()).unwrap(),
            root: umbra_core::BytePath::new(b"/".to_vec()).unwrap(),
            fds: BTreeMap::new(),
        };
        for (fd, close_on_exec) in fds {
            let state = umbra_core::FdState {
                filesystem: None,
                object: umbra_core::ObjectId(uuid::Uuid::new_v4()),
                logical_path: None,
                directory: false,
                flags: umbra_core::OpenFlags {
                    close_on_exec: *close_on_exec,
                    ..Default::default()
                },
                offset: 0,
            };
            context.fds.insert(umbra_core::TracedFd(*fd), state);
        }
        let unforked = unforked
            .iter()
            .map(|fd| (context.task, umbra_core::TracedFd(*fd)))
            .collect();
        let plan = SpawnPlan {
            digest: [0; 32],
            actions,
            close_on_exec_default,
        };
        child_table(&plan, &context, &unforked)
            .routed
            .iter()
            .map(|(fd, origin)| (fd.0, origin.0))
            .collect()
    }

    /// Close-on-fork, then the actions, then close-on-exec.
    #[test]
    fn child_table_follows_the_kernel_s_order() {
        use SpawnAction::{Close, Dup2};
        let fds = [(6, false), (7, true), (8, false), (9, false)];
        let actions = vec![Dup2(7, 1), Close(6), Dup2(8, 9)];
        // 7 is closed by the exec after its copy to 1. 8 did not reach the child,
        // so the copy of it closes 9.
        assert_eq!(table(&fds, &[8], actions, false), [(1, 7)]);
        assert_eq!(
            table(&fds, &[], vec![Dup2(8, 9), Dup2(9, 20)], false),
            [(6, 6), (8, 8), (9, 8), (20, 8)]
        );
    }

    #[test]
    fn child_table_keeps_close_on_exec_of_a_self_copy() {
        use SpawnAction::{Dup2, Inherit};
        assert_eq!(table(&[(7, true)], &[], vec![Dup2(7, 7)], false), []);
        assert_eq!(table(&[(7, true)], &[], vec![Inherit(7)], false), [(7, 7)]);
        assert_eq!(table(&[(7, false)], &[], vec![Dup2(7, 7)], false), [(7, 7)]);
    }

    #[test]
    fn child_table_close_by_default_keeps_named_numbers() {
        use SpawnAction::{Dup2, Inherit};
        let fds = [(7, true), (8, false), (9, false)];
        assert_eq!(
            table(&fds, &[], vec![Inherit(7), Dup2(8, 20)], true),
            [(7, 7), (20, 8)]
        );
    }
}

#[cfg(all(feature = "mutation-probe-spawn-lifecycle", unix))]
pub(crate) fn before_ready(child: TaskId) -> Result<()> {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        time::Duration,
    };
    if std::env::var("UMBRA_FIX_243_PROBE_PHASE").as_deref() != Ok("policy-ready") {
        return Ok(());
    }
    let socket = std::env::var_os("UMBRA_FIX_243_PROBE_SOCKET").ok_or_else(invalid)?;
    let mut stream = UnixStream::connect(socket).map_err(|_| invalid())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .map_err(|_| invalid())?;
    writeln!(stream, "policy-ready {}", child.0.native_id).map_err(|_| invalid())?;
    let mut command = [0];
    stream.read_exact(&mut command).map_err(|_| invalid())?;
    if command[0] != b'E' {
        return Err(invalid());
    }
    if matches!(
        std::env::var("UMBRA_FIX_243_PROBE_TRIGGER").as_deref(),
        Ok("deadline" | "session-drop" | "backend-drop" | "terminate")
    ) {
        // Exercise the provider at Ready receipt, before caller delivery.
        return Ok(());
    }
    if std::env::var("UMBRA_FIX_243_PROBE_TRIGGER").as_deref() == Ok("watchdog") {
        // The fixture configures the provider's real watchdog to ten seconds.
        // Keep policy Ready withheld until that registered owner has expired.
        std::thread::sleep(Duration::from_secs(11));
    }
    Err(UmbraError::new(
        ErrorKind::InvalidState,
        "spawn probe",
        "injected policy-before-Ready failure",
    ))
}
