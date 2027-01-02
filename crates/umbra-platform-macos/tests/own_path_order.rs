#![cfg(all(
    target_os = "macos",
    target_arch = "aarch64",
    feature = "read-path-witness"
))]
//! Orders that a program cannot bring about by itself, forced inside the platform (#687).
//! Each test needs the line that says that the order was forced.
#[path = "support/own_path.rs"]
#[allow(dead_code)]
mod own;

fn forced(out: &own::Out, order: &str) {
    assert!(
        out.stderr
            .contains(&format!("routed: own path order {order}")),
        "precondition not met: the order {order} was forced\n{}",
        out.stderr
    );
}

/// The file gets another name after its name was read and before the look for a removal.
fn renamed_between(routed: bool) {
    if own::skipped() {
        return;
    }
    let place = own::Place::ordered(routed, "renamed-between");
    let app = own::program(&place, "app");
    let out = own::Waiting::supervised(&place, &app, "wait").release();
    forced(&out, "renamed-between");
    out.exits(0);
    // The first question began before the rename, and the later ones after it.
    let name = app.display();
    out.has(&format!("question path size=4096: 0 errno=0 {name}\n"));
    out.has(&format!("errno=0 {name}.new\n"));
    out.lacks("errno=2 ");
}

/// The run's answer comes after the time for it is over.
fn late_answer(routed: bool) {
    if own::skipped() {
        return;
    }
    let place = own::Place::ordered(routed, "late-answer");
    let app = own::program(&place, "app");
    let out = own::Waiting::supervised(&place, &app, "wait").release();
    forced(&out, "late-answer");
    out.lacks("question path size=4096");
    out.refused(&format!(
        "{}: the run did not say within 10 seconds whether it still has this file",
        app.display()
    ));
}

/// The loader has no call in the form that Umbra looks for.
fn other_loader(routed: bool) {
    if own::skipped() {
        return;
    }
    let order = "other-loader";
    let place = || own::Place::ordered(routed, order);
    let same = own::in_run_at(&place(), "lib-same-exec");
    forced(&same, order);
    same.exits(0);
    same.has("library of the host");
    let changed = own::in_run_at(&place(), "lib-changed-exec");
    forced(&changed, order);
    changed.lacks("library answers");
    changed.refused(&format!(
        "{}: the run changed it",
        own::workspace_path("libsib.dylib")
    ));
}

/// The loader has no call that Umbra knows, so no library can be checked.
fn unknown_loader(routed: bool) {
    if own::skipped() {
        return;
    }
    let place = own::Place::ordered(routed, "unknown-loader");
    let out = own::in_run_at(&place, "lib-same-exec");
    forced(&out, "unknown-loader");
    out.lacks("library answers");
    out.refused(&format!(
        "{}: the host's loader has no call that Umbra knows",
        own::workspace_path("app")
    ));
}

/// A process asks about another one that runs a new program, before Umbra has seen the exec.
fn asked_first(routed: bool) {
    if own::skipped() {
        return;
    }
    let place = own::Place::ordered(routed, "asked-first");
    // The two programs have the same bytes, so the kernel names one copy for both.
    let out = own::parity_in(&place, "plain/app", &["ask-exec"], |l| {
        l.contains("waitpid") || l.contains("begins")
    });
    forced(&out, "asked-first");
    out.has(&format!(
        "proc_pidpath(other program)={} errno=0 {}\n",
        own::installed("other/app").len(),
        own::installed("other/app")
    ));
}

/// The kernel answers a question about a child, and the child ends before Umbra has read
/// that answer. The program gets the error for an ended process, and goes on right after
/// its call.
fn ended_first(routed: bool) {
    if own::skipped() {
        return;
    }
    let ended = "own call child: error 3, next=3\n";
    let native = own::natively("plain/app", "next-ended");
    native.exits(0);
    native.has(ended);
    let place = own::Place::ordered(routed, "ended-first");
    let answered = "routed: own path question answered\n";
    let out = own::input_until(&place, "plain/app", "next-ended", answered);
    forced(&out, "ended-first");
    // The first question is the forced one. The second comes after the parent's wait.
    assert_eq!(out.stdout.matches(ended).count(), 2, "{}", out.both());
    out.exits(0);
}

#[test]
fn own_path_order_local_renamed_between() {
    renamed_between(false);
}
#[test]
fn own_path_order_routed_renamed_between() {
    renamed_between(true);
}
#[test]
fn own_path_order_local_late_answer() {
    late_answer(false);
}
#[test]
fn own_path_order_routed_late_answer() {
    late_answer(true);
}
#[test]
fn own_path_order_local_other_loader() {
    other_loader(false);
}
#[test]
fn own_path_order_routed_other_loader() {
    other_loader(true);
}
#[test]
fn own_path_order_local_unknown_loader() {
    unknown_loader(false);
}
#[test]
fn own_path_order_routed_unknown_loader() {
    unknown_loader(true);
}
#[test]
fn own_path_order_local_asked_first() {
    asked_first(false);
}
#[test]
fn own_path_order_routed_asked_first() {
    asked_first(true);
}
#[test]
fn own_path_order_local_ended_first() {
    ended_first(false);
}
#[test]
fn own_path_order_routed_ended_first() {
    ended_first(true);
}
