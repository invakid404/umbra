//! Forced native entry ordering through the real supervisor and overlay.
#[allow(dead_code)]
mod support;

use support::Harness;
use umbra_core::{BytePath, DirRef, FsOp, OpenFlags, OperationOutcome, TaskId, ThreadId};

fn read_open() -> FsOp {
    FsOp::Open {
        dir: DirRef::Cwd,
        path: BytePath::new(b"file".to_vec()).unwrap(),
        flags: OpenFlags { read: true, ..OpenFlags::default() },
        mode: 0,
    }
}

fn collision(children: u64, parent_owner: bool) {
    let mut h = Harness::with_receipts(&[(b"file", b"contents")]);
    let root = TaskId(h.thread().0);
    let children: Vec<_> = (2..2 + children).map(|id| h.child(id)).collect();
    let owner = if parent_owner { root } else { *children.last().unwrap() };
    let receipt_start = h.receipts().len();
    h.entry_for(owner, read_open()).expect("first open prepares");
    let mark = h.mark();
    let peers: Vec<_> = children.iter().copied().filter(|task| *task != owner).collect();
    for peer in &peers {
        h.entry_for(*peer, read_open()).expect("competing native entry must wait for its owner");
        assert!(h.resumes_since(mark).is_empty(), "held entries must remain stopped");
    }
    let mut order = vec![owner];
    order.extend(peers);
    for (index, task) in order.iter().enumerate() {
        let mark = h.mark();
        h.outcome_for(*task, OperationOutcome::Success { return_value: 10 + index as u64 })
            .expect("the real outcome completes and admits the next entry");
        let resumed: Vec<_> = h.resumes_since(mark).into_iter().map(|c| c.thread).collect();
        let mut expected = vec![ThreadId(task.0)];
        if let Some(next) = order.get(index + 1) { expected.push(ThreadId(next.0)); }
        assert_eq!(resumed, expected);
    }
    let receipts = h.receipts()[receipt_start..].to_vec();
    let prepared: Vec<_> = receipts.iter().filter(|s| s.starts_with("prepare ok "))
        .map(|s| s.split_whitespace().nth(2).unwrap().to_owned()).collect();
    assert_eq!(prepared.len(), order.len());
    let unique: std::collections::BTreeSet<_> = prepared.iter().collect();
    assert_eq!(unique.len(), order.len(), "every operation has a distinct identity");
    let phases: Vec<_> = receipts.iter().filter_map(|s| {
        if s.starts_with("registers ") { return None; }
        if s.starts_with("resume ") { return Some("resume".to_owned()); }
        if s.starts_with("outcome ") { return Some("outcome".to_owned()); }
        Some(s.split_whitespace().take(2).collect::<Vec<_>>().join(" "))
    }).collect();
    let expected: Vec<_> = order.iter().flat_map(|_| [
        "resolve enter", "resolve ok", "prepare enter", "prepare ok", "resume",
        "outcome", "observe_result enter", "observe_result ok", "commit enter",
        "commit ok", "resume",
    ]).collect();
    assert_eq!(phases, expected, "next resolution follows successful commit and the real return");
    for (index, id) in prepared.iter().enumerate() {
        for phase in ["prepare enter", "prepare ok", "observe_result enter", "observe_result ok", "commit enter", "commit ok"] {
            assert_eq!(receipts.iter().filter(|s| s.starts_with(&format!("{phase} {id}"))).count(), 1);
        }
        assert!(receipts.iter().any(|s| s == &format!("observe_result ok {id} Success {{ return_value: {} }}", 10 + index)));
    }
    assert!(!h.supervisor.is_poisoned());
    assert!(h.journal_records().is_empty(), "read-only operations have no mutation journal records");
    for task in children.iter().chain(std::iter::once(&root)) {
        h.supervisor.handle_event(umbra_core::TraceEvent::Exit {
            task: *task, status: umbra_core::ExitStatus::Code(0),
        }).unwrap();
        assert_eq!(h.supervisor.state().processes.processes[task].lifecycle,
            umbra_supervisor::ProcessLifecycle::Exited(umbra_core::ExitStatus::Code(0)));
    }
    assert_eq!(h.supervisor.state().processes.processes.len(), children.len() + 1);
    // Parent wait receipts belong to the native fixture: TraceEvent has no wait event.

}

#[test]
fn f311_four_children_forced_order() { collision(4, false); }

#[test]
fn f311_parent_child_forced_order() { collision(1, true); }
