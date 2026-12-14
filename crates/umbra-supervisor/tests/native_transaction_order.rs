//! Forced native entry ordering through the real supervisor and overlay.
#[allow(dead_code)]
mod support;

use support::Harness;
use umbra_core::{BytePath, DirRef, FsOp, OpenFlags, OperationOutcome, TaskId, ThreadId};

fn read_open() -> FsOp {
    FsOp::Open {
        dir: DirRef::Cwd,
        path: BytePath::new(b"file".to_vec()).unwrap(),
        flags: OpenFlags {
            read: true,
            ..OpenFlags::default()
        },
        mode: 0,
    }
}

fn collision(children: u64, parent_owner: bool) {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let children: Vec<_> = (2..2 + children).map(|id| h.child(id)).collect();
    let owner = if parent_owner {
        root
    } else {
        *children.last().unwrap()
    };
    let receipt_start = h.receipts().len();
    h.entry_for(owner, read_open())
        .expect("first open prepares");
    let mark = h.mark();
    let peers: Vec<_> = children
        .iter()
        .copied()
        .filter(|task| *task != owner)
        .collect();
    for peer in &peers {
        h.entry_for(*peer, read_open())
            .expect("competing native entry must wait for its owner");
        assert!(
            h.resumes_since(mark).is_empty(),
            "held entries must remain stopped"
        );
    }
    let mut order = vec![owner];
    order.extend(peers);
    for (index, task) in order.iter().enumerate() {
        let mark = h.mark();
        h.outcome_for(
            *task,
            OperationOutcome::Success {
                return_value: 10 + index as u64,
            },
        )
        .expect("the real outcome completes and admits the next entry");
        let resumed: Vec<_> = h
            .resumes_since(mark)
            .into_iter()
            .map(|c| c.thread)
            .collect();
        let mut expected = vec![ThreadId(task.0)];
        if let Some(next) = order.get(index + 1) {
            expected.push(ThreadId(next.0));
        }
        assert_eq!(resumed, expected);
    }
    let receipts = h.receipts()[receipt_start..].to_vec();
    let prepared: Vec<_> = receipts
        .iter()
        .filter(|s| s.starts_with("prepare ok "))
        .map(|s| s.split_whitespace().nth(2).unwrap().to_owned())
        .collect();
    assert_eq!(prepared.len(), order.len());
    let unique: std::collections::BTreeSet<_> = prepared.iter().collect();
    assert_eq!(
        unique.len(),
        order.len(),
        "every operation has a distinct identity"
    );
    let phases: Vec<_> = receipts
        .iter()
        .filter_map(|s| {
            if s.starts_with("registers ") {
                return None;
            }
            if s.starts_with("resume ") {
                return Some("resume".to_owned());
            }
            if s.starts_with("outcome ") {
                return Some("outcome".to_owned());
            }
            Some(s.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
        })
        .collect();
    let expected: Vec<_> = order
        .iter()
        .flat_map(|_| {
            [
                "resolve enter",
                "resolve ok",
                "prepare enter",
                "prepare ok",
                "resume",
                "outcome",
                "observe_result enter",
                "observe_result ok",
                "commit enter",
                "commit ok",
                "resume",
            ]
        })
        .collect();
    assert_eq!(
        phases, expected,
        "next resolution follows successful commit and the real return"
    );
    for (index, id) in prepared.iter().enumerate() {
        for phase in [
            "prepare enter",
            "prepare ok",
            "observe_result enter",
            "observe_result ok",
            "commit enter",
            "commit ok",
        ] {
            assert_eq!(
                receipts
                    .iter()
                    .filter(|s| s.starts_with(&format!("{phase} {id}")))
                    .count(),
                1
            );
        }
        assert!(receipts.iter().any(|s| s
            == &format!(
                "observe_result ok {id} Success {{ return_value: {} }}",
                10 + index
            )));
    }
    assert!(!h.supervisor.is_poisoned());
    assert!(
        h.journal_records().is_empty(),
        "read-only operations have no mutation journal records"
    );
    for task in children.iter().chain(std::iter::once(&root)) {
        h.supervisor
            .handle_event(umbra_core::TraceEvent::Exit {
                task: *task,
                status: umbra_core::ExitStatus::Code(0),
            })
            .unwrap();
        assert_eq!(
            h.supervisor.state().processes.processes[task].lifecycle,
            umbra_supervisor::ProcessLifecycle::Exited(umbra_core::ExitStatus::Code(0))
        );
    }
    assert_eq!(
        h.supervisor.state().processes.processes.len(),
        children.len() + 1
    );
    // Parent wait receipts belong to the native fixture: TraceEvent has no wait event.
}

#[test]
fn f311_four_children_forced_order() {
    collision(4, false);
}

#[test]
fn f311_parent_child_forced_order() {
    collision(1, true);
}

fn launch(task: TaskId) -> umbra_core::TraceEvent {
    umbra_core::TraceEvent::ScriptLookup {
        task,
        thread: ThreadId(task.0),
        path: BytePath::new(b"/tools/check".to_vec()).unwrap(),
    }
}

#[test]
fn twinsign_lock_owner_names_launch() {
    for flags in [0x10, 0x20] {
        let mut h = Harness::new(&[(b"file", b"contents")]);
        let owner = TaskId(h.thread().0);
        let peer = h.child(2);
        h.entry_with_flags(owner, read_open(), flags).unwrap();
        let mark = h.mark();
        let err = h.supervisor.handle_event(launch(peer)).unwrap_err();
        assert_eq!(err.kind, umbra_core::ErrorKind::InvalidState);
        assert!(h.resumes_since(mark).is_empty());
        assert_eq!(
            err.context,
            "native entry collision: cannot launch /tools/check"
        );
    }
}

#[test]
fn twinsign_queued_lock_names_launch() {
    for flags in [0x10, 0x20] {
        let mut h = Harness::new(&[(b"file", b"contents")]);
        let owner = TaskId(h.thread().0);
        let lock = h.child(2);
        let reader = h.child(3);
        let peer = h.child(4);
        h.entry_for(owner, read_open()).unwrap();
        let mark = h.mark();
        h.entry_with_flags(lock, read_open(), flags).unwrap();
        h.entry_for(reader, read_open()).unwrap();
        h.supervisor.handle_event(launch(peer)).unwrap();
        assert!(h.resumes_since(mark).is_empty());
        let err = h
            .outcome_for(owner, OperationOutcome::Success { return_value: 7 })
            .unwrap_err();
        assert_eq!(err.kind, umbra_core::ErrorKind::InvalidState);
        let resumes = h.resumes_since(mark);
        assert_eq!(resumes.len(), 1);
        assert_eq!(resumes[0].thread, ThreadId(owner.0));
        assert_eq!(
            err.context,
            "lock-at-open collision: cannot launch /tools/check"
        );
    }
}

#[test]
fn twinsign_launch_after_lock_return() {
    for flags in [0x10, 0x20] {
        let mut h = Harness::new(&[(b"file", b"contents"), (b"tools/check", b"binary")]);
        let owner = TaskId(h.thread().0);
        let peer = h.child(2);
        h.entry_with_flags(owner, read_open(), flags).unwrap();
        h.outcome_for(owner, OperationOutcome::Success { return_value: 7 })
            .unwrap();
        let mark = h.mark();
        h.supervisor.handle_event(launch(peer)).unwrap();
        let resumes = h.resumes_since(mark);
        assert_eq!(resumes.len(), 1);
        assert_eq!(resumes[0].thread, ThreadId(peer.0));
        assert!(matches!(
            resumes[0].mode,
            umbra_core::ResumeMode::ScriptBase(umbra_core::ScriptView::Base)
        ));
    }
}

#[test]
fn f311_lock_owner_refuses_peer() {
    for flags in [0x10, 0x20] {
        let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
        let root = TaskId(h.thread().0);
        let peer = h.child(2);
        h.entry_with_flags(root, read_open(), flags).unwrap();
        let mark = h.mark();
        assert_eq!(
            h.entry_for(peer, read_open()).unwrap_err().kind,
            umbra_core::ErrorKind::InvalidState
        );
        assert!(h.resumes_since(mark).is_empty());
    }
}

#[test]
fn f311_held_lock_with_peer_refuses() {
    for flags in [0x10, 0x20] {
        let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
        let root = TaskId(h.thread().0);
        let lock = h.child(2);
        let peer = h.child(3);
        h.entry_for(root, read_open()).unwrap();
        h.entry_with_flags(lock, read_open(), flags).unwrap();
        h.entry_for(peer, read_open()).unwrap();
        let mark = h.mark();
        assert_eq!(
            h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
                .unwrap_err()
                .kind,
            umbra_core::ErrorKind::InvalidState
        );
        assert_eq!(
            h.resumes_since(mark)
                .iter()
                .map(|r| r.thread)
                .collect::<Vec<_>>(),
            vec![ThreadId(root.0)]
        );
        assert_eq!(
            h.receipts()
                .iter()
                .filter(|s| s.starts_with("prepare ok"))
                .count(),
            1
        );
    }
}

#[test]
fn f311_uncontended_lock_preserves_outcome() {
    for flags in [0x10, 0x20] {
        for outcome in [
            OperationOutcome::Success { return_value: 7 },
            OperationOutcome::Failure(umbra_core::Errno(13)),
        ] {
            let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
            let root = TaskId(h.thread().0);
            h.entry_with_flags(root, read_open(), flags).unwrap();
            h.outcome_for(root, outcome.clone()).unwrap();
            assert!(h.receipts().iter().any(
                |s| s.starts_with("observe_result ok") && s.ends_with(&format!("{outcome:?}"))
            ));
            assert!(!h.supervisor.is_poisoned());
        }
    }
}

#[test]
fn f311_not_found_then_peer() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let absent = h.child(2);
    let peer = h.child(3);
    h.entry_for(root, read_open()).unwrap();
    let mut missing = read_open();
    if let FsOp::Open { path, .. } = &mut missing {
        *path = BytePath::new(b"missing".to_vec()).unwrap();
    }
    h.entry_for(absent, missing).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    let mark = h.mark();
    h.outcome_for(absent, OperationOutcome::Failure(umbra_core::Errno(2)))
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(absent.0), ThreadId(peer.0)]
    );
    h.outcome_for(peer, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        2
    );
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("observe_result ok"))
            .count(),
        2
    );
}

fn owner_loss(last_task: bool, thread_only: bool, exec: bool) {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    h.entry_for(root, read_open()).unwrap();
    if !last_task {
        let peer = h.child(2);
        h.entry_for(peer, read_open()).unwrap();
    }
    let mark = h.mark();
    let event = if exec {
        umbra_core::TraceEvent::Exec {
            task: root,
            thread: ThreadId(root.0),
            exec_generation: 1,
        }
    } else if thread_only {
        umbra_core::TraceEvent::ThreadExited {
            task: root,
            thread: ThreadId(root.0),
        }
    } else {
        umbra_core::TraceEvent::Exit {
            task: root,
            status: umbra_core::ExitStatus::Code(0),
        }
    };
    assert_eq!(
        h.supervisor.handle_event(event).unwrap_err().kind,
        umbra_core::ErrorKind::InvalidState
    );
    assert!(h.supervisor.is_poisoned());
    assert_eq!(
        h.supervisor.state().lifecycle,
        umbra_supervisor::RunLifecycle::RecoveryRequired
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .receipts()
        .iter()
        .any(|s| s.starts_with("commit ok") || s.starts_with("abort ok")));
}

#[test]
fn f311_root_exit_with_owner() {
    owner_loss(false, false, false);
}

#[test]
fn f311_run_end_with_owner() {
    owner_loss(true, false, false);
}

#[test]
fn f311_owner_thread_exit() {
    owner_loss(false, true, false);
}

#[test]
fn f311_owner_exec() {
    owner_loss(false, false, true);
}

#[test]
fn f311_owner_program_killed_fail_closes() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    let mark = h.mark();
    assert_eq!(
        h.supervisor
            .handle_event(umbra_core::TraceEvent::Exit {
                task: root,
                status: umbra_core::ExitStatus::Signal(9),
            })
            .unwrap_err()
            .kind,
        umbra_core::ErrorKind::InvalidState
    );
    assert!(h.supervisor.is_poisoned());
    assert_eq!(
        h.supervisor.state().lifecycle,
        umbra_supervisor::RunLifecycle::RecoveryRequired
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .receipts()
        .iter()
        .any(|s| s.starts_with("commit ok") || s.starts_with("abort ok")));
}

#[test]
fn f311_cancellation_fail_closes() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.supervisor
        .terminate_tree(umbra_core::TerminationPolicy::Immediate)
        .unwrap();
    let mark = h.mark();
    let error = h
        .outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap_err();
    assert_eq!(error.kind, umbra_core::ErrorKind::InvalidState);
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h.receipts().iter().any(|s| s.starts_with("commit ok")));
}

#[test]
fn f311_provider_loss_fail_closes() {
    failed_poll_with_held_peer(false);
}

#[test]
fn f311_cutoff_fail_closes() {
    failed_poll_with_held_peer(true);
}

fn failed_poll_with_held_peer(cutoff: bool) {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    let mark = h.mark();
    if cutoff {
        h.expire_poll();
    } else {
        h.fail_poll();
    }
    assert_eq!(
        h.supervisor.step().unwrap_err().operation,
        if cutoff {
            "provider.transport"
        } else {
            "scripted.poll"
        }
    );
    assert!(h.supervisor.is_poisoned());
    assert_eq!(
        h.supervisor.step().unwrap_err().operation,
        "supervisor.step"
    );
    let receipt_mark = h.receipts().len();
    assert!(h
        .outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .is_err());
    assert!(
        !h.receipts()[receipt_mark..]
            .iter()
            .any(|s| s.starts_with("observe_result")
                || s.starts_with("commit")
                || s.starts_with("abort")),
        "a return delivered after poll failure must not touch the owner transaction"
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .receipts()
        .iter()
        .any(|s| s.starts_with("commit ok") || s.starts_with("abort ok")));
}

#[test]
fn f311_commit_failure_fail_closes() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.fail_commit();
    let mark = h.mark();
    assert_eq!(
        h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
            .unwrap_err()
            .operation,
        "scripted.commit"
    );
    assert!(h.supervisor.is_poisoned());
    assert_eq!(
        h.supervisor.state().lifecycle,
        umbra_supervisor::RunLifecycle::RecoveryRequired
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .receipts()
        .iter()
        .any(|s| s.starts_with("commit ok") || s.starts_with("abort ok")));
}

#[test]
fn f311_storage_failure_fail_closes() {
    let mut h = Harness::with_receipts(&[]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    let mut create = read_open();
    if let FsOp::Open { flags, mode, .. } = &mut create {
        flags.create = true;
        flags.write = true;
        *mode = 0o600;
    }
    h.entry_for(root, create).unwrap();
    std::fs::write(h.rewritten_path(root), b"created").unwrap();
    h.entry_for(peer, read_open()).unwrap();
    // Flush traverses the entire run. A physical symlink is refused by storage
    // before opening it, even though the owner file itself can be corroborated.
    let obstacle = h.shadow_root.join("flush-obstacle");
    std::os::unix::fs::symlink("missing", &obstacle).unwrap();
    let mark = h.mark();
    let error = h
        .outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap_err();
    assert_eq!(error.kind, umbra_core::ErrorKind::UnsupportedCapability);
    assert_eq!(error.operation, "stat: symlink or special file");
    assert_eq!(error.context, "not supported by local test storage");
    let receipts = h.receipts();
    let observed = receipts
        .iter()
        .position(|s| s.starts_with("observe_result ok"))
        .unwrap();
    let commit = receipts
        .iter()
        .position(|s| s.starts_with("commit enter"))
        .unwrap();
    assert!(
        observed < commit,
        "the real observed outcome must precede the failing flush"
    );
    assert!(h.supervisor.is_poisoned());
    assert_eq!(
        h.supervisor.state().lifecycle,
        umbra_supervisor::RunLifecycle::RecoveryRequired
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .journal_records()
        .iter()
        .any(|r| matches!(r.payload, umbra_core::JournalPayload::Commit)));
    std::fs::remove_file(obstacle).unwrap();
}

#[test]
fn f311_held_exec_discards_old_entry() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let replaced = h.child(2);
    let peer = h.child(3);
    h.entry_for(root, read_open()).unwrap();
    // An old-image entry with a distinct operand must never reach resolve.
    let mut old = read_open();
    if let FsOp::Open { path, .. } = &mut old {
        *path = BytePath::new(b"old-image-only".to_vec()).unwrap();
    }
    h.entry_for(replaced, old).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.supervisor
        .handle_event(umbra_core::TraceEvent::Exec {
            task: replaced,
            thread: ThreadId(replaced.0),
            exec_generation: 1,
        })
        .unwrap();
    h.entry_for(replaced, read_open()).unwrap();
    let mark = h.mark();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(root.0), ThreadId(peer.0)]
    );
    let mark = h.mark();
    h.outcome_for(peer, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(peer.0), ThreadId(replaced.0)]
    );
    h.outcome_for(replaced, OperationOutcome::Success { return_value: 9 })
        .unwrap();
    let receipts = h.receipts();
    assert!(!receipts.iter().any(|s| s.contains("old-image-only")));
    assert_eq!(
        receipts
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        3
    );
    assert_eq!(
        receipts
            .iter()
            .filter(|s| s.starts_with("commit ok"))
            .count(),
        3
    );
    let contexts = h.resolved_contexts();
    assert_eq!(
        contexts
            .iter()
            .map(|c| (c.task, c.exec_generation))
            .collect::<Vec<_>>(),
        vec![(root, 0), (peer, 0), (replaced, 1)]
    );
    assert!(!h.supervisor.is_poisoned());
}

#[test]
fn f311_held_thread_end() {
    held_entry_end(false);
}

#[test]
fn f311_held_task_termination() {
    held_entry_end(true);
}

fn held_entry_end(task_exit: bool) {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let ended = h.child(2);
    let peer = h.child(3);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(ended, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.supervisor
        .handle_event(if task_exit {
            umbra_core::TraceEvent::Exit {
                task: ended,
                status: umbra_core::ExitStatus::Signal(9),
            }
        } else {
            umbra_core::TraceEvent::ThreadExited {
                task: ended,
                thread: ThreadId(ended.0),
            }
        })
        .unwrap();
    let mark = h.mark();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(root.0), ThreadId(peer.0)]
    );
    h.outcome_for(peer, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        2
    );
}

#[test]
fn f311_root_exit_with_descendant_owner() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let owner = h.child(2);
    let peer = h.child(3);
    h.entry_for(owner, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.supervisor
        .handle_event(umbra_core::TraceEvent::Exit {
            task: root,
            status: umbra_core::ExitStatus::Code(0),
        })
        .unwrap();
    let mark = h.mark();
    h.outcome_for(owner, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(owner.0), ThreadId(peer.0)]
    );
    h.outcome_for(peer, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    assert!(!h.supervisor.is_poisoned());
}

#[test]
fn f311_return_before_peer_entry() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    let mark = h.mark();
    h.entry_for(peer, read_open()).unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(peer.0)]
    );
    h.outcome_for(peer, OperationOutcome::Failure(umbra_core::Errno(13)))
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("commit ok"))
            .count(),
        1
    );
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("abort ok"))
            .count(),
        1
    );
}

#[test]
fn f311_duplicate_return_does_not_release_peer() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let owner = h.child(2);
    let peer = h.child(3);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(owner, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    let mark = h.mark();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(root.0)]
    );
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        2
    );
    h.outcome_for(owner, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    h.outcome_for(peer, OperationOutcome::Success { return_value: 9 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("commit ok"))
            .count(),
        3
    );
}

#[test]
fn f311_wrong_generation_return_does_not_release() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let peer = h.child(2);
    h.entry_for(root, read_open()).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    let mut wrong_task = root;
    wrong_task.0.generation += 1;
    let mark = h.mark();
    assert_eq!(
        h.supervisor
            .handle_event(umbra_core::TraceEvent::SyscallExit {
                task: wrong_task,
                thread: ThreadId(root.0),
                outcome: OperationOutcome::Success { return_value: 7 },
            })
            .unwrap_err()
            .kind,
        umbra_core::ErrorKind::InvalidState
    );
    assert!(h.resumes_since(mark).is_empty());
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(!h
        .receipts()
        .iter()
        .any(|s| s.starts_with("observe_result enter")));
}

#[test]
fn f311_prepare_resume_failure_fail_closes() {
    for phase in ["rewrite", "resume"] {
        let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
        let root = TaskId(h.thread().0);
        let failing = h.child(2);
        let peer = h.child(3);
        h.entry_for(root, read_open()).unwrap();
        h.entry_for(failing, read_open()).unwrap();
        h.entry_for(peer, read_open()).unwrap();
        h.fail_platform(failing, phase);
        let mark = h.mark();
        let error = h
            .outcome_for(root, OperationOutcome::Success { return_value: 7 })
            .unwrap_err();
        assert_eq!(error.operation, "scripted.platform");
        assert_eq!(error.context, phase);
        assert!(h.supervisor.is_poisoned());
        assert_eq!(
            h.resumes_since(mark)
                .iter()
                .map(|r| r.thread)
                .collect::<Vec<_>>(),
            vec![ThreadId(root.0)]
        );
        assert_eq!(
            h.receipts()
                .iter()
                .filter(|s| s.starts_with("prepare ok"))
                .count(),
            2
        );
        assert_eq!(
            h.receipts()
                .iter()
                .filter(|s| s.starts_with("commit ok"))
                .count(),
            1
        );
    }
}

#[test]
fn f311_deny_then_peer() {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    h.entry_for(
        root,
        FsOp::Symlink {
            target: BytePath::new(b"loop".to_vec()).unwrap(),
            link_dir: DirRef::Cwd,
            link_name: BytePath::new(b"loop".to_vec()).unwrap(),
        },
    )
    .unwrap();
    h.outcome_for(root, OperationOutcome::Success { return_value: 0 })
        .unwrap();
    h.clear_receipts();
    let denied = h.child(2);
    let peer = h.child(3);
    h.entry_for(root, read_open()).unwrap();
    let mut operation = read_open();
    if let FsOp::Open { path, .. } = &mut operation {
        *path = BytePath::new(b"loop".to_vec()).unwrap();
    }
    h.entry_for(denied, operation).unwrap();
    h.entry_for(peer, read_open()).unwrap();
    h.outcome_for(root, OperationOutcome::Success { return_value: 7 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    assert!(
        h.receipts()
            .iter()
            .any(|s| s == "emulated Failure(Errno(62))"),
        "{:?}",
        h.receipts()
    );
    let mark = h.mark();
    h.outcome_for(denied, OperationOutcome::Failure(umbra_core::Errno(62)))
        .unwrap();
    assert_eq!(
        h.resumes_since(mark)
            .iter()
            .map(|r| r.thread)
            .collect::<Vec<_>>(),
        vec![ThreadId(denied.0), ThreadId(peer.0)]
    );
    h.outcome_for(peer, OperationOutcome::Success { return_value: 8 })
        .unwrap();
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        2
    );
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("observe_result ok"))
            .count(),
        2
    );
}

#[test]
fn f311_mutation_fifo_records() {
    use std::os::unix::fs::PermissionsExt;
    use umbra_core::{JournalIntent, JournalPayload};
    let mut h = Harness::with_receipts(&[]);
    let tasks = [TaskId(h.thread().0), h.child(2), h.child(3)];
    for (task, name) in tasks.into_iter().zip(["a", "b", "c"]) {
        let mut operation = read_open();
        if let FsOp::Open {
            path, flags, mode, ..
        } = &mut operation
        {
            *path = BytePath::new(name.as_bytes().to_vec()).unwrap();
            flags.create = true;
            flags.write = true;
            *mode = 0o600;
        }
        h.entry_for(task, operation).unwrap();
    }
    let mut paths = Vec::new();
    for (index, task) in tasks.into_iter().enumerate() {
        let path = h.rewritten_path(task);
        paths.push(path.clone());
        let outcome = if index < 2 {
            std::fs::write(&path, b"created").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            OperationOutcome::Success {
                return_value: 7 + index as u64,
            }
        } else {
            OperationOutcome::Failure(umbra_core::Errno(13))
        };
        h.outcome_for(task, outcome).unwrap();
    }
    let journal = h.journal_records();
    assert!(!journal.iter().any(|r| matches!(
        r.payload,
        JournalPayload::Lifecycle(umbra_core::JournalLifecycle::RecoveryRequired)
    )));
    let records: Vec<_> = journal
        .into_iter()
        .filter(|r| {
            !matches!(
                r.payload,
                JournalPayload::Lifecycle(_) | JournalPayload::Custody(_)
            )
        })
        .collect();
    assert_eq!(records.len(), 9, "{records:?}");
    assert!(records.windows(2).all(|w| w[0].sequence < w[1].sequence));
    for (index, group) in records.as_chunks::<3>().0.iter().enumerate() {
        let expected_path = [b'/', b'a' + index as u8];
        assert!(matches!(&group[0].payload, JournalPayload::Prepare {
            intent: JournalIntent::Create { object, path, directory: false, mode: 0o600 }
        } if path.as_bytes() == expected_path && object.0 == group[0].operation_id.0));
        assert_eq!(group[0].operation_id, group[1].operation_id);
        assert_eq!(group[0].operation_id, group[2].operation_id);
        let expected = if index < 2 {
            OperationOutcome::Success {
                return_value: 7 + index as u64,
            }
        } else {
            OperationOutcome::Failure(umbra_core::Errno(13))
        };
        assert_eq!(
            group[1].payload,
            JournalPayload::ObservedResult { outcome: expected }
        );
        if index < 2 {
            assert_eq!(group[2].payload, JournalPayload::Commit);
            assert_eq!(std::fs::read(&paths[index]).unwrap(), b"created");
            assert_eq!(
                std::fs::metadata(&paths[index])
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        } else {
            assert!(matches!(group[2].payload, JournalPayload::Abort { .. }));
            assert!(!paths[index].exists());
        }
    }
    assert_ne!(records[0].operation_id, records[3].operation_id);
    assert_ne!(records[3].operation_id, records[6].operation_id);
    assert_ne!(records[0].operation_id, records[6].operation_id);
}

#[test]
fn f311_queue_crash_journal_prepared() {
    queue_crash_journal(false, false);
}

#[test]
fn f311_queue_crash_journal_observed() {
    queue_crash_journal(true, false);
}

#[test]
fn f311_queue_crash_reopen_prepared() {
    queue_crash_journal(false, true);
}

#[test]
fn f311_queue_crash_reopen_observed() {
    queue_crash_journal(true, true);
}

fn queue_crash_journal(observed: bool, reopen_storage: bool) {
    use umbra_core::{JournalAccess, JournalIntent, JournalPayload, Sequence};
    use umbra_journal::Journal;
    let control = tempfile::tempdir().unwrap();
    let (mut h, mut request) = Harness::with_durable_receipts(&[], control.path());
    let owner = TaskId(h.thread().0);
    let peer = h.child(2);
    for (task, name) in [(owner, b"admitted".as_slice()), (peer, b"held".as_slice())] {
        let mut operation = read_open();
        if let FsOp::Open {
            path, flags, mode, ..
        } = &mut operation
        {
            *path = BytePath::new(name.to_vec()).unwrap();
            flags.create = true;
            flags.write = true;
            *mode = 0o600;
        }
        h.entry_for(task, operation).unwrap();
    }
    assert_eq!(
        h.receipts()
            .iter()
            .filter(|s| s.starts_with("prepare ok"))
            .count(),
        1
    );
    let expected_outcome = OperationOutcome::Success { return_value: 7 };
    if observed {
        std::fs::write(h.rewritten_path(owner), b"durable-create").unwrap();
        h.interrupt_after_observe();
        let error = h.outcome_for(owner, expected_outcome.clone()).unwrap_err();
        assert_eq!(error.operation, "scripted.after_observe");
        assert!(h.supervisor.is_poisoned());
        assert!(!h.receipts().iter().any(|s| s.starts_with("commit ok")));
    }
    // Check the actual backend acknowledgement before close, drop or replay.
    let records = h.journal_records();
    let boundary = records
        .iter()
        .rev()
        .find(|r| {
            if observed {
                matches!(r.payload, JournalPayload::ObservedResult { .. })
            } else {
                matches!(r.payload, JournalPayload::Prepare { .. })
            }
        })
        .unwrap();
    assert!(
        h.durable_flushes()
            .iter()
            .any(|receipt| receipt.run_id == request.control.run_id
                && receipt.writer_epoch == boundary.writer_epoch
                && receipt.sequence >= boundary.sequence),
        "interruption boundary must have a successful real journal flush receipt"
    );
    if reopen_storage {
        use umbra_overlay::NamespaceResolver;
        let process = h.resolved_contexts()[0].clone();
        let physical = h.rewritten_path(owner);
        let before = std::fs::read(&physical).unwrap();
        let held_path = h.shadow_root.join("held");
        let (mut overlay, _storage) = h.interrupt_with_backends().reopen(control.path());
        let error = overlay.resolve(&process, &read_open()).unwrap_err();
        assert_eq!(error.kind, umbra_core::ErrorKind::InvalidState);
        assert_eq!(error.context, "transaction pending or recovery required");
        assert_eq!(std::fs::read(physical).unwrap(), before);
        assert!(!held_path.exists());
        return;
    }
    let _storage = h.interrupt_preserving_storage();
    if let JournalAccess::Writer(authority) = &mut request.access {
        authority.lease_epoch.0 += 1;
        authority.writer_instance_id = "recovery".into();
    }
    let mut journal = umbra_journal_file::FileJournal::new();
    let inventory = journal.open(&request).unwrap();
    assert_eq!(inventory.pending.len(), 1);
    let pending = &inventory.pending[0];
    assert_eq!(pending.writer_epoch.0, 1);
    assert_eq!(
        pending.observed_result,
        observed.then_some(expected_outcome.clone())
    );
    assert!(matches!(&pending.intent, JournalIntent::Create { path, .. }
        if path.as_bytes() == b"/admitted"));
    let records = journal
        .replay(Sequence(0))
        .unwrap()
        .collect::<umbra_core::Result<Vec<_>>>()
        .unwrap();
    let operations: Vec<_> = records
        .iter()
        .filter(|r| {
            !matches!(
                r.payload,
                JournalPayload::Lifecycle(_) | JournalPayload::Custody(_)
            )
        })
        .collect();
    assert_eq!(
        operations.len(),
        if observed { 2 } else { 1 },
        "{operations:?}"
    );
    assert_eq!(operations[0].operation_id, pending.operation_id);
    assert!(matches!(
        operations[0].payload,
        JournalPayload::Prepare { .. }
    ));
    if observed {
        assert_eq!(operations[1].operation_id, pending.operation_id);
        assert_eq!(
            operations[1].payload,
            JournalPayload::ObservedResult {
                outcome: expected_outcome
            }
        );
    }
}
