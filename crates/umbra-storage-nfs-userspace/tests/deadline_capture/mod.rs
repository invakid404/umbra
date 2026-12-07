//! Best-effort deadline evidence. Collection failure must never suppress cleanup.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CAP: Duration = Duration::from_secs(8);

pub(super) fn monotonic_ms() -> Option<u64> {
    let mut time: libc::timespec = unsafe { std::mem::zeroed() };
    (unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } == 0)
        .then_some(time.tv_sec as u64 * 1000 + time.tv_nsec as u64 / 1_000_000)
}

fn ticks_to_ns(ticks: u64, numer: u32, denom: u32) -> u64 {
    ((ticks as u128 * numer as u128) / denom as u128).min(u64::MAX as u128) as u64
}

#[test]
fn cpu_ticks_are_nanoseconds() {
    assert_eq!(ticks_to_ns(24_000_000, 125, 3), 1_000_000_000);
    assert!(ticks_to_ns(200_000, 125, 3) > 5_000_000);
}

fn recheck_allowed(
    pid: i32,
    root: i32,
    original: &super::SlateProcess,
    fresh: &BTreeMap<i32, super::SlateProcess>,
) -> bool {
    fresh
        .get(&pid)
        .is_some_and(|now| now.start == original.start)
        && sampling_allowed(pid, root, fresh)
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}
unsafe extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

fn cpu(pid: i32) -> Option<(u64, u64)> {
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            (&mut info as *mut libc::proc_taskinfo).cast(),
            size,
        )
    };
    let mut timebase: Timebase = unsafe { std::mem::zeroed() };
    if read != size || unsafe { mach_timebase_info(&mut timebase) } != 0 || timebase.denom == 0 {
        return None;
    }
    Some((
        ticks_to_ns(info.pti_total_user, timebase.numer, timebase.denom),
        ticks_to_ns(info.pti_total_system, timebase.numer, timebase.denom),
    ))
}

fn snapshot(pids: &BTreeSet<i32>) -> Vec<serde_json::Value> {
    pids.iter()
        .map(|&pid| {
            let process = super::slate_process(pid);
            serde_json::json!({
                "pid": pid,
                "process": process.as_ref().ok().and_then(|p| p.as_ref()).map(|p| p.json()),
                "cpu_nanoseconds": cpu(pid),
                "error": process.err(),
            })
        })
        .collect()
}

fn read_members(root: i32, sid: Option<i32>) -> Result<BTreeMap<i32, super::SlateProcess>, String> {
    let all = super::slate_processes()?;
    let mut selected = BTreeSet::from([root]);
    loop {
        let before = selected.len();
        for p in &all {
            if selected.contains(&p.ppid) || sid == Some(p.sid) {
                selected.insert(p.pid);
            }
        }
        if selected.len() == before {
            break;
        }
    }
    Ok(all
        .into_iter()
        .filter(|p| selected.contains(&p.pid))
        .map(|p| (p.pid, p))
        .collect())
}

fn role(pid: i32, root: i32, members: &BTreeMap<i32, super::SlateProcess>) -> String {
    let Some(p) = members.get(&pid) else {
        return "unknown".into();
    };
    if pid == root {
        return "Relay (inferred root)".into();
    }
    if p.command.contains("journal") {
        return "JournalProvider".into();
    }
    if p.command.contains("platform") {
        return "PlatformProvider".into();
    }
    if p.command == "provider" || p.command.contains("storage") {
        return "StorageProvider".into();
    }
    if p.command == "umbra" {
        if p.ppid == root {
            return "Guardian (inferred)".into();
        }
        if members
            .values()
            .any(|c| c.ppid == pid && c.command.contains("platform"))
        {
            return "CleanupOwner (inferred)".into();
        }
        if members
            .values()
            .any(|c| c.ppid == pid && (c.command == "provider" || c.command.contains("journal")))
        {
            return "Worker (inferred)".into();
        }
        return "unknown".into();
    }
    format!("supervised/debugger: {}", p.command)
}

// A helper-held descendant may itself be named umbra; classify by ancestry.
fn protected_member(pid: i32, members: &BTreeMap<i32, super::SlateProcess>) -> bool {
    let mut current = pid;
    let mut seen = BTreeSet::new();
    while seen.insert(current) {
        let Some(member) = members.get(&current) else {
            break;
        };
        if current != pid
            && (member.command.contains("platform")
                || member.command.contains("debugserver")
                || member.command == "sandbox-exec")
        {
            return true;
        }
        current = member.ppid;
    }
    false
}

fn sampling_allowed(pid: i32, root: i32, members: &BTreeMap<i32, super::SlateProcess>) -> bool {
    let Some(p) = members.get(&pid) else {
        return false;
    };
    let role = role(pid, root, members);
    p.status != 4
        && !protected_member(pid, members)
        && role != "unknown"
        && !role.starts_with("supervised/debugger:")
        && !p.command.contains("debugserver")
        && p.command != "sandbox-exec"
}

fn publish(evidence: &Path, value: &serde_json::Value) -> Result<(), String> {
    let temporary = evidence.with_extension("capture.json.tmp");
    fs::write(&temporary, value.to_string()).map_err(|e| e.to_string())?;
    fs::rename(temporary, evidence.with_extension("capture.json")).map_err(|e| e.to_string())
}

fn sample_duration() -> String {
    #[cfg(feature = "test-deadline-capture")]
    if let Ok(value) = std::env::var("UMBRA_CAPTURE_TEST_SAMPLE_SECONDS") {
        return value;
    }
    "1".into()
}

struct Sampler {
    pid: i32,
    child: Child,
    status: Option<String>,
}

impl Drop for Sampler {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            // Kill has been requested; collection is attempted below by the caller.
            let _ = self.child.try_wait();
        }
    }
}

thread_local! {
    static LAST_ELAPSED: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

pub(super) fn last_elapsed() -> Option<Duration> {
    LAST_ELAPSED.get()
}

pub(super) fn capture(root: i32, session: Option<i32>, evidence: &Path) -> Duration {
    let result = capture_process(root, session, evidence, 1);
    let _ = (result.group, result.stopped);
    let elapsed = result.elapsed;
    LAST_ELAPSED.set(Some(elapsed));
    elapsed
}

struct CaptureResult {
    elapsed: Duration,
    group: Option<i32>,
    stopped: bool,
}

fn capture_process(
    root: i32,
    session: Option<i32>,
    evidence: &Path,
    sample_seconds: u32,
) -> CaptureResult {
    use std::os::unix::process::CommandExt;
    let started = Instant::now();
    let Ok(executable) = std::env::current_exe() else {
        return CaptureResult {
            elapsed: started.elapsed(),
            group: None,
            stopped: false,
        };
    };
    let child = std::process::Command::new(executable)
        .args(["--exact", "deadline_capture::capture_worker", "--nocapture"])
        .env(
            "UMBRA_CAPTURE_TEST_SAMPLE_SECONDS",
            sample_seconds.to_string(),
        )
        .env(
            "UMBRA_CAPTURE_CUTOFF_MS",
            (monotonic_ms().unwrap_or(0) + 8000).to_string(),
        )
        .env("UMBRA_CAPTURE_WORKER_ROOT", root.to_string())
        .env(
            "UMBRA_CAPTURE_WORKER_SESSION",
            session.unwrap_or(-1).to_string(),
        )
        .env("UMBRA_CAPTURE_WORKER_EVIDENCE", evidence)
        .stdout(Stdio::null())
        .process_group(0)
        .spawn();
    let Ok(mut child) = child else {
        return CaptureResult {
            elapsed: started.elapsed(),
            group: None,
            stopped: false,
        };
    };
    let group = child.id() as i32;
    let cutoff = started + CAP;
    let mut stopped = true;
    while Instant::now() < cutoff {
        if matches!(child.try_wait(), Ok(Some(_))) {
            stopped = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The worker and all sample descendants inherit this private group.
    // Kill the entire group even if the worker has already exited.
    unsafe {
        libc::kill(-group, libc::SIGKILL);
    }
    let reap_cutoff = started + Duration::from_secs(9);
    while Instant::now() < reap_cutoff {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return CaptureResult {
                elapsed: started.elapsed(),
                group: Some(group),
                stopped,
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Retain direct-child custody without delaying the caller's forced stop.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    CaptureResult {
        elapsed: started.elapsed(),
        group: Some(group),
        stopped,
    }
}

#[test]
fn capture_worker() {
    let Ok(root) = std::env::var("UMBRA_CAPTURE_WORKER_ROOT") else {
        return;
    };
    let root = root.parse().expect("capture root");
    let session = std::env::var("UMBRA_CAPTURE_WORKER_SESSION")
        .unwrap()
        .parse::<i32>()
        .unwrap();
    let evidence =
        std::path::PathBuf::from(std::env::var_os("UMBRA_CAPTURE_WORKER_EVIDENCE").unwrap());
    capture_work(root, (session >= 0).then_some(session), &evidence);
}

fn capture_work(root: i32, session: Option<i32>, evidence: &Path) {
    let started = Instant::now();
    let result = std::panic::catch_unwind(|| capture_inner(root, session, evidence, started));
    match result {
        Ok(Ok((count, sampled))) => eprintln!(
            "deadline capture: members={count} samples={sampled} elapsed_ms={} path={}",
            started.elapsed().as_millis(),
            evidence.with_extension("capture.json").display()
        ),
        Ok(Err(error)) => {
            eprintln!("deadline capture unavailable: {error}; forced cleanup follows")
        }
        Err(_) => eprintln!("deadline capture panicked; forced cleanup follows"),
    }
}

fn capture_inner(
    root: i32,
    session: Option<i32>,
    evidence: &Path,
    started: Instant,
) -> Result<(usize, usize), String> {
    let remaining = std::env::var("UMBRA_CAPTURE_CUTOFF_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .zip(monotonic_ms())
        .map(|(end, now)| Duration::from_millis(end.saturating_sub(now)))
        .unwrap_or(CAP);
    let deadline = started + remaining;
    let directory = evidence.with_extension("samples");
    fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    let members = read_members(root, session)?;
    let pids = members.keys().copied().collect();
    let first = snapshot(&pids);
    let first_ms = started.elapsed().as_millis();
    let mut samplers = Vec::new();
    let mut refusals = Vec::new();
    for (&pid, p) in &members {
        if Instant::now() >= deadline {
            break;
        }
        if !sampling_allowed(pid, root, &members) {
            refusals.push(format!(
                "{pid}: stopped, workload, unknown or protected member; sampling unqualified, state/CPU only"
            ));
            continue;
        }
        let fresh = read_members(root, session)?;
        if !recheck_allowed(pid, root, p, &fresh) {
            refusals.push(format!(
                "{pid}: identity or sampling eligibility changed before sampling"
            ));
            continue;
        }
        let stderr = File::create(directory.join(format!("{pid}.stderr")));
        let child = stderr.and_then(|stderr| {
            Command::new("/usr/bin/sample")
                .arg(pid.to_string())
                .arg(sample_duration())
                .arg("-file")
                .arg(directory.join(format!("{pid}.txt")))
                .stdout(Stdio::null())
                .stderr(Stdio::from(stderr))
                .spawn()
        });
        match child {
            Ok(child) => samplers.push(Sampler {
                pid,
                child,
                status: None,
            }),
            Err(error) => refusals.push(format!("{pid}: {error}")),
        }
    }
    let (send, receive) = std::sync::mpsc::channel();
    let sample_cutoff = deadline
        .checked_sub(Duration::from_secs(3))
        .unwrap_or(started);
    let custody_path = evidence.with_extension("sampler-custody.json");
    std::thread::spawn(move || {
        loop {
            for sampler in &mut samplers {
                if sampler.status.is_none() {
                    if let Ok(Some(status)) = sampler.child.try_wait() {
                        sampler.status = Some(status.to_string());
                    }
                }
            }
            if samplers.iter().all(|s| s.status.is_some()) || Instant::now() >= sample_cutoff {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for sampler in &mut samplers {
            if sampler.status.is_none() {
                let _ = sampler.child.kill();
                sampler.status = Some(format!("capture limit: {:?}", sampler.child.wait()));
            }
        }
        let custody: Vec<_> = samplers
            .iter()
            .map(|s| serde_json::json!({"pid": s.child.id(), "status": s.status}))
            .collect();
        let _ = fs::write(custody_path, serde_json::to_vec(&custody).unwrap());
        let _ = send.send(samplers);
    });
    let second_at = started + Duration::from_millis(first_ms as u64) + Duration::from_secs(1);
    if let Some(wait) = second_at.checked_duration_since(Instant::now()) {
        std::thread::sleep(wait.min(deadline.saturating_duration_since(Instant::now())));
    }
    let second = snapshot(&pids);
    let second_ms = started.elapsed().as_millis();
    let mut activity: Vec<_> = members
        .keys()
        .map(|&pid| {
            let total = |rows: &[serde_json::Value]| -> Option<u64> {
                let values =
                    rows.iter().find(|r| r["pid"] == pid)?["cpu_nanoseconds"].as_array()?;
                Some(
                    values
                        .first()?
                        .as_u64()?
                        .saturating_add(values.get(1)?.as_u64()?),
                )
            };
            let delta = total(&first)
                .zip(total(&second))
                .map(|(a, b)| b.saturating_sub(a));
            let class = match delta {
                Some(n) if n > 5_000_000 => "cpu_progress",
                Some(_) => "waiting_or_idle",
                None => "unavailable",
            };
            serde_json::json!({"pid": pid, "role": role(pid, root, &members),
            "cpu_delta_ns": delta, "classification": class})
        })
        .collect();
    activity.sort_by_key(|member| {
        let role = member["role"].as_str().unwrap_or("");
        let priority = if member["classification"] == "cpu_progress" {
            0
        } else if role.starts_with("supervised/") {
            1
        } else if role.starts_with("Worker") {
            2
        } else {
            3
        };
        (priority, member["pid"].as_i64().unwrap_or(0))
    });
    publish(
        evidence,
        &serde_json::json!({"phase": "state", "cap_ms": CAP.as_millis(),
        "first": first, "second": second, "activity": activity, "sample_refusals": refusals}),
    )?;
    let journal = evidence
        .parent()
        .unwrap_or(Path::new("."))
        .join("provider.jsonl");
    // Bounded suffix read: retain partial last records without parsing them.
    let journal_tail = (|| -> std::io::Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = File::open(journal)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(256 * 1024)))?;
        let mut data = String::new();
        file.take(256 * 1024).read_to_string(&mut data)?;
        let mut lines: Vec<_> = data.lines().rev().take(20).collect();
        lines.reverse();
        Ok(lines.join("\n"))
    })();
    let samplers = receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| error.to_string())?;
    let output = serde_json::json!({
        "root": root, "session": session, "cap_ms": CAP.as_millis(),
        "first_ms": first_ms, "second_ms": second_ms,
        "members": members.keys().map(|&pid| serde_json::json!({
            "pid": pid, "role": role(pid, root, &members)
        })).collect::<Vec<_>>(),
        "first": first, "second": second, "activity": activity,
        "sample_refusals": refusals,
        "samples": samplers.iter().map(|s| serde_json::json!({
            "pid": s.pid, "status": s.status
        })).collect::<Vec<_>>(),
        "provider_tail": journal_tail.as_ref().ok(),
        "provider_tail_error": journal_tail.as_ref().err().map(ToString::to_string),
        "elapsed_ms": started.elapsed().as_millis(),
    });
    publish(evidence, &output)?;
    // At most eight member lines plus the one summary from capture().
    for member in activity.iter().take(8) {
        eprintln!(
            "deadline member: role={} pid={} cpu_delta_ns={} {}",
            member["role"], member["pid"], member["cpu_delta_ns"], member["classification"]
        );
    }
    Ok((members.len(), samplers.len()))
}

#[test]
#[cfg(feature = "test-deadline-capture")]
fn capture_output_stall_is_bounded() {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("capture-output-proof-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let evidence = dir.join("output.stderr");
    let fifo = dir.join("provider.jsonl");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let result = capture_process(-1, None, &evidence, 1);
    let elapsed = result.elapsed;
    assert!(result.stopped);
    assert!(result.group.is_some());
    assert!(evidence.with_extension("capture.json").exists());
    assert!(
        elapsed >= Duration::from_secs(8),
        "worker did not hold output"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "caller exceeded capture bound"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[cfg(feature = "test-deadline-capture")]
fn sampling_policy_excludes_protected_members() {
    let mut map = BTreeMap::new();
    // Same role relationships as a routed run with a live supervised program.
    for (pid, ppid, command) in [
        (1, 0, "umbra"),
        (2, 1, "umbra"),
        (3, 2, "umbra"),
        (4, 2, "umbra"),
        (5, 4, "umbra-platform-"),
        (6, 3, "provider"),
        (7, 3, "umbra-journal-f"),
        (8, 5, "debugserver"),
        (9, 8, "publication"),
        (10, 5, "umbra"),
        (11, 2, "umbra"),
        (12, 2, "unknown-tool"),
    ] {
        map.insert(
            pid,
            super::SlateProcess {
                pid,
                ppid,
                pgid: 1,
                sid: 1,
                tty: None,
                tpgid: 0,
                status: 2,
                start: (1, 0),
                command: command.into(),
            },
        );
    }
    for pid in 1..=7 {
        assert!(sampling_allowed(pid, 1, &map), "eligible {pid}");
    }
    for pid in 8..=12 {
        assert!(!sampling_allowed(pid, 1, &map), "protected {pid}");
    }
    let original = super::SlateProcess {
        pid: 3,
        ppid: 2,
        pgid: 1,
        sid: 1,
        tty: None,
        tpgid: 0,
        status: 2,
        start: (1, 0),
        command: "umbra".into(),
    };
    assert!(recheck_allowed(3, 1, &original, &map));
    map.get_mut(&3).unwrap().ppid = 5;
    assert!(!recheck_allowed(3, 1, &original, &map));
    map.get_mut(&3).unwrap().ppid = 8;
    assert!(!recheck_allowed(3, 1, &original, &map));
    map.get_mut(&3).unwrap().ppid = 2;
    map.get_mut(&3).unwrap().start = (2, 0);
    assert!(!recheck_allowed(3, 1, &original, &map));
    map.get_mut(&3).unwrap().start = (1, 0);
    map.get_mut(&3).unwrap().status = 4;
    assert!(!sampling_allowed(3, 1, &map));
    assert!(!recheck_allowed(3, 1, &original, &map));
    assert!(!recheck_allowed(99, 1, &original, &map));
    assert!(!sampling_allowed(99, 1, &map));
}

#[test]
#[cfg(feature = "test-deadline-capture")]
fn capture_stall_collects_sampler_group() {
    use std::os::unix::ffi::OsStrExt;
    let directory = std::env::temp_dir().join(format!("capture-custody-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let fifo = directory.join("provider.jsonl");
    let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut target = Command::new("/bin/sleep").arg("12").spawn().unwrap();
    let evidence = directory.join("routed");
    let result = capture_process(target.id() as i32, None, &evidence, 30);
    let until = Instant::now() + Duration::from_secs(12);
    let status = loop {
        if let Some(status) = target.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= until {
            let _ = target.kill();
            let _ = target.wait();
            panic!("sample target did not resume");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(status.success());
    assert!(result.stopped && result.elapsed < Duration::from_secs(10));
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(evidence.with_extension("capture.json")).unwrap())
            .unwrap();
    assert_eq!(state["phase"], "state");
    let custody: serde_json::Value =
        serde_json::from_slice(&fs::read(evidence.with_extension("sampler-custody.json")).unwrap())
            .unwrap();
    assert!(
        custody
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["status"]
                .as_str()
                .unwrap_or("")
                .starts_with("capture limit: Ok(")),
        "no live sampler was stopped and collected"
    );
    assert!(
        super::slate_processes()
            .unwrap()
            .iter()
            .all(|p| Some(p.pgid) != result.group),
        "capture group still has members"
    );
    fs::remove_dir_all(directory).unwrap();
}
