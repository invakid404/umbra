use super::{built, procs, set, umbra_command};
use std::process::{Command, Output};

fn print_answers(output: &Output) {
    for stream in [&output.stdout, &output.stderr] {
        for line in String::from_utf8_lossy(stream).lines() {
            println!("pgroup: {}", line.strip_prefix("pgroup: ").unwrap_or(line));
        }
    }
    println!("pgroup: exit={}", output.status);
}

fn run(mode: &str) {
    if !set("UMBRA_INTEGRATION_REQUIRED") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    let mut argv = umbra_command(dir.path(), 25_000, &[]);
    *argv.last_mut().unwrap() = built().pgroup.clone().into();
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .arg(mode)
        .current_dir(&ws)
        .env("UMBRA_TEARDOWN_LOG", "1");
    if mode == "absent" {
        // Probe the same candidate in each process; neither may assume it is free.
        let candidate = "99999";
        let native = Command::new(&built().pgroup)
            .args([mode, candidate])
            .output()
            .unwrap();
        print_answers(&native);
        assert!(native.status.success());
        command.arg(candidate);
    }
    let output = command.output().unwrap();
    print_answers(&output);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("spawn unsupported attribute SETPGROUP"));
    if matches!(mode, "leave" | "force" | "control") {
        let leader = stdout
            .lines()
            .find_map(|line| line.strip_prefix("pgroup: leader="))
            .expect("parent reported the child");
        let (pid, parent) = leader.split_once(" parent=").unwrap();
        let pid: i32 = pid.parse().unwrap();
        assert!(pid > 1);
        assert!(stdout.contains("pgroup: reader saw child"));
        assert!(stdout.contains(&format!("pgroup: stored after parent exit pid={pid}\n")));
        assert!(!ws.join("after-exit").try_exists().unwrap());
        assert!(stderr.contains(&format!("tracee exit confirmed: pid={parent} ")));
        check_retirement(&stderr, pid, mode == "force");
    } else {
        assert!(stdout.contains("pgroup: next answer=0"));
    }
    if mode == "force" {
        assert_eq!(output.status.code(), Some(1));
        assert!(stderr.contains("spawn unsupported attribute SETSID"));
    } else {
        assert!(output.status.success());
    }
}

fn check_retirement(stderr: &str, pid: i32, forced: bool) {
    // TeardownReport carries the birth captured at stopped attach. Use that
    // exact identity even after the child has left the run's initial group.
    let report = stderr
        .lines()
        .find(|line| line.contains(&format!("teardown TeardownReport {{ pid: {pid},")))
        .expect("missing moved child in teardown");
    let (_, identity) = report
        .split_once("identity: Some((")
        .expect("missing stopped birth");
    let (seconds, micros) = identity
        .split_once("))")
        .unwrap()
        .0
        .split_once(", ")
        .unwrap();
    let start = seconds.parse::<i64>().unwrap() * 1_000_000 + micros.parse::<i64>().unwrap();
    println!("pgroup: stopped pid={pid} start_us={start}");
    assert!(start > 0);
    let kill = if forced { "KillSent" } else { "KillSkipped" };
    let (_, after_kill) = report.split_once(kill).expect("wrong teardown action");
    let (_, confirmed) = after_kill
        .split_once("Barrier(Confirmed(")
        .expect("exit not confirmed");
    let (evidence, _) = confirmed
        .split_once("TracerReaped(true)")
        .expect("helper not reaped after confirmation");
    assert!(evidence.contains("lookup: Absent"));
    if !forced {
        assert!(evidence.contains("report: \"W00\""));
    }
    assert!(report.contains("unconfirmed: false"));
    if let Some(p) = procs()
        .into_iter()
        .find(|p| p.pid == pid && p.start_us == start)
    {
        assert_ne!(p.ppid, 1, "child handed to launchd");
        panic!("child remains after teardown: {pid}");
    }
}

#[test]
fn new_group() {
    run("new");
}
#[test]
fn existing_group() {
    run("existing");
}
#[test]
fn own_group() {
    run("own");
}
#[test]
fn absent_group() {
    run("absent");
}
#[test]
fn leave() {
    run("leave");
}
#[test]
fn forced_teardown() {
    run("force");
}
