#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
//! Local packed spawn qualification. The CLI supplies the real overlay answers.
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};
use umbra_isolation::{census, sweep};

fn required() -> bool {
    env::var_os("UMBRA_INTEGRATION_REQUIRED").is_some()
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn build(dir: &Path) -> PathBuf {
    let program = dir.join("session-spawn");
    let result = Command::new("clang")
        .args(["-O0", "-o"])
        .arg(&program)
        .arg(repository().join("experiments/fixtures/umbra-session-spawn.c"))
        .status()
        .unwrap();
    println!("session: compile {result}");
    assert!(result.success());
    program
}

fn registry(dir: &Path, bin: &Path) -> PathBuf {
    let descriptor = |package: &str, capabilities: &[&str], options: Vec<u8>| {
        let mut value: Value = serde_json::from_slice(
            &fs::read(
                repository()
                    .join("crates")
                    .join(package)
                    .join("provider.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let providers = env::var_os("UMBRA_SESSION_STORAGE_BIN").map(PathBuf::from);
        let executable = if package == "umbra-platform-macos" {
            bin
        } else {
            providers.as_deref().unwrap_or(bin)
        }
        .join(package);
        assert!(executable.is_file(), "missing {}", executable.display());
        value["executable"] = json!(executable.as_os_str().as_bytes());
        value["capabilities"] = json!(capabilities);
        value["options"] = json!(options);
        value
    };
    let store = dir.join("store");
    fs::create_dir(&store).unwrap();
    let registry = json!({"timeout_ms": 25_000, "providers": {
        "platform": descriptor("umbra-platform-macos", &["sandboxed-stopped-launch-v1", "experimental-syscall-rewrite-v1"], serde_json::to_vec(&json!({"timeout_ms":25_000})).unwrap()),
        "journal": descriptor("umbra-journal-file", &[], vec![]),
        "storage": descriptor("umbra-storage-local", &["local-development-v1", "experimental-open-rewrite-v1"], serde_json::to_vec(store.as_os_str().as_bytes()).unwrap()),
    }});
    let path = dir.join("registry.json");
    fs::write(&path, registry.to_string()).unwrap();
    path
}

// Include zombies. A short read or denied lookup is never evidence of absence.
fn lookup(pid: i32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: the buffer has exactly size writable bytes.
    let n = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if n <= 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
        return None;
    }
    assert_eq!(n, size, "lookup {pid}");
    // SAFETY: a full record was returned.
    Some(unsafe { info.assume_init() })
}

fn matches_birth(info: &libc::proc_bsdinfo, id: &Value) -> bool {
    id["birth"] == json!([info.pbi_start_tvsec, info.pbi_start_tvusec])
}

fn number(row: &Value, key: &str) -> i32 {
    row[key].as_i64().unwrap() as i32
}

fn sample(held: &Value, phase: &str) {
    for key in ["child", "debugger"] {
        let id = &held[key];
        let pid = number(id, "pid");
        let info = lookup(pid).expect("lost live identity");
        println!(
            "session: {phase} {key}={pid} parent={} state={}",
            info.pbi_ppid, info.pbi_status
        );
        assert!(matches_birth(&info, id));
        assert_ne!(info.pbi_ppid, 1);
        assert_ne!(id["parent"], 1);
        assert_eq!(id["group"], info.pbi_pgid);
        let (token, sid) = census::verified_token(pid).unwrap();
        assert_eq!(id["version"], sweep::token_version(&token));
        assert_eq!(id["sid"], sid);
    }
}

fn records(dir: &Path) -> Vec<Value> {
    let bytes = fs::read(dir.join("events")).unwrap_or_default();
    bytes
        .split_inclusive(|b| *b == b'\n')
        .filter(|line| line.ends_with(b"\n"))
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

struct SessionWatch {
    cli: Child,
    end: Instant,
    held: Option<Value>,
}

impl Drop for SessionWatch {
    fn drop(&mut self) {
        // Closing the handshake first lets the child exit on failure. Give the
        // managed run its original deadline to drain before checking survivors.
        while self.cli.try_wait().unwrap().is_none() {
            if Instant::now() >= self.end {
                eprintln!("session: launcher did not drain");
                let _ = self.cli.kill();
                let _ = self.cli.wait();
                break;
            }
            std::thread::yield_now();
        }
        if let Some(held) = &self.held {
            for key in ["child", "debugger"] {
                let id = &held[key];
                let Some(pid) = id["pid"].as_i64() else {
                    continue;
                };
                let pid = pid as i32;
                if lookup(pid).is_some_and(|p| matches_birth(&p, id)) {
                    eprintln!("session: survivor {id}");
                    if let Some((token, _)) = census::verified_token(pid) {
                        if id["version"] == sweep::token_version(&token)
                            && lookup(pid).is_some_and(|p| matches_birth(&p, id))
                        {
                            use sweep::Host;
                            let _ = census::MacHost::new(|| true).kill(&token);
                        }
                    }
                }
            }
        }
    }
}

fn read(dir: &Path, name: &str) -> String {
    fs::read_to_string(dir.join(name)).unwrap()
}

fn run(mode: &str) {
    if !required() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let program = build(&dir);
    let ws = dir.join("ws");
    fs::create_dir(&ws).unwrap();
    let path = ws.join("answer");
    let end = Instant::now() + Duration::from_secs(30);
    let native = Command::new(&program)
        .args([mode, "native"])
        .arg(&path)
        .arg(&program)
        .output()
        .unwrap();
    println!(
        "session: native {}\n{}",
        native.status,
        String::from_utf8_lossy(&native.stdout)
    );
    assert!(native.status.success());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let cli = PathBuf::from(env::var_os("UMBRA_SESSION_CLI").unwrap());
    let job = matches!(mode, "terminal" | "sid1");
    let mut command = if job {
        let observer = dir.join("observer");
        let compile = Command::new("clang")
            .arg("-o")
            .arg(&observer)
            .arg(repository().join("experiments/fixtures/umbra-session-watch.c"))
            .status()
            .unwrap();
        println!("session: observer {compile}");
        assert!(compile.success());
        let mut cmd = Command::new(&observer);
        cmd.arg(dir.join("outside"))
            .arg(mode)
            .arg(&cli)
            .env("UMBRA_SESSION_OBSERVER", &observer)
            .env("UMBRA_SESSION_GROUP_LOG", dir.join("inside"));
        cmd
    } else {
        Command::new(&cli)
    };
    command
        .args(["run", "--registry"])
        .arg(registry(&dir, cli.parent().unwrap()))
        .arg("--workspace")
        .arg(&ws)
        .args(["--experimental", "--local-dev", "--"])
        .arg(&program)
        .arg(if job { "leave_force" } else { mode })
        .arg(listener.local_addr().unwrap().port().to_string())
        .arg(&path)
        .arg(&program)
        .current_dir(&ws)
        .env("UMBRA_SESSION_WATCH", "1")
        .env("UMBRA_TEARDOWN_LOG", "1")
        .env("UMBRA_RETIREMENT_WITNESS", "1")
        .env("UMBRA_FIX_271_EVIDENCE_FILE", dir.join("events"))
        .stdout(Stdio::from(fs::File::create(dir.join("stdout")).unwrap()))
        .stderr(Stdio::from(fs::File::create(dir.join("stderr")).unwrap()));
    let mut watch = SessionWatch {
        cli: command.spawn().unwrap(),
        end,
        held: None,
    };
    let leave = job || mode.starts_with("leave");
    let force = job || mode == "leave_force";
    let mut answered = false;
    let status = loop {
        if let Some(status) = watch.cli.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < end,
            "session: deadline {}",
            read(&dir, "stderr")
        );
        std::thread::yield_now();
        if answered {
            continue;
        }
        let rows = records(&dir);
        if watch.held.is_none() {
            let Some(held) = rows.iter().find(|r| r["event"] == "session-held") else {
                continue;
            };
            println!("session: held {held}");
            watch.held = Some(held.clone());
            sample(held, "registered");
        }
        let held = watch.held.as_ref().unwrap();
        let exited = rows.iter().any(|r| {
            r["event"] == "session-root-exit"
                && r["pid"] == held["root"]
                && r["writer_instance"] == held["writer_instance"]
                && r["report"] == "W00"
        });
        if leave && !exited {
            continue;
        }
        let Ok((mut stream, _)) = listener.accept() else {
            continue;
        };
        let stdout = read(&dir, "stdout");
        println!("session: before GO root_exited={exited}\n{stdout}");
        assert_eq!(exited, leave);
        let pid = number(&held["child"], "pid");
        let root = number(held, "root");
        assert!(stdout.contains(&format!("session: root={root} ")));
        assert!(stdout.contains(&format!(
            "session: child={pid} parent={} sid={pid} group={pid}",
            held["debugger"]["pid"]
        )));
        assert_eq!(held["birth"], held["child"]["birth"]);
        assert!(!held["spawn"].is_null());
        sample(held, "before GO");
        let info = lookup(pid).unwrap();
        let mut stale = held["child"].clone();
        stale["birth"][0] = json!(info.pbi_start_tvsec + 1);
        assert!(!matches_birth(&info, &stale));
        assert!(!stdout.contains(&format!("root={root} group={pid} ")));
        assert!(!stdout
            .lines()
            .any(|l| l.contains("root=") && l.contains(&format!(" sid={pid} "))));
        assert!(!path.try_exists().unwrap());
        // Darwin inherits O_NONBLOCK from the listener. A receive timeout
        // alone does not make the acknowledgement wait for the child's write.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(end.duration_since(Instant::now())))
            .unwrap();
        stream.write_all(b"G").unwrap();
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        sample(held, "after operation");
        assert_eq!(&byte, b"A");
        assert!(!path.try_exists().unwrap());
        stream.write_all(if force { b"F" } else { b"R" }).unwrap();
        answered = true;
    };
    let out = read(&dir, "stdout");
    let err = read(&dir, "stderr");
    println!("session: supervised {status}\n{out}");
    for line in err.lines() {
        println!("session: {line}");
    }
    let rows = records(&dir);
    let count = rows.iter().filter(|r| r["event"] == "session-held").count();
    println!("session: held count={count}");
    if job {
        let inside = read(&dir, "inside");
        let outside = read(&dir, "outside");
        println!("session: inside\n{inside}session: outside\n{outside}");
        for log in [&inside, &outside] {
            assert!(log.contains("positive=1"));
            assert!(log.contains("bad=0 hup=0 cont=0"));
            assert!(!log.contains("samples=0 "));
        }
        let group = |log: &str| {
            log.split_once("group=")
                .unwrap()
                .1
                .split_whitespace()
                .next()
                .unwrap()
                .to_owned()
        };
        assert_eq!(group(&inside) == group(&outside), mode == "terminal");
        if answered {
            assert!(out.contains(&format!(" group={} sid=", group(&inside))));
        }
    }
    assert_eq!(status.success(), !force);
    assert!(out.contains("unchanged=1 next=1"));
    assert!(!path.try_exists().unwrap());
    assert!(rows.iter().any(|r| r["event"] == "session-root-exit"));
    if matches!(mode, "both_zero" | "both_unavailable") {
        assert!(out.contains("answer=1 slot=-77"));
        assert_eq!(count, 0);
        assert!(!out.contains("child="));
        return;
    }
    assert!(answered && count == 1);
    let held = watch.held.as_ref().unwrap();
    let pid = number(&held["child"], "pid");
    assert!(out.contains(&format!("answer=0 slot={pid} ")));
    if !leave {
        assert!(out.contains(&format!("collected={pid} status=0")));
    }
    assert!(out.contains("overlay ok=1 value=child"));
    let reports: Vec<_> = rows
        .iter()
        .filter(|r| {
            r["event"] == "teardown-report"
                && r["pid"] == pid
                && r["writer_instance"] == held["writer_instance"]
        })
        .collect();
    assert_eq!(reports.len(), 1);
    let report = reports[0];
    assert_eq!(report["birth"], held["birth"]);
    assert_eq!(report["tracer"], held["debugger"]["pid"]);
    assert_eq!(report["unconfirmed"], false);
    let steps = report["steps"].as_str().unwrap();
    let (_, after) = steps
        .split_once(if force { "KillSent" } else { "KillSkipped" })
        .unwrap();
    let (_, after) = after.split_once("Barrier(Confirmed(").unwrap();
    let (proof, _) = after.split_once("TracerReaped(true)").unwrap();
    if leave {
        assert!(proof.contains("lookup: Absent"));
    }
    if force {
        assert!(err.contains("spawn unsupported attribute RESETIDS"));
    } else {
        assert!(rows.iter().any(|r| r["event"] == "session-child-exit"
            && r["writer_instance"] == held["writer_instance"]
            && r["pid"] == pid
            && r["report"] == "W00"));
    }
    for key in ["child", "debugger"] {
        let id = &held[key];
        assert!(!lookup(number(id, "pid")).is_some_and(|p| matches_birth(&p, id)));
    }
}

#[test]
fn session_plain() {
    run("plain");
}
#[test]
fn session_codex() {
    run("codex");
}
#[test]
fn session_both_zero() {
    run("both_zero");
}
#[test]
fn session_both_existing() {
    run("both_existing");
}
#[test]
fn session_both_unavailable() {
    run("both_unavailable");
}
#[test]
fn session_leave_retire() {
    run("leave_retire");
}
#[test]
fn session_leave_force() {
    run("leave_force");
}
#[test]
fn session_parent_present() {
    run("present");
}
#[test]
fn session_moved_witness() {
    run("leave_witness");
}

#[test]
fn session_observer_error() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("observer-error");
    let log = dir.path().join("log");
    let compile = Command::new("clang")
        .arg("-o")
        .arg(&program)
        .arg(repository().join("experiments/fixtures/umbra-session-watch-error.c"))
        .status()
        .unwrap();
    println!("session: observer error compile {compile}");
    assert!(compile.success());
    for read in [false, true] {
        let mut cmd = Command::new(&program);
        cmd.env_remove("FAIL_READ");
        if read {
            cmd.env("FAIL_READ", "1");
        }
        let result = cmd.arg(&log).arg("sid1").output().unwrap();
        let report = std::fs::read_to_string(&log).unwrap();
        println!(
            "session: read={read} {}\n{}{report}",
            result.status,
            String::from_utf8_lossy(&result.stdout)
        );
        assert_eq!(result.status.code(), Some(58));
        assert_eq!(
            result.stdout,
            b"session: collected CLI, closed writer, collected owner\n"
        );
        assert!(!report.contains("bad=0 hup=0 cont=0"));
    }
}

#[test]
fn session_observer_timeout() {
    use std::os::unix::process::ExitStatusExt;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("observer-test");
    let compile = Command::new("clang")
        .arg("-o")
        .arg(&program)
        .arg(repository().join("experiments/fixtures/umbra-session-watch-test.c"))
        .status()
        .unwrap();
    println!("session: observer control compile {compile}");
    assert!(compile.success());
    let result = Command::new(program)
        .arg(dir.path().join("log"))
        .output()
        .unwrap();
    println!(
        "session: observer control {}\n{}",
        result.status,
        String::from_utf8_lossy(&result.stdout)
    );
    assert_eq!(result.status.signal(), Some(libc::SIGALRM));
    assert_eq!(
        result.stdout,
        b"session: observer timeout\nsession: continued then collected\n"
    );
}

#[test]
fn session_job_control() {
    run("terminal");
}

#[test]
fn session_job_control_sid1() {
    if !required() {
        return;
    }
    if !umbra_isolation::in_launchd_session() {
        println!("session: SID 1 requires the launchd runner");
        assert!(env::var_os("UMBRA_REQUIRE_SID1").is_none());
        return;
    }
    run("sid1");
}

#[path = "support/managed_admission.rs"]
mod managed_admission;

#[test]
fn session_held_stop() {
    use umbra_core::*;
    use umbra_platform::{EventPoll, TraceBackend, TraceControl};
    use umbra_platform_macos::{MacosTraceBackend, Options};
    if !required() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let program = build(dir.path());
    let mut backend = MacosTraceBackend::new(Options {
        twin_cache: Some(dir.path().join("twins")),
        timeout_ms: Some(25_000),
        ..Options::default()
    });
    let (_, service) = managed_admission::install(&mut backend);
    let exe = program.as_os_str().as_bytes().to_vec();
    let root = backend
        .launch_experimental(LaunchSpec {
            executable: BytePath::new(exe.clone()).unwrap(),
            argv: vec![
                exe.clone(),
                b"plain".to_vec(),
                b"native".to_vec(),
                b"unused".to_vec(),
                exe,
            ],
            environment: vec![],
            cwd: BytePath::new(dir.path().as_os_str().as_bytes().to_vec()).unwrap(),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::UnsandboxedExperiment,
        })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(30);
    let child = loop {
        assert!(Instant::now() < end);
        let event = backend.poll_event(Duration::from_millis(10));
        if let Err(e) = &event {
            println!("session: poll {e}");
        }
        let EventPoll::Event(event) = event.unwrap() else {
            continue;
        };
        let (thread, mode) = match event {
            TraceEvent::SpawnPrepare { token, plan } => (
                token.thread,
                ResumeMode::SpawnAuthorize(SpawnAuthorization {
                    token,
                    digest: plan.digest,
                    table_generation: 1,
                }),
            ),
            TraceEvent::SpawnChild { child, .. } => break child.0 .0.native_id as i32,
            TraceEvent::ThreadStarted { thread, .. }
            | TraceEvent::SyscallEntry { thread, .. }
            | TraceEvent::SyscallExit { thread, .. }
            | TraceEvent::Exec { thread, .. } => (thread, ResumeMode::Syscall),
            other => panic!("session: unexpected {other:?}"),
        };
        let result = backend.resume(ResumeCommand {
            thread,
            mode,
            signal: None,
        });
        if let Err(e) = &result {
            println!("session: resume {e}");
        }
        result.unwrap();
    };
    let info = lookup(child).unwrap();
    println!("session: held stop child={child} group={}", info.pbi_pgid);
    let result = backend.terminate(root, TerminationPolicy::Immediate);
    println!(
        "session: terminate {result:?} {:?}",
        backend.teardown_reports()
    );
    result.unwrap();
    let report = backend
        .teardown_reports()
        .iter()
        .find(|r| r.pid == child)
        .unwrap();
    assert_eq!(
        report.identity,
        Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
    );
    assert_eq!(info.pbi_pgid, child as u32);
    assert!(!report.unconfirmed);
    let steps = format!("{:?}", report.steps);
    assert!(
        steps.contains("KillSent")
            && steps.contains("Barrier(Confirmed(")
            && steps.contains("TracerReaped(true)")
    );
    let start = backend
        .begin_shutdown(umbra_core::shutdown::Nonce::new_v4())
        .unwrap();
    drop(backend);
    let umbra_platform::shutdown::Start::Local { accepted, ledger } = start else {
        panic!("missing native custody")
    };
    assert!(accepted
        .confirms(&ledger.final_snapshot().unwrap())
        .unwrap());
    drop(ledger);
    assert_eq!(service.join().unwrap(), 0);
}
