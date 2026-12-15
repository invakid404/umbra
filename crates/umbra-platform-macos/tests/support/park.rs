//! The outer process retains the only writer to the child's release pipe.
//! Keep it independent of the tracer, which can block inside next_event.
use std::{
    io::{BufRead, BufReader, Write},
    process::{Command, Stdio},
};

pub(super) fn run(test: &str) {
    if let Ok(case) = std::env::var("UMBRA_PARK_HELPER") {
        super::fixture(&case, b"");
    } else if test == "single_thread_park_legal" {
        for case in [
            "mt_park_7_pid",
            "mt_park_7_any",
            "mt_park_400_pid",
            "mt_park_400_any",
        ] {
            drive(test, case);
        }
    } else {
        let case = match test {
            "mt_park_wrong_owner" => "mt_park_owner_order",
            "mt_park_wire_order" => "mt_park_quiesce_race",
            _ => test,
        };
        drive(test, case);
    }
}

fn drive(test: &str, case: &str) {
    let mut command = Command::new(std::env::current_exe().unwrap());
    if let Some(root) = std::env::var_os("UMBRA_PARK_CACHE") {
        command.env(
            "UMBRA_PARK_CACHE",
            std::path::PathBuf::from(root).join(test).join(case),
        );
    }
    let before = case == "mt_park_quiesce_before_ready";
    let mut flag = before.then(|| {
        let file = tempfile::tempfile().unwrap();
        file.set_len(1).unwrap();
        file
    });
    let stdin = match &flag {
        Some(file) => Stdio::from(file.try_clone().unwrap()),
        None => Stdio::piped(),
    };
    let mut child = command
        .args([test, "--exact", "--nocapture"])
        .env("UMBRA_PARK_HELPER", case)
        .env("UMBRA_PARK_TEST", test)
        .stdin(stdin)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = String::new();
    let mut saved = 0;
    let single = test == "single_thread_park_legal";
    let count = if case == "mt_park_competing" { 2 } else { 1 };
    for line in BufReader::new(child.stderr.take().unwrap()).lines() {
        let line = line.unwrap();
        if line.contains("fork:")
            || line.contains("Err` ")
            || line.contains("panicked")
            || line.contains("failed")
        {
            eprintln!("{line}");
        }
        log.push_str(&line);
        log.push('\n');
        let release = if single {
            line.starts_with("fork: Park")
        } else if before {
            line.starts_with("fork: sibling continued after quiesce")
        } else if line.starts_with("fork: saved") {
            saved += 1;
            saved == count
        } else {
            false
        };
        if release {
            eprintln!("fork: driver release");
            log.push_str("fork: driver release\n");
            if let Some(file) = &mut flag {
                file.write_all(b"!").unwrap();
            } else {
                child.stdin.as_mut().unwrap().write_all(b"!").unwrap();
            }
        }
    }
    let result = child.wait().unwrap();
    eprintln!("fork: {case} helper {result}");
    let setup = after(&log, "fork: setup ");
    if case.ends_with("_refused") {
        assert!(!result.success() && saved == 0);
        let refusal = after(setup, "fork/deferred wait requires one thread: ");
        let details = if case == "mt_fork_refused" {
            "fork delivery syscall=2 options=n/a".to_owned()
        } else {
            let pid = if case == "mt_park_any_refused" {
                "-1"
            } else {
                field(setup, "child=")
            };
            let call = if case == "mt_park_nocancel_refused" {
                400
            } else {
                7
            };
            assert!(after(setup, "fork: Park").contains("requires one thread"));
            format!("park wait4 syscall={call} wanted={pid} options=0")
        };
        assert_eq!(
            refusal.split_once('"').unwrap().0,
            format!("{details} first packet count=2")
        );
        return;
    }
    let pid = field(setup, "child=");
    let first = after(setup, "fork: Park tid=");
    let released = after(first, "fork: driver release");
    if single {
        assert!(result.success());
        let call = if case.contains("400") { 400 } else { 7 };
        let wanted = if case.ends_with("any") { "-1" } else { pid };
        assert!(first
            .lines()
            .next()
            .unwrap()
            .ends_with(&format!("call={call} pid={wanted} options=0")));
        assert!(released.contains("fork: pid matched status=9472 usage written ECHILD"));
        return;
    }
    let mut parked = Vec::new();
    let mut cursor = setup;
    for _ in 0..count {
        cursor = after(cursor, "fork: Park tid=");
        let tid = cursor.split_whitespace().next().unwrap();
        assert!(cursor
            .lines()
            .next()
            .unwrap()
            .ends_with(&format!("call=7 pid={pid} options=0")));
        cursor = after(cursor, &format!("fork: saved tid={tid} "));
        assert!(cursor.contains("fork: driver release") && !parked.contains(&tid));
        parked.push(tid);
    }
    assert_eq!(log.matches("fork: saved tid=").count(), count);
    if matches!(
        test,
        "mt_park_wrong_owner" | "mt_park_owner_loss" | "mt_park_opt_in_expiry"
    ) {
        assert!(!result.success() && !log.contains("resume waiter"));
        match test {
            "mt_park_wrong_owner" => {
                assert!(after(released, "injection sibling=").contains("wrong owner before edits"))
            }
            "mt_park_owner_loss" => {
                assert!(after(after(released, "interrupt sent"), "loss before ack")
                    .contains("teardown inherited interrupt"))
            }
            _ => assert!(released.contains("context: \"session timed out\"")),
        }
        return;
    }
    assert!(result.success());
    assert!(released.contains("fork: parent stop W00"));
    if matches!(case, "mt_park_exec" | "mt_park_exit") {
        assert!(!log.contains("resume waiter"));
        return;
    }
    assert_eq!(log.matches("fork: resume waiter tid=").count(), count);
    assert_eq!(log.matches("outcome=Success").count(), 1);
    let mut returned = released;
    for _ in 0..count {
        let wake = after(returned, "fork: resume waiter tid=");
        let tid = wake.split_whitespace().next().unwrap();
        let index = parked.iter().position(|&id| id == tid).unwrap();
        parked.remove(index);
        returned = after(wake, &format!("fork: return rearmed tid={tid} outcome="));
        assert!(
            returned.starts_with(&format!("Success {{ return_value: {pid} }}"))
                || returned.starts_with("Failure(Errno(10))")
        );
    }
    let answer = after(
        returned,
        "fork: pid matched status=9472 usage written ECHILD losers=",
    );
    assert!(answer.starts_with(&(count - 1).to_string()));
    assert!(after(answer, "fork: parent stop W00").contains("fork: shadow-only="));
    match case {
        "mt_park_quiesce_before_ready" => {
            let drained = after(cursor, "fork: queued dispatch T11");
            let waiter = field(setup, "fork: saved tid=").parse::<u64>().unwrap();
            let packet = field(drained, "fork: sibling packet=");
            let sibling = packet.strip_prefix("vCont;c:").unwrap();
            assert_ne!(u64::from_str_radix(sibling, 16).unwrap(), waiter);
            assert_eq!(field(cursor, "fork: sibling packet="), packet);
            assert!(
                after(drained, "fork: sibling continued after quiesce").contains("driver release")
            );
            assert_eq!(
                cursor
                    .split_once("driver release")
                    .unwrap()
                    .0
                    .matches("interrupt sent")
                    .count(),
                1
            );
            assert!(after(released, "fork: reply early=0").contains("fork: resume waiter"));
        }
        "mt_park_quiesce_race" => {
            assert_eq!(log.matches("fork: interrupt sent").count(), 1);
            assert_eq!(log.matches("fork: queued dispatch T05").count(), 1);
            assert!(after(after(released, "queued dispatch T05"), "open return")
                .contains("resume waiter"));
            if test == "mt_park_wire_order" {
                assert!(after(released, "server readable before interrupt")
                    .contains("exact repeat=true"));
            }
        }
        "mt_park_spawn" | "mt_park_child_first_call" => {
            let open = after(&log, &format!("fork: open pid={pid} "));
            assert!(after(open, "open return").contains("fork: setup child="));
            assert!(answer.contains("shadow-only=1"));
        }
        "mt_park_sibling_reply" => {
            assert!(after(released, "reply early=0").contains("resume waiter"))
        }
        "mt_park_owner_order" => {
            assert!(after(released, "injection sibling=").contains("resume waiter"))
        }
        "mt_park_absorbed_signal" => assert!(released.contains("absorbed 20 pending=1")),
        "mt_park_sigchld" => assert!(released.contains("absorbed 20 pending=0")),
        "mt_park_signal_resume" => {
            assert!(after(released, "signal replay=Err").contains("signal=1"))
        }
        "mt_park_edit" => assert!(released.contains("waiter edit rejected")),
        "mt_park_busy_wake" => assert!(released.contains("interrupt sent")),
        "mt_park_failed_exec" => assert!(released.contains("failed exec lookup")),
        _ => {}
    }
}

fn after<'a>(log: &'a str, event: &str) -> &'a str {
    log.split_once(event)
        .unwrap_or_else(|| panic!("fork: missing {event}"))
        .1
}
fn field<'a>(log: &'a str, key: &str) -> &'a str {
    after(log, key).split_whitespace().next().unwrap()
}
