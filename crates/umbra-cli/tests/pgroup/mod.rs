use super::{built, procs, set, umbra_command};
use std::io::{self, PipeReader, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

// Keep both readers here: a surviving writer must not strand a reader thread.
// Read at most one chunk per ready pipe before checking the deadline again.
fn collect(
    child: &mut Child,
    mut pipes: [PipeReader; 2],
    bytes: &mut [Vec<u8>; 2],
    end: Instant,
) -> io::Result<ExitStatus> {
    let mut fds = pipes.each_ref().map(|pipe| libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        let status = child.try_wait()?;
        let remaining = end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "deadline expired: status={status:?}, open pipes={:?}",
                    fds.map(|p| p.fd >= 0)
                ),
            ));
        }
        if let Some(status) = status {
            if fds.iter().all(|p| p.fd < 0) {
                return Ok(status);
            }
        }
        // Check for process exit even if it closed both pipes before exiting.
        let ms = remaining.as_millis().clamp(1, 20) as i32;
        // SAFETY: both entries refer to live, exclusively read pipes or -1 (EOF).
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        for (i, fd) in fds.iter_mut().enumerate() {
            if fd.revents == 0 {
                continue;
            }
            let mut chunk = [0; 8192];
            let n = pipes[i].read(&mut chunk)?;
            if n == 0 {
                fd.fd = -1;
            } else {
                bytes[i].extend_from_slice(&chunk[..n]);
            }
        }
    }
}

fn reap_until(child: &mut Child, end: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < end => std::thread::yield_now(),
            result => return result,
        }
    }
}

fn finish(child: &mut Child, pipes: [PipeReader; 2], end: Instant) -> Result<Output, String> {
    let mut bytes = [Vec::new(), Vec::new()];
    let status = collect(child, pipes, &mut bytes, end).map_err(|error| {
        // Only the directly spawned process belongs to the test. Never signal
        // the run's shared group. Umbra owns its descendants and their teardown.
        let kill = child.kill();
        let reaped = reap_until(child, Instant::now() + Duration::from_secs(1));
        format!(
            "pgroup: {error}; kill={kill:?}, reap={reaped:?}; stdout={:?}, stderr={:?}",
            String::from_utf8_lossy(&bytes[0]),
            String::from_utf8_lossy(&bytes[1])
        )
    })?;
    let [stdout, stderr] = bytes;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn output(mut command: Command, end: Instant) -> Output {
    let (stdout, out) = io::pipe().unwrap();
    let (stderr, err) = io::pipe().unwrap();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .unwrap();
    drop(command);
    finish(&mut child, [stdout, stderr], end).unwrap_or_else(|error| panic!("{error}"))
}

#[test]
fn writer_held_after_exit() {
    let (stdout, out) = io::pipe().unwrap();
    let (stderr, err) = io::pipe().unwrap();
    let held = err.try_clone().unwrap();
    let mut child = Command::new("/bin/sh")
        .args(["-c", "printf done; printf partial >&2"])
        .stdout(out)
        .stderr(err)
        .spawn()
        .unwrap();
    // Force launcher exit first. The short EOF budget starts only once the
    // bytes are already buffered. Even a stalled setup goes through finish.
    let end = Instant::now() + Duration::from_secs(5);
    let exited = reap_until(&mut child, end);
    let result = finish(
        &mut child,
        [stdout, stderr],
        end.min(Instant::now() + Duration::from_secs(1)),
    );
    drop(held);
    let error = result.unwrap_err();
    println!("{error}");
    assert!(exited.unwrap().unwrap().success());
    assert!(error.contains("deadline expired"));
    assert!(error.contains("open pipes=[false, true]"));
    assert!(error.contains(r#"stdout="done", stderr="partial""#));
    assert!(error.contains("reap=Ok(Some("));
}

#[test]
fn stalled_launcher_is_reaped() {
    use std::os::unix::process::ExitStatusExt;
    let (input, held) = io::pipe().unwrap();
    let (stdout, out) = io::pipe().unwrap();
    let (stderr, err) = io::pipe().unwrap();
    let mut child = Command::new("/bin/cat")
        .stdin(input)
        .stdout(out)
        .stderr(err)
        .spawn()
        .unwrap();
    let error = finish(&mut child, [stdout, stderr], Instant::now()).unwrap_err();
    drop(held);
    println!("{error}");
    assert!(error.contains("deadline expired"));
    assert!(error.contains("reap=Ok(Some("));
    assert_eq!(
        child.try_wait().unwrap().unwrap().signal(),
        Some(libc::SIGKILL)
    );
}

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
    // One harness deadline, including the native control and both EOFs.
    let end = Instant::now() + Duration::from_secs(30);
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .arg(mode)
        .current_dir(&ws)
        .env("UMBRA_TEARDOWN_LOG", "1");
    if mode == "absent" {
        // Probe the same candidate in each process; neither may assume it is free.
        let candidate = "99999";
        let mut control = Command::new(&built().pgroup);
        control.args([mode, candidate]);
        let native = output(control, end);
        print_answers(&native);
        assert!(native.status.success());
        command.arg(candidate);
    }
    let output = output(command, end);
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
        assert!(stderr.contains("spawn unsupported attribute RESETIDS"));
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
