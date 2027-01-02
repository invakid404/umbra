//! Ordinary-child RSP peer: exercises production teardown without tracing.
use super::*;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

struct TestChild {
    child: std::process::Child,
    reaped: bool,
}

impl Drop for TestChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
        }
        // ordered_teardown may already have reaped it with waitpid; still wait
        // on every path, including unwinding from a failed peer assertion.
        let _ = self.child.wait();
    }
}

impl Session {
    /// Continue until the tracee stops at exactly this address, then retire the
    /// breakpoint that stopped it.
    ///
    /// Plants no breakpoint but its own, so a caller must not have planted syscall
    /// sites yet: a stub trap during the run would leave the PC on a `brk` this
    /// loop does not know how to step over, and it would re-trap forever.
    ///
    /// Startup goes through the event loop. These fixtures still drive the resume and
    /// its stop parsing through this function.
    fn run_to(&mut self, address: u64) -> Result<()> {
        self.temporary_breakpoint(address)?;
        #[cfg(feature = "signal-witness")]
        self.signal_probe("internal")?;
        loop {
            self.returned_syscall = None;
            self.stopped = false;
            let reply = self.rsp.request("c");
            let consumed_stop = self.rsp.take_stop_evidence();
            let stop = match reply {
                Ok(stop) => stop,
                Err(error) => {
                    self.stopped = consumed_stop;
                    return Err(error);
                }
            };
            if !stop.starts_with('T') {
                self.stopped = stop_reply_signal("run_to", &stop).is_ok();
                return Err(error("run_to", stop));
            }
            let signal = stop_reply_signal("run_to", &stop)? as i32;
            self.stopped = true;
            let fields = rsp::fields(&stop[3..]);
            self.thread = tid(
                rsp::number(
                    fields
                        .get("thread")
                        .ok_or_else(|| error("run_to", "no thread"))?,
                )?,
                self.id.0.generation,
            );
            // The tracee is stopped at its first instruction with one thread, so
            // the slot just assigned is the only thread there is to read.
            let regs = self.regs(self.thread)?;
            if deliverable_signal(signal) {
                return Err(unsupported(format!(
                    "signal-during-internal-operation: signal={signal} stop={stop}"
                )));
            }
            if get(&regs, PC)? == address {
                self.remove_breakpoint(address)?;
                return Ok(());
            }
            if ![libc::SIGSTOP, libc::SIGTRAP, libc::SIGCONT].contains(&signal) {
                return Err(error("run_to", stop));
            }
        }
    }
}

fn session(pid: i32, rsp: Rsp) -> Session {
    let later_id = TaskId(TaskIdentity {
        native_id: pid as u64,
        generation: 1,
    });
    let task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
    Session {
        ownership: None,
        id: later_id,
        thread: tid(later_id.0.native_id, 1),
        parent: None,
        stopped: false,
        done: false,
        reaped: false,
        birth: bsd_info(pid).map(|i| (i.pbi_start_tvsec, i.pbi_start_tvusec)),
        outside: false,
        news: park::News::default(),
        birth_untrusted: false,
        torn_down: false,
        exit_evidence: None,
        exit_report: None,
        exec_generation: 0,
        #[cfg(feature = "signal-witness")]
        signal_probe_fired: false,
        signals: crate::signals::Delivery::default(),
        policy_exec_generation: 0,
        initial: false,
        retirement: None,
        retirement_report: None,
        live: Some(Box::new(LiveSession {
            script: None,
            returned_syscall: None,
            delivered: None,
            handler_call: None,
            device: None,
            _witness: crate::ownership::Witness::new(later_id.0.native_id, "body"),
            task,
            rsp,
            forked: false,
            loader: vec![],
            starting: None,
            twin: crate::cache::Launch::default(),
            interposer: None,
            sigwait: None,
            loan: None,
            prepared: None,
            channel: None,
            spawn: None,
            replaced: false,
            breaks: crate::ownership::Owned::new(BTreeMap::new(), later_id.0.native_id, "breaks"),
            pending: crate::ownership::Owned::new(BTreeMap::new(), later_id.0.native_id, "pending"),
            parked: BTreeMap::new(),
            frame: None,
            wake_deadline: None,
            waiting: crate::ownership::Owned::new(vec![], later_id.0.native_id, "waiting"),
            entry: crate::ownership::Owned::new(BTreeMap::new(), later_id.0.native_id, "entry"),
            registers: crate::ownership::Owned::new(vec![], later_id.0.native_id, "registers"),
            scratch: crate::ownership::Owned::new(vec![], later_id.0.native_id, "scratch"),
        })),
    }
}

fn packet(peer: &mut std::net::TcpStream, body: &str) {
    let checksum = body.bytes().fold(0u8, u8::wrapping_add);
    write!(peer, "${body}#{checksum:02x}").unwrap();
}

fn run(stopped: bool) -> (TeardownReport, Vec<u8>) {
    run_peer(stopped, None, Some("T02thread:1;"), true)
}

fn run_peer(
    stopped: bool,
    queued: Option<&str>,
    stop_reply: Option<&'static str>,
    collect: bool,
) -> (TeardownReport, Vec<u8>) {
    run_peer_resume(stopped, queued, stop_reply, collect, false)
}

fn run_peer_resume(
    stopped: bool,
    queued: Option<&str>,
    stop_reply: Option<&'static str>,
    collect: bool,
    failed_resume: bool,
) -> (TeardownReport, Vec<u8>) {
    run_peer_internal(stopped, queued, stop_reply, collect, failed_resume, false)
}

fn run_peer_internal(
    stopped: bool,
    queued: Option<&str>,
    stop_reply: Option<&'static str>,
    collect: bool,
    failed_resume: bool,
    internal_resume: bool,
) -> (TeardownReport, Vec<u8>) {
    // The native control proves this ordinary child is collectable without RSP.
    let mut control = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    control.child.kill().unwrap();
    let status = control.child.wait().unwrap();
    control.reaped = true;
    assert!(status.code().is_none());
    let mut child = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    let pid = child.child.id() as i32;
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    peer.set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    let mut session = session(pid, rsp);
    session.stopped = stopped;
    if internal_resume {
        // Breakpoint installation succeeds, then the resume receives an error
        // instead of its stop. The actual answering stop arrives at handover.
        let instruction = [0u8; 4];
        let address = instruction.as_ptr() as u64;
        packet(&mut peer, "OK");
        packet(&mut peer, "E01");
        assert!(session.run_to(address).is_err());
        let body = format!("Z0,{address:x},4");
        let mut sent = vec![0; body.len() + 4 + 5];
        peer.read_exact(&mut sent).unwrap();
        assert!(sent.ends_with(b"$c#63"), "{sent:?}");
    }
    if failed_resume {
        rsp::SIGNAL_WRITE_FAULT.with(|fault| fault.set(Some((usize::MAX, "completed resume"))));
        assert!(session.continue_run().is_err());
        let mut resume = [0; 5];
        peer.read_exact(&mut resume).unwrap();
        assert_eq!(&resume, b"$c#63");
    }
    if let Some(queued) = queued {
        for reply in queued.split('|') {
            packet(&mut peer, reply);
        }
        session.rsp.buffer_test_packets(queued.split('|').count());
    }
    let done = Arc::new(AtomicBool::new(false));
    let peer_done = done.clone();
    let peer_stopped = stopped || queued.is_some();
    let worker = std::thread::spawn(move || {
        let mut stopped = peer_stopped;
        let mut bytes = Vec::new();
        let mut pending = Vec::new();
        while !peer_done.load(Ordering::Acquire) {
            let mut byte = [0];
            match peer.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    bytes.push(byte[0]);
                    if byte[0] == 3 {
                        stopped = stop_reply.is_some();
                        if let Some(reply) = stop_reply {
                            packet(&mut peer, reply);
                        }
                    } else {
                        pending.push(byte[0]);
                        if pending.ends_with(b"$k#6b") {
                            if stopped && collect {
                                // SAFETY: the test still owns this live ordinary child.
                                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
                                packet(&mut peer, "X09");
                                break;
                            }
                            // Running debugserver discards asynchronous k.
                            pending.clear();
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => panic!("scripted peer read: {e}"),
            }
        }
        bytes
    });
    let report = session.ordered_teardown();
    child.reaped = session.reaped;
    done.store(true, Ordering::Release);
    let bytes = worker.join().unwrap();
    // The production root fallback normally reaps it. Clean up even on oracle failure.
    drop(child);
    eprintln!("scripted teardown: {report:?}; wire={bytes:?}");
    (report, bytes)
}

#[test]
fn running_peer_requires_interrupt_before_k() {
    let (report, bytes) = run(false);
    assert!(
        !report.timed_out,
        "must confirm before killing tracer: {report:?}"
    );
    let interrupt = bytes.iter().position(|b| *b == 3).expect("interrupt");
    let kill = bytes.windows(5).position(|b| b == b"$k#6b").expect("k");
    assert!(interrupt < kill);
    let barrier = report
        .steps
        .iter()
        .position(|s| matches!(s, TeardownStep::Barrier(BarrierReading::Confirmed(_))))
        .unwrap();
    let tracer = report
        .steps
        .iter()
        .position(|s| matches!(s, TeardownStep::TracerKilled))
        .unwrap();
    assert!(barrier < tracer);
}

#[test]
fn stopped_peer_native_control_confirms_before_tracer_kill() {
    let (report, _) = run(true);
    assert!(!report.timed_out, "{report:?}");
}

#[test]
fn darwin_sigstop_interrupt_reply_confirms() {
    let (report, bytes) = run_peer(false, None, Some("T11thread:1;"), true);
    assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"\x03$k#6b");
}

#[test]
fn missing_stop_never_sends_k() {
    let (report, bytes) = run_peer(false, None, None, true);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert_eq!(bytes, [3]);
}

#[test]
fn eof_before_interrupt_records_connection_failure() {
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let (rsp, peer) = Rsp::retirement_test_pair();
    drop(peer);
    let mut session = session(child.id() as i32, rsp);
    let report = session.ordered_teardown();
    let _ = child.kill();
    let _ = child.wait();
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert!(report
        .steps
        .iter()
        .any(|s| matches!(s, TeardownStep::ConnectionClosed(_))));
    assert!(!report
        .steps
        .iter()
        .any(|s| matches!(s, TeardownStep::KillSent)));
}

#[test]
fn buffered_sigchld_answers_outstanding_resume_without_interrupt() {
    let (report, bytes) = run_peer(false, Some("T14thread:1;"), None, true);
    assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"$k#6b");
}

#[test]
fn unsolicited_stop_is_loud() {
    let (report, bytes) = run_peer(true, Some("T14thread:1;"), None, true);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert!(bytes.is_empty(), "{bytes:?}");
}

#[test]
fn duplicate_buffered_stop_is_loud() {
    let (report, bytes) = run_peer(false, Some("T14thread:1;|T14thread:1;"), None, true);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert!(bytes.is_empty(), "{bytes:?}");
}

#[test]
fn breakpoint_answers_outstanding_resume() {
    let (report, bytes) = run_peer(false, None, Some("T05thread:1;"), true);
    assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"\x03$k#6b");
}

/// End a program that is held at a stop of thread 1. The platform has one breakpoint, which is
/// in the memory. `answer` gives the helper's packets for each request; `!` is the interrupt.
/// At `k` the program ends. Returns the requests too.
fn end_held(
    prepare: impl FnOnce(Session) -> Session,
    answer: impl FnMut(&str) -> &'static [&'static str] + Send + 'static,
) -> (TeardownReport, Vec<String>) {
    end_held_after(|s, _| prepare(s), answer)
}
/// The same. `prepare` also gets the helper's side of the connection.
fn end_held_after(
    prepare: impl FnOnce(Session, &mut std::net::TcpStream) -> Session,
    mut answer: impl FnMut(&str) -> &'static [&'static str] + Send + 'static,
) -> (TeardownReport, Vec<String>) {
    let mut child = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    let pid = child.child.id() as i32;
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    let mut s = session(pid, rsp);
    s.stopped = true;
    s.thread = tid(1, 1);
    s.registers.extend((0..34).map(|i| (i * 8, 8)));
    let breakpoint = Breakpoint {
        original: [0; 4],
        interposer: false,
    };
    s.breaks.insert(trap_address(), breakpoint);
    let mut s = prepare(s, &mut peer);
    let worker = std::thread::spawn(move || {
        let (mut seen, mut body, mut byte) = (Vec::new(), Vec::new(), [0]);
        while peer.read(&mut byte).is_ok_and(|n| n == 1) {
            body.push(byte[0]);
            let whole = body.len() > 3 && body[body.len() - 3] == b'#';
            if !whole && body != [3] {
                continue;
            }
            let request = if whole {
                String::from_utf8_lossy(&body[1..body.len() - 3]).into_owned()
            } else {
                "!".into()
            };
            body.clear();
            for reply in answer(&request) {
                packet(&mut peer, reply);
            }
            if request == "k" {
                // SAFETY: the test still owns this live ordinary child.
                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
                // Like debugserver, report the end once it is there. The child stays unreaped.
                let ended = libc::WEXITED | libc::WNOWAIT;
                // SAFETY: a zeroed `siginfo_t` is valid, and the call only writes to it.
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let waited = unsafe { libc::waitid(libc::P_PID, pid as u32, &mut info, ended) };
                // The platform looks for the end too. It may have collected the child already.
                let error = std::io::Error::last_os_error().raw_os_error();
                assert!(waited == 0 || error == Some(libc::ECHILD), "{error:?}");
                // It may then be gone before this answer.
                let _ = peer.write_all(b"$X09#c1");
            }
            seen.push(request);
        }
        seen
    });
    let report = s.ordered_teardown();
    child.reaped = s.reaped;
    drop(s);
    let seen = worker.join().unwrap();
    eprintln!("scripted end: {report:?}; requests={seen:?}");
    (report, seen)
}
/// Where the memory of this process has a breakpoint instruction.
fn trap_address() -> u64 {
    static TRAP: u32 = 0xd420_0000;
    &TRAP as *const u32 as u64
}
fn confirmed_by_k(report: &TeardownReport) -> bool {
    let confirmed = |s: &TeardownStep| {
        matches!(
            s,
            TeardownStep::Barrier(BarrierReading::Confirmed(BarrierEvidence::ReapedByPlatform))
        )
    };
    report.steps.contains(&TeardownStep::KillSent)
        && report.steps.iter().any(confirmed)
        && !report.unconfirmed
        && !report.timed_out
}

/// The step before `k`, and what follows when the program does not stop after it.
#[test]
fn waiting_signals_are_taken_before_k() {
    for stops in [true, false] {
        let (report, seen) = end_held(
            |s| s,
            move |request| match request {
                r if r.starts_with("P20=") => &["OK"],
                "vCont;c:1" if stops => &["T05thread:1;"],
                "!" => &["T11thread:1;"],
                _ => &[],
            },
        );
        assert!(confirmed_by_k(&report), "{report:?}");
        assert!(seen[0].starts_with("P20=") && seen[1] == "vCont;c:1");
        let rest: &[_] = if stops { &["k"] } else { &["!", "k"] };
        assert_eq!(seen[2..], *rest);
    }
}

/// What each answer to the requests of the step means. While the program is held, `k` follows
/// with no interrupt. An answer that says nothing about the resume is not taken for one.
#[test]
fn end_answers_keep_k() {
    type Replies = &'static [&'static str];
    const STOP: &str = "T05thread:1;";
    // The case, the answers to the register write, to the resume and to an interrupt, and the
    // requests that follow the register write.
    let cases: [(&str, Replies, Replies, Replies, Replies); 13] = [
        ("the register write is refused", &["E01"], &[], &[], &["k"]),
        ("another packet for it", &["00"], &[], &[], &["k"]),
        ("the resume is refused", &["OK"], &["E01"], &[], &["R", "k"]),
        ("the resume is unknown", &["OK"], &[""], &[], &["R", "k"]),
        ("no signal in the stop", &["OK"], &["Tzz"], &[], &["R", "k"]),
        ("no thread", &["OK"], &["T05thread:;"], &[], &["R", "k"]),
        ("no status in the exit", &["OK"], &["Wzz"], &[], &["R", "k"]),
        (
            "another process",
            &["OK"],
            &["T05thread:pffffffff.1;"],
            &[],
            &["R", "k"],
        ),
        (
            "another thread",
            &["OK"],
            &["T05thread:2;"],
            &[],
            &["R", "k"],
        ),
        ("output first", &["OK"], &["O41", STOP], &[], &["R", "k"]),
        ("a late OK first", &["OK"], &["OK", STOP], &[], &["R", "k"]),
        ("a late refusal", &["OK"], &[], &["E01"], &["R", "!", "k"]),
        ("a late stop", &["OK"], &[], &[STOP], &["R", "!", "k"]),
    ];
    let mut wrong = Vec::new();
    for (case, write, resume, interrupt, wanted) in cases {
        let (report, seen) = end_held(
            |s| s,
            move |request| match request {
                r if r.starts_with("P20=") => write,
                "vCont;c:1" => resume,
                "!" => interrupt,
                _ => &[],
            },
        );
        let named = |r: &String| match r.as_str() {
            "vCont;c:1" => "R".to_string(),
            r => r.to_string(),
        };
        let after: Vec<_> = seen.iter().skip(1).map(named).collect();
        if !confirmed_by_k(&report) || after != wanted {
            wrong.push(format!("{case}: {after:?} {:?}", report.steps));
        }
    }
    assert!(wrong.is_empty(), "k was lost or came late: {wrong:#?}");
    let (report, seen) = end_held(
        |s| s,
        |request| match request {
            r if r.starts_with("P20=") => &["OK"],
            "vCont;c:1" => &["X09"],
            _ => &[],
        },
    );
    assert!(report.steps.contains(&TeardownStep::KillSkipped));
    assert_eq!(seen[1..], ["vCont;c:1"]);
}

/// The step's resume got no answer, and the stop for the interrupt comes later than the time
/// that a running program has for it. Without the step `k` would have gone out at once.
#[test]
fn late_stop_after_the_step_keeps_k() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            rsp::F306_HOOK.with(|slot| slot.borrow_mut().take());
            crate::clock::NOW_CALLBACK.with(|slot| slot.borrow_mut().take());
        }
    }
    let _reset = Reset;
    rsp::F306_HOOK.with(|slot| {
        let mut sent = false;
        slot.replace(Some(Box::new(move |event| {
            sent |= matches!(event, rsp::F306Event::Write(bytes, 0) if bytes == [3]);
            // The interrupt is out, and the platform reads for its stop.
            let reads =
                matches!(event, rsp::F306Event::Ready { event, .. } if event == libc::POLLIN);
            if sent && reads {
                let later = || Instant::now() + Duration::from_millis(300);
                crate::clock::NOW_CALLBACK.with(|slot| slot.replace(Some(Box::new(later))));
            }
            Ok(())
        })))
    });
    let (report, seen) = end_held(
        |s| s,
        |request| match request {
            r if r.starts_with("P20=") => &["OK"],
            "!" => &["T05thread:1;"],
            _ => &[],
        },
    );
    assert!(confirmed_by_k(&report), "k was lost: {report:?} {seen:?}");
    assert_eq!(seen[1..], ["vCont;c:1", "!", "k"]);
}

/// The program is held, and the answer to the register write is late. No resume was sent, so
/// `k` goes out without an interrupt. The late answer changes nothing.
#[test]
fn late_register_answer_keeps_k() {
    let (report, seen) = end_held(
        |s| s,
        |request| match request {
            r if r.starts_with("P20=") => &[],
            // The helper answers in order: the write first.
            _ => &["OK"],
        },
    );
    assert!(confirmed_by_k(&report), "k was lost: {report:?} {seen:?}");
    assert_eq!(seen[1..], ["k"]);
}

/// An older request went out and has no answer of its own when the end begins: the platform gave
/// up its wait, or a stop came in the answer's place. The answer comes when the helper has seen
/// the next request. It is not the answer to that one, which the helper refuses. So no thread may
/// be continued, as its place was not changed, and `k` goes out as if there were no step.
#[test]
fn older_request_keeps_the_place() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            rsp::F306_HOOK.with(|slot| slot.borrow_mut().take());
        }
    }
    const OLDER: &str = "z0,1000,4";
    let mut wrong = Vec::new();
    for stop_first in [false, true] {
        let (report, seen) = end_held_after(
            |mut s, peer| {
                let _reset = Reset;
                if stop_first {
                    packet(peer, "T14thread:1;");
                    assert_eq!(s.rsp.request(OLDER).unwrap(), "T14thread:1;");
                    return s;
                }
                rsp::F306_HOOK.with(|slot| {
                    slot.replace(Some(Box::new(|event| match event {
                        rsp::F306Event::Ready { event, .. } if event == libc::POLLIN => {
                            Err(unsupported("ordinary work cancelled"))
                        }
                        _ => Ok(()),
                    })))
                });
                assert!(s.rsp.request(OLDER).is_err());
                s
            },
            |request| match request {
                r if r.starts_with("P20=") => &["OK", "E01"],
                r if r.starts_with("vCont") => &["T05thread:1;"],
                _ => &[],
            },
        );
        assert_eq!(seen[0], OLDER);
        if !confirmed_by_k(&report) || seen[1..] != ["k"] {
            wrong.push(format!("stop first={stop_first}: {seen:?}"));
        }
    }
    assert!(wrong.is_empty(), "a thread was continued: {wrong:#?}");
}

/// The step's resume and the interrupt after it get no answer. The program may run, and a running
/// one would not take `k`. So none goes out, and the report says why.
#[test]
fn no_stop_after_the_step_sends_no_k() {
    let (report, seen) = end_held(
        |s| s,
        |request| match request {
            r if r.starts_with("P20=") => &["OK"],
            _ => &[],
        },
    );
    assert_eq!(seen[1..], ["vCont;c:1", "!"]);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
}

/// The step's limit passes right before one of its requests, of which no byte goes out. The
/// program is still held, so `k` follows.
#[test]
fn limit_before_a_request_keeps_k() {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            rsp::F306_HOOK.with(|slot| slot.borrow_mut().take());
            crate::clock::NOW_CALLBACK.with(|slot| slot.borrow_mut().take());
        }
    }
    for (request, before) in [(&b"$P20"[..], 0), (b"$vCont", 1)] {
        let _reset = Reset;
        rsp::F306_HOOK.with(|slot| {
            slot.replace(Some(Box::new(move |event| {
                if matches!(event, rsp::F306Event::Write(bytes, 0) if bytes.starts_with(request)) {
                    let later = || Instant::now() + Duration::from_millis(130);
                    crate::clock::NOW_CALLBACK.with(|slot| slot.replace(Some(Box::new(later))));
                }
                Ok(())
            })))
        });
        let (report, seen) = end_held(
            |s| s,
            |request| match request {
                r if r.starts_with("P20=") => &["OK"],
                _ => &[],
            },
        );
        assert!(confirmed_by_k(&report), "k was lost: {report:?} {seen:?}");
        assert_eq!(seen[before..], ["k"]);
    }
}

/// The breakpoint of the step may be in the memory of the image before, or nowhere. Then no
/// thread is continued, and `k` goes out as if there were no step.
#[test]
fn no_step_without_a_breakpoint_in_the_present_image() {
    type Prepare = fn(Session) -> Session;
    let cases: [(&str, Prepare); 3] = [
        ("an unread stop for exec", |mut s| {
            s.stopped = false;
            s.rsp
                .handoff_to_teardown(Some("T05thread:1;reason:exec;".into()));
            s
        }),
        ("the handling of a stop for exec failed", |mut s| {
            s.stopped = false;
            let mut b = MacosTraceBackend::default();
            b.sessions.push(s);
            let why = b.stop(0, "T05thread:1;reason:exec;".into(), false);
            let why = why.unwrap_err().to_string();
            assert!(why.contains("missing exec ownership"), "{why}");
            b.sessions.pop().unwrap()
        }),
        ("the memory has no breakpoint there", |mut s| {
            static OTHER: u32 = 0xd503_201f;
            let breakpoint = s.breaks.remove(&trap_address()).unwrap();
            let address = &OTHER as *const u32 as u64;
            s.breaks.insert(address, breakpoint);
            s
        }),
    ];
    let mut wrong = Vec::new();
    for (case, prepare) in cases {
        let (report, seen) = end_held(prepare, |request| match request {
            r if r.starts_with("P20=") => &["OK"],
            r if r.starts_with("vCont") => &["T05thread:1;"],
            _ => &[],
        });
        assert!(confirmed_by_k(&report), "{case}: {report:?}");
        if seen != ["k"] {
            wrong.push(format!("{case}: {seen:?}"));
        }
    }
    assert!(wrong.is_empty(), "a thread was continued: {wrong:#?}");
}

#[test]
fn wrong_process_stop_is_loud() {
    let (report, bytes) = run_peer(false, None, Some("T02thread:pffffffff.1;"), true);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert_eq!(bytes, [3]);
}

#[test]
fn stop_and_k_do_not_prove_collection() {
    let (report, bytes) = run_peer(false, None, Some("T02thread:1;"), false);
    assert!(report.timed_out && report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"\x03$k#6b");
    assert!(!report
        .steps
        .iter()
        .any(|step| matches!(step, TeardownStep::Barrier(BarrierReading::Confirmed(_)))));
}

#[test]
fn malformed_teardown_reply_is_rejected() {
    for packet in [
        "T",
        "S02extra",
        "Tzz",
        "T02thread:;",
        "T02thread:xyz;",
        "T02process:ffff;",
        "W00broken",
    ] {
        assert!(teardown_reply(packet, 123).is_err(), "{packet}");
    }
}

#[test]
fn completed_resume_error_accepts_answering_stop() {
    let (report, bytes) = run_peer_resume(true, Some("T05thread:1;"), None, true, true);
    assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"$k#6b");
}

#[test]
fn internal_resume_error_accepts_answering_stop() {
    let (report, bytes) = run_peer_internal(true, Some("T05thread:1;"), None, true, false, true);
    assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
    assert_eq!(bytes, b"$k#6b");
}

#[test]
fn internal_stop_is_recorded_before_thread_validation() {
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    let mut session = session(std::process::id() as i32, rsp);
    // This session borrows the test process; never tear that process down.
    session.done = true;
    session.torn_down = true;
    session.stopped = true;
    let instruction = [0u8; 4];
    packet(&mut peer, "OK");
    // A consumed stop still answers the resume if later parsing fails.
    packet(&mut peer, "T05");
    assert!(session.run_to(instruction.as_ptr() as u64).is_err());
    assert!(session.stopped);
}

// Named wire fixtures for the consumed-stop regression. Header recognition is
// independent of decoded-field parsing; bare malformed headers pin that existing
// behavior separately from errors while decoding a valid header's body.
#[derive(Clone, Copy, Debug)]
enum F306Reply {
    HeaderSequence,
    HeaderCase(&'static [u8]),
    HeaderControl,
    ExtendedTrailingEscape,
    ExtendedMissingCount,
    ExtendedInvalidCount,
    ExtendedNonUtf8,
    ShortValid,
    ShortTrailingEscape,
    ShortExtraDigit,
    ExtendedShortEscaped,
    ExtendedNonhexEscaped,
    ShortShort,
    ShortNonhex,
    EscapedHeaderDigit,
    EncodedHeaderDigit,
    ExtendedHexField,
    ExtendedEmpty,
    ErrorValid,
    ErrorMalformed,
    NonstopValid,
    NonstopMalformed,
    BareExtendedShort,
    BareExtendedNonhex,
    BareEscapedHeader,
    BareEncodedHeader,
    BareHexField,
    ChecksumMismatch,
    ChecksumSyntax,
    PartialFrame,
    NoResponse,
}

#[derive(Debug, PartialEq, Eq)]
enum F306WireEvent {
    Acknowledgement,
    Interrupt,
    Request(Vec<u8>),
}

#[derive(Clone, Copy, Debug)]
enum F306Resume {
    RunTo,
    Dyld,
}

#[derive(Clone, Copy, Debug)]
enum F306Fault {
    ContinueWrite,
    StopAcknowledgement,
}

#[derive(Default, Debug)]
struct F306RequestState {
    generation: usize,
    continue_request: bool,
    drained_stop: bool,
    injected: bool,
}

struct F306HookGuard;

thread_local! {
    static F306_TEARDOWN_RELEASE: std::cell::RefCell<Option<Arc<F306Release>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn f306_barrier(reading: &BarrierReading) {
    if matches!(reading, BarrierReading::Unconfirmed(_)) {
        F306_TEARDOWN_RELEASE.with(|slot| {
            if let Some(release) = slot.borrow().as_ref() {
                // The ordinary child has no real tracer relationship. Release
                // its exit gate at the observed fallback boundary; production
                // still owns collection and the initial failure stays recorded.
                release.child_exit();
                release.clock_released.store(true, Ordering::Release);
            }
        });
    }
}

struct F306BarrierGuard;

impl Drop for F306BarrierGuard {
    fn drop(&mut self) {
        F306_TEARDOWN_RELEASE.with(|slot| slot.borrow_mut().take());
    }
}

#[derive(Default)]
struct F306Release {
    child_gate: std::sync::Mutex<Option<std::process::ChildStdin>>,
    clock_released: AtomicBool,
    watchdog_fired: AtomicBool,
    failures: std::sync::Mutex<Vec<String>>,
    reply_sent: AtomicBool,
    force_partial_reply_order: AtomicBool,
    partial_ready: AtomicBool,
    interrupt_seen: AtomicBool,
    second_resume: AtomicBool,
}

struct F306Clock {
    real_start: std::time::Instant,
    forced: std::time::Instant,
    last: std::time::Instant,
    release_offset: Option<Duration>,
    release: Arc<F306Release>,
}

struct F306ClockGuard;

impl F306ClockGuard {
    fn install(release: Arc<F306Release>) -> (Self, std::rc::Rc<std::cell::RefCell<F306Clock>>) {
        let clock = std::rc::Rc::new(std::cell::RefCell::new(F306Clock::new(release)));
        let observed = clock.clone();
        crate::clock::NOW_CALLBACK.with(|slot| {
            assert!(slot.borrow().is_none(), "test clock already installed");
            *slot.borrow_mut() = Some(Box::new(move || observed.borrow_mut().now()));
        });
        (Self, clock)
    }
}

impl Drop for F306ClockGuard {
    fn drop(&mut self) {
        crate::clock::NOW_CALLBACK.with(|slot| slot.borrow_mut().take());
    }
}

fn f306_timeout_hook(
    clock: std::rc::Rc<std::cell::RefCell<F306Clock>>,
    release: Arc<F306Release>,
    reply: F306Reply,
) -> F306HookGuard {
    let mut continuing = false;
    let mut partial_received = false;
    let mut blocked = false;
    rsp::F306_HOOK.with(|slot| {
        assert!(slot.borrow().is_none(), "nested timeout hook");
        *slot.borrow_mut() = Some(Box::new(move |event| {
            match event {
                rsp::F306Event::Request(body) => {
                    continuing = body == "c";
                    partial_received = false;
                    blocked = false;
                }
                rsp::F306Event::Received(buffer) if continuing => {
                    partial_received =
                        matches!(reply, F306Reply::PartialFrame) && buffer.ends_with(b"$T05");
                }
                rsp::F306Event::ReadBlocked if continuing => blocked = true,
                rsp::F306Event::Ready {
                    event,
                    limit,
                    teardown,
                } if event == libc::POLLIN && !release.clock_released.load(Ordering::Acquire) => {
                    if !teardown && continuing && matches!(reply, F306Reply::NoResponse) {
                        let started = std::time::Instant::now();
                        while !release.reply_sent.load(Ordering::Acquire)
                            && !release.clock_released.load(Ordering::Acquire)
                        {
                            if started.elapsed() >= Duration::from_millis(250) {
                                release.fail("no-response peer barrier expired");
                                break;
                            }
                            std::thread::yield_now();
                        }
                    }
                    let request_quiet = !teardown
                        && continuing
                        && match reply {
                            F306Reply::PartialFrame => partial_received,
                            F306Reply::NoResponse => release.reply_sent.load(Ordering::Acquire),
                            _ => false,
                        };
                    // Release the peer only after this Ready has decided whether to block.
                    // An acknowledgement alone must not release the partial reply.
                    if !teardown && continuing && partial_received {
                        release.partial_ready.store(true, Ordering::Release);
                    }
                    if request_quiet && !blocked {
                        rsp::F306_BLOCKED_READ.with(|slot| slot.set(true));
                    }
                    let request_expiry = request_quiet && blocked;
                    let teardown_expiry = teardown
                        && matches!(reply, F306Reply::PartialFrame)
                        && release.interrupt_seen.load(Ordering::Acquire);
                    if request_expiry || teardown_expiry {
                        clock.borrow_mut().advance_to(limit);
                    }
                }
                _ => {}
            }
            Ok(())
        }));
    });
    F306HookGuard
}

impl F306Clock {
    fn new(release: Arc<F306Release>) -> Self {
        let start = std::time::Instant::now();
        Self {
            real_start: start,
            forced: start,
            last: start,
            release_offset: None,
            release,
        }
    }

    fn advance_to(&mut self, cutoff: std::time::Instant) {
        assert!(cutoff >= self.last, "scripted clock must never rewind");
        self.forced = cutoff;
    }

    fn now(&mut self) -> std::time::Instant {
        let value = if self.release.clock_released.load(Ordering::Acquire) {
            let real = self.real_start + self.real_start.elapsed();
            let offset = *self
                .release_offset
                .get_or_insert_with(|| self.last.saturating_duration_since(real));
            real + offset
        } else {
            self.forced
        };
        assert!(value >= self.last, "clock release must never rewind");
        self.last = value;
        value
    }
}

impl F306Release {
    fn child_exit(&self) {
        // EOF releases the ordinary child; the production barrier owns reaping.
        self.child_gate.lock().unwrap().take();
    }

    fn fail(&self, reason: impl Into<String>) {
        self.failures.lock().unwrap().push(reason.into());
        self.child_exit();
        self.clock_released.store(true, Ordering::Release);
    }
}

struct F306Watchdog {
    complete: Option<std::sync::mpsc::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
    release: Arc<F306Release>,
}

impl F306Watchdog {
    fn arm(release: Arc<F306Release>) -> Self {
        let (complete, wait) = std::sync::mpsc::channel();
        let observed = release.clone();
        let worker = std::thread::spawn(move || {
            if wait.recv_timeout(Duration::from_millis(250)).is_err() {
                observed.watchdog_fired.store(true, Ordering::Release);
                observed.fail("teardown watchdog reached its real-time bound");
            }
        });
        Self {
            complete: Some(complete),
            worker: Some(worker),
            release,
        }
    }

    // Call only after capturing the actual report and collection observation.
    fn finish(mut self) {
        if let Some(complete) = self.complete.take() {
            let _ = complete.send(());
        }
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
    }
}

impl Drop for F306Watchdog {
    fn drop(&mut self) {
        self.release.child_exit();
        self.release.clock_released.store(true, Ordering::Release);
        if let Some(complete) = self.complete.take() {
            let _ = complete.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn f306_child() -> (TestChild, Arc<F306Release>) {
    let mut child = std::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let release = Arc::new(F306Release {
        child_gate: std::sync::Mutex::new(child.stdin.take()),
        ..Default::default()
    });
    (
        TestChild {
            child,
            reaped: false,
        },
        release,
    )
}

#[derive(Default, Debug)]
struct F306PeerReading {
    wire: Vec<u8>,
    teardown_events: Vec<&'static str>,
    acknowledgements: usize,
    setup_acknowledgements: usize,
    setup_replies: usize,
    continue_acknowledgements: usize,
    continues: usize,
}

struct F306Observation {
    consumed_evidence: bool,
    first: Option<(Option<Result<()>>, bool)>,
    middle: Option<(Option<Result<()>>, bool)>,
    result: Option<Result<()>>,
    stopped: bool,
    report: TeardownReport,
    collected: bool,
    peer: F306PeerReading,
    release: Arc<F306Release>,
    fault_injected: bool,
}

fn f306_body_matrix(method: F306Resume) -> Vec<String> {
    f306_body_cases(method, false)
}

fn f306_body_cases(method: F306Resume, force_partial_reply_order: bool) -> Vec<String> {
    let mut failures = Vec::new();
    for acknowledgements in [false, true] {
        for &reply in F306Reply::BODY_CASES.iter().chain(
            [
                F306Reply::ChecksumMismatch,
                F306Reply::ChecksumSyntax,
                F306Reply::PartialFrame,
                F306Reply::NoResponse,
            ]
            .iter(),
        ) {
            if force_partial_reply_order && !matches!(reply, F306Reply::PartialFrame) {
                continue;
            }
            let observation = f306_observe_ordered(
                method,
                reply,
                acknowledgements,
                None,
                false,
                force_partial_reply_order,
            );
            eprintln!(
                "f306 method={method:?} reply={reply:?} ack={acknowledgements} \
                 stopped={} collected={} events={:?} report={:?}",
                observation.stopped,
                observation.collected,
                observation.peer.teardown_events,
                observation.report,
            );
            let mut check = |condition: bool, detail: &str| {
                if !condition {
                    failures.push(format!(
                        "{method:?}/{reply:?}/ack={acknowledgements}: {detail}"
                    ));
                }
            };
            let retained = reply.retained(acknowledgements);
            check(
                observation.consumed_evidence == reply.consumed_stop(acknowledgements),
                "independent continue-request evidence",
            );
            check(
                observation.peer.setup_acknowledgements
                    == if acknowledgements {
                        observation.peer.setup_replies
                    } else {
                        0
                    },
                "setup reply acknowledgement count",
            );
            let expected_ack =
                acknowledgements && !retained && !matches!(reply, F306Reply::NoResponse);
            check(
                observation.peer.continue_acknowledgements == usize::from(expected_ack),
                "continue reply acknowledgement count",
            );
            let expected_stop =
                reply.consumed_stop(acknowledgements) || reply.native_parser_stops();
            check(observation.stopped == expected_stop, "stopped state");
            let expected_events: &[&str] = if retained {
                if matches!(reply, F306Reply::PartialFrame) {
                    &["interrupt"]
                } else {
                    &[]
                }
            } else if expected_stop {
                &["kill"]
            } else {
                &["interrupt", "kill"]
            };
            check(
                observation.peer.teardown_events == expected_events,
                "teardown protocol order",
            );
            check(observation.collected, "production child collection");
            if !retained {
                check(
                    !observation.report.unconfirmed && !observation.report.timed_out,
                    "ordered teardown guards",
                );
                check(
                    matches!(
                        observation.report.steps.iter().find_map(|step| match step {
                            TeardownStep::Barrier(reading) => Some(reading),
                            _ => None,
                        }),
                        Some(BarrierReading::Confirmed(_))
                    ),
                    "initial barrier confirmation",
                );
                check(
                    observation.report.steps.contains(&TeardownStep::KillSent),
                    "kill recorded",
                );
            } else {
                let initial = observation.report.steps.iter().find_map(|step| match step {
                    TeardownStep::Barrier(reading) => Some(reading),
                    _ => None,
                });
                let reason = match initial {
                    Some(BarrierReading::Unconfirmed(reason)) => Some(reason.as_str()),
                    _ => None,
                };
                check(
                    reason.is_some(),
                    "initial retained-frame barrier must be unconfirmed",
                );
                check(
                    !observation.report.steps.contains(&TeardownStep::KillSent),
                    "no protocol kill after retained-frame error",
                );
                if matches!(reply, F306Reply::PartialFrame) {
                    check(
                        reason.is_some_and(|s| s.contains("interrupt stop phase expired")),
                        "partial-frame cutoff classification",
                    );
                    check(
                        observation
                            .report
                            .steps
                            .contains(&TeardownStep::InterruptSent),
                        "partial-frame interrupt recorded",
                    );
                } else {
                    check(
                        reason.is_some_and(|s| s.starts_with("RSP closed before interrupt")),
                        "retained checksum closure classification",
                    );
                    check(
                        !observation
                            .report
                            .steps
                            .contains(&TeardownStep::InterruptSent),
                        "checksum error precedes interrupt",
                    );
                    let (_, context) = reply.request_error(acknowledgements).unwrap();
                    check(
                        observation.report.steps.iter().any(|step| {
                            matches!(
                                step, TeardownStep::ConnectionClosed(why) if why.contains(&context)
                            )
                        }),
                        "retained checksum error identity",
                    );
                }
            }
            check(
                !observation.release.watchdog_fired.load(Ordering::Acquire),
                "watchdog fired",
            );
            for failure in observation.release.failures.lock().unwrap().iter() {
                check(false, failure);
            }
            if let Some((operation, context)) = reply
                .request_error(acknowledgements)
                .or_else(|| reply.decode_error())
            {
                match &observation.result {
                    Some(Err(error)) => {
                        check(error.kind == umbra_core::ErrorKind::Io, "error kind");
                        check(error.operation == operation, "error operation");
                        check(error.context == context, "error context");
                        check(error.errno.is_none(), "error errno");
                    }
                    _ => check(false, "missing original decode error"),
                }
            } else {
                let (operation, context) = if matches!(
                    reply,
                    F306Reply::BareExtendedShort | F306Reply::BareExtendedNonhex
                ) {
                    (
                        match method {
                            F306Resume::RunTo => "run_to",
                            F306Resume::Dyld => "run_to_dyld_notification",
                        },
                        match reply {
                            F306Reply::BareExtendedShort => "invalid stop reply header: T0",
                            F306Reply::BareExtendedNonhex => "invalid stop reply header: Tgg",
                            _ => unreachable!(),
                        }
                        .to_owned(),
                    )
                } else if reply.native_parser_stops() {
                    (
                        match method {
                            F306Resume::RunTo => "run_to",
                            F306Resume::Dyld => "dyld",
                        },
                        "no thread".to_owned(),
                    )
                } else {
                    (
                        match method {
                            F306Resume::RunTo => "run_to",
                            F306Resume::Dyld => "dyld startup",
                        },
                        String::from_utf8(reply.body().to_vec()).unwrap(),
                    )
                };
                match &observation.result {
                    Some(Err(error)) => {
                        check(error.kind == umbra_core::ErrorKind::Io, "method error kind");
                        check(error.operation == operation, "method error operation");
                        check(error.context == context, "method error context");
                        check(error.errno.is_none(), "method error errno");
                    }
                    _ => check(false, "original method rejection"),
                }
            }
        }
    }
    failures
}

#[test]
fn f306_run_to_partial_reply_before_peer_store() {
    let failures = f306_body_cases(F306Resume::RunTo, true);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn f306_run_to_invalid_stop() {
    f306_matrix(F306Resume::RunTo);
}

#[test]
fn f306_dyld_invalid_stop() {
    f306_matrix(F306Resume::Dyld);
}

#[test]
fn f306_run_to_stale_stop() {
    f306_stale_stop(F306Resume::RunTo);
}

#[test]
fn f306_dyld_stale_stop() {
    f306_stale_stop(F306Resume::Dyld);
}

fn f306_stale_stop(method: F306Resume) {
    let mut failures = Vec::new();
    for ack in [false, true] {
        let observed = f306_observe_sequence(
            method,
            F306Reply::ExtendedTrailingEscape,
            ack,
            Some(F306Fault::ContinueWrite),
            true,
        );
        eprintln!("f306 stale method={method:?} ack={ack} stopped={} collected={} events={:?} report={:?}",
            observed.stopped, observed.collected, observed.peer.teardown_events, observed.report);
        let first_ok = matches!(&observed.first, Some((Some(Err(error)), true))
            if error.operation == "rsp" && error.context == "bad escape" && error.errno.is_none());
        let second_ok = matches!(&observed.result, Some(Err(error))
            if error.operation == "rsp write" && error.context == "k2 injected continue write" && error.errno == Some(umbra_core::Errno(libc::EIO)));
        if !first_ok
            || !second_ok
            || observed.stopped
            || !observed.fault_injected
            || !observed.collected
            || observed.report.unconfirmed
            || observed.report.timed_out
            || observed.peer.teardown_events != ["interrupt", "kill"]
            || observed.release.watchdog_fired.load(Ordering::Acquire)
            || !observed.release.failures.lock().unwrap().is_empty()
        {
            failures.push(format!(
                "{method:?}/ack={ack}: stale stop sequence mismatch first={:?} second={:?}",
                observed.first, observed.result
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn f306_matrix(method: F306Resume) {
    let mut failures = f306_body_matrix(method);
    for (fault, ack, expected_stopped, context) in [
        (
            F306Fault::ContinueWrite,
            false,
            false,
            "k2 injected continue write",
        ),
        (
            F306Fault::ContinueWrite,
            true,
            false,
            "k2 injected continue write",
        ),
        (
            F306Fault::StopAcknowledgement,
            true,
            true,
            "k2 injected stop ack write",
        ),
    ] {
        let observed = f306_observe_fault(method, F306Reply::ExtendedEmpty, ack, Some(fault));
        eprintln!(
            "f306 method={method:?} fault={fault:?} ack={ack} stopped={} \
             collected={} events={:?} report={:?}",
            observed.stopped, observed.collected, observed.peer.teardown_events, observed.report
        );
        let expected_events: &[&str] = if expected_stopped {
            &["kill"]
        } else {
            &["interrupt", "kill"]
        };
        let original_error = matches!(
            &observed.result,
            Some(Err(error)) if error.kind == umbra_core::ErrorKind::Io
                && error.operation == "rsp write"
                && error.context == context
                && error.errno == Some(umbra_core::Errno(libc::EIO))
        );
        let initial_confirmed = matches!(
            observed.report.steps.iter().find_map(|step| match step {
                TeardownStep::Barrier(reading) => Some(reading),
                _ => None,
            }),
            Some(BarrierReading::Confirmed(_))
        );
        if !observed.fault_injected
            || !original_error
            || observed.stopped != expected_stopped
            || observed.peer.teardown_events != expected_events
            || !observed.collected
            || !initial_confirmed
            || observed.report.unconfirmed
            || observed.report.timed_out
            || observed.release.watchdog_fired.load(Ordering::Acquire)
            || !observed.release.failures.lock().unwrap().is_empty()
        {
            failures.push(format!(
                "{method:?}/{fault:?}/ack={ack}: fault observation mismatch"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn f306_observe(method: F306Resume, reply: F306Reply, acknowledgements: bool) -> F306Observation {
    f306_observe_fault(method, reply, acknowledgements, None)
}

fn f306_observe_fault(
    method: F306Resume,
    reply: F306Reply,
    acknowledgements: bool,
    fault: Option<F306Fault>,
) -> F306Observation {
    f306_observe_sequence(method, reply, acknowledgements, fault, false)
}

fn f306_observe_sequence(
    method: F306Resume,
    reply: F306Reply,
    acknowledgements: bool,
    fault: Option<F306Fault>,
    second: bool,
) -> F306Observation {
    f306_observe_ordered(method, reply, acknowledgements, fault, second, false)
}

fn f306_observe_ordered(
    method: F306Resume,
    reply: F306Reply,
    acknowledgements: bool,
    fault: Option<F306Fault>,
    second: bool,
    force_partial_reply_order: bool,
) -> F306Observation {
    let instruction = [0u8; 4];
    let address = instruction.as_ptr() as u64;
    let image_info = method.image_info(address);
    let (mut child, release) = f306_child();
    release
        .force_partial_reply_order
        .store(force_partial_reply_order, Ordering::Release);
    F306_TEARDOWN_RELEASE.with(|slot| {
        assert!(slot.borrow().is_none(), "nested teardown observation");
        *slot.borrow_mut() = Some(release.clone());
    });
    let _barrier_guard = F306BarrierGuard;
    let (mut rsp, peer) = Rsp::retirement_test_pair();
    rsp.f306_acknowledgements(acknowledgements);
    let mut session = session(child.child.id() as i32, rsp);
    session.stopped = true;
    if matches!(reply, F306Reply::HeaderControl) {
        session.live.as_mut().unwrap().registers = crate::ownership::Owned::new(
            (0..34).map(|index| (index * 8, 8)).collect(),
            session.id.0.native_id,
            "registers",
        );
    }
    let done = Arc::new(AtomicBool::new(false));
    let peer_done = done.clone();
    let peer_release = release.clone();
    let worker = std::thread::spawn(move || {
        f306_peer(
            peer,
            image_info,
            address,
            reply,
            acknowledgements,
            peer_release,
            peer_done,
        )
    });
    let third = matches!(reply, F306Reply::HeaderSequence);
    let selected_generation = (match method {
        F306Resume::RunTo => 2,
        F306Resume::Dyld => 3,
    }) * if third {
        3
    } else if second {
        2
    } else {
        1
    } + if third { 2 } else { usize::from(second) };
    let (_clock, clock_state) = F306ClockGuard::install(release.clone());
    let timeout_hook = matches!(reply, F306Reply::PartialFrame | F306Reply::NoResponse)
        .then(|| f306_timeout_hook(clock_state, release.clone(), reply));
    let request_fault = fault.map(|fault| f306_request_fault(selected_generation, fault));
    rsp::F306_CONTINUE_EVIDENCE.with(|slot| slot.set(Some((false, false))));
    let first = (second || third).then(|| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            method.invoke(&mut session, address)
        }))
        .ok();
        let stopped = session.stopped;
        session
            .remove_breakpoint(address)
            .expect("remove first invocation breakpoint");
        release.second_resume.store(true, Ordering::Release);
        (result, stopped)
    });
    let middle = third.then(|| {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            method.invoke(&mut session, address)
        }))
        .ok();
        let stopped = session.stopped;
        session
            .remove_breakpoint(address)
            .expect("remove middle invocation breakpoint");
        (result, stopped)
    });
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        method.invoke(&mut session, address)
    }))
    .ok();
    let consumed_evidence = rsp::F306_CONTINUE_EVIDENCE.with(|slot| slot.take().unwrap().1);
    let fault_injected = request_fault
        .as_ref()
        .is_some_and(|(_, state)| state.borrow().injected);
    drop(request_fault);
    let stopped = session.stopped;
    F306_TEARDOWN_RELEASE.with(|slot| *slot.borrow_mut() = Some(release.clone()));
    let _barrier = F306BarrierGuard;
    let watchdog = F306Watchdog::arm(release.clone());
    let report = session.ordered_teardown();
    let collected = session.reaped;
    drop(timeout_hook);
    child.reaped = collected;
    watchdog.finish();
    done.store(true, Ordering::Release);
    let peer = worker.join().unwrap();
    F306Observation {
        consumed_evidence,
        first,
        middle,
        result,
        stopped,
        report,
        collected,
        peer,
        release,
        fault_injected,
    }
}

fn f306_peer(
    mut peer: std::net::TcpStream,
    image_info: Option<u64>,
    address: u64,
    reply: F306Reply,
    acknowledgements: bool,
    release: Arc<F306Release>,
    done: Arc<AtomicBool>,
) -> F306PeerReading {
    let mut reading = F306PeerReading::default();
    if let Err(error) = peer.set_read_timeout(Some(Duration::from_millis(10))) {
        release.fail(format!("peer timeout setup: {error}"));
        return reading;
    }
    if let Err(error) = peer.set_write_timeout(Some(Duration::from_millis(250))) {
        release.fail(format!("peer write timeout setup: {error}"));
        return reading;
    }
    let started = std::time::Instant::now();
    while !done.load(Ordering::Acquire) {
        // Independent backstop for setup as well as a broken caller. Successful
        // scripts finish by protocol and report capture, never by this bound.
        if started.elapsed() >= Duration::from_secs(5) {
            release.fail("peer lifetime backstop");
            break;
        }
        let before = reading.wire.len();
        let event = match f306_wire_event(&mut peer, &mut reading.wire) {
            Ok(event) => event,
            Err(error)
                if before == reading.wire.len()
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
            {
                continue;
            }
            Err(error) => {
                release.fail(format!("peer event read: {error}"));
                break;
            }
        };
        let response = match event {
            F306WireEvent::Acknowledgement => {
                reading.acknowledgements += 1;
                if reading.continues == 0 {
                    reading.setup_acknowledgements += 1;
                } else if reading.teardown_events.is_empty() {
                    reading.continue_acknowledgements += 1;
                }
                None
            }
            F306WireEvent::Interrupt => {
                reading.teardown_events.push("interrupt");
                release.interrupt_seen.store(true, Ordering::Release);
                if reading.continues > 0
                    && !release.second_resume.load(Ordering::Acquire)
                    && (reply.consumed_stop(acknowledgements) || reply.native_parser_stops())
                {
                    release.fail("redundant interrupt after consumed stop");
                }
                if reply.retained(acknowledgements) {
                    None
                } else {
                    Some(f306_frame(b"T02thread:1;"))
                }
            }
            F306WireEvent::Request(body) if body == b"qShlibInfoAddr" => match image_info {
                Some(address) => Some(f306_frame(format!("{address:x}").as_bytes())),
                None => {
                    release.fail("unexpected dyld setup");
                    None
                }
            },
            F306WireEvent::Request(body)
                if body.starts_with(b"Z0,") || body.starts_with(b"z0,") =>
            {
                Some(f306_frame(b"OK"))
            }
            F306WireEvent::Request(body) if body == b"c" => {
                reading.continues += 1;
                Some(if matches!(reply, F306Reply::HeaderSequence) {
                    if reading.continues == 1 {
                        F306Reply::ExtendedTrailingEscape.frame()
                    } else {
                        f306_frame(b"T0g")
                    }
                } else {
                    reply.frame()
                })
            }
            F306WireEvent::Request(body)
                if body.starts_with(b"g;thread:")
                    && matches!(reply, F306Reply::HeaderControl | F306Reply::HeaderCase(_)) =>
            {
                let mut registers = [0u8; 272];
                registers[PC * 8..PC * 8 + 8].copy_from_slice(&address.to_le_bytes());
                let encoded: String = registers.iter().map(|byte| format!("{byte:02x}")).collect();
                Some(f306_frame(encoded.as_bytes()))
            }
            F306WireEvent::Request(body) if body == b"k" => {
                reading.teardown_events.push("kill");
                release.child_exit();
                Some(f306_frame(b"W00"))
            }
            F306WireEvent::Request(_) => {
                release.fail("unexpected peer request");
                None
            }
        };
        if let Some(response) = response {
            if reading.continues == 0 {
                reading.setup_replies += 1;
            }
            if let Err(error) = peer.write_all(&response) {
                release.fail(format!("peer response write: {error}"));
                break;
            }
            if reading.continues > 0 {
                if matches!(reply, F306Reply::PartialFrame)
                    && release.force_partial_reply_order.load(Ordering::Acquire)
                {
                    while !release.partial_ready.load(Ordering::Acquire)
                        && !done.load(Ordering::Acquire)
                        && !release.clock_released.load(Ordering::Acquire)
                    {
                        if started.elapsed() >= Duration::from_secs(5) {
                            release.fail("peer lifetime backstop");
                            break;
                        }
                        std::thread::yield_now();
                    }
                }
                release.reply_sent.store(true, Ordering::Release);
            }
        }
    }
    // Keep the socket until report capture even after a peer failure. The
    // watchdog releases the child/clock independently; EOF is not confirmation.
    while !done.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(5) {
        std::thread::park_timeout(Duration::from_millis(1));
    }
    reading
}

fn f306_frame(body: &[u8]) -> Vec<u8> {
    let checksum = body.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    let mut frame = vec![b'$'];
    frame.extend_from_slice(body);
    frame.extend_from_slice(format!("#{checksum:02x}").as_bytes());
    frame
}

impl Drop for F306HookGuard {
    fn drop(&mut self) {
        rsp::F306_BLOCKED_READ.with(|slot| slot.set(false));
        rsp::F306_HOOK.with(|hook| {
            hook.borrow_mut().take();
        });
    }
}

fn f306_request_fault(
    selected_generation: usize,
    fault: F306Fault,
) -> (
    F306HookGuard,
    std::rc::Rc<std::cell::RefCell<F306RequestState>>,
) {
    let state = std::rc::Rc::new(std::cell::RefCell::new(F306RequestState::default()));
    let observed = state.clone();
    rsp::F306_HOOK.with(|hook| {
        assert!(hook.borrow().is_none(), "nested request fault hook");
        *hook.borrow_mut() = Some(Box::new(move |event| {
            let mut state = observed.borrow_mut();
            match event {
                rsp::F306Event::Ready { .. }
                | rsp::F306Event::Received(_)
                | rsp::F306Event::ReadBlocked => {}
                rsp::F306Event::Request(body) => {
                    state.generation += 1;
                    state.continue_request = body == "c";
                    state.drained_stop = false;
                }
                rsp::F306Event::Drained(body) => {
                    // This event follows checksum validation and frame drain.
                    // Validate the raw header independently of body decoding.
                    state.drained_stop = body.len() >= 3
                        && body[1..3].iter().all(u8::is_ascii_hexdigit)
                        && (body[0] == b'T' || (body[0] == b'S' && body.len() == 3));
                }
                rsp::F306Event::Write(bytes, offset) => {
                    if state.generation != selected_generation
                        || !state.continue_request
                        || state.injected
                        || offset != 0
                    {
                        return Ok(());
                    }
                    let context = match fault {
                        F306Fault::ContinueWrite if bytes.starts_with(b"$c#") => {
                            "k2 injected continue write"
                        }
                        F306Fault::StopAcknowledgement if bytes == b"+" && state.drained_stop => {
                            "k2 injected stop ack write"
                        }
                        _ => return Ok(()),
                    };
                    state.injected = true;
                    let mut failure = error("rsp write", context);
                    failure.errno = Some(umbra_core::Errno(libc::EIO));
                    return Err(failure);
                }
            }
            Ok(())
        }));
    });
    (F306HookGuard, state)
}

impl F306Resume {
    fn invoke(self, session: &mut Session, address: u64) -> Result<()> {
        match self {
            Self::RunTo => session.run_to(address),
            Self::Dyld => session.run_to_dyld_notification(),
        }
    }

    // Supply an address whose notifier resolves to the test's real readable
    // instruction. The method still performs its actual dyld symbol setup.
    fn image_info(self, instruction: u64) -> Option<u64> {
        match self {
            Self::RunTo => None,
            Self::Dyld => {
                let output = std::process::Command::new("/usr/bin/xcrun")
                    .args(["nm", "-arch", "arm64e", "-g", "/usr/lib/dyld"])
                    .output()
                    .unwrap();
                assert!(output.status.success(), "dyld symbol control failed");
                let text = String::from_utf8(output.stdout).unwrap();
                let symbol = |name: &str| {
                    text.lines()
                        .find_map(|line| {
                            let fields: Vec<_> = line.split_whitespace().collect();
                            (fields.len() == 3 && fields[2] == name)
                                .then(|| u64::from_str_radix(fields[0], 16).unwrap())
                        })
                        .unwrap_or_else(|| panic!("missing dyld symbol {name}"))
                };
                Some(
                    instruction
                        .checked_sub(symbol("_lldb_image_notifier"))
                        .unwrap()
                        .checked_add(symbol("_dyld_all_image_infos"))
                        .unwrap(),
                )
            }
        }
    }
}

// Decode one peer event while retaining the exact wire for the final oracle.
// Read timeouts are configured by the caller's bounded peer lifetime.
fn f306_wire_event(
    peer: &mut std::net::TcpStream,
    wire: &mut Vec<u8>,
) -> std::io::Result<F306WireEvent> {
    let mut byte = [0u8; 1];
    peer.read_exact(&mut byte)?;
    wire.push(byte[0]);
    match byte[0] {
        b'+' => Ok(F306WireEvent::Acknowledgement),
        3 => Ok(F306WireEvent::Interrupt),
        b'$' => {
            let mut body = Vec::new();
            loop {
                peer.read_exact(&mut byte)?;
                wire.push(byte[0]);
                if byte[0] == b'#' {
                    break;
                }
                body.push(byte[0]);
                if body.len() > 4096 {
                    return Err(std::io::Error::other("unexpected oversized peer request"));
                }
            }
            let mut checksum = [0u8; 2];
            peer.read_exact(&mut checksum)?;
            wire.extend_from_slice(&checksum);
            let expected = body.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
            if format!("{expected:02x}").as_bytes() != checksum {
                return Err(std::io::Error::other("peer request checksum mismatch"));
            }
            Ok(F306WireEvent::Request(body))
        }
        _ => Err(std::io::Error::other("unexpected peer event")),
    }
}

impl F306Reply {
    fn retained(self, acknowledgements: bool) -> bool {
        matches!(self, Self::ChecksumSyntax | Self::PartialFrame)
            || (acknowledgements && matches!(self, Self::ChecksumMismatch))
    }

    fn request_error(self, acknowledgements: bool) -> Option<(&'static str, String)> {
        match self {
            Self::ChecksumMismatch if acknowledgements => {
                Some(("rsp", "checksum mismatch".to_owned()))
            }
            Self::ChecksumMismatch => Some(("rsp", "bad escape".to_owned())),
            Self::ChecksumSyntax => {
                Some(("rsp number", "invalid digit found in string".to_owned()))
            }
            Self::PartialFrame | Self::NoResponse => Some(("rsp request", "timeout: c".to_owned())),
            _ => self.decode_error(),
        }
    }

    fn consumed_stop(self, acknowledgements: bool) -> bool {
        self.stop_evidence() || (!acknowledgements && matches!(self, Self::ChecksumMismatch))
    }

    const BODY_CASES: &[Self] = &[
        Self::ExtendedTrailingEscape,
        Self::ExtendedMissingCount,
        Self::ExtendedInvalidCount,
        Self::ExtendedNonUtf8,
        Self::ShortValid,
        Self::ShortTrailingEscape,
        Self::ShortExtraDigit,
        Self::ExtendedShortEscaped,
        Self::ExtendedNonhexEscaped,
        Self::ShortShort,
        Self::ShortNonhex,
        Self::EscapedHeaderDigit,
        Self::EncodedHeaderDigit,
        Self::ExtendedHexField,
        Self::ExtendedEmpty,
        Self::ErrorValid,
        Self::ErrorMalformed,
        Self::NonstopValid,
        Self::NonstopMalformed,
        Self::BareExtendedShort,
        Self::BareExtendedNonhex,
        Self::BareEscapedHeader,
        Self::BareEncodedHeader,
        Self::BareHexField,
    ];

    // A decoded reply sets stopped only for T followed by two hex digits,
    // or exactly S followed by two hex digits.
    fn native_parser_stops(self) -> bool {
        matches!(
            self,
            Self::ExtendedEmpty
                | Self::BareEscapedHeader
                | Self::BareEncodedHeader
                | Self::BareHexField
        )
    }

    fn decode_error(self) -> Option<(&'static str, String)> {
        let context = match self {
            Self::ExtendedTrailingEscape
            | Self::ShortTrailingEscape
            | Self::ExtendedShortEscaped
            | Self::ExtendedNonhexEscaped
            | Self::EscapedHeaderDigit
            | Self::EncodedHeaderDigit
            | Self::ExtendedHexField
            | Self::ErrorMalformed
            | Self::NonstopMalformed => "bad escape",
            Self::ExtendedMissingCount => "bad RLE",
            Self::ExtendedInvalidCount => "bad RLE count",
            Self::ExtendedNonUtf8 => {
                return Some((
                    "rsp packet",
                    String::from_utf8(self.body().to_vec())
                        .unwrap_err()
                        .to_string(),
                ));
            }
            _ => return None,
        };
        Some(("rsp", context.to_owned()))
    }

    fn body(self) -> &'static [u8] {
        match self {
            Self::HeaderSequence => b"T0g",
            Self::HeaderCase(body) => body,
            Self::HeaderControl => b"T05thread:1;",
            Self::ExtendedTrailingEscape => b"T05}",
            Self::ExtendedMissingCount => b"T05*",
            Self::ExtendedInvalidCount => b"T05*\x1c",
            Self::ExtendedNonUtf8 => b"T05\xff",
            Self::ShortValid => b"S05",
            Self::ShortTrailingEscape => b"S05}",
            Self::ShortExtraDigit => b"S050",
            Self::ExtendedShortEscaped => b"T0}",
            Self::ExtendedNonhexEscaped => b"Tgg}",
            Self::ShortShort => b"S0",
            Self::ShortNonhex => b"Sgg",
            Self::EscapedHeaderDigit => b"T}\x105}",
            Self::EncodedHeaderDigit => b"T0*\x1e}",
            Self::ExtendedHexField => b"T05a}",
            Self::ExtendedEmpty => b"T05",
            Self::ErrorValid => b"E01",
            Self::ErrorMalformed => b"E01}",
            Self::NonstopValid => b"OK",
            Self::NonstopMalformed => b"OK}",
            Self::BareExtendedShort => b"T0",
            Self::BareExtendedNonhex => b"Tgg",
            Self::BareEscapedHeader => b"T}\x105",
            Self::BareEncodedHeader => b"T0*\x1e",
            Self::BareHexField => b"T05a",
            Self::ChecksumMismatch | Self::ChecksumSyntax => Self::ExtendedTrailingEscape.body(),
            Self::PartialFrame => b"T05",
            Self::NoResponse => b"",
        }
    }

    fn stop_evidence(self) -> bool {
        matches!(
            self,
            Self::ExtendedTrailingEscape
                | Self::ExtendedMissingCount
                | Self::ExtendedInvalidCount
                | Self::ExtendedNonUtf8
                | Self::ShortValid
                | Self::ExtendedHexField
                | Self::ExtendedEmpty
                | Self::BareHexField
        )
    }

    fn frame(self) -> Vec<u8> {
        match self {
            Self::NoResponse => return Vec::new(),
            Self::PartialFrame => return b"$T05".to_vec(),
            Self::ChecksumMismatch => {
                let mut frame = f306_frame(self.body());
                let length = frame.len();
                // Deliberately incorrect but syntactically valid checksum.
                frame[length - 2..].copy_from_slice(b"00");
                return frame;
            }
            Self::ChecksumSyntax => {
                let mut frame = f306_frame(self.body());
                let length = frame.len();
                frame[length - 2..].copy_from_slice(b"gg");
                return frame;
            }
            _ => {}
        }
        let body = self.body();
        let checksum = body.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
        let mut frame = Vec::with_capacity(body.len() + 4);
        frame.push(b'$');
        frame.extend_from_slice(body);
        frame.extend_from_slice(format!("#{checksum:02x}").as_bytes());
        frame
    }
}

// These cases use the real resume methods and the existing bounded peer.
fn f328_headers(method: F306Resume) {
    for operation in ["run_to", "run_to_dyld_notification"] {
        for (reply, signal) in [("Taf", 0xaf), ("TAF", 0xaf), ("T05", 5), ("S05", 5)] {
            assert_eq!(super::stop_reply_signal(operation, reply).unwrap(), signal);
        }
        for reply in [
            "",
            "T",
            "T0",
            "Tgg",
            "S05extra",
            "éT0",
            "Té",
            &"é".repeat(100),
        ] {
            let error = super::stop_reply_signal(operation, reply).unwrap_err();
            assert_eq!(error.kind, umbra_core::ErrorKind::Io);
            assert_eq!(error.operation, operation);
            assert!(error.errno.is_none());
            assert!(error.context.starts_with("invalid stop reply header: "));
            assert!(error.context.len() <= "invalid stop reply header: ".len() + 128);
        }
    }
    let mut failures = Vec::new();
    for (class, body, stopped) in [
        ("empty signal", &b"T"[..], false),
        ("short signal", &b"T0"[..], false),
        ("partial nonhex signal", &b"T0g"[..], false),
        ("nonhex signal with fields", &b"Tzzthread:1;"[..], false),
        ("nonhex signal", &b"Tgg"[..], false),
        ("missing fields", &b"T05"[..], true),
        ("invalid thread field", &b"T05thread:zz;"[..], true),
    ] {
        for ack in [false, true] {
            let observed = f306_observe(method, F306Reply::HeaderCase(body), ack);
            let operation = match method {
                F306Resume::RunTo => "run_to",
                F306Resume::Dyld => "run_to_dyld_notification",
            };
            let error_ok = matches!(&observed.result, Some(Err(error))
                if error.kind == umbra_core::ErrorKind::Io
                    && (stopped || (error.operation == operation
                    && error.errno.is_none()
                    && error.context.contains("invalid stop reply header")
                    && error.context.len() <= 200)));
            let expected_events: &[&str] = if stopped {
                &["kill"]
            } else {
                &["interrupt", "kill"]
            };
            let ok = error_ok
                && observed.stopped == stopped
                && observed.collected
                && !observed.report.unconfirmed
                && !observed.report.timed_out
                && observed.peer.teardown_events == expected_events
                && !observed.release.watchdog_fired.load(Ordering::Acquire)
                && observed.release.failures.lock().unwrap().is_empty();
            eprintln!("f328 {method:?} class={class} ack={ack} error_ok={error_ok} stopped={} collected={} events={:?}",
                observed.stopped, observed.collected, observed.peer.teardown_events);
            if !ok {
                failures.push(format!("{method:?} {class} ack={ack}"));
            }
        }
    }
    for ack in [false, true] {
        let observed = f306_observe(method, F306Reply::HeaderControl, ack);
        let ok = matches!(observed.result, Some(Ok(())))
            && observed.stopped
            && observed.collected
            && !observed.report.unconfirmed
            && !observed.report.timed_out
            && observed.peer.teardown_events == ["kill"]
            && !observed.release.watchdog_fired.load(Ordering::Acquire)
            && observed.release.failures.lock().unwrap().is_empty();
        eprintln!("f328 {method:?} valid control ack={ack} ok={ok}");
        if !ok {
            failures.push(format!("{method:?} valid control ack={ack}"));
        }
    }
    assert!(
        failures.is_empty(),
        "header regressions: {}",
        failures.join(", ")
    );
}

#[test]
fn f328_run_to_invalid_headers() {
    f328_headers(F306Resume::RunTo);
}

#[test]
fn f328_dyld_invalid_headers() {
    f328_headers(F306Resume::Dyld);
}

fn f328_stale_stop(method: F306Resume) {
    for ack in [false, true] {
        let observed = f306_observe_sequence(
            method,
            F306Reply::HeaderSequence,
            ack,
            Some(F306Fault::ContinueWrite),
            false,
        );
        assert!(matches!(&observed.first, Some((Some(Err(error)), true))
            if error.operation == "rsp" && error.context == "bad escape"));
        assert!(matches!(&observed.middle, Some((Some(Err(error)), false))
            if error.kind == umbra_core::ErrorKind::Io
                && error.context.contains("invalid stop reply header")));
        assert!(matches!(&observed.result, Some(Err(error))
            if error.operation == "rsp write"
                && error.errno == Some(umbra_core::Errno(libc::EIO))));
        assert!(observed.fault_injected);
        assert!(!observed.stopped);
        assert!(observed.collected);
        assert!(!observed.report.unconfirmed);
        assert!(!observed.report.timed_out);
        assert_eq!(observed.peer.teardown_events, ["interrupt", "kill"]);
        assert!(!observed.release.watchdog_fired.load(Ordering::Acquire));
        assert!(observed.release.failures.lock().unwrap().is_empty());
    }
}

#[test]
fn f328_run_to_no_stale_stop() {
    f328_stale_stop(F306Resume::RunTo);
}

#[test]
fn f328_dyld_no_stale_stop() {
    f328_stale_stop(F306Resume::Dyld);
}

#[cfg(feature = "test-park-order")]
fn interrupt_handoff(queued: bool, late: bool, spent: bool) -> bool {
    // Use ordinary children only. A failed barrier must still leave both
    // children in the test's custody for collection.
    let mut child = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    let pid = child.child.id() as i32;
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    peer.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let mut session = session(pid, rsp);
    session.stopped = queued;
    session.rsp.interrupt().unwrap();
    let mut byte = [0];
    peer.read_exact(&mut byte).unwrap();
    eprintln!("fork: interrupt={byte:?} queued={queued} late={late} spent={spent}");
    assert_eq!(byte, [3]);
    let trap = "T05thread:1;";
    packet(&mut peer, trap);
    if queued {
        let stop = session.rsp.poll(Duration::from_millis(25)).unwrap();
        eprintln!("fork: queued {stop:?}");
        assert_eq!(stop.as_deref(), Some(trap));
    } else {
        session.rsp.buffer_test_packets(1);
    }
    if spent {
        packet(&mut peer, trap);
        packet(&mut peer, "");
        let request = "g;thread:1;";
        let answer = session.rsp.request(request).unwrap();
        let mut bytes = vec![0; request.len() + 4];
        peer.read_exact(&mut bytes).unwrap();
        eprintln!("fork: register request {bytes:?} after repeat {answer:?}");
        assert!(bytes.starts_with(b"$g;thread:1;#") && answer.is_empty());
    }
    let worker = std::thread::spawn(move || {
        let mut bytes = [0; 5];
        peer.read_exact(&mut bytes).unwrap();
        if late {
            packet(&mut peer, "T11thread:1;");
        }
        // SAFETY: this test owns the ordinary child and it is still alive.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        packet(&mut peer, "X09");
        bytes
    });
    let report = session.ordered_teardown();
    child.reaped = session.reaped;
    let bytes = worker.join().unwrap();
    eprintln!("fork: handoff report={report:?} wire={bytes:?}");
    assert_eq!(&bytes, b"$k#6b");
    assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
    assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
    if spent {
        return report.unconfirmed && report.steps.iter().any(|step| matches!(step,
            TeardownStep::Barrier(BarrierReading::Unconfirmed(why)) if why == "unsolicited or duplicate stop during kill"));
    }
    !report.timed_out
        && !report.unconfirmed
        && report
            .steps
            .iter()
            .any(|step| matches!(step, TeardownStep::Barrier(BarrierReading::Confirmed(_))))
}

#[cfg(feature = "test-park-order")]
#[test]
fn inherited_interrupt_before_k() {
    for stopped in [true, false] {
        let (mut child, mut backend, mut peer) = interrupted_wait();
        let mut s = backend.sessions.pop().unwrap();
        let pid = child.child.id() as i32;
        let trap = "T05thread:1;";
        packet(&mut peer, trap);
        if stopped {
            assert_eq!(
                s.rsp.poll(Duration::from_secs(1)).unwrap().as_deref(),
                Some(trap)
            );
            s.stopped = true;
        }
        let answer = "T11thread:1;";
        packet(&mut peer, answer);
        s.rsp.buffer_test_packets(if stopped { 1 } else { 2 });
        assert!(s.rsp.interrupt_outstanding());
        let worker = std::thread::spawn(move || {
            let mut wire = [0; 5];
            let read = peer.read_exact(&mut wire);
            if read.is_ok() {
                // SAFETY: this test owns the live ordinary child.
                assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
                packet(&mut peer, "X09");
            }
            wire
        });
        let report = s.ordered_teardown();
        child.reaped = s.reaped;
        let wire = worker.join().unwrap();
        eprintln!("fork: stopped={stopped} report={report:?} wire={wire:?}");
        let steps = &report.steps;
        assert!(steps.contains(&TeardownStep::TracerReaped(true)));
        assert!(steps.contains(&TeardownStep::TraceeReaped(true)));
        assert_eq!(&wire, b"$k#6b");
        assert_eq!(
            steps
                .iter()
                .filter(|s| **s == TeardownStep::KillSent)
                .count(),
            1
        );
        assert!(steps
            .windows(2)
            .any(|pair| pair == [TeardownStep::Reply(answer.into()), TeardownStep::KillSent]));
        assert!(steps
            .iter()
            .any(|s| matches!(s, TeardownStep::Barrier(BarrierReading::Confirmed(_)))));
        assert!(!steps.iter().any(|s| matches!(
            s,
            TeardownStep::Barrier(BarrierReading::Unconfirmed(_))
                | TeardownStep::EmergencyTracer(_)
        )));
        assert!(!report.timed_out && !report.unconfirmed);
    }
}

#[cfg(feature = "test-park-order")]
#[test]
fn teardown_interrupt_drains_late_stop() {
    let mut child = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    let pid = child.child.id() as i32;
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    peer.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let mut session = session(pid, rsp);
    let worker = std::thread::spawn(move || {
        let mut interrupt = [0];
        peer.read_exact(&mut interrupt).unwrap();
        assert_eq!(interrupt, [3]);
        packet(&mut peer, "T11thread:1;");
        let mut kill = [0; 5];
        peer.read_exact(&mut kill).unwrap();
        assert_eq!(&kill, b"$k#6b");
        packet(&mut peer, "T05thread:1;");
        packet(&mut peer, "X09");
        // SAFETY: the test owns this live ordinary child.
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    });
    let report = session.ordered_teardown();
    child.reaped = session.reaped;
    worker.join().unwrap();
    eprintln!("fork: teardown interrupt report={report:?}");
    assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
    assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
    assert!(report
        .steps
        .contains(&TeardownStep::Reply("T05thread:1;".into())));
    assert!(!report.timed_out && !report.unconfirmed);
    assert!(report
        .steps
        .iter()
        .any(|step| matches!(step, TeardownStep::Barrier(BarrierReading::Confirmed(_)))));
}

#[cfg(feature = "test-park-order")]
#[test]
fn order_handoff() {
    let mut confirmed = true;
    for queued in [true, false] {
        for late in [false, true] {
            confirmed &= interrupt_handoff(queued, late, false);
        }
    }
    assert!(confirmed, "fork: collection not confirmed");
}

#[cfg(feature = "test-park-order")]
#[test]
fn spent_interrupt_rejects_extra_stop() {
    assert!(interrupt_handoff(true, true, true));
}

#[cfg(feature = "test-park-order")]
#[test]
fn parked_wake_stop_budget() {
    use crate::clock::NOW_CALLBACK;
    struct ResetClock;
    impl Drop for ResetClock {
        fn drop(&mut self) {
            NOW_CALLBACK.with(|slot| slot.replace(None));
        }
    }

    let mut passed = true;
    for (console, handoff) in [(false, false), (true, false), (true, true)] {
        let (mut child, mut backend, mut peer) = interrupted_wait();
        let root = ProcessHandle(backend.sessions[0].id);
        let start = Instant::now();
        eprintln!("fork: silent peer console={console} quiesce={handoff}");
        if console {
            packet(&mut peer, "O41");
            backend.sessions[0].rsp.buffer_test_packets(1);
        }
        // A short event poll after four seconds is still allowed to idle.
        let reset = ResetClock;
        NOW_CALLBACK
            .with(|slot| slot.replace(Some(Box::new(|| Instant::now() + Duration::from_secs(4)))));
        let first = backend.poll_event(Duration::from_millis(10));
        eprintln!("fork: poll before stop deadline={first:?}");
        assert!(matches!(first, Ok(umbra_platform::EventPoll::Idle)));
        // Advance awake time inside quiesce, or between two caller polls.
        // No real timeout is used as the oracle, including on the old code.
        let expired = if handoff {
            let mut now = start + Duration::from_secs(4);
            NOW_CALLBACK.with(|slot| {
                slot.replace(Some(Box::new(move || {
                    now += Duration::from_millis(50);
                    now
                })))
            });
            backend.quiesce(root).err()
        } else {
            NOW_CALLBACK.with(|slot| {
                slot.replace(Some(Box::new(|| Instant::now() + Duration::from_secs(6))))
            });
            backend.poll_event(Duration::from_millis(10)).err()
        };
        let elapsed = crate::clock::now().duration_since(start);
        drop(reset);
        eprintln!("fork: elapsed={elapsed:?} error={expired:?}");
        let mut s = backend.sessions.pop().unwrap();
        // Model terminate's task termination before ordered teardown. This
        // fixture owns an ordinary child, not a Mach right to the child.
        child.child.kill().unwrap();
        let report = s.ordered_teardown();
        child.reaped = s.reaped;
        drop(s);
        let mut extra = Vec::new();
        peer.read_to_end(&mut extra).unwrap();
        eprintln!("fork: cleanup={report:?} extra bytes={extra:?}");
        assert!(report.unconfirmed && report.timed_out && extra.is_empty());
        assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
        assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
        passed &= expired.is_some_and(|err| {
            err.to_string()
                .contains("park wait4: wake stop deadline expired")
        }) && (!handoff || elapsed < Duration::from_secs(6));
    }
    assert!(passed, "fork: wake must keep the original stop deadline");
}

#[cfg(feature = "test-park-order")]
fn interrupted_wait() -> (TestChild, MacosTraceBackend, std::net::TcpStream) {
    let child = TestChild {
        child: std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap(),
        reaped: false,
    };
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut s = session(child.child.id() as i32, rsp);
    // Quiesce can terminate the task on error. Use the synthetic null
    // right, never the test process's own right from the session helper.
    s.task = Arc::new(Task(0, None, None));
    let wait = park::Wait {
        ready: true,
        ..Default::default()
    };
    s.parked.insert(tid(7, 1), wait);
    let mut backend = MacosTraceBackend::default();
    backend.sessions.push(s);
    assert!(backend.deadline.is_none());
    backend.service_waiters(0).unwrap();
    let mut byte = [0];
    peer.read_exact(&mut byte).unwrap();
    eprintln!("fork: interrupt={byte:?}");
    assert_eq!(byte, [3]);
    (child, backend, peer)
}

#[cfg(feature = "test-park-order")]
#[test]
fn parked_sigchld_register_reply() {
    let (mut child, mut backend, mut peer) = interrupted_wait();
    let mut s = backend.sessions.pop().unwrap();
    let stop = "T14thread:1;";
    packet(&mut peer, stop);
    assert_eq!(
        s.rsp.poll(Duration::from_secs(1)).unwrap().as_deref(),
        Some(stop)
    );
    s.stopped = true;
    s.registers.push((0, 8));
    packet(&mut peer, stop);
    packet(&mut peer, "2500000000000000");
    let regs = s.regs(tid(1, 1));
    let mut wire = [0; 15];
    peer.read_exact(&mut wire).unwrap();
    eprintln!(
        "fork: stop={stop} repeat={stop} request={} error={:?}",
        String::from_utf8_lossy(&wire),
        regs.as_ref().err()
    );
    child.child.kill().unwrap();
    let worker = std::thread::spawn(move || {
        let mut kill = [0; 5];
        peer.read_exact(&mut kill).unwrap();
        assert_eq!(&kill, b"$k#6b");
        packet(&mut peer, "X09");
    });
    let report = s.ordered_teardown();
    child.reaped = s.reaped;
    worker.join().unwrap();
    assert!(!report.unconfirmed && !report.timed_out);
    assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
    assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
    assert_eq!(&wire, b"$g;thread:1;#c0");
    assert_eq!(get(&regs.unwrap(), 0).unwrap(), 37);

    // Neither an ordinary interrupt, a different sibling nor a second
    // duplicate authorizes consuming another stop as register traffic.
    for (wake, spent, unexpected) in [
        (false, false, stop),
        (true, false, "T14thread:2;"),
        (true, true, stop),
    ] {
        let (mut rsp, mut peer) = Rsp::retirement_test_pair();
        if wake {
            rsp.wake_interrupt_until(Instant::now() + Duration::from_secs(1))
                .unwrap();
        } else {
            rsp.interrupt().unwrap();
        }
        packet(&mut peer, stop);
        assert_eq!(
            rsp.poll(Duration::from_secs(1)).unwrap().as_deref(),
            Some(stop)
        );
        if spent {
            packet(&mut peer, stop);
        }
        packet(&mut peer, unexpected);
        packet(&mut peer, "");
        let reply = rsp.request("g;thread:1;").unwrap();
        eprintln!("fork: wake={wake} spent={spent} register reply={reply}");
        assert_eq!(reply, unexpected);
    }
}

#[cfg(feature = "test-park-order")]
#[test]
fn expired_wake_after_drain() {
    let mut passed = true;
    for quiesce in [false, true] {
        for reply in ["T11thread:1;", "T05thread:1;", "X09"] {
            let (mut child, mut backend, mut peer) = interrupted_wait();
            let s = &mut backend.sessions[0];
            let root = ProcessHandle(s.id);
            let expired = s.wake_deadline.unwrap() + Duration::from_millis(1);
            packet(&mut peer, reply);
            s.rsp.buffer_test_packets(1);
            rsp::F306_HOOK.with(|hook| {
                hook.replace(Some(Box::new(move |event| {
                    if let rsp::F306Event::Drained(body) = event {
                        assert_eq!(body, reply.as_bytes());
                        crate::clock::NOW_CALLBACK.with(|slot| {
                            slot.replace(Some(Box::new(move || expired)));
                        });
                    }
                    Ok(())
                })));
            });
            let err = if quiesce {
                backend.quiesce(root).err()
            } else {
                backend.poll_event(Duration::from_millis(50)).err()
            };
            rsp::F306_HOOK.with(|hook| hook.replace(None));
            crate::clock::NOW_CALLBACK.with(|slot| assert!(slot.replace(None).is_some()));
            let mut s = backend.sessions.pop().unwrap();
            child.child.kill().unwrap();
            let worker = std::thread::spawn(move || {
                let mut wire = Vec::new();
                let mut byte = [0];
                while peer.read(&mut byte).unwrap() != 0 {
                    wire.push(byte[0]);
                    if wire == b"$k#6b" {
                        packet(&mut peer, "X09");
                    }
                }
                wire
            });
            let report = s.ordered_teardown();
            child.reaped = s.reaped;
            drop(s);
            let wire = worker.join().unwrap();
            eprintln!("fork: quiesce={quiesce} drained={reply} err={err:?} wire={wire:?} cleanup={report:?}");
            passed &= err.is_some_and(|e| {
                e.to_string()
                    .contains("park wait4: wake stop deadline expired")
            }) && backend.events.is_empty()
                && backend.quiesced_stops.is_empty()
                && (if reply == "X09" {
                    wire.is_empty()
                } else {
                    wire == b"$k#6b"
                })
                && !report.unconfirmed
                && !report.timed_out
                && report.steps.contains(&TeardownStep::TracerReaped(true))
                && report.steps.contains(&TeardownStep::TraceeReaped(true));
        }
    }
    assert!(passed, "fork: cleanup lost a decoded reply");
}

#[cfg(feature = "test-park-order")]
pub(super) mod routed {
    use super::*;

    pub(in crate::native) fn admission() {
        for (pages, path) in [
            ("m7", "single"),
            ("m7,8 l", "siblings"),
            ("m8,9 m7 l", "siblings"),
            ("m7,0", "refuse"),
            ("m7,7", "refuse"),
            ("m7,8 m8", "refuse"),
            ("m8,9 l", "refuse"),
            ("m7,8 E01", "refuse"),
            ("m7,?", "refuse"),
            ("l", "refuse"),
            ("m7,8 m0", "refuse"),
            ("m7,8 m?", "refuse"),
            ("incomplete", "refuse"),
        ] {
            peer_case(|b, p| {
                let t = tid(7, 1);
                let s = &mut b.sessions[0];
                s.parked.clear();
                s.thread = t;
                s.stopped = true;
                if pages == "incomplete" {
                    packet(p, "m7,8");
                    for id in 9..=72 {
                        packet(p, &format!("m{id:x}"));
                    }
                } else {
                    for page in pages.split_whitespace() {
                        packet(p, page);
                    }
                }
                if path == "siblings" {
                    actions(p);
                }
                // Base reads registers again for its one-thread diagnostic.
                packet(p, &context(4096));
                let regs =
                    RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(4096)).unwrap())
                        .unwrap();
                let result = b.intercept(0, t, regs);
                let s = &b.sessions[0];
                eprintln!(
                    "routed: pages={pages} expected={path} result={result:?} saved={} waiting={}",
                    s.parked.len(),
                    s.waiting.len()
                );
                assert_eq!(s.waiting.len(), usize::from(path == "single"));
                assert_eq!(s.parked.len(), usize::from(path == "siblings"));
                assert_eq!(s.stopped, path != "siblings");
                assert!(s.pending.is_empty());
                assert_eq!(result.is_err(), path == "refuse");
            });
        }
    }

    fn context(pc: u64) -> String {
        let mut a = [0u64; 34];
        a[PC] = pc;
        a[16] = 7;
        a[0] = 42;
        rsp::hex(&a.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
    }

    // ---- Routed per-call floor: counted requests per answered call (no network) ----

    /// What the scripted helper saw: every request body in order, acknowledgement
    /// bytes it received, and packets it sent.
    #[derive(Debug, Default)]
    struct FloorCounts {
        requests: Vec<String>,
        acks_received: usize,
        packets_sent: usize,
        /// The client's own counts: sent, received, logical waits, completed exchanges,
        /// acknowledgements sent, interrupt bytes sent.
        client: [u64; 6],
        /// The register values the helper holds when the connection ends.
        final_values: Vec<u64>,
    }
    impl FloorCounts {
        fn count(&self, prefix: &str) -> usize {
            self.requests
                .iter()
                .filter(|r| r.starts_with(prefix))
                .count()
        }
    }
    const FLOOR_PC: u64 = 4096;
    /// x0..x28, fp, lr, sp, pc at 8 bytes and the flags register at 4, as the
    /// system's helper describes an arm64 thread.
    fn floor_layout() -> Vec<(usize, usize)> {
        (0..34)
            .map(|i| (i * 8, if i == CPSR { 4 } else { 8 }))
            .collect()
    }
    fn floor_values(fd: u64, carry: bool) -> Vec<u64> {
        let mut v: Vec<u64> = (0..34).map(|i| 0x1000 + i as u64).collect();
        v[0] = fd;
        v[16] = 6; // close
        v[PC] = FLOOR_PC;
        v[CPSR] = 0x6000_0000 | if carry { 1 << 29 } else { 0 };
        v
    }
    fn floor_hex(v: u64, len: usize) -> String {
        rsp::hex(&v.to_le_bytes()[..len])
    }
    /// A stop packet for thread 7. `fields` picks which register fields it carries
    /// and how each is written (None leaves a register out).
    fn floor_stop(values: &[u64], field: impl Fn(usize, String) -> Option<String>) -> String {
        let layout = floor_layout();
        let mut s = String::from("T05thread:7;");
        for i in 0..34 {
            if let Some(f) = field(i, floor_hex(values[i], layout[i].1)) {
                s.push_str(&f);
            }
        }
        s
    }
    fn floor_frame(body: &str) -> Vec<u8> {
        let sum = body.bytes().fold(0u8, |a, b| a.wrapping_add(b));
        format!("${body}#{sum:02x}").into_bytes()
    }
    /// The scripted helper: answers each request as it arrives. A full read gets
    /// `full_read` (empty: unsupported, as the system's helper answers today), a
    /// single-register read gets the current value, a write is applied and gets OK,
    /// a continue gets nothing. Ends at end of stream.
    /// 0 answers as the system's helper; 1 fails reads; 2 fails every register write
    /// after the first; 3 closes the connection at the next request; 5 also performs
    /// memory writes, which the read cases direct at this process's own memory.
    type FloorMode = std::sync::Arc<std::sync::atomic::AtomicU16>;
    fn floor_helper(
        mut peer: std::os::unix::net::UnixStream,
        values: Vec<u64>,
        full_read_supported: bool,
        mode: FloorMode,
    ) -> std::thread::JoinHandle<FloorCounts> {
        std::thread::spawn(move || {
            let layout = floor_layout();
            let mut values = values;
            let mut counts = FloorCounts::default();
            let mut memory_writes = 0;
            let mut late: Option<String> = None;
            let mut buf = Vec::new();
            let mut bytes = [0u8; 4096];
            loop {
                let n = match peer.read(&mut bytes) {
                    Ok(0) | Err(_) => {
                        counts.final_values = values;
                        return counts;
                    }
                    Ok(n) => n,
                };
                buf.extend_from_slice(&bytes[..n]);
                loop {
                    while let Some(&b) = buf.first() {
                        match b {
                            b'+' | b'-' => {
                                counts.acks_received += 1;
                                buf.remove(0);
                            }
                            3 => {
                                counts.requests.push("!".into());
                                buf.remove(0);
                            }
                            b'$' => break,
                            _ => {
                                buf.remove(0);
                            }
                        }
                    }
                    let Some(end) = buf.iter().position(|b| *b == b'#') else {
                        break;
                    };
                    if buf.len() < end + 3 {
                        break;
                    }
                    let body = String::from_utf8(buf[1..end].to_vec()).unwrap();
                    buf.drain(..end + 3);
                    counts.requests.push(body.clone());
                    let m = mode.load(std::sync::atomic::Ordering::SeqCst);
                    // Bits 3 to 6: the memory writes that go wrong, in order. They get
                    // an error. With bit 7 the first address, or else the last of them,
                    // gets no reply. With bit 8 an address is written anyway. With both
                    // it is written and answered once the next request is here.
                    let (silent, lands) = (m & 128 != 0, m & 256 != 0);
                    let (refused, m) = (m >> 3 & 15, m & 7);
                    if let Some(late) = late.take() {
                        floor_write_memory(&late);
                        peer.write_all(&floor_frame("OK")).unwrap();
                    }
                    if m == 3 {
                        counts.final_values = values;
                        return counts;
                    }
                    if m == 4 {
                        values[5] ^= 0xff;
                        mode.store(0, std::sync::atomic::Ordering::SeqCst);
                    }
                    let failed_write = m == 2
                        && body.starts_with('P')
                        && counts
                            .requests
                            .iter()
                            .filter(|r| r.starts_with('P'))
                            .count()
                            > 1;
                    let reply = if (m == 1
                        && (body.starts_with("g;thread:") || body.starts_with('p')))
                        || failed_write
                    {
                        Some("E01".into())
                    } else if body.starts_with("g;thread:") {
                        Some(if full_read_supported {
                            let mut raw = vec![0u8; 34 * 8];
                            for (i, (off, len)) in layout.iter().enumerate() {
                                raw[*off..off + len]
                                    .copy_from_slice(&values[i].to_le_bytes()[..*len]);
                            }
                            rsp::hex(&raw)
                        } else {
                            String::new()
                        })
                    } else if let Some(rest) = body.strip_prefix('p') {
                        let i = usize::from_str_radix(rest.split(';').next().unwrap(), 16).unwrap();
                        Some(floor_hex(values[i], layout[i].1))
                    } else if let Some(rest) = body.strip_prefix('P') {
                        let (i, v) = rest.split(';').next().unwrap().split_once('=').unwrap();
                        let i = usize::from_str_radix(i, 16).unwrap();
                        let mut b = [0u8; 8];
                        let raw = rsp::unhex(v).unwrap();
                        b[..raw.len()].copy_from_slice(&raw);
                        values[i] = u64::from_le_bytes(b);
                        Some("OK".into())
                    } else if body.starts_with('z') || body.starts_with('Z') {
                        Some("OK".to_string())
                    } else if body == "c" || body.starts_with("vCont") {
                        None
                    } else if m == 5 && body.starts_with('M') {
                        let left = refused.checked_shr(memory_writes).unwrap_or(0);
                        memory_writes += 1;
                        let address = body.contains(",8:");
                        if left & 1 == 0 {
                            floor_write_memory(&body);
                            Some("OK".into())
                        } else if silent && (address || left == 1) {
                            late = (lands && address).then_some(body);
                            None
                        } else {
                            if lands && address {
                                floor_write_memory(&body);
                            }
                            Some("E01".into())
                        }
                    } else {
                        Some(String::new())
                    };
                    if let Some(reply) = reply {
                        peer.write_all(&floor_frame(&reply)).unwrap();
                        counts.packets_sent += 1;
                    }
                }
            }
        })
    }
    fn floor_write_memory(body: &str) {
        let (at, data) = body[1..].split_once(':').unwrap();
        let address = u64::from_str_radix(at.split(',').next().unwrap(), 16).unwrap();
        let data = rsp::unhex(data).unwrap();
        // SAFETY: the cases below name only live, writable memory of this process.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), address as *mut u8, data.len()) };
    }
    /// One answered call through the call stop and resume path: the stop, the
    /// register write that answers it (success, or a refusal with the carry flag),
    /// the resume that queues its exit, and the resume that continues the program.
    /// Returns what the helper saw.
    fn floor_case(
        routed: bool,
        stop: impl FnOnce(&[u64]) -> String,
        full_read_supported: bool,
        refusal: bool,
        between: impl FnOnce(&mut MacosTraceBackend, ThreadId) -> bool,
    ) -> FloorCounts {
        floor_case_with(
            FloorMode::default(),
            routed,
            stop,
            full_read_supported,
            refusal,
            between,
        )
    }
    fn floor_case_with(
        mode: FloorMode,
        routed: bool,
        stop: impl FnOnce(&[u64]) -> String,
        full_read_supported: bool,
        refusal: bool,
        between: impl FnOnce(&mut MacosTraceBackend, ThreadId) -> bool,
    ) -> FloorCounts {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(ours));
        let values = floor_values(3, refusal);
        let helper = floor_helper(theirs, values.clone(), full_read_supported, mode);
        crate::rsp::client_counts::take();
        let mut b = MacosTraceBackend::default();
        b.routed_group = routed;
        let mut s = session(i32::MAX, Rsp::test_on_stream(stream));
        s.task = Arc::new(Task(0, None, None));
        s.registers.extend(floor_layout());
        s.breaks.insert(
            FLOOR_PC,
            Breakpoint {
                original: [1, 16, 0, 212],
                interposer: false,
            },
        );
        b.sessions.push(s);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            b.stop(0, stop(&values), false).unwrap();
            let Some(TraceEvent::SyscallEntry {
                thread,
                mut registers,
                ..
            }) = b.events.pop_front()
            else {
                panic!("routed: no call entry event");
            };
            if between(&mut b, thread) {
                return;
            }
            let outcome = if refusal {
                OperationOutcome::Failure(umbra_core::Errno(9))
            } else {
                OperationOutcome::Success { return_value: 0 }
            };
            use umbra_platform::SyscallAbi as _;
            abi::DarwinArm64Abi
                .emulate_result(
                    &mut registers,
                    &EmulatedResult {
                        outcome,
                        memory_writes: vec![],
                    },
                )
                .unwrap();
            b.set_registers(thread, &registers).unwrap();
            let resume = ResumeCommand {
                thread,
                mode: ResumeMode::Syscall,
                signal: None,
            };
            b.resume(resume.clone()).unwrap();
            assert!(matches!(
                b.events.pop_front(),
                Some(TraceEvent::SyscallExit { .. })
            ));
            b.resume(resume).unwrap();
        }));
        let client = crate::rsp::client_counts::take();
        for s in &mut b.sessions {
            s.torn_down = true;
        }
        drop(b);
        let mut counts = helper.join().unwrap();
        counts.client = client;
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        counts
    }
    fn floor_report(name: &str, c: &FloorCounts) {
        eprintln!(
            "routed: {name} full_reads={} single_reads={} writes={} continues={} interrupts={} other={} requests={} helper_packets={} acks_received={} client_sent={} client_received={} client_waits={} client_completed={} client_acks_sent={} client_interrupts={}",
            c.count("g;thread:"),
            c.count("p"),
            c.count("P"),
            c.requests.iter().filter(|r| *r == "c" || r.starts_with("vCont")).count(),
            c.count("!"),
            c.requests.iter().filter(|r| !["g", "p", "P", "c", "vCont", "!"].iter().any(|p| r.starts_with(p))).count(),
            c.requests.len(),
            c.packets_sent,
            c.acks_received,
            c.client[0], c.client[1], c.client[2], c.client[3], c.client[4], c.client[5],
        );
    }
    /// The client and the helper agree: every packet the client sent arrived, every
    /// reply the helper sent was received, completed and waited for once.
    fn floor_client_agrees(c: &FloorCounts) {
        let packets = c.requests.iter().filter(|r| *r != "!").count() as u64;
        assert_eq!(
            c.client[0], packets,
            "routed: client packets sent vs helper requests"
        );
        assert_eq!(
            c.client[1], c.packets_sent as u64,
            "routed: client packets received vs helper replies"
        );
        assert_eq!(
            c.client[3], c.packets_sent as u64,
            "routed: completed exchanges vs helper replies"
        );
        assert_eq!(
            c.client[2], c.client[3],
            "routed: a logical wait without a completed exchange"
        );
        assert_eq!(
            (c.client[4], c.acks_received),
            (0, 0),
            "routed: acknowledgements"
        );
    }
    /// A reduced call: only `writes` register writes are exchanged, then one continue.
    fn floor_reduced(c: &FloorCounts, writes: u64) {
        floor_client_agrees(c);
        assert_eq!(
            c.client,
            [writes + 1, writes, writes, writes, 0, 0],
            "routed: sent, received, waits, completed, acks, interrupts"
        );
        assert_eq!(c.packets_sent as u64, writes);
        floor_ends_with_one_continue(c);
    }
    /// Asserts the call ended with exactly one continue, sent last.
    fn floor_ends_with_one_continue(c: &FloorCounts) {
        let continues = c
            .requests
            .iter()
            .filter(|r| *r == "c" || r.starts_with("vCont"))
            .count();
        assert_eq!(continues, 1, "routed: continues {:?}", c.requests);
        assert!(
            matches!(c.requests.last().map(String::as_str), Some("c")),
            "routed: trailing requests after the continue"
        );
    }
    fn complete(i: usize, hex: String) -> Option<String> {
        Some(format!("{i:02x}:{hex};"))
    }

    #[test]
    fn call_floor_complete_stop_packet_answer() {
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |_, _| false,
        );
        floor_report("call_floor_complete_stop_packet_answer", &c);
        assert_eq!(
            (c.count("g;thread:"), c.count("p")),
            (0, 0),
            "routed: register reads asked of the helper on an answered call"
        );
        assert_eq!(c.count("P"), 3, "routed: x0, flags and PC change");
        assert_eq!(c.requests.len(), 4);
        assert_eq!(c.packets_sent, 3);
        assert_eq!(c.acks_received, 0);
        floor_ends_with_one_continue(&c);
        floor_reduced(&c, 3);
        eprintln!("routed: call_floor_complete_stop_packet_answer verified");
    }
    #[test]
    fn call_floor_complete_stop_packet_refusal() {
        let c = floor_case(true, |v| floor_stop(v, complete), false, true, |_, _| false);
        floor_report("call_floor_complete_stop_packet_refusal", &c);
        assert_eq!(
            (c.count("g;thread:"), c.count("p")),
            (0, 0),
            "routed: register reads asked of the helper on a refused call"
        );
        assert_eq!(
            c.count("P"),
            2,
            "routed: x0 and PC change; the carry was already set"
        );
        assert_eq!(c.requests.len(), 3);
        assert_eq!(c.acks_received, 0);
        floor_ends_with_one_continue(&c);
        floor_reduced(&c, 2);
        eprintln!("routed: call_floor_complete_stop_packet_refusal verified");
    }
    #[test]
    fn call_floor_complete_stop_packet_full_read_supported() {
        let c = floor_case(true, |v| floor_stop(v, complete), true, false, |_, _| false);
        floor_report("call_floor_complete_stop_packet_full_read_supported", &c);
        assert_eq!(
            c.count("g;thread:"),
            0,
            "routed: full reads asked of the helper on an answered call"
        );
        assert_eq!(c.count("P"), 3);
        floor_ends_with_one_continue(&c);
        floor_reduced(&c, 3);
        eprintln!("routed: call_floor_complete_stop_packet_full_read_supported verified");
    }
    /// Guards: every case the stop values do not cover reads exactly as master.
    fn reads_as_master(name: &str, c: &FloorCounts, full_read_supported: bool) {
        floor_report(name, c);
        assert_eq!(
            c.count("g;thread:"),
            3,
            "routed: master reads at the stop, before the write and at resume"
        );
        assert_eq!(c.count("p"), if full_read_supported { 0 } else { 3 * 34 });
        assert_eq!(c.count("P"), 3);
        floor_ends_with_one_continue(c);
        floor_client_agrees(c);
    }
    #[test]
    fn call_floor_partial_stop_packet_reads_as_master() {
        let c = floor_case(
            true,
            |v| floor_stop(v, |i, h| (i != CPSR).then(|| complete(i, h)).flatten()),
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_partial_stop_packet_reads_as_master", &c, false);
        eprintln!("routed: call_floor_partial_stop_packet_reads_as_master verified");
    }

    fn floor_regs(values: &[u64]) -> RegisterSet {
        let mut r = RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap();
        for (i, v) in values.iter().enumerate() {
            set(&mut r, i, *v).unwrap();
        }
        r
    }
    /// Requests after the last one matching `mark` (or after the start).
    fn floor_after<'a>(c: &'a FloorCounts, mark: &str) -> &'a [String] {
        let at = c
            .requests
            .iter()
            .rposition(|r| r.starts_with(mark))
            .map_or(0, |i| i + 1);
        &c.requests[at..]
    }
    fn floor_reads_in(rs: &[String], thread: &str) -> (usize, usize) {
        (
            rs.iter()
                .filter(|r| r.starts_with("g;thread:") && r.ends_with(&format!("thread:{thread};")))
                .count(),
            rs.iter()
                .filter(|r| r.starts_with('p') && r.ends_with(&format!("thread:{thread};")))
                .count(),
        )
    }
    /// Answer the call the stop reported and continue it, as `floor_case` does.
    fn floor_answer(b: &mut MacosTraceBackend, thread: ThreadId, registers: &mut RegisterSet) {
        use umbra_platform::SyscallAbi as _;
        abi::DarwinArm64Abi
            .emulate_result(
                registers,
                &EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: 0 },
                    memory_writes: vec![],
                },
            )
            .unwrap();
        b.set_registers(thread, registers).unwrap();
        let resume = ResumeCommand {
            thread,
            mode: ResumeMode::Syscall,
            signal: None,
        };
        b.resume(resume.clone()).unwrap();
        assert!(matches!(
            b.events.pop_front(),
            Some(TraceEvent::SyscallExit { .. })
        ));
        b.resume(resume).unwrap();
    }

    #[test]
    fn call_floor_explicit_read_after_complete_stop_is_fresh() {
        // The stop carried x5 one value; the thread now holds another. The explicit
        // control read (the held-stat recheck, the address-fault health check) must
        // report the thread's value, so a changed stop is still refused.
        let helper_x5 = floor_values(3, false)[5];
        let c = floor_case(
            true,
            |v| {
                let mut w = v.to_vec();
                w[5] ^= 0xff;
                floor_stop(&w, complete)
            },
            false,
            false,
            |b, thread| {
                let r = b.registers(thread).unwrap();
                assert_eq!(
                    get(&r, 5).unwrap(),
                    helper_x5,
                    "routed: the explicit read reported the stop's value"
                );
                true
            },
        );
        floor_report("call_floor_explicit_read_after_complete_stop_is_fresh", &c);
        assert_eq!(
            floor_reads_in(&c.requests[c.requests.len() - 35..], "7"),
            (1, 34),
            "routed: the explicit read asks the helper"
        );
        floor_client_agrees(&c);
        eprintln!("routed: call_floor_explicit_read_after_complete_stop_is_fresh verified");
    }
    #[test]
    fn call_floor_explicit_read_failure_is_reported() {
        let mode = FloorMode::default();
        let m = mode.clone();
        let c = floor_case_with(
            mode,
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            move |b, thread| {
                m.store(1, std::sync::atomic::Ordering::SeqCst);
                assert!(
                    b.registers(thread).is_err(),
                    "routed: a failed explicit read must not be answered from the stop"
                );
                true
            },
        );
        floor_report("call_floor_explicit_read_failure_is_reported", &c);
        assert_eq!(c.requests.last().map(String::as_str), Some("g;thread:7;"));
        eprintln!("routed: call_floor_explicit_read_failure_is_reported verified");
    }
    #[test]
    fn call_floor_ambiguous_case_reads_as_master() {
        // 0a and 0A name the same register.
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    complete(i, h).map(|f| {
                        if i == 10 {
                            format!("{f}0A:{};", floor_hex(1, 8))
                        } else {
                            f
                        }
                    })
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_ambiguous_case_reads_as_master", &c, false);
        eprintln!("routed: call_floor_ambiguous_case_reads_as_master verified");
    }
    #[test]
    fn call_floor_ambiguous_width_reads_as_master() {
        // 0 and 00 name the same register.
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    complete(i, h).map(|f| {
                        if i == 0 {
                            format!("0:{};{f}", floor_hex(9, 8))
                        } else {
                            f
                        }
                    })
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_ambiguous_width_reads_as_master", &c, false);
        eprintln!("routed: call_floor_ambiguous_width_reads_as_master verified");
    }
    #[test]
    fn call_floor_signed_key_reads_as_master() {
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    if i == 1 {
                        Some(format!("+1:{h};"))
                    } else {
                        complete(i, h)
                    }
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_signed_key_reads_as_master", &c, false);
        eprintln!("routed: call_floor_signed_key_reads_as_master verified");
    }
    #[test]
    fn call_floor_signed_value_reads_as_master() {
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    if i == 1 {
                        Some(format!("01:+{};", &h[1..]))
                    } else {
                        complete(i, h)
                    }
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_signed_value_reads_as_master", &c, false);
        eprintln!("routed: call_floor_signed_value_reads_as_master verified");
    }
    #[test]
    fn call_floor_sibling_reads_as_master() {
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |b, thread| {
                let sibling = tid(8, thread.0.generation);
                b.sessions[0].entry.insert(sibling, FLOOR_PC);
                b.set_registers(sibling, &floor_regs(&floor_values(3, false)))
                    .unwrap();
                true
            },
        );
        floor_report("call_floor_sibling_reads_as_master", &c);
        assert_eq!(
            floor_reads_in(&c.requests, "8"),
            (1, 34),
            "routed: a sibling's register write reads the sibling"
        );
        floor_client_agrees(&c);
        eprintln!("routed: call_floor_sibling_reads_as_master verified");
    }
    #[test]
    fn call_floor_partial_stop_after_complete_reads_as_master() {
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |b, thread| {
                let mut regs = floor_regs(&floor_values(3, false));
                floor_answer(b, thread, &mut regs);
                // The same thread stops again; this stop leaves x5 out.
                let mut next = floor_values(3, false);
                next[PC] += 4;
                b.sessions[0].breaks.insert(
                    next[PC],
                    Breakpoint {
                        original: [1, 16, 0, 212],
                        interposer: false,
                    },
                );
                b.stop(
                    0,
                    floor_stop(&next, |i, h| if i == 5 { None } else { complete(i, h) }),
                    false,
                )
                .unwrap();
                let Some(TraceEvent::SyscallEntry { thread, .. }) = b.events.pop_front() else {
                    panic!("routed: no second call entry event");
                };
                b.set_registers(thread, &floor_regs(&next)).unwrap();
                true
            },
        );
        floor_report("call_floor_partial_stop_after_complete_reads_as_master", &c);
        let second = floor_after(&c, "c");
        assert_eq!(
            floor_reads_in(second, "7"),
            (2, 68),
            "routed: after a partial stop, the stop and the write read as master"
        );
        floor_client_agrees(&c);
        eprintln!("routed: call_floor_partial_stop_after_complete_reads_as_master verified");
    }
    #[test]
    fn call_floor_partially_failed_write_reads_as_master() {
        let mode = FloorMode::default();
        let m = mode.clone();
        let c = floor_case_with(
            mode,
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            move |b, thread| {
                m.store(2, std::sync::atomic::Ordering::SeqCst);
                let mut regs = floor_regs(&floor_values(3, false));
                use umbra_platform::SyscallAbi as _;
                abi::DarwinArm64Abi
                    .emulate_result(
                        &mut regs,
                        &EmulatedResult {
                            outcome: OperationOutcome::Success { return_value: 0 },
                            memory_writes: vec![],
                        },
                    )
                    .unwrap();
                assert!(
                    b.set_registers(thread, &regs).is_err(),
                    "routed: the second write fails"
                );
                m.store(0, std::sync::atomic::Ordering::SeqCst);
                let _ = b.set_registers(thread, &regs);
                true
            },
        );
        floor_report("call_floor_partially_failed_write_reads_as_master", &c);
        let first_p = c.requests.iter().position(|r| r.starts_with('P')).unwrap();
        assert_eq!(
            floor_reads_in(&c.requests[first_p..], "7"),
            (1, 34),
            "routed: after a partially failed write the next write reads as master"
        );
        eprintln!("routed: call_floor_partially_failed_write_reads_as_master verified");
    }
    #[test]
    fn call_floor_lost_control_fails_the_call() {
        let mode = FloorMode::default();
        let m = mode.clone();
        let c = floor_case_with(
            mode,
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            move |b, thread| {
                m.store(3, std::sync::atomic::Ordering::SeqCst);
                let mut regs = floor_regs(&floor_values(3, false));
                use umbra_platform::SyscallAbi as _;
                abi::DarwinArm64Abi
                    .emulate_result(
                        &mut regs,
                        &EmulatedResult {
                            outcome: OperationOutcome::Success { return_value: 0 },
                            memory_writes: vec![],
                        },
                    )
                    .unwrap();
                assert!(
                    b.set_registers(thread, &regs).is_err(),
                    "routed: the answer is not reported written"
                );
                assert!(
                    b.registers(thread).is_err(),
                    "routed: no read is answered from the stop after control is lost"
                );
                true
            },
        );
        floor_report("call_floor_lost_control_fails_the_call", &c);
        eprintln!("routed: call_floor_lost_control_fails_the_call verified");
    }
    #[test]
    fn call_floor_interrupt_then_cleared_reads_as_master() {
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |b, thread| {
                b.sessions[0]
                    .rsp
                    .interrupt_until(crate::clock::now() + Duration::from_secs(1))
                    .unwrap();
                b.sessions[0].rsp.test_clear_interrupt();
                b.set_registers(thread, &floor_regs(&floor_values(3, false)))
                    .unwrap();
                true
            },
        );
        floor_report("call_floor_interrupt_then_cleared_reads_as_master", &c);
        let after = floor_after(&c, "!");
        assert_eq!(
            floor_reads_in(after, "7"),
            (1, 34),
            "routed: once the interrupt has cleared, the stop's values are gone"
        );
        eprintln!("routed: call_floor_interrupt_then_cleared_reads_as_master verified");
    }
    #[test]
    fn call_floor_other_write_shape_reads_as_master() {
        // A register write that is not an answer (here x1 changes, PC does not):
        // resume's entry check must read the thread.
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |b, thread| {
                let mut v = floor_values(3, false);
                v[1] ^= 0x10;
                b.set_registers(thread, &floor_regs(&v)).unwrap();
                let _ = b.resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                });
                true
            },
        );
        floor_report("call_floor_other_write_shape_reads_as_master", &c);
        let after = floor_after(&c, "P");
        assert_eq!(floor_reads_in(after, "7"), (2, 68), "routed: after another write shape, both of resume's reads ask the helper, as on master");
        eprintln!("routed: call_floor_other_write_shape_reads_as_master verified");
    }

    type FloorScenario =
        fn(&mut MacosTraceBackend, ThreadId, &FloorMode, &mut Vec<String>, &[TraceEvent]);
    /// One stop and a scenario after it, logging every result and event.
    fn floor_drive(
        stop: &str,
        values: &[u64],
        at_break: bool,
        child: bool,
        scenario: FloorScenario,
    ) -> (FloorCounts, Vec<String>) {
        let mode = FloorMode::default();
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(ours));
        let helper = floor_helper(theirs, values.to_vec(), false, mode.clone());
        crate::rsp::client_counts::take();
        let mut b = MacosTraceBackend::default();
        b.routed_group = true;
        let mut s = session(i32::MAX, Rsp::test_on_stream(stream));
        s.task = Arc::new(Task(0, None, None));
        s.registers.extend(floor_layout());
        if at_break {
            s.breaks.insert(
                FLOOR_PC,
                Breakpoint {
                    original: [1, 16, 0, 212],
                    interposer: false,
                },
            );
        }
        b.sessions.push(s);
        // A child whose helper stays silent: no exit is ready, so a WNOHANG wait is answered directly.
        let mut _child_peer = None;
        if child {
            let (c_ours, c_theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            let c_stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(c_ours));
            let mut c = session(i32::MAX - 1, Rsp::test_on_stream(c_stream));
            c.task = Arc::new(Task(0, None, None));
            c.parent = Some(0);
            b.sessions.push(c);
            _child_peer = Some(c_theirs);
        }
        let mut log = Vec::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let r = b.stop(0, stop.to_string(), FLOOR_INTERRUPTED.with(|c| c.get()));
            log.push(format!(
                "stop: {:?}",
                r.as_ref().map(|_| ()).map_err(|e| e.to_string())
            ));
            let first: Vec<_> = b.events.drain(..).collect();
            log.push(format!("events: {first:?}"));
            // Keep a signal event queued: delivery needs its token. Pass the others to the scenario.
            let (signals, others): (Vec<_>, Vec<_>) = first
                .into_iter()
                .partition(|e| matches!(e, TraceEvent::Signal { .. }));
            b.events.extend(signals);
            let thread = b.sessions[0].thread;
            scenario(&mut b, thread, &mode, &mut log, &others);
            log.push(format!(
                "events at end: {:?}",
                b.events.drain(..).collect::<Vec<_>>()
            ));
        }));
        let client = crate::rsp::client_counts::take();
        for s in &mut b.sessions {
            s.torn_down = true;
        }
        drop(b);
        let mut counts = helper.join().unwrap();
        counts.client = client;
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        (counts, log)
    }
    fn floor_log<T: std::fmt::Debug>(log: &mut Vec<String>, what: &str, r: Result<T>) {
        log.push(format!("{what}: {:?}", r.map_err(|e| e.to_string())));
    }
    fn floor_non_reads(c: &FloorCounts) -> Vec<String> {
        c.requests
            .iter()
            .filter(|r| !r.starts_with("g;thread:") && !r.starts_with('p'))
            .cloned()
            .collect()
    }
    /// The scenario routed and on master's path: same outcome, same order, same registers; the routed
    /// run saves exactly `saved` (full, single) reads.
    /// Refusals echo the stop packet, which differs between the two runs by construction.
    fn floor_without_packet(log: Vec<String>) -> Vec<String> {
        log.into_iter()
            .map(|l| match (l.find("stop=T"), l.find(" (errno")) {
                (Some(a), Some(z)) if a < z => format!("{}stop=<packet>{}", &l[..a], &l[z..]),
                _ => l,
            })
            .collect()
    }
    fn floor_same_as_master(
        name: &str,
        signal: &str,
        saved: (usize, usize),
        scenario: FloorScenario,
    ) {
        floor_same_as_master_at(name, signal, true, saved, scenario)
    }
    fn floor_same_as_master_at(
        name: &str,
        signal: &str,
        at_break: bool,
        saved: (usize, usize),
        scenario: FloorScenario,
    ) {
        floor_same_as_master_full(
            name,
            signal,
            &floor_values(3, false),
            at_break,
            false,
            saved,
            scenario,
        )
    }
    fn floor_same_as_master_full(
        name: &str,
        signal: &str,
        values: &[u64],
        at_break: bool,
        child: bool,
        saved: (usize, usize),
        scenario: FloorScenario,
    ) {
        let complete_stop = floor_stop(values, complete);
        let (r, rlog) = floor_drive(
            &format!("T{signal}{}", &complete_stop[3..]),
            values,
            at_break,
            child,
            scenario,
        );
        let (m, mlog) = floor_drive(
            &format!("T{signal}thread:7;"),
            values,
            at_break,
            child,
            scenario,
        );
        let (rlog, mlog) = (floor_without_packet(rlog), floor_without_packet(mlog));
        for l in &rlog {
            eprintln!(
                "routed: {name} log {}",
                l.chars().take(150).collect::<String>()
            );
        }
        floor_report(name, &r);
        floor_report(&format!("{name}_master"), &m);
        assert_eq!(
            rlog, mlog,
            "routed: outcome, events and entry registers differ from master"
        );
        assert_eq!(
            floor_non_reads(&r),
            floor_non_reads(&m),
            "routed: writes, continues or their order differ from master"
        );
        assert_eq!(
            r.final_values, m.final_values,
            "routed: the thread's registers differ from master"
        );
        let reads = |c: &FloorCounts| (c.count("g;thread:"), c.count("p"));
        assert_eq!(
            (reads(&m).0 - reads(&r).0, reads(&m).1 - reads(&r).1),
            saved,
            "routed: reads saved beyond the allowed ones"
        );
        floor_client_agrees(&r);
        floor_client_agrees(&m);
    }
    fn floor_answer_regs(b: &mut MacosTraceBackend, thread: ThreadId, carry: bool) -> RegisterSet {
        let _ = b;
        let mut regs = floor_regs(&floor_values(3, false));
        use umbra_platform::SyscallAbi as _;
        let outcome = if carry {
            OperationOutcome::Failure(umbra_core::Errno(9))
        } else {
            OperationOutcome::Success { return_value: 0 }
        };
        abi::DarwinArm64Abi
            .emulate_result(
                &mut regs,
                &EmulatedResult {
                    outcome,
                    memory_writes: vec![],
                },
            )
            .unwrap();
        let _ = thread;
        regs
    }

    #[test]
    fn call_floor_answer_same_as_master() {
        floor_same_as_master(
            "call_floor_answer_same_as_master",
            "05",
            (3, 102),
            |b, thread, _, log, _first| {
                let regs = floor_answer_regs(b, thread, false);
                floor_log(log, "write", b.set_registers(thread, &regs));
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume.clone()));
                log.push(format!(
                    "events: {:?}",
                    b.events.drain(..).collect::<Vec<_>>()
                ));
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_answer_same_as_master verified");
    }
    #[test]
    fn call_floor_refusal_same_as_master() {
        floor_same_as_master(
            "call_floor_refusal_same_as_master",
            "05",
            (3, 102),
            |b, thread, _, log, _first| {
                let regs = floor_answer_regs(b, thread, true);
                floor_log(log, "write", b.set_registers(thread, &regs));
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume.clone()));
                log.push(format!(
                    "events: {:?}",
                    b.events.drain(..).collect::<Vec<_>>()
                ));
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_refusal_same_as_master verified");
    }
    #[test]
    fn call_floor_unanswered_resume_same_as_master() {
        // A call entry resumed without an answer: PC unchanged, so the real call runs.
        floor_same_as_master(
            "call_floor_unanswered_resume_same_as_master",
            "05",
            (1, 34),
            |b, thread, _, log, _first| {
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume.clone()));
                log.push(format!(
                    "events: {:?}",
                    b.events.drain(..).collect::<Vec<_>>()
                ));
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_unanswered_resume_same_as_master verified");
    }
    #[test]
    fn call_floor_other_write_shape_same_as_master() {
        // Saved: the stop handler's read and the write's own read (values present, nothing written yet).
        floor_same_as_master(
            "call_floor_other_write_shape_same_as_master",
            "05",
            (2, 68),
            |b, thread, _, log, _first| {
                let mut v = floor_values(3, false);
                v[1] ^= 0x10;
                floor_log(log, "write", b.set_registers(thread, &floor_regs(&v)));
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume.clone()));
                log.push(format!(
                    "events: {:?}",
                    b.events.drain(..).collect::<Vec<_>>()
                ));
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_other_write_shape_same_as_master verified");
    }
    #[test]
    fn call_floor_signal_stop_same_as_master() {
        // A complete stop for a signal (SIGUSR1) at the breakpoint: the signal path, then delivery.
        floor_same_as_master(
            "call_floor_signal_stop_same_as_master",
            "1e",
            (1, 34),
            |b, thread, _, log, _first| {
                floor_log(
                    log,
                    "write",
                    b.set_registers(thread, &floor_regs(&floor_values(3, false))),
                );
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Continue,
                    signal: Some(30),
                };
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_signal_stop_same_as_master verified");
    }
    #[test]
    fn call_floor_signal_delivery_same_as_master() {
        // The same signal stop away from any breakpoint: the signal event, then delivery on resume.
        floor_same_as_master_at(
            "call_floor_signal_delivery_same_as_master",
            "1e",
            false,
            (1, 34),
            |b, thread, _, log, _first| {
                let token = b.events.iter().find_map(|e| match e {
                    TraceEvent::Signal { token, .. } => Some(*token),
                    _ => None,
                });
                log.push(format!("token present: {}", token.is_some()));
                let mode = match token {
                    Some(t) => ResumeMode::Signal(t),
                    None => ResumeMode::Continue,
                };
                floor_log(
                    log,
                    "resume",
                    b.resume(ResumeCommand {
                        thread,
                        mode,
                        signal: Some(30),
                    }),
                );
            },
        );
        eprintln!("routed: call_floor_signal_delivery_same_as_master verified");
    }
    #[test]
    fn call_floor_sigchld_stop_same_as_master() {
        // A complete SIGCHLD stop with no wait or handler pending: the held-owner/park branches.
        floor_same_as_master(
            "call_floor_sigchld_stop_same_as_master",
            "14",
            (1, 34),
            |b, thread, _, log, _first| {
                floor_log(
                    log,
                    "write",
                    b.set_registers(thread, &floor_regs(&floor_values(3, false))),
                );
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Continue,
                    signal: Some(20),
                };
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_sigchld_stop_same_as_master verified");
    }
    #[test]
    fn call_floor_later_change_same_held_decision_as_master() {
        // The held-stat recheck (events.rs:485-493) compares the entry event's register snapshot with a
        // fresh read of every register. At entry the comparison finds no difference; after a later
        // change of x5 it finds exactly that change. Both paths log the same snapshot and decisions.
        floor_same_as_master(
            "call_floor_later_change_same_held_decision_as_master",
            "05",
            (1, 34),
            |b, thread, mode, log, first| {
                let snapshot = first
                    .iter()
                    .find_map(|e| match e {
                        TraceEvent::SyscallEntry { registers, .. } => Some(registers.clone()),
                        _ => None,
                    })
                    .expect("routed: no call entry event");
                let at_entry = b.registers(thread).unwrap();
                assert!(
                    at_entry == snapshot,
                    "routed: the entry snapshot differs from a fresh read at entry"
                );
                log.push(format!(
                    "held decision at entry: {}",
                    if at_entry != snapshot {
                        "changed stop"
                    } else {
                        "same"
                    }
                ));
                mode.store(4, std::sync::atomic::Ordering::SeqCst);
                let later = b.registers(thread).unwrap();
                assert!(later != snapshot, "routed: the later change was not seen");
                let differing: Vec<usize> = (0..34)
                    .filter(|&i| get(&later, i).unwrap() != get(&snapshot, i).unwrap())
                    .collect();
                assert_eq!(differing, vec![5], "routed: only x5 was changed");
                log.push(format!(
                    "held decision after the change: {} (registers {differing:?})",
                    if later != snapshot {
                        "changed stop"
                    } else {
                        "same"
                    }
                ));
            },
        );
        eprintln!("routed: call_floor_later_change_same_held_decision_as_master verified");
    }
    fn floor_wait_values() -> Vec<u64> {
        // wait4(-1, status, WNOHANG, 0) at the call's breakpoint.
        let mut v = floor_values(3, false);
        v[0] = u64::MAX;
        v[2] = 1;
        v[16] = 7;
        v
    }
    #[test]
    fn call_floor_wait_poll_same_as_master() {
        // A complete wait stop with a running child and no exit ready: the wait arm answers directly
        // (x0 = 0, carry cleared, PC + 4) and continues. The values were set aside at the stop and are
        // not handed back on this arm, so the write's own read is master's.
        floor_same_as_master_full(
            "call_floor_wait_poll_same_as_master",
            "05",
            &floor_wait_values(),
            true,
            true,
            (1, 34),
            |b, thread, _, log, _first| {
                let _ = (b, thread, log);
            },
        );
        eprintln!("routed: call_floor_wait_poll_same_as_master verified");
    }
    #[test]
    fn call_floor_wait_no_child_same_as_master() {
        // A complete wait stop with no child: the wait is left to the system (the real call runs).
        floor_same_as_master_full(
            "call_floor_wait_no_child_same_as_master",
            "05",
            &floor_wait_values(),
            true,
            false,
            (1, 34),
            |b, thread, _, log, _first| {
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume));
            },
        );
        eprintln!("routed: call_floor_wait_no_child_same_as_master verified");
    }

    thread_local! {
        static FLOOR_INTERRUPTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    /// A test Rsp over a Unix socket pair, and the peer's end (as a stream for the existing helpers).
    fn unix_rsp() -> (Rsp, std::net::TcpStream) {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(ours));
        let peer = std::net::TcpStream::from(std::os::fd::OwnedFd::from(theirs));
        (Rsp::test_on_stream(stream), peer)
    }
    /// Everything the client wrote, read to end of stream: `$body#xx` → body, 0x03 → "!", acks → "+".
    fn drain_wire(p: &mut std::net::TcpStream) -> Vec<String> {
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match p.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&buf[..n]),
                Err(_) => {
                    bytes.extend_from_slice(b"?");
                    break;
                }
            }
        }
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'$' => {
                    let end = bytes[i..]
                        .iter()
                        .position(|&c| c == b'#')
                        .map_or(bytes.len(), |e| i + e);
                    out.push(String::from_utf8_lossy(&bytes[i + 1..end]).into_owned());
                    i = (end + 3).min(bytes.len().max(end + 3));
                }
                3 => {
                    out.push("!".into());
                    i += 1;
                }
                b'+' | b'-' => {
                    out.push("+".into());
                    i += 1;
                }
                b'?' => {
                    out.push("(read error before end of stream)".into());
                    i += 1;
                }
                _ => i += 1,
            }
        }
        out
    }
    fn wire_reads(w: &[String]) -> (usize, usize) {
        (
            w.iter()
                .filter(|b| b.starts_with("g;thread:") || b.as_str() == "g")
                .count(),
            w.iter()
                .filter(|b| {
                    b.starts_with('p')
                        && b[1..].chars().next().is_some_and(|c| c.is_ascii_hexdigit())
                })
                .count(),
        )
    }
    /// The scripted parent and child of `peer_case`, both over Unix pairs. Returns the case's log and
    /// the whole wire the client wrote to the parent's peer.
    fn unix_peer_run(
        f: impl FnOnce(&mut MacosTraceBackend, &mut std::net::TcpStream, &mut Vec<String>),
    ) -> (Vec<String>, Vec<String>) {
        let (rsp, mut p) = unix_rsp();
        p.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut b = MacosTraceBackend::default();
        b.routed_group = true;
        let mut s = session(i32::MAX, rsp);
        s.task = Arc::new(Task(0, None, None));
        s.registers.extend((0..34).map(|i| (i * 8, 8)));
        s.breaks.insert(
            4096,
            Breakpoint {
                original: [1, 16, 0, 212],
                interposer: false,
            },
        );
        let w = park::Wait {
            wanted: 42,
            call: [4096, 7, 42, 0, 0, 0],
            ..Default::default()
        };
        s.parked.insert(tid(7, 1), w);
        b.sessions.push(s);
        let (r, _child_peer) = unix_rsp();
        let mut c = session(42, r);
        c.parent = Some(0);
        c.stopped = true;
        c.torn_down = true;
        b.sessions.push(c);
        let mut log = Vec::new();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut b, &mut p, &mut log)));
        for s in &mut b.sessions {
            s.torn_down = true;
        }
        drop(b);
        let wire = drain_wire(&mut p);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        (log, wire)
    }
    /// A T11 stop carrying every register of `context(4096)` (34 x 8 bytes).
    fn complete_t11() -> String {
        let mut a = [0u64; 34];
        a[PC] = 4096;
        a[16] = 7;
        a[0] = 42;
        let mut s = String::from("T11thread:7;");
        for (i, v) in a.iter().enumerate() {
            s.push_str(&format!("{i:02x}:{};", rsp::hex(&v.to_le_bytes())));
        }
        s
    }
    fn interrupted_log(b: &mut MacosTraceBackend, r: Result<()>, log: &mut Vec<String>) {
        log.push(format!("dispatch: {:?}", r.map_err(|e| e.to_string())));
        log.push(format!(
            "events: {:?}",
            b.events.drain(..).collect::<Vec<_>>()
        ));
        let s0 = &b.sessions[0];
        log.push(format!(
            "stopped={} owner={:?} pending={}",
            s0.stopped,
            s0.parked.keys().collect::<Vec<_>>(),
            s0.pending.len()
        ));
    }
    /// The wake path with no wire reads: the interrupt is sent, the stop polled, the deadline taken,
    /// and the stop dispatched with the handler told it was interrupted.
    fn wake_unix(
        b: &mut MacosTraceBackend,
        p: &mut std::net::TcpStream,
        stop: &str,
        log: &mut Vec<String>,
    ) {
        b.sessions[1].done = true;
        b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = true;
        log.push(format!(
            "service: {:?}",
            b.service_waiters(0).map_err(|e| e.to_string())
        ));
        log.push(format!(
            "service: {:?}",
            b.service_waiters(0).map_err(|e| e.to_string())
        ));
        packet(p, stop);
        packet(p, &context(4096));
        let s = &mut b.sessions[0];
        let Ok(Some(reply)) = s.rsp.poll(Duration::from_secs(1)) else {
            log.push("wake: no stop polled".into());
            return;
        };
        log.push(format!(
            "client flag clear at dispatch: {}",
            !s.rsp.interrupt_outstanding()
        ));
        log.push(format!(
            "wake deadline taken: {}",
            s.wake_deadline.take().is_some()
        ));
        let r = b.stop(0, reply, true);
        interrupted_log(b, r, log);
    }
    fn wake_unix_case(stop: String) -> (Vec<String>, Vec<String>) {
        unix_peer_run(|b, p, log| {
            packet(p, &context(4096));
            actions(p);
            log.push(format!(
                "first stop: {:?}",
                b.stop(0, "T14thread:7;".into(), false)
                    .map_err(|e| e.to_string())
            ));
            wake_unix(b, p, &stop, log);
        })
    }
    fn quiesce_unix_case(stop: String) -> (Vec<String>, Vec<String>) {
        unix_peer_run(|b, p, log| {
            packet(p, &stop);
            log.push(format!(
                "quiesce: {:?}",
                b.quiesce(ProcessHandle(b.sessions[0].id))
                    .map_err(|e| e.to_string())
            ));
            let Some((i, r)) = b.quiesced_stops.pop_front() else {
                log.push("quiesce: no queued stop".into());
                return;
            };
            packet(p, &context(4096));
            actions(p);
            log.push(format!(
                "client flag clear at dispatch: {}",
                !b.sessions[i].rsp.interrupt_outstanding()
            ));
            let res = b.stop(i, r, true);
            interrupted_log(b, res, log);
            wake_unix(b, p, &stop, log);
        })
    }
    /// Counts first, then the wire, then the outcome.
    fn interrupted_same_as_master(
        name: &str,
        complete: (Vec<String>, Vec<String>),
        master: (Vec<String>, Vec<String>),
    ) {
        let (clog, cwire) = complete;
        let (mlog, mwire) = master;
        eprintln!(
            "routed: {name} reads complete={:?} master={:?} wire_complete={} wire_master={}",
            wire_reads(&cwire),
            wire_reads(&mwire),
            cwire.len(),
            mwire.len()
        );
        for l in clog.iter().chain(cwire.iter()) {
            eprintln!(
                "routed: {name} log {}",
                l.chars().take(140).collect::<String>()
            );
        }
        let (c, m) = (wire_reads(&cwire), wire_reads(&mwire));
        assert_eq!(
            (m.0 - c.0.min(m.0), m.1 - c.1.min(m.1)),
            (0, 0),
            "routed: reads saved on an interrupted stop"
        );
        assert_eq!(c, m, "routed: read counts differ from master");
        assert_eq!(
            cwire, mwire,
            "routed: writes, continues or the continuing thread differ from master"
        );
        assert!(
            clog.iter()
                .filter(|l| l.starts_with("client flag clear at dispatch"))
                .all(|l| l.ends_with("true")),
            "routed: the client flag was not clear"
        );
        assert!(
            clog.iter()
                .any(|l| l.starts_with("client flag clear at dispatch")),
            "routed: no interrupted dispatch reached"
        );
        assert_eq!(
            clog, mlog,
            "routed: dispatch, events, owner or pending gates differ from master"
        );
    }
    #[test]
    fn call_floor_wake_complete_interrupted_stop_reads_as_master() {
        interrupted_same_as_master(
            "call_floor_wake_complete_interrupted_stop_reads_as_master",
            wake_unix_case(complete_t11()),
            wake_unix_case("T11thread:7;".into()),
        );
        eprintln!("routed: call_floor_wake_complete_interrupted_stop_reads_as_master verified");
    }
    #[test]
    fn call_floor_quiesce_complete_interrupted_stop_reads_as_master() {
        interrupted_same_as_master(
            "call_floor_quiesce_complete_interrupted_stop_reads_as_master",
            quiesce_unix_case(complete_t11()),
            quiesce_unix_case("T11thread:7;".into()),
        );
        eprintln!("routed: call_floor_quiesce_complete_interrupted_stop_reads_as_master verified");
    }
    #[test]
    fn call_floor_interrupted_entry_stop_reads_as_master() {
        // A non-parked thread: a complete T11 at the entry breakpoint, dispatched with the handler told
        // it was interrupted (no interrupt is outstanding at the client). It reaches the namespace entry.
        FLOOR_INTERRUPTED.with(|c| c.set(true));
        floor_same_as_master_full(
            "call_floor_interrupted_entry_stop_reads_as_master",
            "11",
            &floor_values(3, false),
            true,
            false,
            (0, 0),
            |b, thread, _, log, first| {
                log.push(format!(
                    "client flag clear at dispatch: {}",
                    !b.sessions[0].rsp.interrupt_outstanding()
                ));
                let snapshot = first.iter().find_map(|e| match e {
                    TraceEvent::SyscallEntry { registers, .. } => Some(registers.clone()),
                    _ => None,
                });
                let snapshot = snapshot.expect("routed: no namespace entry queued");
                assert!(
                    snapshot == floor_regs(&floor_values(3, false)),
                    "routed: the entry snapshot is not the stopped thread's registers"
                );
                log.push("entry snapshot: the stopped thread's registers".into());
                let regs = floor_answer_regs(b, thread, false);
                floor_log(log, "write", b.set_registers(thread, &regs));
                let resume = ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                floor_log(log, "resume", b.resume(resume.clone()));
                log.push(format!(
                    "events: {:?}",
                    b.events.drain(..).collect::<Vec<_>>()
                ));
                floor_log(log, "resume", b.resume(resume));
            },
        );
        FLOOR_INTERRUPTED.with(|c| c.set(false));
        eprintln!("routed: call_floor_interrupted_entry_stop_reads_as_master verified");
    }
    #[test]
    fn call_floor_repeated_other_key_answer() {
        // Keys other than the thread and register fields may repeat (one per
        // exception datum); the stop values are still used.
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    complete(i, h).map(|f| {
                        if i == 0 {
                            format!("medata:1;medata:2;{f}")
                        } else {
                            f
                        }
                    })
                })
            },
            false,
            false,
            |_, _| false,
        );
        floor_report("call_floor_repeated_other_key_answer", &c);
        assert_eq!(
            (c.count("g;thread:"), c.count("p")),
            (0, 0),
            "routed: register reads asked of the helper with a repeated exception field"
        );
        assert_eq!(c.count("P"), 3, "routed: x0, flags and PC change");
        assert_eq!(c.requests.len(), 4);
        floor_ends_with_one_continue(&c);
        floor_reduced(&c, 3);
        eprintln!("routed: call_floor_repeated_other_key_answer verified");
    }
    #[test]
    fn call_floor_duplicate_field_reads_as_master() {
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    complete(i, h.clone()).map(|f| if i == 0 { format!("{f}00:{h};") } else { f })
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_duplicate_field_reads_as_master", &c, false);
        eprintln!("routed: call_floor_duplicate_field_reads_as_master verified");
    }
    #[test]
    fn call_floor_wrong_width_reads_as_master() {
        let c = floor_case(
            true,
            |v| {
                floor_stop(v, |i, h| {
                    complete(i, if i == CPSR { format!("{h}00000000") } else { h })
                })
            },
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_wrong_width_reads_as_master", &c, false);
        eprintln!("routed: call_floor_wrong_width_reads_as_master verified");
    }
    #[test]
    fn call_floor_not_routed_reads_as_master() {
        let c = floor_case(
            false,
            |v| floor_stop(v, complete),
            false,
            false,
            |_, _| false,
        );
        reads_as_master("call_floor_not_routed_reads_as_master", &c, false);
        eprintln!("routed: call_floor_not_routed_reads_as_master verified");
    }
    #[test]
    fn call_floor_partial_full_read_supported_reads_as_master() {
        let c = floor_case(
            true,
            |v| floor_stop(v, |i, h| (i != 0).then(|| complete(i, h)).flatten()),
            true,
            false,
            |_, _| false,
        );
        reads_as_master(
            "call_floor_partial_full_read_supported_reads_as_master",
            &c,
            true,
        );
        eprintln!("routed: call_floor_partial_full_read_supported_reads_as_master verified");
    }
    #[test]
    fn call_floor_interrupt_clears_stop_values() {
        let c = floor_case(
            true,
            |v| floor_stop(v, complete),
            false,
            false,
            |b, thread| {
                b.sessions[0]
                    .rsp
                    .interrupt_until(crate::clock::now() + Duration::from_secs(1))
                    .unwrap();
                b.set_registers(thread, &floor_regs(&floor_values(3, false)))
                    .unwrap();
                true
            },
        );
        floor_report("call_floor_interrupt_clears_stop_values", &c);
        assert_eq!(c.count("!"), 1);
        let after = c.requests.iter().position(|r| r == "!").unwrap();
        assert_eq!(
            c.requests[after..]
                .iter()
                .filter(|r| r.starts_with("g;thread:"))
                .count(),
            1,
            "routed: the read after an interrupt asks the helper"
        );
        eprintln!("routed: call_floor_interrupt_clears_stop_values verified");
    }
    fn peer_case(f: impl FnOnce(&mut MacosTraceBackend, &mut std::net::TcpStream)) {
        let (rsp, mut p) = Rsp::retirement_test_pair();
        p.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut b = MacosTraceBackend::default();
        b.routed_group = true;
        let mut s = session(i32::MAX, rsp);
        s.task = Arc::new(Task(0, None, None));
        s.registers.extend((0..34).map(|i| (i * 8, 8)));
        s.breaks.insert(
            4096,
            Breakpoint {
                original: [1, 16, 0, 212],
                interposer: false,
            },
        );
        let w = park::Wait {
            wanted: 42,
            call: [4096, 7, 42, 0, 0, 0],
            ..Default::default()
        };
        s.parked.insert(tid(7, 1), w);
        b.sessions.push(s);
        let (r, _peer) = Rsp::retirement_test_pair();
        let mut c = session(42, r);
        c.parent = Some(0);
        c.stopped = true;
        c.torn_down = true;
        b.sessions.push(c);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut b, &mut p)));
        for s in &mut b.sessions {
            s.torn_down = true;
        }
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
    }
    /// A question about a file, and no time left for its answer.
    fn overdue(b: &mut MacosTraceBackend, own: script::Ask) {
        let regs = RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap();
        let path = BytePath::new(b"/p/asked".to_vec()).unwrap();
        b.ask_own(0, tid(7, 1), &regs, path, own).unwrap();
        b.sessions[0].script.as_mut().unwrap().expire();
    }
    fn questions() -> [script::Ask; 2] {
        let buffer = OwnBuffer {
            kind: OwnBuffer::PATH,
            address: 4096,
            before: vec![],
            twin: PathBuf::new(),
            named: 0,
        };
        let launch = crate::cache::Launch::default();
        let pid = 7;
        [
            script::Ask::Library { open: false },
            script::Ask::Own {
                pid,
                buffer,
                launch,
            },
        ]
    }
    const LATE: &str =
        "/p/asked: the run did not say within 10 seconds whether it still has this file";
    /// The answer would let the program go on. It comes too late for that.
    #[test]
    fn a_late_answer_is_named() {
        for own in questions() {
            peer_case(|b, _| {
                overdue(b, own);
                let end = b.script_reply(0, tid(7, 1), ScriptView::Base);
                assert!(end.unwrap_err().to_string().contains(LATE));
            });
        }
    }
    /// No answer comes, and the run is asked for its next event instead.
    #[test]
    fn a_missing_answer_is_named() {
        for own in questions() {
            peer_case(|b, _| {
                overdue(b, own);
                b.events.clear();
                let end = b.poll_event(Duration::from_millis(1));
                assert!(end.unwrap_err().to_string().contains(LATE));
            });
        }
    }
    fn actions(p: &mut std::net::TcpStream) {
        packet(p, "m7,8");
        packet(p, "l");
    }
    fn wire(p: &mut std::net::TcpStream, expected: &str) {
        let mut bytes = Vec::new();
        for body in expected.split(' ') {
            if body == "!" {
                bytes.push(3);
                continue;
            }
            let sum = body.bytes().fold(0u8, u8::wrapping_add);
            write!(bytes, "${body}#{sum:02x}").unwrap();
        }
        let mut got = vec![0; bytes.len()];
        p.read_exact(&mut got).unwrap();
        assert_eq!(got, bytes);
        eprintln!("routed: wire {expected}");
    }
    fn wake(b: &mut MacosTraceBackend, p: &mut std::net::TcpStream, stop: &str) {
        b.sessions[1].done = true;
        b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = true;
        assert!(!b.service_waiters(0).unwrap());
        assert!(!b.service_waiters(0).unwrap());
        wire(p, "!");
        packet(p, stop);
        if stop.starts_with("T14") {
            packet(p, stop);
        }
        packet(p, &context(b.sessions[0].parked[&tid(7, 1)].call[0]));
        let s = &mut b.sessions[0];
        let reply = s.rsp.poll(Duration::from_secs(1)).unwrap().unwrap();
        assert!(s.wake_deadline.take().is_some());
        b.stop(0, reply, true).unwrap();
        wire(p, "g;thread:7;");
        assert!(
            b.sessions[0].stopped
                && b.sessions[0].parked.len() == 1
                && b.sessions[0].pending.is_empty()
        );
    }
    /// The saved wait of thread 7 stands at code that the platform can read, so it can ask
    /// the thread a question there. Returns its entry.
    fn readable_wait(b: &mut MacosTraceBackend) -> u64 {
        static CODE: [u32; 2] = [0xd400_1001; 2];
        let pc = CODE.as_ptr() as u64;
        let s = &mut b.sessions[0];
        s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
        let saved = s.breaks.remove(&4096).unwrap();
        s.breaks.insert(pc, saved);
        s.parked.get_mut(&tid(7, 1)).unwrap().call[0] = pc;
        pc
    }
    /// The held thread 7 is asked which signals are pending on it, before the process runs.
    /// None is. Checks that question, and that the other requests are `expected`.
    fn asked_at_park(
        b: &mut MacosTraceBackend,
        p: &mut std::net::TcpStream,
        expected: &str,
        first: impl FnOnce(&mut MacosTraceBackend),
    ) {
        let pc = readable_wait(b);
        let replies = helper(p, pc, "m7,8", "vCont;c:8", |_, _| unreachable!());
        first(b);
        b.stop(0, "T05thread:7;".into(), false).unwrap();
        let mut seen = replies.join().unwrap();
        // The question begins with the read of the saved registers and ends before the
        // thread list for the resume.
        let end = seen.iter().position(|r| r == "qfThreadInfo").unwrap();
        let question: Vec<_> = seen.drain(1..end).collect();
        let at = |r: &str| question.iter().position(|q| q == r).expect(r);
        let ask = at("P10=3400000000000000;thread:7;");
        assert!(ask < at("vCont;c:7") && at("vCont;c:7") < at(&format!("Z0,{pc:x},4")));
        assert_eq!(b.sessions[0].news.old.get(&tid(7, 1)), Some(&0));
        assert_eq!(seen.join(" "), expected);
    }
    #[test]
    fn routed_park_owner_before_ready() {
        peer_case(|b, p| {
            asked_at_park(
                b,
                p,
                "g;thread:7; qfThreadInfo qsThreadInfo vCont;c:8",
                |b| b.stop(0, "T14thread:7;".into(), false).unwrap(),
            );
            wake(b, p, "T11thread:7;");
        });
        eprintln!("\nrouted: routed_park_owner_before_ready verified");
    }
    #[test]
    fn routed_park_owner_after_ready() {
        peer_case(|b, p| wake(b, p, "T14thread:7;"));
        eprintln!("\nrouted: routed_park_owner_after_ready verified");
    }
    #[test]
    fn routed_park_quiesce() {
        peer_case(|b, p| {
            packet(p, "T11thread:7;");
            b.quiesce(ProcessHandle(b.sessions[0].id)).unwrap();
            wire(p, "!");
            let (i, r) = b.quiesced_stops.pop_front().unwrap();
            asked_at_park(
                b,
                p,
                "g;thread:7; qfThreadInfo qsThreadInfo vCont;c:8",
                |b| b.stop(i, r, true).unwrap(),
            );
            wake(b, p, "T11thread:7;");
        });
        eprintln!("\nrouted: routed_park_quiesce verified");
    }
    #[test]
    fn routed_park_sibling_first() {
        peer_case(|b, p| {
            wake(b, p, "T11thread:7;");
            // A sibling's wait trap wins dispatch before the saved owner.
            // No process has this PID, so the action read must refuse before
            // the sibling can start a kernel wait, even for WNOHANG.
            b.sessions[0].id.0.native_id = (i32::MAX - 1) as u64;
            let mut regs =
                RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(4096)).unwrap())
                    .unwrap();
            set(&mut regs, 2, libc::WNOHANG as u64).unwrap();
            packet(p, &context(4096));
            let err = b.intercept(0, tid(8, 1), regs).unwrap_err();
            assert!(
                err.to_string().contains("SIGCHLD action unavailable"),
                "{err}"
            );
            assert!(b.sessions[0].pending.is_empty() && b.sessions[0].stopped);
        });
        eprintln!("\nrouted: routed_park_sibling_first verified");
    }
    fn returning(b: &mut MacosTraceBackend) {
        // The return register holds A (42); the remaining session is B.
        b.sessions[1].id.0.native_id = 43;
        let thread = tid(7, 1);
        let s = &mut b.sessions[0];
        s.parked.remove(&thread).unwrap();
        let entry_breakpoint = s.breaks.remove(&4096).unwrap();
        s.breaks.insert(4100, entry_breakpoint.clone());
        s.pending.insert(
            thread,
            Pending {
                terminal: None,
                forwarded: None,
                keep: false,
                thread,
                creation: None,
                entry: 4096,
                gate: 4100,
                entry_breakpoint,
                kind: ReturnKind::WaitAfterSignal { handler_sp: None },
                hardware: false,
            },
        );
    }
    /// The handler of a late call begins inside a wait of its own thread. Before it runs, Umbra
    /// asks what is installed, and the window of that wait is open again after the answer. With
    /// another handler, flags or mask the run ends, and also when nothing can be asked.
    #[test]
    fn routed_park_late_inside() {
        const HANDLER: usize = 0x1000;
        let restart = libc::SA_RESTART;
        let changed = Err("another handler is installed");
        let mut wrong = Vec::new();
        for (name, armed, installed, expected) in [
            ("same", true, (HANDLER, 0, restart), Ok(())),
            ("handler", true, (HANDLER + 4, 0, restart), changed),
            ("flags", true, (HANDLER, 0, 0), changed),
            ("mask", true, (HANDLER, 1, restart), changed),
            (
                "no answer",
                false,
                (HANDLER, 0, restart),
                Err("could not learn which handler"),
            ),
        ] {
            let mut memory = vec![0u32; 4096];
            let at = memory.as_mut_ptr();
            let mut found = Ok(());
            peer_case(|b, p| {
                let owner = tid(7, 1);
                let pc = readable_wait(b);
                let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
                let s = &mut b.sessions[0];
                s.news.routed = true;
                s.stopped = true;
                s.thread = owner;
                s.parked.clear();
                // This process has a SIGCHLD handler.
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.scratch.push((at as u64 + 16, 4096, 0));
                let forwarded = Some((4096, 4100, 4096, 64));
                let armed_call = s.breaks[&pc].clone();
                // The gate is on an instruction that is no call.
                let gate = Breakpoint {
                    original: [0; 4],
                    interposer: false,
                };
                s.breaks.insert(4100, gate);
                if !armed {
                    s.breaks.remove(&pc);
                }
                s.pending.insert(
                    owner,
                    Pending {
                        terminal: None,
                        forwarded,
                        keep: false,
                        thread: owner,
                        creation: None,
                        entry: 4096,
                        gate: 4100,
                        entry_breakpoint: armed_call,
                        kind: ReturnKind::Wait,
                        hardware: false,
                    },
                );
                s.begins_late_with(HANDLER as u64, 0, restart);
                s.stopped = false;
                let mut end = s.go("vCont;c:7");
                if let Some(ReturnKind::LostHandler { address, .. }) =
                    s.pending.get(&owner).map(|w| &w.kind)
                {
                    // SAFETY: a zero `sigaction` is valid, and the answer has its place in `memory`.
                    unsafe {
                        let mut action: libc::sigaction = std::mem::zeroed();
                        action.sa_sigaction = installed.0;
                        action.sa_mask = installed.1;
                        action.sa_flags = installed.2;
                        (*address as *mut libc::sigaction).write_volatile(action);
                    }
                    end = b.stop(0, "T05thread:7;".into(), false);
                }
                let s = &mut b.sessions[0];
                found = end.map_err(|e| e.to_string());
                if found.is_ok() {
                    let window = s.pending.get(&owner).expect("the wait's window");
                    assert_eq!((window.entry, window.forwarded), (4096, forwarded));
                }
                s.rsp.test_close();
                replies.join().unwrap();
            });
            let right = match (&found, expected) {
                (Ok(()), Ok(())) => true,
                (Err(e), Err(reason)) => e.contains(reason),
                _ => false,
            };
            if !right {
                wrong.push(format!("{name}: {found:?}, not {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_late_inside verified");
    }
    /// Which calls another thread's handler can run beside, the reason for each other one, and
    /// that every thread beside a call runs with it until it comes to a call of its own.
    #[test]
    fn routed_park_beside_call() {
        peer_case(|b, _| {
            returning(b);
            let (caller, first, second) = (tid(7, 1), tid(8, 1), tid(9, 1));
            let s = &mut b.sessions[0];
            let window = |s: &Session, device| s.pending[&caller].waits_for(device);
            let starts = Some("that call starts, replaces or waits for a program");
            assert_eq!(window(s, false), starts);
            s.pending.get_mut(&caller).unwrap().kind = ReturnKind::Syscall;
            assert_eq!(window(s, false), None);
            assert_eq!(window(s, true), Some("that call opens a device"));
            s.pending.get_mut(&caller).unwrap().forwarded = Some((4096, 4100, 0, 64));
            let handler = "the thread of that call runs a signal handler during it";
            assert_eq!(window(s, false), Some(handler));
            s.pending.get_mut(&caller).unwrap().forwarded = None;
            s.news.beside(first);
            s.news.beside(second);
            assert_eq!(s.beside_call(caller), [first, second]);
            assert_eq!(s.beside_call(first), []);
            let pc = *s.breaks.keys().next().unwrap();
            assert!(s.waits_beside(first, pc) && !s.waits_beside(caller, pc));
            assert_eq!(s.beside_call(caller), [second]);
            assert!(s.ends_apart() && !s.ends_apart());
            // Every call that waits has a reason, whoever took the signal.
            let why = |s: &Session, whole, took: &[_], signal| {
                let waits = s.waits_behind(caller, whole, took, signal);
                waits.into_iter().map(|w| w.2).collect::<Vec<_>>()
            };
            let unclear = "it or another held thread took the signal, and Umbra cannot tell which";
            let unseen = "it took the signal, and no stop showed that";
            assert_eq!(why(s, None, &[first], true), [unseen]);
            assert_eq!(why(s, None, &[first, second], true), [unclear; 2]);
            assert_eq!(why(s, Some(handler), &[first], true), [handler]);
            assert_eq!(why(s, None, &[], true), [""; 0]);
            s.lose(second).unwrap();
            let first_come = "another held thread has taken a signal that comes first";
            assert_eq!(why(s, None, &[], true), [first_come]);
            let asleep = "it could not be woken during that call";
            assert_eq!(why(s, None, &[], false), [asleep]);
            let more = "it took one more signal, and no stop showed that";
            assert_eq!(why(s, None, &[second], true)[0], more);
            // Its call was on its way when it was held. It waits, unless it runs beside the call.
            s.news.on_its_way(second);
            let sent = "the signal was sent again, and the thread was held before it took it";
            assert_eq!(why(s, None, &[], false), [sent]);
            s.news.beside(second);
            assert_eq!(why(s, None, &[], false), [""; 0]);
            assert!(s.ends_apart());
            // The call begins again only while a thread runs beside it.
            assert!(s.begins_again(caller, 4096).is_ok());
            s.news.beside(first);
            assert!(s.begins_again(caller, 4100).is_ok() && s.begins_again(first, 4096).is_ok());
            let again = s.begins_again(caller, 4096).unwrap_err().to_string();
            assert!(
                again.contains("begins again while another thread"),
                "{again}"
            );
        });
        eprintln!("\nrouted: routed_park_beside_call verified");
    }
    /// Two calls that one thread is owed wait behind another thread's open call. Each has its own
    /// notice after a second, once.
    #[test]
    fn routed_park_notice_each() {
        let start = Instant::now();
        let result = std::panic::catch_unwind(|| {
            peer_case(|b, _| {
                returning(b);
                let (caller, owed) = (tid(7, 1), tid(8, 1));
                let s = &mut b.sessions[0];
                s.pending.get_mut(&caller).unwrap().kind = ReturnKind::Syscall;
                let due = |s: &mut Session, after: Duration| {
                    at_time(start + after);
                    let waits = s.waits_behind(caller, None, &[], false);
                    s.due_notices(caller, waits).len()
                };
                s.lose(owed).unwrap();
                assert_eq!(due(s, Duration::ZERO), 0);
                // It runs on and loses another one. That is a call of its own.
                s.gives("c").unwrap();
                s.lose(owed).unwrap();
                let half = Duration::from_millis(500);
                let seen = [half, 2 * half, 3 * half, 6 * half].map(|after| due(s, after));
                assert_eq!(seen, [0, 1, 1, 0]);
            })
        });
        crate::clock::SCRIPT.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        eprintln!("\nrouted: routed_park_notice_each verified");
    }
    /// This system has the stubs on which the check points for `sigwait` go.
    #[test]
    fn routed_park_sigwait_stubs() {
        let found = park::SigwaitStubs::find().found();
        assert!(found.as_ref().is_ok_and(|n| *n >= 1), "{found:?}");
        eprintln!("\nrouted: routed_park_sigwait_stubs verified");
    }
    /// The set as the check point sees it. What it cannot read is left to the kernel.
    #[test]
    fn routed_park_sigwait_sets() {
        peer_case(|b, _| {
            let s = &mut b.sessions[0];
            s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
            let set = 1u32 << 29 | 1 << 19;
            assert_eq!(s.sigwait_set(&set as *const u32 as u64), Some(set));
            assert_eq!(
                [0, 1, u64::MAX - 4095].map(|at| s.sigwait_set(at)),
                [None; 3]
            );
        });
        eprintln!("\nrouted: routed_park_sigwait_sets verified");
    }
    /// `sigwait` may take a lost signal only while the program cannot know that it had come: no
    /// child for which that signal itself can stand is collected.
    #[test]
    fn routed_park_sigwait_settles() {
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Ends(usize),
            Collected(usize),
            Lost(u64),
            /// It is sent again, and the thread runs on with it pending.
            Sent(u64),
            Called(u64),
        }
        use Step::*;
        let cases: [(&str, &[Step], bool); 11] = [
            ("one child", &[Ends(0), Lost(7)], true),
            ("collected", &[Ends(0), Lost(7), Collected(0)], false),
            (
                "collected before the loss",
                &[Ends(0), Collected(0), Ends(1), Lost(7)],
                false,
            ),
            (
                "another child is there",
                &[Ends(0), Lost(7), Collected(0), Ends(1)],
                false,
            ),
            (
                "another child is gone",
                &[Ends(0), Lost(7), Ends(1), Collected(1)],
                true,
            ),
            ("two children", &[Ends(0), Ends(1), Lost(7)], true),
            (
                "one of two",
                &[Ends(0), Ends(1), Lost(7), Collected(0)],
                false,
            ),
            (
                "joined later",
                &[Ends(0), Lost(7), Sent(7), Ends(1), Lost(7), Collected(1)],
                false,
            ),
            (
                "another thread",
                &[Ends(0), Lost(7), Ends(1), Lost(8), Collected(1)],
                false,
            ),
            (
                "a call before",
                &[Ends(0), Lost(7), Called(7), Collected(0), Ends(1), Lost(7)],
                true,
            ),
            ("sent by the program", &[Lost(7)], false),
        ];
        let mut wrong = Vec::new();
        for (name, steps, expected) in cases {
            let mut settles = None;
            peer_case(|b, _| {
                let s = &mut b.sessions[0];
                s.id.0.native_id = u64::from(std::process::id());
                let mut kids = [0; 2].map(|_| {
                    let mut kid = std::process::Command::new("/bin/cat");
                    let pipe = std::process::Stdio::piped;
                    kid.stdin(pipe()).stdout(pipe()).spawn().unwrap()
                });
                kids.iter().for_each(|kid| s.knows_child(kid.id() as i32));
                for step in steps {
                    match *step {
                        Ends(i) => {
                            drop(kids[i].stdin.take());
                            let pid = kids[i].id() as i32;
                            let ended = |l| matches!(l, Lookup::Found { status: SZOMB, .. });
                            while !ended(lookup(pid)) {
                                std::thread::yield_now();
                            }
                            s.look_at_ends().unwrap();
                        }
                        Collected(i) => assert!(kids[i].wait().unwrap().success()),
                        Lost(t) => s.lose(tid(t, 1)).unwrap(),
                        Sent(t) => s.sent_and_ran(tid(t, 1)),
                        Called(t) => s.news.called(tid(t, 1), park::Notice::None),
                    }
                }
                settles = Some(s.can_settle());
                for mut kid in kids {
                    drop(kid.stdin.take());
                    kid.wait().unwrap();
                }
            });
            if settles != Some(expected) {
                wrong.push(format!("{name}: {settles:?}, not {expected}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_sigwait_settles verified");
    }
    #[test]
    fn routed_park_handler_stop() {
        peer_case(|b, p| {
            b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
            packet(p, &context(8192));
            b.stop(0, "T05thread:8;".into(), false).unwrap();
            // Only the handler goes on; the sibling stays held.
            wire(p, "g;thread:8; vCont;c:7");
        });
        eprintln!("\nrouted: routed_park_handler_stop verified");
    }

    /// Thread 7 is asked a question in its own window when thread 8, at an armed entry, stops
    /// with SIGCHLD, and the wait is ready by then. That stop is no call of thread 8: only
    /// the window's owner goes on, and the handler's call is owed.
    #[test]
    fn routed_park_notice_beside_question() {
        peer_case(|b, p| {
            // This process has a handler, so the call for the signal is owed after that.
            b.sessions[0].id.0.native_id = (i32::MAX - 2) as u64;
            let pc = readable_wait(b);
            let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
            b.stop(0, "T05thread:8;".into(), false).unwrap();
            let entry = b.sessions[0].pending[&tid(7, 1)].entry_breakpoint.clone();
            b.sessions[0].breaks.insert(8192, entry);
            let open = |b: &MacosTraceBackend| {
                let window = b.sessions[0].pending.get(&tid(7, 1)).map(|w| &w.kind);
                b.sessions[0].pending.len() == 1
                    && matches!(window, Some(ReturnKind::WaiterPending { .. }))
            };
            assert!(open(b));
            b.sessions[1].done = true;
            b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = true;
            let end = b.stop(0, "T14thread:8;".into(), false);
            b.sessions[0].rsp.test_close();
            let seen = replies.join().unwrap();
            end.unwrap();
            assert!(open(b) && b.sessions[0].entry.is_empty() && b.events.is_empty());
            assert!(b.sessions[0].news.notice == park::Notice::Lost);
            let runs: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
            assert_eq!(runs, ["vCont;c:7", "vCont;c:7"], "{seen:?}");
        });
        eprintln!("\nrouted: routed_park_notice_beside_question verified");
    }
    /// Another stop came before the answer to this platform's interrupt. The interrupt's own
    /// stop follows at the next resume, on the held first thread. Any other SIGSTOP there
    /// still ends the run.
    #[test]
    fn routed_park_late_interrupt() {
        for own in [true, false] {
            peer_case(|b, p| {
                let pc = readable_wait(b);
                let s = &mut b.sessions[0];
                s.news.old.insert(tid(7, 1), 0);
                s.news.own = own.then_some((tid(7, 1), false));
                s.time_known(tid(7, 1));
                let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
                b.stop(0, "T14thread:8;".into(), true).unwrap();
                let end = b.stop(0, "T11thread:7;".into(), false);
                b.sessions[0].rsp.test_close();
                let seen = replies.join().unwrap();
                if own {
                    end.unwrap();
                    let runs: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
                    assert_eq!(runs, ["vCont;c:8", "vCont;c:8"], "{seen:?}");
                } else {
                    let end = end.unwrap_err().to_string();
                    assert!(end.contains("park: unexpected owner stop 17"), "{end}");
                }
            });
        }
        eprintln!("\nrouted: routed_park_late_interrupt verified");
    }

    /// The look before a resume reads registers after the caller marked the
    /// program as running, and leaves that mark as it was.
    #[test]
    fn routed_park_resume_look() {
        peer_case(|b, p| {
            for stopped in [false, true] {
                packet(p, &context(4096));
                b.sessions[0].stopped = stopped;
                let limit = crate::clock::now() + STOP_BUDGET;
                actions(p);
                let given = b.sessions[0].unseen(Some(tid(8, 1)), limit, "c").unwrap();
                wire(p, "g;thread:8; qfThreadInfo qsThreadInfo");
                let given = given.expect("the same resume gives the signal");
                assert!(given.contains("C14:8"), "{given}");
                assert_eq!(b.sessions[0].stopped, stopped);
            }
        });
        eprintln!("\nrouted: routed_park_resume_look verified");
    }

    /// An address inside the signal trampoline, which has no public symbol: this thread's own
    /// frames while it runs a handler.
    fn trampoline() -> u64 {
        static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        static FOUND: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        extern "C" fn on_signal(_: i32) {
            let mut frames = [std::ptr::null_mut(); 16];
            // SAFETY: a writable array of its own length.
            let count = unsafe { libc::backtrace(frames.as_mut_ptr(), 16) };
            let inside = |f: &&*mut libc::c_void| in_signal_trampoline(**f as u64);
            if let Some(f) = frames[..count as usize].iter().find(inside) {
                SEEN.store(*f as u64, Ordering::SeqCst);
            }
        }
        *FOUND.get_or_init(|| {
            // SAFETY: an ignored-by-default signal, handled for one raise on this thread.
            unsafe {
                let before = libc::signal(libc::SIGWINCH, on_signal as *const () as usize);
                libc::raise(libc::SIGWINCH);
                libc::signal(libc::SIGWINCH, before);
            }
            let seen = SEEN.load(Ordering::SeqCst);
            assert_ne!(seen, 0);
            seen
        })
    }

    /// Threads 7 and 8 wait, and thread 7 runs its SIGCHLD handler. Thread 8 is in its window
    /// at `entry`, whose gate follows. Returns the entry.
    fn second_waiter(
        b: &mut MacosTraceBackend,
        kind: impl FnOnce(RegisterSet) -> ReturnKind,
    ) -> u64 {
        static CODE: [u32; 2] = [0xd400_1001; 2];
        let pc = CODE.as_ptr() as u64;
        let (first, second) = (tid(7, 1), tid(8, 1));
        let s = &mut b.sessions[0];
        // This process has a SIGCHLD handler.
        s.id.0.native_id = (i32::MAX - 2) as u64;
        let entry_breakpoint = s.breaks.remove(&4096).unwrap();
        s.breaks.insert(pc + 4, entry_breakpoint.clone());
        s.parked.get_mut(&first).unwrap().handler_sp = Some(64);
        s.parked.get_mut(&first).unwrap().call[0] = pc;
        let wait = park::Wait {
            wanted: 43,
            call: [pc, 7, 42, 0, 0, 0],
            inner: Some(false),
            ..Default::default()
        };
        s.parked.insert(second, wait);
        s.news.old.extend([(first, 0), (second, 0)]);
        let original =
            RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(pc)).unwrap()).unwrap();
        s.pending.insert(
            second,
            Pending {
                terminal: None,
                forwarded: None,
                keep: false,
                thread: second,
                creation: None,
                entry: pc,
                gate: pc + 4,
                entry_breakpoint,
                kind: kind(original),
                hardware: false,
            },
        );
        pc
    }
    /// The platform sends thread 8 its own SIGCHLD while the handler of thread 7 is open. That
    /// stop is the call itself, so thread 8 goes one step to its handler. `woken`: its wait
    /// was taken out for the answer first.
    #[test]
    fn routed_park_own_notice() {
        for woken in [false, true] {
            peer_case(|b, p| {
                // SAFETY: take two extra send references, one for Task and
                // one for the targeted delivery's deallocation.
                let port = unsafe {
                    let port = mach_task_self();
                    let right = mach2::port::MACH_PORT_RIGHT_SEND;
                    assert_eq!(
                        mach2::mach_port::mach_port_mod_refs(port, port, right, 2),
                        0
                    );
                    port
                };
                b.sessions[0].task = Arc::new(Task(port, None, None));
                let pc = second_waiter(b, |original| ReturnKind::AwaitChildSignal {
                    original,
                    port,
                });
                let second = tid(8, 1);
                if woken {
                    b.sessions[0].parked.remove(&second);
                }
                let mut sent = rsp::unhex(&context(pc + 4)).unwrap();
                sent[..8].fill(0);
                packet(p, &rsp::hex(&sent));
                packet(p, &context(pc));
                packet(p, "OK");
                packet(p, "OK");
                b.stop(0, "T14thread:8;".into(), false).unwrap();
                let s = &b.sessions[0];
                assert!(
                    s.pending.is_empty() && s.news.notice != park::Notice::Lost,
                    "the platform's own SIGCHLD was put off: woken={woken}"
                );
                assert!(s.parked[&second].handler_sp.is_some() && s.frame.is_some());
                let gate = pc + 4;
                wire(
                    p,
                    &format!("g;thread:8; g;thread:8; z0,{gate:x},4 Z0,{pc:x},4 vCont;S14:8"),
                );
            });
        }
        eprintln!("\nrouted: routed_park_own_notice verified");
    }
    /// The same two threads. Thread 8 takes another SIGCHLD at each of the platform's questions
    /// before that send. The call stays owed, and only the window's owner goes on.
    #[test]
    fn routed_park_notice_in_question() {
        for question in 0..5 {
            peer_case(|b, p| {
                b.sessions[0].task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
                let pc = second_waiter(b, |original| match question {
                    0 => ReturnKind::ChildAction {
                        original,
                        address: 64,
                    },
                    1 => ReturnKind::WaiterMask {
                        original,
                        address: 64,
                    },
                    2 => ReturnKind::WaiterPort { original },
                    3 => ReturnKind::SignalAction {
                        original,
                        address: 64,
                    },
                    // The send is set up and was not made yet.
                    _ => ReturnKind::AwaitChildSignal { original, port: 0 },
                });
                packet(p, &context(pc));
                b.stop(0, "T14thread:8;".into(), false).unwrap();
                wire(p, "g;thread:8; vCont;c:8");
                let s = &b.sessions[0];
                assert!(s.news.notice == park::Notice::Lost, "question {question}");
                assert!(s.pending.len() == 1 && s.parked.len() == 2);
            });
        }
        eprintln!("\nrouted: routed_park_notice_in_question verified");
    }
    /// The SIGCHLD handler of thread 7 is open and thread 8 waits outside any handler. Only
    /// the handler goes on: thread 8's child runs, or has ended with no call owed, or a call is
    /// owed that thread 8 blocks.
    #[test]
    fn routed_park_held_beside_handler() {
        for (ready, blocked, owed) in [
            (false, None, false),
            (true, None, false),
            (false, Some(true), true),
            (true, Some(true), true),
        ] {
            peer_case(|b, p| {
                second_waiter(b, |original| ReturnKind::WaiterPort { original });
                let s = &mut b.sessions[0];
                s.pending.clear();
                let wait = s.parked.get_mut(&tid(8, 1)).unwrap();
                (wait.ready, wait.blocked) = (ready, blocked);
                if owed {
                    s.news.notice = park::Notice::Due;
                }
                s.stopped = true;
                actions(p);
                s.continue_run().unwrap();
                wire(p, "qfThreadInfo qsThreadInfo vCont;c:7");
            });
        }
        eprintln!("\nrouted: routed_park_held_beside_handler verified");
    }
    /// Threads 7 and 9 wait, and the SIGCHLD handler of 7 is open. Thread 8 took SIGUSR1 before.
    /// Whether that handler is still open follows from the thread's registers and frames now, on
    /// any stack. Only then does thread 8 run too.
    #[test]
    fn routed_park_handler_state() {
        let inside = trampoline();
        // Frame records of thread 8. Its normal stack is the middle part. The signal came at
        // word 88, in a function with its record at 90, and with 8200 in x30.
        let mut memory = [0u64; 128];
        let at = |memory: &[u64; 128], word: usize| memory[word..].as_ptr() as u64;
        let mut record = |word: usize, next: Option<usize>, back: u64| {
            memory[word] = next.map_or(0, |n| at(&memory, n));
            memory[word + 1] = back;
        };
        record(110, None, 8192); // the thread's first function
        record(90, Some(110), 8192); // the interrupted function
        record(86, Some(90), 8200); // one that it calls after the handler
        record(70, Some(90), 8200); // the trampoline, on the same stack
        record(68, Some(70), inside); // a handler
        record(60, Some(70), 8192); // a function called by a handler with no record
        record(50, Some(68), 8192); // the trampoline again, for a signal in that handler
        record(48, Some(50), inside); // the second handler
        record(6, Some(90), 8200); // the trampoline on a stack below the normal one
        record(4, Some(6), inside);
        record(122, Some(90), 8200); // and on one above it
        record(120, Some(122), inside);
        let place = |word| at(&memory, word);
        let cases = [
            ("returned, in a deeper call", 8192, 20, 90, 0, false),
            ("returned, in a new call there", 8192, 84, 86, 0, false),
            ("left for good, at the same depth", 8192, 100, 110, 0, false),
            ("open", 8192, 66, 68, 0, true),
            ("open, in a leaf function", 8192, 67, 70, inside, true),
            ("open, at the trampoline", inside, 70, 90, 8200, true),
            ("open, with no record", 8192, 64, 70, 8192, true),
            ("open, with no record, in a call", 8192, 58, 60, 0, true),
            ("a second one open inside it", 8192, 46, 48, 0, true),
            ("open on a stack below", 8192, 2, 4, 0, true),
            ("open on a stack above", 8192, 118, 120, 0, true),
            ("open there, with no record", 8192, 116, 122, 8192, true),
            ("open, before a call", 4096, 67, 70, inside, true),
        ];
        let mut wrong = Vec::new();
        for (state, pc, sp, fp, lr, runs) in cases {
            peer_case(|b, p| {
                let registers = |pc: u64, sp: u64, fp: u64, lr: u64| {
                    let mut all = rsp::unhex(&context(pc)).unwrap();
                    for (register, value) in [(29, fp), (30, lr), (31, sp)] {
                        all[register * 8..][..8].copy_from_slice(&value.to_le_bytes());
                    }
                    rsp::hex(&all)
                };
                b.sessions[0].task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
                packet(p, &registers(8196, place(88), place(90), 8200));
                b.stop(0, "T1ethread:8;".into(), false).unwrap();
                wire(p, "g;thread:8;");
                let s = &mut b.sessions[0];
                s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                let wait = park::Wait {
                    inner: Some(false),
                    ..Default::default()
                };
                s.parked.insert(tid(9, 1), wait);
                packet(p, "m7,8,9");
                packet(p, "l");
                packet(p, &registers(pc, place(sp), place(fp), lr));
                let list = b.sessions[0].sibling_actions(None);
                let wanted = if runs { "vCont;c:7;c:8" } else { "vCont;c:7" };
                eprintln!("routed: handler {state}: {list:?}");
                if !list
                    .as_ref()
                    .is_ok_and(|list| list.as_deref() == Some(wanted))
                {
                    wrong.push(format!("{state}: {list:?}"));
                }
            });
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_handler_state verified");
    }

    /// One thread waits, and its SIGCHLD handler is open. Thread 8 comes to a call. The call's
    /// return window would hold that handler, so the call waits: it is not dispatched, and
    /// only the handler goes on.
    #[test]
    fn routed_park_call_waits() {
        let mut wrong = Vec::new();
        for before in BEFORE {
            peer_case(|b, p| {
                earlier(b, p, before);
                b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                packet(p, &context(4096));
                let end = b.stop(0, "T05thread:8;".into(), false);
                let s = &b.sessions[0];
                if end.is_err()
                    || s.parked.len() != 1
                    || !s.pending.is_empty()
                    || !b.events.is_empty()
                {
                    wrong.push(format!("{before:?}: {end:?}"));
                    return;
                }
                wire(p, "g;thread:8; vCont;c:7");
            });
        }
        assert!(
            wrong.is_empty(),
            "the call was dispatched beside the handler: {wrong:#?}"
        );
        eprintln!("\nrouted: routed_park_call_waits verified");
    }
    /// A handler of this thread has begun.
    fn started(s: &mut Session, thread: ThreadId) {
        let regs = rsp::unhex(&context(8192)).unwrap();
        let regs = RegisterSet::new(Architecture::Aarch64, regs).unwrap();
        s.handler_starts(thread, &regs, false).unwrap();
    }
    const BEFORE: [&str; 3] = ["", "a signal at the wait", "a signal, then exec"];
    /// What came before the only wait there is now, of thread 7: an ordinary signal at that
    /// wait, or at a wait of the program that ran in this process before.
    fn earlier(b: &mut MacosTraceBackend, p: &mut std::net::TcpStream, before: &str) {
        if before.is_empty() {
            return;
        }
        let waiter = tid(7, 1);
        b.sessions[0].id.0.native_id = (i32::MAX - 2) as u64;
        b.sessions[0].news.begun.insert(waiter);
        packet(p, &context(4096));
        b.stop(0, "T1ethread:7;".into(), false).unwrap();
        wire(p, "g;thread:7; vCont;S1e:7");
        let s = &mut b.sessions[0];
        s.frame = None;
        if before.ends_with("exec") {
            s.forget();
        }
        let wait = park::Wait {
            wanted: 42,
            call: [4096, 7, 42, 0, 0, 0],
            ..Default::default()
        };
        s.parked.insert(waiter, wait);
    }
    /// One thread waits, and its SIGCHLD handler is open. Thread 8 is inside its own handler. It
    /// stays held, as on master: it could take something that the SIGCHLD handler needs, and
    /// then come to a call. `before`: the wait had an ordinary signal, or another program ran.
    #[test]
    fn routed_park_handler_alone() {
        let inside = trampoline();
        let mut wrong = Vec::new();
        for before in BEFORE {
            peer_case(|b, p| {
                let waiter = tid(7, 1);
                earlier(b, p, before);
                let s = &mut b.sessions[0];
                s.stopped = true;
                s.parked.get_mut(&waiter).unwrap().handler_sp = Some(64);
                started(s, tid(8, 1));
                actions(p);
                let mut regs = rsp::unhex(&context(8192)).unwrap();
                regs[30 * 8..][..8].copy_from_slice(&inside.to_le_bytes());
                packet(p, &rsp::hex(&regs));
                let list = s.run_packet(None).unwrap().unwrap();
                eprintln!("routed: one wait, before: {before:?}: {list}");
                if list != "vCont;c:7" {
                    wrong.push(format!("{before:?}: {list}"));
                }
            });
        }
        assert!(wrong.is_empty(), "thread 8 runs beside it: {wrong:#?}");
        eprintln!("\nrouted: routed_park_handler_alone verified");
    }
    /// Threads 7 and 9 wait, and the SIGCHLD handler of 7 is open. Thread 8 is in a handler that
    /// keeps its way back outside the chain of frame records, so the chain ends in it. That does
    /// not show that the handler is over: the run ends and names the thread and the cause. So it
    /// does for a chain that is not valid or too long. For thread 7 itself the same frames do
    /// not show a long jump out of its handler.
    #[test]
    fn routed_park_handler_hidden() {
        // One record of a handler, the record of the interrupted function, and a chain with a
        // record on each of more than 1024 pages.
        let mut memory = vec![0u64; 1030 * 2048];
        for i in 0..1028 {
            memory[8 + 2048 * i] = memory[8 + 2048 * (i + 1)..].as_ptr() as u64;
        }
        let place = |word: usize| memory[word..].as_ptr() as u64;
        let registers = |pc: u64, sp: u64, fp: u64| {
            let mut all = rsp::unhex(&context(pc)).unwrap();
            for (register, value) in [(29, fp), (30, 8192), (31, sp)] {
                all[register * 8..][..8].copy_from_slice(&value.to_le_bytes());
            }
            rsp::hex(&all)
        };
        // The same chain, with each record across the end of its page.
        let mut across = vec![0u64; 1032 * 2048];
        let end = 2047 - across.as_ptr() as usize % 16384 / 8;
        for i in 0..1028 {
            across[end + 2048 * i] = across[end + 2048 * (i + 1)..].as_ptr() as u64;
        }
        for (fp, cause) in [
            (
                across[end..].as_ptr() as u64,
                "its frames are on more than 1024 pages",
            ),
            (place(0), "its frames end before the place"),
            (9, "a frame record is not valid"),
            (place(8), "its frames are on more than 1024 pages"),
        ] {
            peer_case(|b, p| {
                b.sessions[0].task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
                packet(p, &registers(8192, place(2) - 16, place(2)));
                b.stop(0, "T1ethread:8;".into(), false).unwrap();
                wire(p, "g;thread:8;");
                let s = &mut b.sessions[0];
                s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                let wait = park::Wait {
                    inner: Some(false),
                    ..Default::default()
                };
                s.parked.insert(tid(9, 1), wait);
                packet(p, "m7,8,9");
                packet(p, "l");
                packet(p, &registers(8192, place(0) - 4096, fp));
                let end = s.sibling_actions(None);
                assert!(
                    end.as_ref().is_err_and(|e| {
                        let e = e.to_string();
                        e.contains("cannot tell whether thread 8 is in a signal handler")
                            && e.contains(cause)
                    }),
                    "thread 8 is held with no reason: {end:?}"
                );
            });
        }
        peer_case(|b, p| {
            let s = &mut b.sessions[0];
            s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
            started(s, tid(7, 1));
            s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(place(2));
            packet(p, &registers(4096, place(0) - 4096, place(0)));
            let end = b.stop(0, "T05thread:7;".into(), false).unwrap_err();
            let end = end.to_string();
            assert!(
                end.contains("traced call during SIGCHLD handler"),
                "taken for a long jump: {end}"
            );
        });
        eprintln!("\nrouted: routed_park_handler_hidden verified");
    }
    /// One thread waits, and its SIGCHLD handler runs alone. Shortly before the limit nothing
    /// happens. At the limit the run ends if a held thread stands at a call, or is or may be in
    /// a handler of its own. A thread that is held elsewhere gives no reason.
    ///
    /// The end is false when the handler needs no other thread and is only slow: this test
    /// cannot tell the two apart, and neither can the platform.
    #[test]
    fn routed_park_alone_limit() {
        let inside = trampoline();
        for (pc, lr, taken, wanted) in [
            (4096, 0, false, "held at its traced call 6;"),
            (8192, inside, true, "held inside its own signal handler;"),
            (
                8192,
                0,
                true,
                "held perhaps inside its own signal handler (",
            ),
            (8192, 0, false, ""),
        ] {
            alone_case(taken, |s, start| {
                at_time(start + STOP_BUDGET - Duration::from_millis(1));
                park::SHOWN.set(Some(vec![[7, 0, 8192, 0, 0, 0], [8, 6, pc, 64, 9, lr]]));
                s.check_alone().unwrap();
                at_time(start + STOP_BUDGET);
                let end = s.check_alone();
                if wanted.is_empty() {
                    // However often the threads are looked at.
                    end.unwrap();
                    at_time(start + 9 * STOP_BUDGET);
                    park::SHOWN.set(Some(vec![[7, 0, 8192, 0, 0, 0], [8, 6, pc, 64, 9, lr]]));
                    return s.check_alone().unwrap();
                }
                let end = end.unwrap_err().to_string();
                eprintln!("routed: {end}");
                for part in ["waiting thread 7", "limit of 5.0 s", "thread 8 is", "#242"] {
                    assert!(end.contains(part), "{part}: {end}");
                }
                assert!(end.contains(wanted), "{wanted}: {end}");
            });
        }
        eprintln!("\nrouted: routed_park_alone_limit verified");
    }
    /// The handler ends shortly before the limit, or a second wait is there: no limit is left.
    /// A later handler has its own.
    #[test]
    fn routed_park_alone_in_time() {
        for ends in [true, false] {
            alone_case(true, |s, start| {
                let late = start + STOP_BUDGET - Duration::from_millis(1);
                at_time(late);
                s.check_alone().unwrap();
                let owner = tid(7, 1);
                s.stopped = true;
                if ends {
                    let regs = rsp::unhex(&context(4096)).unwrap();
                    let regs = RegisterSet::new(Architecture::Aarch64, regs).unwrap();
                    s.parked.get_mut(&owner).unwrap().handler_sp = None;
                    s.handler_ended(owner, &regs).unwrap();
                } else {
                    s.parked.insert(tid(8, 1), park::Wait::default());
                    // Thread 8 waits too now, and its frames do not tell where it does.
                    s.run_packet(None).unwrap_err();
                }
                s.stopped = false;
                at_time(start + 2 * STOP_BUDGET);
                park::SHOWN.set(Some(vec![[8, 6, 4096, 0, 0, 0]]));
                s.check_alone().unwrap();
                assert!(park::SHOWN.take().is_some(), "the threads were looked at");
                if ends {
                    s.parked.get_mut(&owner).unwrap().handler_sp = Some(64);
                    s.run_packet(None).unwrap();
                    at_time(start + 3 * STOP_BUDGET - Duration::from_millis(1));
                    park::SHOWN.set(Some(vec![[8, 6, 4096, 0, 0, 0]]));
                    s.check_alone().unwrap();
                    at_time(start + 3 * STOP_BUDGET);
                    s.check_alone().unwrap_err();
                }
            });
        }
        eprintln!("\nrouted: routed_park_alone_in_time verified");
    }
    fn at_time(now: Instant) {
        crate::clock::SCRIPT.set(Some((now, now)));
    }
    /// Thread 7's handler begins to run alone at the given time. `taken`: thread 8 took a
    /// signal before that.
    fn alone_case(taken: bool, f: impl FnOnce(&mut Session, Instant)) {
        let start = Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            peer_case(|b, p| {
                at_time(start);
                let s = &mut b.sessions[0];
                if taken {
                    started(s, tid(8, 1));
                }
                s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                let packet_ = s.run_packet(None).unwrap();
                assert_eq!(packet_.as_deref(), Some("vCont;c:7"));
                s.stopped = false;
                for _ in 0..2 {
                    packet(p, "m7,8");
                    packet(p, "l");
                }
                f(s, start);
            })
        }));
        crate::clock::SCRIPT.set(None);
        park::SHOWN.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
    }
    /// Several threads have waited, and thread 8's frames do not tell whether its handler is
    /// open: it runs, or its wait was made there. The run ends and names the thread.
    #[test]
    fn routed_park_handler_unknown() {
        for waits in [false, true] {
            peer_case(|b, p| {
                second_waiter(b, |original| ReturnKind::WaiterPort { original });
                let second = tid(8, 1);
                let s = &mut b.sessions[0];
                s.pending.clear();
                s.stopped = true;
                started(s, second);
                packet(p, "m7,8,9");
                packet(p, "l");
                if waits {
                    // It began to wait at the same place.
                    own_memory(s);
                    let regs = rsp::unhex(&at_place([8192, 0, 9, 0])).unwrap();
                    let regs = RegisterSet::new(Architecture::Aarch64, regs).unwrap();
                    s.park_again(second, &regs).unwrap();
                } else {
                    let wait = s.parked.remove(&second).unwrap();
                    s.parked.insert(tid(9, 1), wait);
                    // A frame record cannot be at this address.
                    let mut regs = rsp::unhex(&context(8192)).unwrap();
                    regs[29 * 8] = 9;
                    packet(p, &rsp::hex(&regs));
                }
                let end = s.sibling_actions(None).unwrap_err().to_string();
                for part in [
                    "cannot tell whether thread 8 is in a signal handler",
                    "a frame record is not valid",
                ] {
                    assert!(end.contains(part), "{part}: {end}");
                }
                assert_eq!(end.contains("when it began to wait"), waits, "{end}");
            });
        }
        eprintln!("\nrouted: routed_park_handler_unknown verified");
    }
    /// Registers of a thread: PC, stack position, x29, x30.
    fn at_place([pc, sp, fp, lr]: [u64; 4]) -> String {
        let mut all = rsp::unhex(&context(pc)).unwrap();
        for (register, value) in [(29, fp), (30, lr), (31, sp)] {
            all[register * 8..][..8].copy_from_slice(&value.to_le_bytes());
        }
        rsp::hex(&all)
    }
    /// A handler of the thread begins and interrupted the code at `at`. The kernel saved that
    /// place where x4 leads.
    fn begins(s: &mut Session, thread: ThreadId, at: [u64; 4]) {
        let (mut saved, mut context_) = ([0u64; 40], [0u64; 8]);
        (saved[264 / 8], saved[272 / 8]) = (at[1], at[0]);
        context_[48 / 8] = saved.as_ptr() as u64;
        let mut regs = rsp::unhex(&at_place([8192, 1024, at[2], at[3]])).unwrap();
        regs[4 * 8..][..8].copy_from_slice(&(context_.as_ptr() as u64).to_le_bytes());
        let regs = RegisterSet::new(Architecture::Aarch64, regs).unwrap();
        s.handler_starts(thread, &regs, false).unwrap();
        std::hint::black_box((&saved, &context_));
    }
    fn own_memory(s: &mut Session) {
        s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
    }
    /// Answer the requests of a stopped process with threads 7 and 8, or 7 alone. Thread 8 is
    /// where `eighth` says.
    fn answers(p: &std::net::TcpStream, eighth: &Arc<Mutex<Option<String>>>) {
        answers_at(p, eighth, None);
    }
    /// The same. Thread 7 is where `seventh` says, if that is given.
    fn answers_at(
        p: &std::net::TcpStream,
        eighth: &Arc<Mutex<Option<String>>>,
        seventh: Option<String>,
    ) {
        let (mut p, eighth) = (p.try_clone().unwrap(), eighth.clone());
        p.set_read_timeout(None).unwrap();
        std::thread::spawn(move || {
            let (mut byte, mut body) = ([0], String::new());
            while p.read(&mut byte).is_ok_and(|n| n == 1) {
                body.push(byte[0] as char);
                if !body.split_once('#').is_some_and(|(_, sum)| sum.len() == 2) {
                    continue;
                }
                let request = body.trim_start_matches('$').split('#').next().unwrap();
                let now = eighth.lock().unwrap().clone();
                match (request, now) {
                    ("g;thread:7;", _) if seventh.is_some() => {
                        packet(&mut p, seventh.as_ref().unwrap());
                    }
                    ("g;thread:8;", Some(regs)) => packet(&mut p, &regs),
                    ("g;thread:8;", None) => packet(&mut p, "E03"),
                    ("qfThreadInfo", Some(_)) => packet(&mut p, "m7,8"),
                    ("qfThreadInfo", None) => packet(&mut p, "m7"),
                    ("qsThreadInfo", _) => packet(&mut p, "l"),
                    (r, _) if r.starts_with("_M") => {
                        let memory = Box::leak(vec![0u8; 16384].into_boxed_slice());
                        packet(&mut p, &format!("{:x}", memory.as_ptr() as u64));
                    }
                    (r, _) if r.starts_with("vCont") || r == "c" => {}
                    _ => packet(&mut p, "OK"),
                }
                body.clear();
            }
        });
    }
    /// Thread 8's wait was interrupted, started again and got its answer. Then thread 7 is the
    /// only one with an unfinished wait, also while thread 8 makes another call from the same
    /// function, at the same stack position: the first resume names thread 7 alone, the limit
    /// starts, and the call of thread 8 waits.
    #[test]
    fn routed_park_wait_finished() {
        // The record of the function that waited.
        let memory = [0u64, 8192];
        let fp = memory.as_ptr() as u64;
        // The wait's stub, and that of the other call.
        static CODE: [u32; 4] = [0xd400_1001; 4];
        let [pc, other] = [0, 2].map(|i| CODE[i..].as_ptr() as u64);
        let wait = [pc, 512, fp, 8192];
        let next = [other, 512, fp, 8192];
        let mut wrong = Vec::new();
        for part in ["the first resume", "the limit", "the call"] {
            peer_case(|b, p| {
                let (first, second) = (tid(7, 1), tid(8, 1));
                let place = Arc::new(Mutex::new(Some(at_place(wait))));
                answers(p, &place);
                let s = &mut b.sessions[0];
                own_memory(s);
                let breakpoint = s.breaks[&4096].clone();
                s.breaks.insert(pc, breakpoint.clone());
                s.breaks.insert(other, breakpoint);
                s.news.resumed.insert(second);
                begins(s, second, wait);
                // It is back at its wait, which starts again and is parked.
                s.news.old.insert(first, 0);
                b.stop(0, "T05thread:8;".into(), false).unwrap();
                // The answer comes, and the thread goes on.
                let s = &mut b.sessions[0];
                assert!(s.parked.remove(&second).is_some());
                // The question about its pending signals is over too.
                s.pending.clear();
                s.news.begun.remove(&second);
                s.news.resumed.remove(&second);
                let mut call = rsp::unhex(&at_place(next)).unwrap();
                call[16 * 8] = 6;
                *place.lock().unwrap() = Some(rsp::hex(&call));
                // Now the SIGCHLD handler of thread 7 opens.
                s.parked.get_mut(&first).unwrap().handler_sp = Some(64);
                if part == "the call" {
                    let end = b.stop(0, "T05thread:8;".into(), false);
                    if end.is_err() || !b.sessions[0].pending.is_empty() || !b.events.is_empty() {
                        wrong.push(format!("{part} is made: {end:?}"));
                    }
                    return;
                }
                let start = Instant::now();
                at_time(start);
                s.stopped = true;
                let resume = s.run_packet(None);
                if part == "the first resume" {
                    if resume.as_ref().ok() != Some(&Some("vCont;c:7".into())) {
                        wrong.push(format!("{part}: {resume:?}"));
                    }
                } else {
                    s.stopped = false;
                    at_time(start + STOP_BUDGET);
                    let inside = [7, 0, 8192, 32, 0, trampoline()];
                    park::SHOWN.set(Some(vec![inside, [8, 6, other, 512, fp, 8192]]));
                    let end = s.check_alone();
                    let named = |e: &UmbraError| {
                        let e = e.to_string();
                        e.contains("thread 8 is held at its traced call 6")
                    };
                    if !end.as_ref().is_err_and(named) {
                        wrong.push(format!("{part} did not start: {end:?}"));
                    }
                }
                crate::clock::SCRIPT.set(None);
                park::SHOWN.set(None);
            });
        }
        assert!(
            wrong.is_empty(),
            "a finished wait counts as unfinished: {wrong:#?}"
        );
        eprintln!("\nrouted: routed_park_wait_finished verified");
    }
    /// Thread 8's wait ended with EINTR, and the thread has ended. No register of it is read,
    /// and the SIGCHLD handler of thread 7 runs alone.
    #[test]
    fn routed_park_waiter_ended() {
        peer_case(|b, p| {
            let second = tid(8, 1);
            answers(p, &Arc::new(Mutex::new(None)));
            let s = &mut b.sessions[0];
            s.news.resumed.insert(second);
            started(s, second);
            s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
            s.stopped = true;
            assert_eq!(s.run_packet(None).unwrap().as_deref(), Some("vCont;c:7"));
        });
        eprintln!("\nrouted: routed_park_waiter_ended verified");
    }
    /// Thread 8 took a signal below 600 calls. Its handler has returned, and so have the calls.
    /// The frames still show that, beside a second wait and beside one. While the handler is
    /// open they show that too.
    #[test]
    fn routed_park_handler_deep() {
        let inside = trampoline();
        // The records of 600 calls, the first function's last. Before them those of the
        // handler and of the trampoline.
        let mut memory = vec![0u64; 1300];
        for i in 0..603 {
            memory[8 + 2 * i] = memory[10 + 2 * i..].as_ptr() as u64;
            memory[9 + 2 * i] = 8192;
        }
        memory[8 + 2 * 603] = 0;
        let place = |word: usize| memory[word..].as_ptr() as u64;
        let deep = [8192, place(40), place(48), 8192];
        // In the first function again, and in the handler.
        let short = [8192, place(1204), place(8 + 2 * 600), 8192];
        let open = [8192, place(4), 0, inside];
        let mut wrong = Vec::new();
        for waits in [2, 1] {
            for (now, runs) in [(short, false), (open, true)] {
                peer_case(|b, p| {
                    let s = &mut b.sessions[0];
                    own_memory(s);
                    begins(s, tid(8, 1), deep);
                    s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                    if waits == 2 {
                        let wait = park::Wait {
                            inner: Some(false),
                            ..Default::default()
                        };
                        s.parked.insert(tid(9, 1), wait);
                        s.stopped = true;
                        packet(p, "m7,8,9");
                        packet(p, "l");
                        packet(p, &at_place(now));
                        let list = s.sibling_actions(None);
                        let wanted = if runs { "vCont;c:7;c:8" } else { "vCont;c:7" };
                        if list.as_ref().ok() != Some(&Some(wanted.into())) {
                            wrong.push(format!("two waits, open={runs}: {list:?}"));
                        }
                        return;
                    }
                    let start = Instant::now();
                    at_time(start);
                    s.run_packet(None).unwrap();
                    s.stopped = false;
                    at_time(start + STOP_BUDGET);
                    let [pc, sp, fp, lr] = now;
                    let owner = [7, 0, 8192, 32, 0, inside];
                    park::SHOWN.set(Some(vec![owner, [8, 0, pc, sp, fp, lr]]));
                    let end = s.check_alone();
                    crate::clock::SCRIPT.set(None);
                    if end.is_err() != runs {
                        wrong.push(format!("one wait, open={runs}: {end:?}"));
                    }
                });
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_handler_deep verified");
    }
    /// The SIGCHLD handler of thread 7 left its wait by a long jump, and the thread computes.
    /// Thread 8 is held in its own handler. At the limit the reason "did not return" would be
    /// false: the platform interrupts the process instead, forgets the wait and lets every
    /// thread run. If the thread is back at its wait by then, the wait stays. A stop at a call
    /// can come before the one for the interrupt. A SIGCHLD that is still owed stays owed, and
    /// a child can end between the look and the stop.
    #[test]
    fn routed_park_alone_left() {
        let inside = trampoline();
        let memory = [0u64, 8192];
        let fp = memory.as_ptr() as u64;
        let wait = [4096, 512, fp, 8192];
        for case in ["", "back", "a call first", "a notice", "a child ends"] {
            let (back, call) = (case == "back", case == "a call first");
            let result = std::panic::catch_unwind(|| {
                peer_case(|b, p| {
                    let (owner, start) = (tid(7, 1), Instant::now());
                    at_time(start);
                    let s = &mut b.sessions[0];
                    own_memory(s);
                    begins(s, owner, wait);
                    begins(s, tid(8, 1), [8192, 512, fp, 8192]);
                    s.parked.get_mut(&owner).unwrap().handler_sp = Some(512);
                    s.run_packet(None).unwrap();
                    s.stopped = false;
                    at_time(start + STOP_BUDGET);
                    let left = [7, 0, 8192, 640, fp, 8192];
                    let held = [8, 0, 8192, 256, 0, inside];
                    park::SHOWN.set(Some(vec![left, held]));
                    s.check_alone().unwrap();
                    b.serve_notice(0).unwrap();
                    wire(p, "!");
                    crate::clock::SCRIPT.set(None);
                    packet(p, if call { "T05thread:7;" } else { "T11thread:7;" });
                    if case == "a child ends" {
                        // As its exit report does it: the wait can be answered from now on.
                        b.sessions[1].done = true;
                        b.child_ended(1).unwrap();
                        assert!(b.sessions[0].parked[&owner].ready);
                    }
                    let s = &mut b.sessions[0];
                    if case == "a notice" {
                        s.news.notice = park::Notice::Lost;
                    }
                    let reply = s.rsp.poll(Duration::from_secs(1)).unwrap().unwrap();
                    assert!(s.wake_deadline.take().is_some());
                    let now = match case {
                        "back" => wait,
                        "a call first" => [4096, 640, fp, 8192],
                        _ => [8192, 640, fp, 8192],
                    };
                    if call {
                        // The thread left its wait, and the call is made as any other.
                        answers_at(p, &Arc::new(Mutex::new(None)), Some(at_place(now)));
                        b.stop(0, reply, false).unwrap();
                        let s = &b.sessions[0];
                        assert!(s.parked.is_empty(), "{case}");
                        assert_eq!(&s.waiting[..], &[1], "{case}: the new wait is not made");
                        return;
                    }
                    for _ in 0..2 {
                        packet(p, &at_place(now));
                    }
                    actions(p);
                    b.stop(0, reply, true).unwrap();
                    let s = &b.sessions[0];
                    assert_eq!(s.parked.contains_key(&owner), back, "{case}");
                    let owed = s.news.notice == park::Notice::Lost;
                    assert_eq!(owed, case == "a notice", "{case}");
                    let last = if back { "vCont;c:7" } else { "c" };
                    wire(p, &format!("g;thread:7; g;thread:7; {last}"));
                })
            });
            crate::clock::SCRIPT.set(None);
            park::SHOWN.set(None);
            if let Err(e) = result {
                std::panic::resume_unwind(e)
            }
        }
        eprintln!("\nrouted: routed_park_alone_left verified");
    }
    /// At the limit the SIGCHLD handler of thread 7 is open, and thread 8 is held in ordinary
    /// code, so the program goes on. Then thread 7 jumps out and computes. No stop comes. The
    /// next look finds that. Between two looks the program is left alone.
    #[test]
    fn routed_park_alone_again() {
        let inside = trampoline();
        let memory = [0u64, 8192];
        let fp = memory.as_ptr() as u64;
        let result = std::panic::catch_unwind(|| {
            peer_case(|b, p| {
                let (owner, start) = (tid(7, 1), Instant::now());
                at_time(start);
                let s = &mut b.sessions[0];
                own_memory(s);
                begins(s, owner, [4096, 512, fp, 8192]);
                s.parked.get_mut(&owner).unwrap().handler_sp = Some(512);
                s.run_packet(None).unwrap();
                s.stopped = false;
                let open = [7, 0, 8192, 256, 0, inside];
                let left = [7, 0, 8192, 640, fp, 8192];
                let held = [8, 0, 8192, 640, fp, 8192];
                at_time(start + STOP_BUDGET);
                park::SHOWN.set(Some(vec![open, held]));
                s.check_alone().unwrap();
                park::SHOWN.set(Some(vec![left, held]));
                at_time(start + STOP_BUDGET + Duration::from_millis(500));
                s.check_alone().unwrap();
                let early = park::SHOWN.take();
                assert!(early.is_some(), "a look too early");
                park::SHOWN.set(early);
                at_time(start + STOP_BUDGET + Duration::from_secs(1));
                s.check_alone().unwrap();
                assert!(park::SHOWN.take().is_none(), "no second look");
                b.serve_notice(0).unwrap();
                wire(p, "!");
                b.sessions[0].wake_deadline = None;
            })
        });
        crate::clock::SCRIPT.set(None);
        park::SHOWN.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        eprintln!("\nrouted: routed_park_alone_again verified");
    }
    /// The SIGCHLD handler of thread 7 created thread 9, which comes to a call after the first
    /// look and is held there. The limit runs from then on, and ends the run with a reason.
    #[test]
    fn routed_park_alone_later() {
        let inside = trampoline();
        alone_case(false, |s, start| {
            let threads = || {
                let owner = [7, 0, 8192, 0, 0, inside];
                vec![owner, [8, 0, 8192, 64, 0, 0], [9, 6, 4096, 64, 0, 0]]
            };
            at_time(start + STOP_BUDGET);
            park::SHOWN.set(Some(threads()[..2].to_vec()));
            s.check_alone().unwrap();
            let came = start + STOP_BUDGET + Duration::from_millis(500);
            at_time(came);
            s.stopped = true;
            assert!(s.call_waits(tid(9, 1)).unwrap());
            assert_eq!(s.run_packet(None).unwrap().as_deref(), Some("vCont;c:7"));
            s.stopped = false;
            at_time(came + STOP_BUDGET - Duration::from_millis(1));
            park::SHOWN.set(Some(threads()));
            s.check_alone().unwrap();
            at_time(came + STOP_BUDGET + Duration::from_secs(1));
            park::SHOWN.set(Some(threads()));
            let end = s.check_alone();
            let named = |e: &UmbraError| {
                let e = e.to_string();
                e.contains("thread 9 is held at its traced call 6")
            };
            assert!(end.as_ref().is_err_and(named), "held for ever: {end:?}");
        });
        eprintln!("\nrouted: routed_park_alone_later verified");
    }
    /// Thread 7 has left its SIGCHLD handler and computes, and thread 8 is held at a call. As
    /// soon as the look lets the program go on, thread 7 uses the place of its last frame for
    /// something else. The look has seen the frames before that, so the run goes on.
    #[test]
    fn routed_park_look_held() {
        let memory: &'static mut [u64; 2] = Box::leak(Box::new([0, 8192]));
        let record = memory.as_mut_ptr();
        let fp = record as u64;
        let result = std::panic::catch_unwind(|| {
            peer_case(|b, p| {
                let (owner, start) = (tid(7, 1), Instant::now());
                at_time(start);
                let s = &mut b.sessions[0];
                own_memory(s);
                begins(s, owner, [4096, 512, fp, 8192]);
                s.parked.get_mut(&owner).unwrap().handler_sp = Some(512);
                s.run_packet(None).unwrap();
                s.stopped = false;
                at_time(start + STOP_BUDGET);
                let left = [7, 0, 8192, 640, fp, 8192];
                park::SHOWN.set(Some(vec![left, [8, 6, 4096, 64, 0, 0]]));
                // SAFETY: a leaked record that only this test uses.
                let changes = move || unsafe { record.write_volatile(9) };
                park::RELEASED.set(Some(Box::new(changes)));
                let end = s.check_alone();
                assert!(end.is_ok(), "a good run ends: {end:?}");
                assert!(park::RELEASED.take().is_none());
                b.serve_notice(0).unwrap();
                wire(p, "!");
                b.sessions[0].wake_deadline = None;
            })
        });
        crate::clock::SCRIPT.set(None);
        park::SHOWN.set(None);
        park::RELEASED.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        eprintln!("\nrouted: routed_park_look_held verified");
    }
    /// The frames of thread 7 are on 1000 pages, and each reading of the clock is 1 ms later. A
    /// look lets the program go on after 0.1 s, and says so where it needs those frames.
    #[test]
    fn routed_park_look_short() {
        let mut memory = vec![0u64; 1002 * 2048];
        for i in 0..1000 {
            memory[8 + 2048 * i] = memory[8 + 2048 * (i + 1)..].as_ptr() as u64;
        }
        let fp = memory[8..].as_ptr() as u64;
        let result = std::panic::catch_unwind(|| {
            peer_case(|b, _| {
                let (owner, start) = (tid(7, 1), Instant::now());
                at_time(start);
                let s = &mut b.sessions[0];
                own_memory(s);
                begins(s, owner, [4096, 512, fp, 8192]);
                s.parked.get_mut(&owner).unwrap().handler_sp = Some(512);
                s.run_packet(None).unwrap();
                s.stopped = false;
                crate::clock::SCRIPT.set(None);
                let read = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let reads = read.clone();
                let later = move || {
                    let n = reads.fetch_add(1, Ordering::SeqCst);
                    start + STOP_BUDGET + Duration::from_millis(n)
                };
                crate::clock::NOW_CALLBACK.with(|slot| slot.replace(Some(Box::new(later))));
                let left = [7, 0, 8192, 640, fp, 8192];
                park::SHOWN.set(Some(vec![left, [8, 6, 4096, 64, 0, 0]]));
                let end = s.check_alone().unwrap_err().to_string();
                let took = read.load(Ordering::SeqCst);
                assert!(took < 120, "the program was held for {took} ms");
                assert!(end.contains("could not be read within 0.1 s"), "{end}");
            })
        });
        crate::clock::NOW_CALLBACK.with(|slot| slot.borrow_mut().take());
        crate::clock::SCRIPT.set(None);
        park::SHOWN.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        eprintln!("\nrouted: routed_park_look_short verified");
    }
    /// Thread 8 is back at its wait after a restarting handler, and has not made the call again.
    /// A question who may run changes nothing about that, however often it is asked, and
    /// neither does a second signal there. The record goes when thread 8 makes the call.
    #[test]
    fn routed_park_wait_kept() {
        let memory = [0u64, 8192];
        let fp = memory.as_ptr() as u64;
        static CODE: [u32; 2] = [0xd400_1001; 2];
        let pc = CODE.as_ptr() as u64;
        let wait = [pc, 512, fp, 8192];
        let mut wrong = Vec::new();
        for signal in [false, true] {
            peer_case(|b, p| {
                let (first, second, third) = (tid(7, 1), tid(8, 1), tid(9, 1));
                let place = Arc::new(Mutex::new(Some(at_place(wait))));
                answers(p, &place);
                let s = &mut b.sessions[0];
                own_memory(s);
                let breakpoint = s.breaks[&4096].clone();
                s.breaks.insert(pc, breakpoint);
                s.news.resumed.insert(second);
                begins(s, second, wait);
                s.news.old.insert(first, 0);
                s.parked.get_mut(&first).unwrap().handler_sp = Some(64);
                s.stopped = true;
                if signal {
                    let regs = rsp::unhex(&at_place(wait)).unwrap();
                    let regs = RegisterSet::new(Architecture::Aarch64, regs).unwrap();
                    s.handler_starts(second, &regs, true).unwrap();
                    let inside = at_place([8192, 256, 0, trampoline()]);
                    *place.lock().unwrap() = Some(inside);
                    if s.call_waits(third).unwrap() {
                        wrong.push("in a second handler".to_string());
                    }
                    *place.lock().unwrap() = Some(at_place(wait));
                }
                for time in 1..=3 {
                    s.sibling_actions(None).unwrap();
                    if s.call_waits(third).unwrap() {
                        wrong.push(format!("signal={signal}, question {time}"));
                    }
                }
                s.parked.get_mut(&first).unwrap().handler_sp = None;
                b.stop(0, "T05thread:8;".into(), false).unwrap();
                let s = &mut b.sessions[0];
                assert!(s.parked.remove(&second).is_some());
                s.pending.clear();
                s.news.begun.remove(&second);
                s.parked.get_mut(&first).unwrap().handler_sp = Some(64);
                assert!(
                    s.call_waits(third).unwrap(),
                    "the old record is still there"
                );
            });
        }
        assert!(wrong.is_empty(), "an open wait was forgotten: {wrong:#?}");
        eprintln!("\nrouted: routed_park_wait_kept verified");
    }
    /// What the end at the limit says about the SIGCHLD handler of thread 7: it is open, its
    /// frames do not tell, or it was left for a handler that it had interrupted. A thread that
    /// is about to trap at its wait or at a call ends nothing.
    #[test]
    fn routed_park_alone_reason() {
        let inside = trampoline();
        // The records of the first function, and of the trampoline of an outer handler.
        let mut memory = [0u64, 8192, 0, 8192];
        let [outer, fp] = [0, 2].map(|i| memory[i..].as_ptr() as u64);
        memory[0] = fp;
        std::hint::black_box(&memory);
        let wait = [4096, 512, outer, 8192];
        for (owner, wanted) in [
            ([8192, 256, 0, inside], "did not return within the limit"),
            (
                [8192, 640, 9, 8192],
                "may not have returned (its frames do not tell: a frame record is not valid) within",
            ),
            (
                [8192, 640, outer, 8192],
                "was left for another handler, and none of them returned within the limit",
            ),
            (
                [8192, 512, 9, 8192],
                "was left, perhaps for another handler (its frames do not tell: a frame record is \
                 not valid), and none of them returned within the limit",
            ),
            (wait, ""),
            ([4096, 640, fp, 8192], ""),
        ] {
            let result = std::panic::catch_unwind(|| {
                peer_case(|b, _| {
                    let (first, start) = (tid(7, 1), Instant::now());
                    at_time(start);
                    let s = &mut b.sessions[0];
                    own_memory(s);
                    // The outer handler came where the first function made a call.
                    begins(s, first, [8192, 1024, fp, 8192]);
                    begins(s, first, wait);
                    s.parked.get_mut(&first).unwrap().handler_sp = Some(512);
                    s.run_packet(None).unwrap();
                    s.stopped = false;
                    at_time(start + STOP_BUDGET);
                    let [pc, sp, fp, lr] = owner;
                    let held = [8, 6, 4096, 64, 0, 0];
                    park::SHOWN.set(Some(vec![[7, 0, pc, sp, fp, lr], held]));
                    let end = s.check_alone();
                    if wanted.is_empty() {
                        return end.unwrap();
                    }
                    let end = end.unwrap_err().to_string();
                    assert!(end.contains(wanted), "{wanted}: {end}");
                    assert!(end.contains("thread 8 is held at its traced call 6"), "{end}");
                })
            });
            crate::clock::SCRIPT.set(None);
            park::SHOWN.set(None);
            if let Err(e) = result {
                std::panic::resume_unwind(e)
            }
        }
        eprintln!("\nrouted: routed_park_alone_reason verified");
    }
    /// Thread 8's handler ends its wait with EINTR, and its frames do not tell whether it is
    /// open. The wait counts as finished: thread 7's handler runs alone, and the limit names
    /// thread 8 and what is not known.
    #[test]
    fn routed_park_wait_unknown() {
        let result = std::panic::catch_unwind(|| {
            peer_case(|b, p| {
                let (second, start) = (tid(8, 1), Instant::now());
                answers(p, &Arc::new(Mutex::new(Some(at_place([8192, 64, 9, 0])))));
                at_time(start);
                let s = &mut b.sessions[0];
                own_memory(s);
                s.news.resumed.insert(second);
                started(s, second);
                s.handler_restarts(second, false);
                s.parked.get_mut(&tid(7, 1)).unwrap().handler_sp = Some(64);
                s.stopped = true;
                assert_eq!(s.run_packet(None).unwrap().as_deref(), Some("vCont;c:7"));
                s.stopped = false;
                at_time(start + STOP_BUDGET);
                let inside = [7, 0, 8192, 32, 0, trampoline()];
                park::SHOWN.set(Some(vec![inside, [8, 0, 8192, 64, 9, 0]]));
                let end = s.check_alone().unwrap_err().to_string();
                let wanted = "thread 8 is held perhaps inside its own signal handler (a frame";
                assert!(end.contains(wanted), "{end}");
            })
        });
        crate::clock::SCRIPT.set(None);
        park::SHOWN.set(None);
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        eprintln!("\nrouted: routed_park_wait_unknown verified");
    }
    /// A parked thread takes a signal while another one's return window is open. It goes one
    /// step, up to its handler, and is held there. The question about the handler's flags comes
    /// before the window's owner runs, because code that runs with it can replace the handler.
    #[test]
    fn routed_park_signal_in_window() {
        static WAIT: [u32; 2] = [0xd400_1001; 2];
        let handler = trampoline();
        peer_case(|b, p| {
            let (parked, owner) = (tid(7, 1), tid(8, 1));
            let s = &mut b.sessions[0];
            s.id.0.native_id = (i32::MAX - 2) as u64;
            s.news.begun.insert(parked);
            // The wait has an entry of its own, which stays armed.
            let wait = WAIT.as_ptr() as u64;
            let armed = s.breaks[&4096].clone();
            s.breaks.insert(wait, armed);
            s.parked.get_mut(&parked).unwrap().call[0] = wait;
            let entry_breakpoint = s.breaks.remove(&4096).unwrap();
            s.breaks.insert(4100, entry_breakpoint.clone());
            s.pending.insert(
                owner,
                Pending {
                    terminal: None,
                    forwarded: None,
                    keep: false,
                    thread: owner,
                    creation: None,
                    entry: 4096,
                    gate: 4100,
                    entry_breakpoint,
                    kind: ReturnKind::Syscall,
                    hardware: false,
                },
            );
            packet(p, &context(wait));
            b.stop(0, "T1ethread:7;".into(), false).unwrap();
            wire(p, "g;thread:7; vCont;S1e:7");
            let s = &b.sessions[0];
            assert!(!s.stopped && !s.parked.contains_key(&parked) && s.frame.is_some());
            assert!(b.events.is_empty());

            // The resume came before the helper had the signal: the thread's own stop
            // follows, still at the wait, and gets the signal then.
            packet(p, &context(wait));
            b.stop(0, "T1ethread:7;".into(), false).unwrap();
            wire(p, "g;thread:7; vCont;S1e:7");
            assert!(b.sessions[0].frame.is_some() && b.events.is_empty());

            // The kernel saved the interrupted code's mask where x4 leads.
            own_memory(&mut b.sessions[0]);
            let saved = [0u64; 8];
            let mut regs = rsp::unhex(&context(handler)).unwrap();
            regs[4 * 8..][..8].copy_from_slice(&(saved.as_ptr() as u64).to_le_bytes());
            let replies = remembers(p, regs, "vCont;c:8");
            b.stop(0, "T05thread:7;".into(), false).unwrap();
            let question = |b: &MacosTraceBackend| {
                let window = b.sessions[0].pending.get(&parked).map(|w| &w.kind);
                matches!(window, Some(ReturnKind::SignalAction { .. }))
            };
            assert!(question(b) && !b.sessions[0].pending.contains_key(&owner));
            let Some(ReturnKind::SignalAction { address, .. }) =
                b.sessions[0].pending.get(&parked).map(|w| &w.kind)
            else {
                unreachable!()
            };
            // SAFETY: a zero `sigaction` is valid.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_flags = libc::SA_RESTART;
            // SAFETY: the scratch memory of this process that the question names.
            unsafe { (*address as *mut libc::sigaction).write_volatile(action) };
            b.stop(0, "T05thread:7;".into(), false).unwrap();
            let seen = replies.join().unwrap();
            let runs: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
            assert_eq!(runs, ["vCont;c:7", "vCont;c:8"], "{seen:?}");
            let s = &b.sessions[0];
            assert!(s.news.entered.is_empty() && s.pending.contains_key(&owner));
            assert!(!s.can_wake() && !s.can_ask());
            // With no call open, a resume of siblings names the thread, because it was asked. It
            // does not name a thread that is still to be asked.
            for (asked, resume) in [(true, "vCont;c:7;c:8"), (false, "vCont;c:8")] {
                if !asked {
                    let at = park::Interrupted {
                        thread: parked,
                        entry: wait,
                        signal: libc::SIGUSR1,
                    };
                    b.sessions[0].news.entered.push(at);
                }
                actions(p);
                let list = b.sessions[0].sibling_actions(None).unwrap();
                assert_eq!(list.as_deref(), Some(resume));
            }
        });
        eprintln!("\nrouted: routed_park_signal_in_window verified");
    }

    /// With a wait parked, a list that ends early or misses a thread is refused.
    #[test]
    fn routed_park_one_id_list() {
        for (pages, beside) in [
            (&["m8", "l"][..], None),
            (&["m7", "l"], None),
            (&["l"], None),
            (&["m8,9", "l"], None),
            (&["m7", "m8", "l"], Some(true)),
        ] {
            peer_case(|b, p| {
                pages.iter().for_each(|page| packet(p, page));
                let got = b.sessions[0].routed_siblings(tid(8, 1));
                match beside {
                    Some(beside) => assert_eq!(got.unwrap(), beside, "{pages:?}"),
                    None => {
                        let err = got.unwrap_err().to_string();
                        assert!(err.contains("park: waiter missing"), "{pages:?}: {err}");
                    }
                }
            });
        }
        eprintln!("\nrouted: routed_park_one_id_list verified");
    }

    #[test]
    fn routed_park_nested_wait() {
        for nested in [true, false] {
            peer_case(|b, p| {
                // The wait's entry and its gate, which the platform reads.
                static CODE: [u32; 2] = [0xd400_1001; 2];
                let pc = CODE.as_ptr() as u64;
                let gate = pc + 4;
                returning(b);
                let thread = tid(7, 1);
                let s = &mut b.sessions[0];
                let saved = s.breaks.remove(&4100).unwrap();
                s.breaks.insert(gate, saved);
                let window = s.pending.get_mut(&thread).unwrap();
                (window.entry, window.gate) = (pc, gate);
                // SAFETY: take two extra send references, one for Task and
                // one for the targeted delivery's deallocation.
                let port = unsafe {
                    let port = mach_task_self();
                    assert_eq!(
                        mach2::mach_port::mach_port_mod_refs(
                            port,
                            port,
                            mach2::port::MACH_PORT_RIGHT_SEND,
                            2
                        ),
                        0
                    );
                    port
                };
                s.task = Arc::new(Task(port, None, None));
                let original =
                    RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(pc)).unwrap())
                        .unwrap();
                s.pending.get_mut(&thread).unwrap().kind =
                    ReturnKind::AwaitChildSignal { original, port };
                let mut sent = rsp::unhex(&context(gate)).unwrap();
                sent[..8].fill(0);
                packet(p, &rsp::hex(&sent));
                packet(p, &context(pc));
                packet(p, "OK");
                packet(p, "OK");
                b.stop(0, "T14thread:7;".into(), false).unwrap();
                assert!(
                    b.sessions[0].breaks.contains_key(&pc),
                    "handler can enter wait4 untraced"
                );
                // The wait keeps no gate during the handler. It is parked again.
                wire(
                    p,
                    &format!("g;thread:7; g;thread:7; z0,{gate:x},4 Z0,{pc:x},4 vCont;C14:7"),
                );
                assert!(b.sessions[0].pending.is_empty() && b.sessions[0].parked.len() == 1);
                let mut call = rsp::unhex(&context(pc)).unwrap();
                if nested {
                    // A leaf function that the handler's trampoline called.
                    call[31 * 8] = 64;
                    call[30 * 8..][..8].copy_from_slice(&trampoline().to_le_bytes());
                }
                packet(p, &rsp::hex(&call));
                if !nested {
                    packet(p, &rsp::hex(&call));
                    packet(p, "OK");
                }
                packet(p, "OK");
                let result = b.stop(0, "T05thread:7;".into(), false);
                if nested {
                    assert!(result
                        .unwrap_err()
                        .to_string()
                        .contains("traced call during SIGCHLD"));
                } else {
                    result.unwrap();
                    // The wait is dispatched anew, and the kernel answers it now.
                    wire(
                        p,
                        &format!("g;thread:7; g;thread:7; z0,{pc:x},4 Z0,{gate:x},4 vCont;c:7"),
                    );
                }
            });
        }
        eprintln!("\nrouted: routed_park_nested_wait verified");
    }

    /// Thread 8 stops with an ordinary signal, and the time of the held thread 7 is not known. It
    /// can wait for its turn with a signal of its own. So thread 8 runs one step alone, to its
    /// handler, and thread 7 is asked before anything else runs.
    #[test]
    fn routed_park_two_signals_unknown_time() {
        for known in [true, false] {
            peer_case(|b, p| {
                if known {
                    b.sessions[0].time_known(tid(7, 1));
                }
                packet(p, &context(8192));
                b.stop(0, "T1ethread:8;".into(), false).unwrap();
                let Some(TraceEvent::Signal {
                    thread,
                    signal,
                    token,
                    ..
                }) = b.events.pop_front()
                else {
                    panic!()
                };
                actions(p);
                b.resume(ResumeCommand {
                    thread,
                    signal: Some(signal),
                    mode: ResumeMode::Signal(token),
                })
                .unwrap();
                let how = if known { "C" } else { "S" };
                wire(
                    p,
                    &format!("g;thread:8; qfThreadInfo qsThreadInfo vCont;{how}1e:8"),
                );
            });
        }
        eprintln!("\nrouted: routed_park_two_signals_unknown_time verified");
    }

    #[test]
    fn routed_park_signals() {
        // The last sibling can exit after the park. With only the owner
        // left, B's exit report must trigger the action check by itself.
        peer_case(|b, p| {
            // The wait names another child, which still runs.
            let (r, _other) = Rsp::retirement_test_pair();
            let mut c = session(43, r);
            c.parent = Some(0);
            c.torn_down = true;
            b.sessions.push(c);
            let s = &mut b.sessions[0];
            s.stopped = true;
            s.parked.get_mut(&tid(7, 1)).unwrap().wanted = 43;
            s.id.0.native_id = (i32::MAX - 1) as u64;
            packet(p, "m7");
            packet(p, "l");
            let err = b.stop(1, "W25".into(), false).unwrap_err();
            assert!(
                err.to_string().contains("SIGCHLD action unavailable"),
                "{err}"
            );
            wire(p, "qfThreadInfo qsThreadInfo");
        });
        peer_case(|b, _| {
            returning(b);
            b.sessions[0].id.0.native_id = (i32::MAX - 2) as u64;
            b.stop(1, "W25".into(), false).unwrap();
            // The end is recorded; the wait's own window is left alone.
            assert!(b.sessions[1].done && !b.sessions[0].pending.is_empty());
        });
        // B's exit packet can trail A's return trap, with B's signal
        // held on a sibling. Refuse before releasing A's answer.
        peer_case(|b, p| {
            returning(b);
            packet(p, &context(4100));
            packet(p, "OK");
            packet(p, "OK");
            // A's answer goes out although B's report is still to come. B's
            // signal then reaches the program by the ordinary path.
            b.stop(0, "T05thread:7;".into(), false).unwrap();
            wire(p, "g;thread:7; z0,1004,4 Z0,1000,4 c");
            b.stop(1, "W25".into(), false).unwrap();
            packet(p, &context(8192));
            b.stop(0, "T14thread:8;".into(), false).unwrap();
            assert!(b.events.iter().any(
                |e| matches!(e, TraceEvent::Signal { signal, .. } if *signal == libc::SIGCHLD)
            ));
        });
        // A's handler is in flight. B can stop either thread.
        for (pc, reporter) in [(8192, 7), (4100, 7), (8192, 8)] {
            peer_case(|b, p| {
                returning(b);
                b.sessions[0].id.0.native_id = (i32::MAX - 2) as u64;
                packet(p, &context(pc));
                b.stop(0, format!("T14thread:{reporter};"), false).unwrap();
                wire(p, &format!("g;thread:{reporter}; vCont;c:7"));
                assert!(!b.sessions[0].pending.is_empty());
                assert_eq!(b.sessions[0].news.notice, park::Notice::Lost);
            });
        }
        // A completion before the targeted send reaches its gate must not
        // finish the window or resume siblings. The handler is still ahead.
        for (stage, pc) in [(0, 4096), (0, 4100), (1, 4096), (1, 4100), (2, 4096)] {
            peer_case(|b, p| {
                let thread = tid(7, 1);
                let s = &mut b.sessions[0];
                let original =
                    RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(4096)).unwrap())
                        .unwrap();
                let kind = match stage {
                    0 => ReturnKind::ChildAction {
                        original,
                        address: 0,
                    },
                    1 => ReturnKind::WaiterPort { original },
                    _ => ReturnKind::AwaitChildSignal { original, port: 1 },
                };
                let entry_breakpoint = s.breaks.remove(&4096).unwrap();
                s.pending.insert(
                    thread,
                    Pending {
                        terminal: None,
                        forwarded: None,
                        keep: false,
                        thread,
                        creation: None,
                        entry: 4096,
                        gate: 4100,
                        entry_breakpoint,
                        kind,
                        hardware: false,
                    },
                );
                s.parked.get_mut(&thread).unwrap().ready = true;
                packet(p, &context(pc));
                b.stop(0, "T14thread:7;".into(), false).unwrap();
                wire(p, "g;thread:7; vCont;c:7");
                assert!(b.sessions[0].pending.contains_key(&thread));
                assert!(!b.sessions[0].can_wake());
            });
        }
        // A different child's handler returns to the parked entry.
        for reporter in [7, 8] {
            peer_case(|b, p| {
                let w = b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap();
                w.handler_sp = Some(64);
                b.sessions[0].id.0.native_id = (i32::MAX - 2) as u64;
                packet(p, &context(8192));
                b.stop(0, format!("T14thread:{reporter};"), false).unwrap();
                if reporter == 7 {
                    // The handler's own thread took it, so it is not blocked there.
                    wire(p, "g;thread:7; vCont;S14:7");
                } else {
                    // So did a sibling. Its handler begins too, beside the open one.
                    wire(p, "g;thread:8; vCont;S14:8");
                }
                assert_eq!(b.sessions[0].news.notice, park::Notice::None);
            });
        }
        // Other child's signal on the sibling, both before and at its gate.
        // Only the window owner can resume until the entry is armed again.
        for pc in [8192, 8196] {
            peer_case(|b, p| {
                let s = &mut b.sessions[0];
                s.id.0.native_id = (i32::MAX - 2) as u64;
                let thread = tid(8, 1);
                let entry_breakpoint = s.breaks[&4096].clone();
                s.pending.insert(
                    thread,
                    Pending {
                        terminal: None,
                        forwarded: None,
                        keep: false,
                        thread,
                        creation: None,
                        entry: 8192,
                        gate: 8196,
                        entry_breakpoint,
                        kind: ReturnKind::Syscall,
                        hardware: false,
                    },
                );
                packet(p, &context(pc));
                b.stop(0, "T14thread:8;".into(), false).unwrap();
                wire(p, "g;thread:8; vCont;c:8");
                assert_eq!(b.sessions[0].news.notice, park::Notice::Lost);
                assert!(b.sessions[0].pending.contains_key(&thread));
                assert!(b.events.is_empty());
            });
        }
        peer_case(|b, p| {
            b.sessions[0].time_known(tid(7, 1));
            packet(p, &context(8192));
            b.stop(0, "T1ethread:8;".into(), false).unwrap();
            let Some(TraceEvent::Signal {
                thread,
                signal,
                token,
                ..
            }) = b.events.pop_front()
            else {
                panic!()
            };
            b.sessions[1].done = true;
            b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = true;
            assert!(!b.service_waiters(0).unwrap());
            actions(p);
            b.resume(ResumeCommand {
                thread,
                signal: Some(signal),
                mode: ResumeMode::Signal(token),
            })
            .unwrap();
            wire(p, "g;thread:8; qfThreadInfo qsThreadInfo vCont;C1e:8");
            wake(b, p, "T11thread:7;");
        });
        for mode in ["wake", "quiesce"] {
            peer_case(|b, p| {
                let mut r = "T1ethread:7;".to_string();
                if mode == "wake" {
                    b.sessions[1].done = true;
                    b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = true;
                    b.service_waiters(0).unwrap();
                    packet(p, &r);
                    let s = &mut b.sessions[0];
                    r = s.rsp.poll(Duration::from_secs(1)).unwrap().unwrap();
                    assert!(s.wake_deadline.take().is_some());
                }
                if mode == "quiesce" {
                    packet(p, &r);
                    b.quiesce(ProcessHandle(b.sessions[0].id)).unwrap();
                    r = b.quiesced_stops.pop_front().unwrap().1;
                }
                packet(p, &context(4096));
                let err = b.stop(0, r, true).unwrap_err();
                assert!(err.to_string().contains("ambiguous-interrupt-signal"));
                assert!(b.events.is_empty() && !b.sessions[0].signals.pending());
                eprintln!("routed: {mode} {err} zero delivery");
            });
        }
        eprintln!("\nrouted: routed_park_signals verified");
    }

    #[test]
    fn routed_park_device_reply() {
        for op in [umbra_platform::INTERPOSE_SEEK, 1] {
            peer_case(|b, p| {
                let thread = tid(7, 1);
                let s = &mut b.sessions[0];
                s.parked.clear();
                s.stopped = true;
                s.thread = thread;
                s.interposer = Some((Default::default(), Default::default(), 0));
                s.breaks.get_mut(&4096).unwrap().interposer = true;
                let call = |b: &mut MacosTraceBackend,
                            p: &mut std::net::TcpStream,
                            n,
                            operation,
                            value| {
                    let mut a = [0u64; 34];
                    a[PC] = 4096;
                    a[16] = n;
                    a[0] = operation;
                    let encode = |a: [u64; 34]| {
                        rsp::hex(&a.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
                    };
                    let regs =
                        RegisterSet::new(Architecture::Aarch64, rsp::unhex(&encode(a)).unwrap())
                            .unwrap();
                    b.sessions[0].stopped = true;
                    b.intercept(0, thread, regs).unwrap();
                    assert!(matches!(
                        b.events.pop_front(),
                        Some(TraceEvent::SyscallEntry { .. })
                    ));
                    a[PC] += 4;
                    a[0] = value;
                    packet(p, &encode(a));
                    let resume = || ResumeCommand {
                        thread,
                        signal: None,
                        mode: ResumeMode::Continue,
                    };
                    b.resume(resume()).unwrap();
                    assert!(
                        matches!(b.events.pop_front(),Some(TraceEvent::SyscallExit{outcome:OperationOutcome::Success{return_value},..}) if return_value==value)
                    );
                    b.resume(resume()).unwrap();
                    wire(p, "g;thread:7; c");
                };
                call(b, p, abi::INTERPOSE_TRAP, op, 1 << 32);
                if op == 1 {
                    packet(p, &context(8192));
                    b.stop(0, "T14thread:7;".into(), false).unwrap();
                    assert!(b.events.is_empty());
                    wire(p, "g;thread:7; c");
                    call(b, p, 5, 0, 3);
                }
                packet(p, &context(8192));
                b.stop(0, "T14thread:7;".into(), false).unwrap();
                let Some(TraceEvent::Signal {
                    signal: 20, token, ..
                }) = b.events.pop_front()
                else {
                    panic!("lost notification after op {op}")
                };
                b.resume(ResumeCommand {
                    thread,
                    signal: Some(20),
                    mode: ResumeMode::Signal(token),
                })
                .unwrap();
                wire(p, "g;thread:7; vCont;C14:7;c");
            });
        }
        eprintln!("\nrouted: routed_park_device_reply verified");
    }
    #[test]
    fn routed_park_nested_signal_order() {
        let t = tid(7, 1);

        for case in [
            "outside",
            "second-context",
            "repeat-entry",
            "repeat-gate",
            "close-entry",
            "close-gate",
            "entry-live",
            "entry-done",
            "early",
            "gate",
            "after-rearm",
            "wrong-stack",
            "premature",
            "other-stub",
            "wrong-thread",
            "wrong-gate-stack",
            "interrupted",
            "teardown",
            "armed",
        ] {
            peer_case(|b, p| {
                returning(b);
                b.sessions[0].pending.get_mut(&t).unwrap().kind = ReturnKind::Wait;
                let (r, _other) = Rsp::retirement_test_pair();
                let mut c = session(42, r);
                c.parent = Some(0);
                c.torn_down = true;
                c.stopped = true;
                b.sessions.push(c);
                let exit = |b: &mut MacosTraceBackend, i| {
                    b.stop(i, "W25".into(), false).unwrap();
                    assert!(matches!(
                        b.events.pop_front(),
                        Some(TraceEvent::Exit { .. })
                    ));
                };
                if case != "early" {
                    exit(b, 2);
                }
                if case == "entry-done" {
                    exit(b, 1);
                }
                let s = &mut b.sessions[0];
                s.pending.get_mut(&t).unwrap().kind =
                    if case == "after-rearm" || case.starts_with("close") {
                        ReturnKind::Syscall
                    } else {
                        ReturnKind::Wait
                    };
                if case == "other-stub" {
                    let stub = s.breaks[&4100].clone();
                    s.breaks.insert(8192, stub);
                }
                if case == "after-rearm" {
                    packet(p, &context(4100));
                    packet(p, "OK");
                    packet(p, "OK");
                    b.stop(0, "T05thread:7;".into(), false).unwrap();
                    wire(p, "g;thread:7; z0,1004,4 Z0,1000,4");
                    assert!(
                        matches!(b.events.pop_front(),Some(TraceEvent::SyscallExit{thread,..}) if thread==t)
                    );
                }
                let gate = matches!(
                    case,
                    "gate" | "wrong-gate-stack" | "repeat-gate" | "close-gate"
                );
                let pc = if gate {
                    4100
                } else if matches!(case, "outside") {
                    8192
                } else {
                    4096
                };
                if case == "armed" {
                    let s = &mut b.sessions[0];
                    let call = s.pending.remove(&t).unwrap();
                    s.breaks.clear();
                    s.breaks.insert(4096, call.entry_breakpoint);
                }
                packet(p, &context(pc));
                let open = !b.sessions[0].pending.is_empty();
                if open {
                    packet(p, "OK");
                }
                b.sessions[0].torn_down = case == "teardown";
                let result = b.stop(
                    0,
                    if case == "wrong-thread" {
                        "T14thread:8;"
                    } else {
                        "T14thread:7;"
                    }
                    .into(),
                    case == "interrupted",
                );
                eprintln!(
                    "\nrouted: {case} stop={result:?} signal={} stopped={}",
                    matches!(b.events.front(), Some(TraceEvent::Signal { .. })),
                    b.sessions[0].stopped
                );
                if matches!(
                    case,
                    "teardown" | "interrupted" | "wrong-thread" | "outside"
                ) {
                    result.unwrap();
                    assert!(b.events.is_empty() && !b.sessions[0].stopped);
                    wire(
                        p,
                        if case == "wrong-thread" {
                            "g;thread:8; vCont;c:7"
                        } else {
                            "g;thread:7; vCont;c:7"
                        },
                    );
                    return;
                }

                assert!(!b.events.is_empty(), "lost {case}: {result:?}");
                result.unwrap();
                let Some(TraceEvent::Signal {
                    thread,
                    signal,
                    token,
                    ..
                }) = b.events.pop_front()
                else {
                    panic!("lost {case}")
                };
                assert_eq!((thread, signal), (t, 20));
                b.resume(ResumeCommand {
                    thread,
                    signal: Some(signal),
                    mode: ResumeMode::Signal(token),
                })
                .unwrap();
                if !open {
                    wire(p, "g;thread:7; vCont;C14:7;c");
                    return;
                }
                wire(p, "g;thread:7; Z0,1000,4 vCont;C14:7");
                if case == "second-context" {
                    packet(p, &context(8192));
                    let err = b.stop(0, "T14thread:7;".into(), false).unwrap_err();
                    assert!(err
                        .to_string()
                        .contains("different stop during SIGCHLD handler"));
                    assert!(b.events.is_empty() && !b.sessions[2].reaped);
                    return;
                }
                if case == "early" {
                    exit(b, 2);
                    exit(b, 1);
                }
                if case.starts_with("repeat") {
                    exit(b, 1);
                    packet(p, &context(pc));
                    b.stop(0, "T11thread:7;".into(), false).unwrap();
                    wire(p, "g;thread:7; vCont;c:7");
                    packet(p, &context(pc));
                    b.stop(0, "T14thread:7;".into(), false).unwrap();
                    let Some(TraceEvent::Signal {
                        thread,
                        signal,
                        token,
                        ..
                    }) = b.events.pop_front()
                    else {
                        panic!("lost second stop")
                    };
                    assert_eq!((thread, signal), (t, 20));
                    b.resume(ResumeCommand {
                        thread,
                        signal: Some(signal),
                        mode: ResumeMode::Signal(token),
                    })
                    .unwrap();
                    wire(p, "g;thread:7; vCont;C14:7");
                }
                if matches!(
                    case,
                    "wrong-stack" | "premature" | "other-stub" | "wrong-gate-stack"
                ) {
                    let mut regs = rsp::unhex(&context(match case {
                        "other-stub" => 8192,
                        "wrong-stack" => 4096,
                        _ => 4100,
                    }))
                    .unwrap();
                    if case != "premature" {
                        regs[31 * 8] = 64;
                    }
                    packet(p, &rsp::hex(&regs));
                    let err = b.stop(0, "T05thread:7;".into(), false).unwrap_err();
                    assert!(err.to_string().contains("SIGCHLD"), "{err}");
                    assert!(b.events.is_empty() && !b.sessions[2].reaped);
                    return;
                }
                if !gate {
                    packet(p, &context(4096));
                    packet(p, "OK");
                    b.stop(0, "T05thread:7;".into(), false).unwrap();
                    wire(p, "g;thread:7; z0,1000,4 vCont;c:7");
                    assert!(!b.sessions[2].reaped);
                }
                packet(p, &context(4100));
                if gate {
                    packet(p, "OK");
                }
                packet(p, "OK");
                packet(p, "OK");
                b.stop(0, "T05thread:7;".into(), false).unwrap();
                if case.starts_with("close") {
                    wire(
                        p,
                        if gate {
                            "g;thread:7; z0,1000,4 z0,1004,4 Z0,1000,4"
                        } else {
                            "g;thread:7; z0,1004,4 Z0,1000,4"
                        },
                    );
                    assert!(
                        matches!(b.events.pop_front(),Some(TraceEvent::SyscallExit{thread,..}) if thread==t)
                    );
                    assert!(b.events.is_empty() && b.sessions[0].pending.is_empty());
                    return;
                }
                wire(
                    p,
                    if gate {
                        "g;thread:7; z0,1000,4 z0,1004,4 Z0,1000,4 c"
                    } else {
                        "g;thread:7; z0,1004,4 Z0,1000,4 c"
                    },
                );
                assert!(
                    b.sessions[2].reaped
                        && !b.sessions[1].reaped
                        && b.sessions[0].pending.is_empty()
                );
                assert!(
                    b.sessions[0].breaks.contains_key(&4096)
                        && !b.sessions[0].breaks.contains_key(&4100)
                );
                if case == "entry-live" {
                    exit(b, 1);
                }
                eprintln!("\nrouted: completed {case}");
            });
        }
        for last in ["m8", "m9"] {
            peer_case(|b, p| {
                packet(p, "m7");
                packet(p, last);
                packet(p, "l");
                let result = b.sessions[0].sibling_actions(Some((tid(8, 1), libc::SIGUSR1)));
                wire(p, "qfThreadInfo qsThreadInfo qsThreadInfo");
                if last == "m8" {
                    assert_eq!(result.unwrap().unwrap(), "vCont;C1e:8");
                } else {
                    assert!(result
                        .unwrap_err()
                        .to_string()
                        .contains("missing signal owner"));
                }
            });
        }

        eprintln!("\nrouted: routed_park_nested_signal_order verified");
    }
    #[test]
    fn routed_park_unrelated_caller() {
        peer_case(|b, p| {
            returning(b);
            b.sessions[0].pending.clear();
            b.sessions[0].breaks.clear();
            b.stop(1, "W25".into(), false).unwrap();
            b.events.pop_front();
            let mut a = [0u64; 34];
            a[PC] = 8196;
            a[16] = 6;
            packet(
                p,
                &rsp::hex(&a.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()),
            );
            b.stop(0, "T14thread:8;".into(), false).unwrap();
            let Some(TraceEvent::Signal {
                thread,
                signal,
                token,
                ..
            }) = b.events.pop_front()
            else {
                panic!("lost unrelated notification")
            };
            assert_eq!(thread, tid(8, 1));
            assert_eq!(signal, 20);
            b.resume(ResumeCommand {
                thread,
                signal: Some(signal),
                mode: ResumeMode::Signal(token),
            })
            .unwrap();
            wire(p, "g;thread:8; vCont;C14:8;c");
        });
        eprintln!("\nrouted: routed_park_unrelated_caller verified");
    }
    #[test]
    fn routed_park_window() {
        peer_case(|b, p| {
            let site = [0xd4001001u32, 0];
            let pc = site.as_ptr() as u64;
            let a = tid(7, 1);
            let t = tid(8, 1);
            let bp = Breakpoint {
                original: [1, 16, 0, 212],
                interposer: false,
            };
            b.sessions[1].done = true;
            let s = &mut b.sessions[0];
            s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
            s.breaks.remove(&4096);
            s.breaks.insert(pc, bp.clone());
            s.breaks.insert(8196, bp.clone());
            let w = s.parked.get_mut(&a).unwrap();
            w.ready = true;
            w.call[0] = pc;
            let saved = w.call;
            s.pending.insert(
                t,
                Pending {
                    terminal: None,
                    forwarded: None,
                    keep: false,
                    thread: t,
                    creation: None,
                    entry: 8192,
                    gate: 8196,
                    entry_breakpoint: bp,
                    kind: ReturnKind::Syscall,
                    hardware: false,
                },
            );
            let mut file = std::io::Cursor::new(Vec::new());
            file.write_all(b"AB").unwrap();
            packet(p, &context(pc));
            b.stop(0, "T14thread:7;".into(), false).unwrap();
            wire(p, "g;thread:7; vCont;c:8");
            assert_eq!(b.sessions[0].parked[&a].call, saved);
            assert_eq!(b.sessions[0].pending[&t].thread, t);
            assert!(!b.service_waiters(0).unwrap());
            let mut ret = context(8196);
            ret.replace_range(0..2, "01");
            packet(p, &ret);
            packet(p, "OK");
            packet(p, "OK");
            b.stop(0, "T05thread:8;".into(), false).unwrap();
            wire(p, "g;thread:8; z0,2004,4 Z0,2000,4");
            let Some(TraceEvent::SyscallExit {
                thread,
                outcome: OperationOutcome::Success { return_value },
                ..
            }) = b.events.pop_front()
            else {
                panic!()
            };
            assert_eq!(thread, t);
            assert_eq!(return_value, 1);
            assert!(b.events.is_empty());
            assert!(!b.service_waiters(0).unwrap());
            file.write_all(&b"C"[..return_value as usize]).unwrap();
            assert_eq!(file.position(), 3);
            assert_eq!(file.get_ref(), b"ABC");
            b.resume(ResumeCommand {
                thread: t,
                signal: None,
                mode: ResumeMode::Continue,
            })
            .unwrap();
            assert!(b.sessions[0].stopped);
            for _ in 0..2 {
                packet(p, &context(pc));
            }
            packet(p, "OK");
            packet(p, "OK");
            assert!(b.service_waiters(0).unwrap());
            assert!(!b.service_waiters(0).unwrap());
            wire(
                p,
                &format!(
                    "g;thread:7; g;thread:7; z0,{pc:x},4 Z0,{:x},4 vCont;c:7",
                    pc + 4
                ),
            );
            assert!(b.sessions[0].parked.is_empty());
            assert_eq!(b.sessions[0].pending.len(), 1);
            assert_eq!(b.sessions[0].pending[&a].thread, a);
            std::hint::black_box(site);
            eprintln!("routed: window reply=8 count=1 model=ABC offset=3 wake=7 once");
        });
        eprintln!("\nrouted: routed_park_window verified");
    }
    #[test]
    fn routed_park_closure() {
        let (mut child, mut b, mut p) = interrupted_wait();
        b.routed_group = true;
        let s = &mut b.sessions[0];
        packet(&mut p, "T11thread:7;");
        let _ = s.rsp.poll(Duration::from_secs(1)).unwrap().unwrap();
        s.wake_deadline.take();
        s.stopped = true;
        s.thread = tid(8, 1);
        let thread = s.thread;
        let signal = libc::SIGUSR1;
        let token = s
            .signals
            .issue(s.id, thread, s.exec_generation, signal)
            .unwrap();
        assert!(s.signals.pending());
        b.begin_shutdown(Default::default()).unwrap();
        assert!(b.sessions[0].signals.closed() && !b.sessions[0].signals.pending());
        let err = b
            .resume(ResumeCommand {
                thread,
                signal: Some(signal),
                mode: ResumeMode::Signal(token),
            })
            .unwrap_err();
        eprintln!("routed: late delivery {err}");
        assert!(err.to_string().contains("operation after closure"));
        assert!(!b.service_waiters(0).unwrap());
        let mut s = b.sessions.pop().unwrap();
        child.child.kill().unwrap();
        let worker = std::thread::spawn(move || {
            let mut buf = [0; 5];
            p.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"$k#6b");
            packet(&mut p, "X09");
            let mut rest = Vec::new();
            p.read_to_end(&mut rest).unwrap();
            assert!(rest.is_empty());
        });
        let r = s.ordered_teardown();
        child.reaped = s.reaped;
        drop(s);
        worker.join().unwrap();
        eprintln!("routed: closed wire=k {:?}", r.steps);
        assert!(!r.unconfirmed && !r.timed_out);
        assert!(
            r.steps
                .iter()
                .position(|v| *v == TeardownStep::TracerReaped(true))
                .unwrap()
                < r.steps
                    .iter()
                    .position(|v| *v == TeardownStep::TraceeReaped(true))
                    .unwrap()
        );
        eprintln!("\nrouted: routed_park_closure verified");
    }

    #[test]
    fn routed_park_closed_only() {
        peer_case(|b, p| {
            packet(p, &context(8192));
            b.stop(0, "T1ethread:8;".into(), false).unwrap();
            wire(p, "g;thread:8;");
            let Some(TraceEvent::Signal {
                thread,
                signal,
                token,
                ..
            }) = b.events.pop_front()
            else {
                panic!()
            };
            b.sessions[0].signals.close();
            let err = b
                .resume(ResumeCommand {
                    thread,
                    signal: Some(signal),
                    mode: ResumeMode::Signal(token),
                })
                .unwrap_err();
            assert!(err.to_string().contains("signal-delivery-closed"));
            eprintln!("routed: {err}");
            packet(p, &context(8192));
            let err = b.stop(0, "T1ethread:8;".into(), false).unwrap_err();
            assert!(err.to_string().contains("signal-during-teardown"));
            wire(p, "g;thread:8;");
            assert!(b.events.is_empty() && !b.sessions[0].signals.pending());
            eprintln!("routed: {err}");
        });
        eprintln!("\nrouted: routed_park_closed_only verified");
    }
    #[test]
    fn routed_park_mismatch() {
        for fault in [
            "pc",
            "syscall",
            "arg0",
            "arg1",
            "arg2",
            "arg3",
            "generation",
            "site",
            "owner",
            "trap",
            "signal",
            "unrequested",
        ] {
            for phase in ["stop", "wake"] {
                if phase == "wake" && matches!(fault, "trap" | "signal" | "unrequested") {
                    continue;
                }
                peer_case(|b, p| {
                    b.sessions[1].done = true;
                    let s = &mut b.sessions[0];
                    s.stopped = true;
                    let w = s.parked.get_mut(&tid(7, 1)).unwrap();
                    w.ready = true;
                    match fault {
                        "pc" => w.call[0] += 4,
                        "syscall" => w.call[1] = 400,
                        "generation" => w.exec += 1,
                        "site" => s.breaks.clear(),
                        "owner" => {}
                        x if x.starts_with("arg") => {
                            w.call[2 + x[3..].parse::<usize>().unwrap()] += 1
                        }
                        _ => (),
                    }
                    packet(p, &context(4096));
                    let err = if phase == "stop" {
                        let signal = match fault {
                            "trap" => "05",
                            "signal" => "0b",
                            "unrequested" => "11",
                            _ => "14",
                        };
                        if fault == "owner" {
                            s.validate_park(
                                tid(8, 1),
                                &RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap(),
                            )
                            .unwrap_err()
                        } else {
                            b.stop(0, format!("T{signal}thread:7;"), fault != "unrequested")
                                .unwrap_err()
                        }
                    } else if fault == "owner" {
                        s.wake_waiter(tid(8, 1), Some(true)).unwrap_err()
                    } else {
                        b.service_waiters(0).unwrap_err()
                    };
                    assert!(err.to_string().contains("park:"));
                    assert!(b.sessions[0].pending.is_empty() && b.sessions[0].stopped);
                    eprintln!("routed: {phase} {fault} {err}");
                });
            }
        }
        eprintln!("\nrouted: routed_park_mismatch verified");
    }
    #[test]
    fn routed_park_second_owner() {
        peer_case(|b, p| {
            // Both waits name A. The kernel answers each when A ends.
            let regs = RegisterSet::new(Architecture::Aarch64, rsp::unhex(&context(4096)).unwrap())
                .unwrap();
            actions(p);
            actions(p);
            b.intercept(0, tid(8, 1), regs).unwrap();
            assert_eq!(b.sessions[0].parked.len(), 2);
            assert!(b.sessions[0]
                .parked
                .values()
                .all(|w| w.wanted == 42 && !w.ready));
            wire(p, "qfThreadInfo qsThreadInfo qfThreadInfo qsThreadInfo");
        });
        eprintln!("\nrouted: routed_park_second_owner verified");
    }

    /// Answer as the helper does while thread 7 stands at `regs`, with what is written there.
    /// When it runs, its system call returns zero. Ends with the request `last`, or with the
    /// connection, and returns the requests.
    fn remembers(
        p: &std::net::TcpStream,
        mut regs: Vec<u8>,
        last: &'static str,
    ) -> std::thread::JoinHandle<Vec<String>> {
        const PC: usize = 32 * 8;
        // The platform and the test write there.
        let scratch = Box::leak(Box::new([0u64; 2048])).as_mut_ptr() as u64;
        let mut helper = p.try_clone().unwrap();
        std::thread::spawn(move || {
            let (mut byte, mut body, mut seen) = ([0], String::new(), vec![]);
            while helper.read(&mut byte).is_ok_and(|n| n == 1) {
                body.push(byte[0] as char);
                let Some((request, sum)) = body.split_once('#') else {
                    continue;
                };
                if sum.len() < 2 {
                    continue;
                }
                let request = request.trim_start_matches('$').to_owned();
                body.clear();
                match &request[..] {
                    "g;thread:7;" => packet(&mut helper, &rsp::hex(&regs)),
                    "qfThreadInfo" => packet(&mut helper, "m7,8"),
                    "qsThreadInfo" => packet(&mut helper, "l"),
                    "vCont;c:7" => {
                        let pc = u64::from_le_bytes(regs[PC..][..8].try_into().unwrap());
                        regs[PC..][..8].copy_from_slice(&(pc + 4).to_le_bytes());
                        regs[..8].fill(0);
                    }
                    r if r.starts_with("vCont") => {}
                    r if r.starts_with("_M") => packet(&mut helper, &format!("{scratch:x}")),
                    r => {
                        if let Some((number, value)) =
                            r.strip_prefix('P').and_then(|r| r.split_once('='))
                        {
                            let value = rsp::unhex(value.split_once(';').unwrap().0).unwrap();
                            let at = usize::from_str_radix(number, 16).unwrap() * 8;
                            regs[at..][..value.len()].copy_from_slice(&value);
                        }
                        packet(&mut helper, "OK");
                    }
                }
                let end = request == last;
                seen.push(request);
                if end {
                    break;
                }
            }
            seen
        })
    }
    /// Answer the requests of a stopped process as the helper does. `answer` gives the reply
    /// for each question about a thread, counted from 1. Ends with the connection, and returns
    /// the requests.
    fn helper(
        p: &std::net::TcpStream,
        pc: u64,
        threads: &'static str,
        last: &'static str,
        mut answer: impl FnMut(u32, &str) -> String + Send + 'static,
    ) -> std::thread::JoinHandle<Vec<String>> {
        static SCRATCH: [u64; 2048] = [0; 2048];
        let mut helper = p.try_clone().unwrap();
        // It ends with the connection. A limit here would leave the platform with no answer,
        // and for ever under a scripted clock, when this process is held up.
        let limit = helper.read_timeout().unwrap();
        helper.set_read_timeout(None).unwrap();
        std::thread::spawn(move || {
            let (mut asked, mut byte, mut body, mut seen) = (0, [0], String::new(), vec![]);
            // Thread 7 ran for a question. Its call has returned zero.
            let mut returned = false;
            while helper.read(&mut byte).is_ok_and(|n| n == 1) {
                body.push(byte[0] as char);
                let Some((request, sum)) = body.split_once('#') else {
                    continue;
                };
                if sum.len() < 2 {
                    continue;
                }
                let request = request.trim_start_matches('$').to_owned();
                body.clear();
                let reply = match &request[..] {
                    "g;thread:8;" => context(8192),
                    "g;thread:7;" if returned => {
                        let mut regs = rsp::unhex(&context(pc + 4)).unwrap();
                        regs[..8].fill(0);
                        rsp::hex(&regs)
                    }
                    r if r.starts_with("g;") => context(pc),
                    r if r.starts_with("_M") => format!("{:x}", SCRATCH.as_ptr() as u64),
                    "qfThreadInfo" => threads.into(),
                    "qsThreadInfo" => "l".into(),
                    r if r.starts_with("qThreadStopInfo") => {
                        asked += 1;
                        answer(asked, r)
                    }
                    r if r.starts_with("vCont") || r == "c" => String::new(),
                    _ => "OK".into(),
                };
                // A resume has no answer until the program stops.
                if !request.starts_with("vCont") && request != "c" {
                    packet(&mut helper, &reply);
                } else {
                    returned = request == "vCont;c:7";
                }
                // The platform moved the thread to its next question, or back to its wait.
                returned &= !request.starts_with(['G', 'P']);
                let end = request == last;
                seen.push(request);
                if end {
                    break;
                }
            }
            // Both ends of the clone share it. The connection can be closed by now.
            let _ = helper.set_read_timeout(limit);
            seen
        })
    }
    /// Thread 8 stops, and the kernel shows that a parked thread took SIGUSR1. `answer`
    /// gives the helper's reply for each question about a thread, and can move the clock.
    /// Returns the end of the run's reason.
    fn late_name(
        wake: Option<Duration>,
        mut answer: impl FnMut(u32, &std::sync::atomic::AtomicU64) -> &'static str + Send + 'static,
    ) -> String {
        use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
        let mut reason = String::new();
        peer_case(|b, p| {
            let start = Instant::now();
            let clock = Arc::new(AtomicU64::new(0));
            let shown = clock.clone();
            crate::clock::NOW_CALLBACK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    start + Duration::from_millis(shown.load(SeqCst))
                }));
            });
            b.sessions[1].wake_deadline = wake.map(|w| start + w);
            let pc = readable_wait(b);
            let replies = helper(p, pc, "m7,8", "", move |asked, _| {
                answer(asked, &clock).into()
            });
            // Thread 7 is first asked which signals are pending on it. None is.
            let asked = b.stop(0, "T05thread:8;".into(), false);
            let asks = b.sessions[0].pending.get(&tid(7, 1)).map(|w| &w.kind);
            let asks = matches!(asks, Some(ReturnKind::WaiterPending { .. }));
            let asked = asked.and_then(|()| b.stop(0, "T05thread:7;".into(), false));
            park::TAKEN.set(Some(libc::SIGUSR1 as u32));
            let end = asked.and_then(|()| b.stop(0, "T05thread:8;".into(), false));
            assert!(asks, "{end:?}");
            crate::clock::NOW_CALLBACK.with(|slot| *slot.borrow_mut() = None);
            park::TAKEN.set(None);
            // The peer reads what was sent up to here, and then the end.
            b.sessions[0].rsp.test_close();
            replies.join().unwrap();
            reason = end.expect_err("the run must end").to_string();
        });
        eprintln!("routed: reason {reason}");
        reason
    }
    /// A parked thread takes SIGUSR1 while the process is stopped, and its wait is run for its
    /// answer at that moment. The signal goes first, and the wait's call is not made.
    #[test]
    fn routed_park_signal_before_answer() {
        peer_case(|b, p| {
            // The wait's entry and its gate, which the platform reads.
            static CODE: [u32; 2] = [0xd400_1001; 2];
            let pc = CODE.as_ptr() as u64;
            let s = &mut b.sessions[0];
            s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
            let saved = s.breaks.remove(&4096).unwrap();
            s.breaks.insert(pc, saved);
            s.news.routed = true;
            s.news.begun.insert(tid(7, 1));
            s.stopped = true;
            s.thread = tid(8, 1);
            let wait = s.parked.get_mut(&tid(7, 1)).unwrap();
            wait.ready = true;
            wait.call[0] = pc;
            b.sessions[1].done = true;
            park::TAKEN.set(Some(libc::SIGUSR1 as u32));
            let replies = helper(p, pc, "m7,8", "", |_, _| "T1ethread:7;".into());
            let end = b.service_waiters(0);
            park::TAKEN.set(None);
            // The peer reads what was sent up to here, and then the end.
            b.sessions[0].rsp.test_close();
            let seen = replies.join().unwrap();
            assert!(end.unwrap(), "{seen:?}");
            let sent: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
            assert_eq!(sent, ["vCont;S1e:7"], "{seen:?}");
            assert!(b.sessions[0].pending.is_empty());
        });
        eprintln!("\nrouted: routed_park_signal_before_answer verified");
    }
    /// Thread 8 maps a lent file, and parked thread 7 takes SIGUSR1. That shows at the next
    /// resume, or as a stop of its own. Thread 7 gets its one step to the start of its handler.
    /// Until the last report only thread 8 runs, also through a second loan. Then comes the
    /// question about the handler, which begins once, and the wait ends with EINTR.
    #[test]
    fn routed_park_signal_during_loan() {
        for own_stop in [false, true] {
            peer_case(|b, p| {
                let (parked, owner) = (tid(7, 1), tid(8, 1));
                let pc = readable_wait(b);
                let s = &mut b.sessions[0];
                s.news.routed = true;
                s.news.begun.insert(parked);
                s.thread = owner;
                s.loan = Some(owner);
                b.sessions[1].done = true;
                let step = "vCont;S1e:7";
                if own_stop {
                    packet(p, &context(pc));
                    b.stop(0, "T1ethread:7;".into(), false).unwrap();
                    wire(p, "g;thread:7; vCont;S1e:7");
                } else {
                    b.sessions[0].stopped = true;
                    park::TAKEN.set(Some(libc::SIGUSR1 as u32));
                    let replies = helper(p, pc, "m7,8", step, |_, _| "T1ethread:7;".into());
                    let end = b.sessions[0].continue_run();
                    park::TAKEN.set(None);
                    end.unwrap();
                    let seen = replies.join().unwrap();
                    let runs: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
                    assert_eq!(runs, [step], "{seen:?}");
                }
                assert_eq!(b.sessions[0].loan, Some(owner));

                // The step ends at the start of the handler. The kernel saved the wait's state.
                let mut saved = [0u64; 64];
                saved[272 / 8] = pc;
                let mut outer = [0u64; 8];
                outer[48 / 8] = saved.as_mut_ptr() as u64;
                let mut regs = rsp::unhex(&context(trampoline())).unwrap();
                regs[4 * 8..][..8].copy_from_slice(&(outer.as_ptr() as u64).to_le_bytes());
                let replies = remembers(p, regs, "c");
                b.stop(0, "T05thread:7;".into(), false).unwrap();
                let waits = |b: &MacosTraceBackend| {
                    let s = &b.sessions[0];
                    s.pending.is_empty() && s.news.entered.len() == 1 && s.loan == Some(owner)
                };
                assert!(waits(b), "the question is put off");
                // The report asks for a second loan, and the loan stays open between the two.
                for _ in 0..2 {
                    b.sessions[0].stopped = true;
                    b.sessions[0].continue_run().unwrap();
                    assert!(waits(b));
                }
                b.sessions[0].stopped = true;
                let task = b.sessions[0].id;
                b.map_host(task, umbra_platform::MapRequest::End).unwrap();
                b.sessions[0].continue_run().unwrap();
                let Some(ReturnKind::SignalAction { address, .. }) =
                    b.sessions[0].pending.get(&parked).map(|w| &w.kind)
                else {
                    panic!("no question after the last report");
                };
                // The kernel's answer: a handler without SA_RESTART.
                // SAFETY: a zero `sigaction` is valid, and the question names scratch memory.
                unsafe { (*address as *mut libc::sigaction).write_volatile(std::mem::zeroed()) };
                b.stop(0, "T05thread:7;".into(), false).unwrap();
                let seen = replies.join().unwrap();
                let run = |r: &&String| r.starts_with("vCont") || *r == "c";
                let runs: Vec<_> = seen.iter().filter(run).collect();
                // Three times the thread that maps alone, the question, then everyone.
                let expected = ["vCont;c:8", "vCont;c:8", "vCont;c:8", "vCont;c:7", "c"];
                assert_eq!(runs, expected, "{seen:?}");
                assert!(b.sessions[0].news.entered.is_empty());
                // The wait's answer, in the state to which the handler returns.
                let at = saved.as_ptr() as u64;
                let word = |v: u64| rsp::hex(&v.to_le_bytes());
                for (at, value) in [(at + 16, libc::EINTR as u64), (at + 272, pc + 4)] {
                    let write = format!("M{at:x},8:{}", word(value));
                    assert!(seen.contains(&write), "{write}: {seen:?}");
                }
            });
        }
        eprintln!("\nrouted: routed_park_signal_during_loan verified");
    }
    /// The same with a signal that ends the process: its step has no handler to begin.
    #[test]
    fn routed_park_loan_signal_ends() {
        peer_case(|b, p| {
            let (parked, owner) = (tid(7, 1), tid(8, 1));
            let pc = readable_wait(b);
            let s = &mut b.sessions[0];
            // This process has no handler for SIGUSR1.
            s.id.0.native_id = u64::from(std::process::id());
            s.news.routed = true;
            s.loan = Some(owner);
            packet(p, &context(pc));
            b.stop(0, "T1ethread:7;".into(), false).unwrap();
            wire(p, "g;thread:7; vCont;S1e:7");
            let s = &b.sessions[0];
            assert!(s.frame.is_none() && !s.parked.contains_key(&parked));
        });
        eprintln!("\nrouted: routed_park_loan_signal_ends verified");
    }
    /// Thread 8 maps a lent file, and thread 9, which has no parked wait, stops with a signal.
    /// The call for a child's end is owed until after the report, with and without a parked
    /// wait. An ordinary signal is kept. With a pending call it ends the run as on any other
    /// return window.
    #[test]
    fn routed_park_loan_other_thread() {
        let mut wrong = Vec::new();
        for (parked, stop, expected) in [
            (true, "T14thread:9;", "owed"),
            (false, "T14thread:9;", "owed"),
            (true, "T1ethread:9;", "[\"vCont;c:8\"]"),
            (false, "T1ethread:9;", "[\"vCont;c:8\"]"),
        ] {
            peer_case(|b, p| {
                let pc = readable_wait(b);
                let s = &mut b.sessions[0];
                // This process has a handler for both signals.
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.news.routed = true;
                s.loan = Some(tid(8, 1));
                if !parked {
                    s.parked.clear();
                }
                let replies = helper(p, pc + 8, "m7,8,9", "", |_, _| unreachable!());
                let end = b.stop(0, stop.into(), false);
                b.sessions[0].rsp.test_close();
                let seen = replies.join().unwrap();
                let runs: Vec<_> = seen.iter().filter(|r| r.starts_with("vCont")).collect();
                let s = &b.sessions[0];
                let found = match end {
                    Err(e) => e.to_string(),
                    Ok(()) if !b.events.is_empty() => "goes to the supervisor".into(),
                    Ok(()) if s.news.notice == park::Notice::Lost && runs == ["vCont;c:8"] => {
                        "owed".into()
                    }
                    Ok(()) => format!("{runs:?}"),
                };
                if !found.contains(expected) {
                    wrong.push(format!("parked {parked}, {stop} {found}, not {expected}"));
                }
            });
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        // The owed call comes after the report, once: nothing is owed after the handler's entry,
        // and a further resume without a new end of a child sends nothing.
        for parked in [true, false] {
            peer_case(|b, p| {
                const SP: u64 = 0x9000;
                let (owner, thread) = (tid(8, 1), tid(9, 1));
                let pc = readable_wait(b);
                let mut saved = [0u64; 64];
                (saved[272 / 8], saved[264 / 8]) = (pc + 4, SP);
                let mut outer = [0u64; 8];
                outer[48 / 8] = saved.as_mut_ptr() as u64;
                let at = Stands::default();
                let all = [7, 8, 9].map(|t| (t, standing(if t == 7 { pc } else { pc + 4 }, SP)));
                at.lock().unwrap().extend(all);
                let s = &mut b.sessions[0];
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.news.routed = true;
                s.loan = Some(owner);
                if !parked {
                    s.parked.clear();
                }
                park::TOLD.with(|told| told.borrow_mut().clear());
                let sent = || park::TOLD.with(|told| told.borrow().clone());
                let replies = stands(p, if parked { "m7,8,9" } else { "m8,9" }, &at);
                b.stop(0, "T14thread:9;".into(), false).unwrap();
                // The report asks for a second loan.
                b.sessions[0].stopped = true;
                b.sessions[0].continue_run().unwrap();
                assert!(sent().is_empty(), "nothing is sent during a loan");
                assert_eq!(b.sessions[0].news.owed[&thread].len(), 1);
                let task = b.sessions[0].id;
                b.sessions[0].stopped = true;
                b.map_host(task, umbra_platform::MapRequest::End).unwrap();
                b.sessions[0].continue_run().unwrap();
                // The program is asked what is pending and which handler it has. Nothing is, and
                // the handler is the one from before the loan. Each answer returns at its gate.
                while let Some((&asked, question)) = b.sessions[0].pending.iter().next() {
                    let id = asked.0.native_id;
                    let gate = question.gate;
                    let mut all = at.lock().unwrap();
                    let regs = all.get_mut(&id).unwrap();
                    (regs[PC], regs[0]) = (gate, 0);
                    drop(all);
                    b.stop(0, format!("T05thread:{id};"), false).unwrap();
                }
                assert_eq!(sent(), [9], "parked {parked}");
                // Its own stop, then the step to the start of the handler. Without a parked wait
                // the supervisor gives the signal back.
                b.stop(0, "T14thread:9;".into(), false).unwrap();
                if let Some(TraceEvent::Signal {
                    thread,
                    signal,
                    token,
                    ..
                }) = b.events.pop_front()
                {
                    assert!(!parked);
                    b.resume(ResumeCommand {
                        thread,
                        signal: Some(signal),
                        mode: ResumeMode::Signal(token),
                    })
                    .unwrap();
                }
                let begun = in_handler(libc::SIGCHLD, SP - 0x800, &outer);
                at.lock().unwrap().insert(9, begun);
                b.stop(0, "T05thread:9;".into(), false).unwrap();
                let clear = |b: &MacosTraceBackend| {
                    let news = &b.sessions[0].news;
                    news.owed.is_empty() && news.notice != park::Notice::Lost
                };
                assert!(
                    clear(b),
                    "parked {parked}: still owed at the handler's entry"
                );
                b.sessions[0].stopped = true;
                b.sessions[0].continue_absorbed().unwrap();
                b.sessions[0].rsp.test_close();
                let seen = replies.join().unwrap();
                assert!(clear(b) && b.events.is_empty());
                assert_eq!(sent(), [9], "parked {parked}: {seen:?}");
                let steps = seen.iter().filter(|r| *r == "vCont;S14:9").count();
                assert_eq!(steps, 1, "parked {parked}: {seen:?}");
            });
        }
        eprintln!("\nrouted: routed_park_loan_other_thread verified");
    }
    /// The registers of each thread, as the platform and the test last set them.
    type Stands = Arc<std::sync::Mutex<std::collections::BTreeMap<u64, [u64; 34]>>>;
    /// A thread at `pc`, with the registers of a `wait4` for child 42.
    fn standing(pc: u64, sp: u64) -> [u64; 34] {
        let mut regs = [0; 34];
        (regs[0], regs[16], regs[31], regs[PC]) = (42, 7, sp, pc);
        regs
    }
    /// The start of a handler for `signal`, whose saved state is at `outer`.
    fn in_handler(signal: i32, sp: u64, outer: &[u64; 8]) -> [u64; 34] {
        let mut regs = standing(trampoline(), sp);
        // No details are in the saved state, so the same place serves for them.
        (regs[2], regs[3], regs[4]) = (signal as u64, outer.as_ptr() as u64, outer.as_ptr() as u64);
        regs
    }
    /// The helper's side of a program whose threads stand where `at` says. A resume has no answer.
    /// Returns the resumes.
    fn stands(
        p: &std::net::TcpStream,
        threads: &'static str,
        at: &Stands,
    ) -> std::thread::JoinHandle<Vec<String>> {
        let scratch = Box::leak(Box::new([0u64; 2048])).as_ptr() as u64;
        let at = at.clone();
        let mut helper = p.try_clone().unwrap();
        helper.set_read_timeout(None).unwrap();
        std::thread::spawn(move || {
            let (mut byte, mut body, mut seen) = ([0], String::new(), vec![]);
            while helper.read(&mut byte).is_ok_and(|n| n == 1) {
                body.push(byte[0] as char);
                let Some((request, sum)) = body.split_once('#') else {
                    continue;
                };
                if sum.len() < 2 {
                    continue;
                }
                let request = request.trim_start_matches(['$', '+']).to_owned();
                body.clear();
                let reply = match &request[..] {
                    r if r.starts_with("vCont") || r == "c" => {
                        seen.push(request);
                        continue;
                    }
                    r if r.starts_with("g;thread:") => {
                        let id = r[9..].trim_end_matches(';');
                        let id = u64::from_str_radix(id, 16).unwrap();
                        let regs = at.lock().unwrap()[&id];
                        rsp::hex(
                            &regs
                                .iter()
                                .flat_map(|x| x.to_le_bytes())
                                .collect::<Vec<_>>(),
                        )
                    }
                    "qfThreadInfo" => threads.into(),
                    "qsThreadInfo" => "l".into(),
                    r if r.starts_with("_M") => format!("{scratch:x}"),
                    r => {
                        if let Some((number, rest)) =
                            r.strip_prefix('P').and_then(|r| r.split_once('='))
                        {
                            let (value, thread) = rest.split_once(";thread:").unwrap();
                            let value = rsp::unhex(value).unwrap().try_into().unwrap();
                            let hex = |n: &str| u64::from_str_radix(n, 16).unwrap();
                            let id = hex(thread.trim_end_matches(';'));
                            at.lock().unwrap().get_mut(&id).unwrap()[hex(number) as usize] =
                                u64::from_le_bytes(value);
                        }
                        "OK".into()
                    }
                };
                packet(&mut helper, &reply);
            }
            seen
        })
    }
    /// Thread 8 maps a lent file. Threads 9 and 10 have no parked wait and take ordinary signals:
    /// each of `stops`. Until the last report only thread 8 runs, also through a second loan.
    /// Then the signals come in this order, each alone for one step, to the start of its handler.
    /// With `late` the step finds the signal still pending, and the thread's own stop is first.
    /// Returns the resumes after the last report, or the reason of the run's end.
    fn kept(parked: bool, late: bool, stops: &[&'static str]) -> Vec<String> {
        let mut found = vec![];
        peer_case(|b, p| {
            const SP: u64 = 0x9000;
            let pc = readable_wait(b);
            let owner = tid(8, 1);
            // The state that the kernel saved for a handler: where the thread was.
            let mut saved = [0u64; 64];
            (saved[272 / 8], saved[264 / 8]) = (pc + 4, SP);
            let mut outer = [0u64; 8];
            outer[48 / 8] = saved.as_mut_ptr() as u64;
            let at = Stands::default();
            let all = [7, 8, 9, 10].map(|t| (t, standing(if t == 7 { pc } else { pc + 4 }, SP)));
            at.lock().unwrap().extend(all);
            let s = &mut b.sessions[0];
            s.id.0.native_id = (i32::MAX - 2) as u64;
            s.news.routed = true;
            s.loan = Some(owner);
            if !parked {
                s.parked.clear();
            }
            let replies = stands(p, if parked { "m7,8,9,a" } else { "m8,9,a" }, &at);
            let mut end = Ok(());
            for stop in stops {
                end = end.and_then(|_| b.stop(0, (*stop).into(), false));
            }
            // The report asks for a second loan.
            if end.is_ok() {
                b.sessions[0].stopped = true;
                end = b.sessions[0].continue_run();
            }
            let mut steps = 0;
            if end.is_ok() {
                b.sessions[0].stopped = true;
                let task = b.sessions[0].id;
                b.map_host(task, umbra_platform::MapRequest::End).unwrap();
                end = b.sessions[0].continue_run();
                steps = stops.len();
            }
            for stop in stops.iter().take(steps) {
                if end.is_err() {
                    break;
                }
                let id = if stop.contains(":9;") { 9 } else { 10 };
                if late {
                    end = b.stop(0, (*stop).into(), false);
                }
                let signal = if stop.starts_with("T1e") { 30 } else { 31 };
                let begun = in_handler(signal, SP - 0x800, &outer);
                at.lock().unwrap().insert(id, begun);
                let step = format!("T05thread:{id:x};");
                end = end.and_then(|_| b.stop(0, step, false));
            }
            b.sessions[0].rsp.test_close();
            let seen = replies.join().unwrap();
            assert!(b.events.is_empty(), "no signal goes to the supervisor");
            found = match end {
                Err(e) => vec![e.to_string()],
                Ok(()) => {
                    let (loan, rest) = seen.split_at(stops.len() + 1);
                    assert!(loan.iter().all(|r| r == "vCont;c:8"), "{seen:?}");
                    rest.to_vec()
                }
            };
        });
        found
    }
    /// An ordinary signal of a thread without a parked wait waits for the last report.
    #[test]
    fn routed_park_loan_kept() {
        let mut wrong = Vec::new();
        // With a parked wait its thread is asked about the handler next, alone as ever.
        for (parked, late, all) in [
            (false, false, "c"),
            (false, true, "c"),
            (true, false, "vCont;c:7"),
            (true, true, "vCont;c:7"),
        ] {
            let found = kept(parked, late, &["T1ethread:9;"]);
            let steps = if late { 2 } else { 1 };
            let mut expected = vec!["vCont;S1e:9".to_owned(); steps];
            expected.push(all.into());
            if found != expected {
                wrong.push(format!("parked {parked}, late {late}: {found:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_loan_kept verified");
    }
    /// Two threads took one each. Both handlers begin before the program goes on.
    #[test]
    fn routed_park_loan_kept_order() {
        let found = kept(false, false, &["T1ethread:9;", "T1fthread:a;"]);
        assert_eq!(found, ["vCont;S1e:9", "vCont;S1f:a", "c"]);
        eprintln!("\nrouted: routed_park_loan_kept_order verified");
    }
    /// The send of a kept signal finds no such thread. If the process does not list it any more,
    /// it has ended, and its signal with it. If it is still listed, it only could not be read.
    #[test]
    fn routed_park_loan_kept_gone() {
        const PROC_PIDLISTTHREADIDS: i32 = 28;
        let mut child = std::process::Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let mut ids = [0u64; 8];
        let size = std::mem::size_of_val(&ids) as i32;
        // SAFETY: a writable array and its own size.
        let n = unsafe {
            libc::proc_pidinfo(pid, PROC_PIDLISTTHREADIDS, 0, ids.as_mut_ptr().cast(), size)
        };
        let mut found = Vec::new();
        for id in [ids[0], u64::MAX >> 1] {
            peer_case(|b, p| {
                let pc = readable_wait(b);
                let at = Stands::default();
                at.lock().unwrap().insert(id, standing(pc + 4, 0x9000));
                let s = &mut b.sessions[0];
                s.parked.clear();
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.loan = Some(tid(8, 1));
                let replies = stands(p, "m8", &at);
                b.stop(0, format!("T1ethread:{id:x};"), false).unwrap();
                let s = &mut b.sessions[0];
                // The thread list is read from this process, and the other facts from the child.
                own_memory(s);
                s.news.routed = false;
                s.id.0.native_id = pid as u64;
                s.loan = None;
                s.stopped = true;
                let end = s.continue_run().map_err(|e| e.to_string());
                s.rsp.test_close();
                let last = replies.join().unwrap().pop().unwrap();
                found.push(end.err().unwrap_or(last));
            });
        }
        drop(child.stdin.take());
        child.wait().unwrap();
        assert!(n >= 8 && ids[0] != 0);
        let (read, ended) = (&found[0], &found[1]);
        assert!(read.contains("could not be read"), "{found:?}");
        assert_eq!(ended, "c");
        eprintln!("\nrouted: routed_park_loan_kept_gone verified");
    }
    /// The CPU time of waiting thread 7 rose when its child ended, and no stop has shown the
    /// child's signal. A call is made in its place only if thread 7 must have taken it. If the
    /// thread blocks SIGCHLD, the rise was a wake. If a SIGUSR1 that it blocks became pending on
    /// it, that can be the cause too, and the child's signal is still to come: the run ends.
    #[test]
    fn routed_park_used_or_woken() {
        let bit = |signal: i32| 1u32 << (signal - 1);
        let (usr1, child) = (bit(libc::SIGUSR1), bit(libc::SIGCHLD));
        let mut wrong = Vec::new();
        for (mask, pending, expected) in [
            (0, 0, "call"),
            (usr1, 0, "call"),
            (usr1, usr1, "reason"),
            (child, child, "none"),
            (child | usr1, child | usr1, "none"),
        ] {
            let mut memory = vec![0u32; 4096];
            let at = memory.as_mut_ptr();
            let mut seen = String::new();
            peer_case(|b, p| {
                let owner = tid(7, 1);
                let pc = readable_wait(b);
                let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
                b.sessions[1].done = true;
                b.sessions[1].news.explained = true;
                b.sessions[1].news.taker = Some(owner);
                let s = &mut b.sessions[0];
                s.news.routed = true;
                s.news.begun.insert(owner);
                s.news.notice = park::Notice::Due;
                s.stopped = true;
                s.thread = owner;
                s.parked.get_mut(&owner).unwrap().ready = true;
                // The thread's answers are written here: its mask, then its pending signals.
                s.scratch.push((at as u64 + 16, 4096, 0));
                let regs = s.regs(owner).unwrap();
                s.query_mask(owner, pc, regs, at as u64).unwrap();
                let mut end = Ok(());
                for (word, value) in [(0, mask), (4, pending)] {
                    // SAFETY: both words are in `memory`, which outlives this process's reads.
                    unsafe { at.add(word).write_volatile(value) };
                    end = b.stop(0, "T05thread:7;".into(), false);
                    let window = b.sessions[0].pending.get(&owner).map(|w| &w.kind);
                    let port = matches!(window, Some(ReturnKind::WaiterPort { .. }));
                    if end.is_err() || port || window.is_none() {
                        break;
                    }
                }
                let s = &b.sessions[0];
                let window = s.pending.get(&owner).map(|w| &w.kind);
                seen = match end {
                    Err(e) if e.to_string().contains("Umbra cannot tell whether it took") => {
                        "reason".into()
                    }
                    Err(e) => e.to_string(),
                    Ok(()) if matches!(window, Some(ReturnKind::WaiterPort { .. })) => {
                        "call".into()
                    }
                    Ok(()) if s.news.notice == park::Notice::Lost => "lost".into(),
                    Ok(()) => "none".into(),
                };
                b.sessions[0].rsp.test_close();
                replies.join().unwrap();
            });
            if seen != expected {
                wrong.push(format!("{mask:x} {pending:x}: {seen}, not {expected}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_used_or_woken verified");
    }
    /// Two children end, each end explains one rise, and the program can install another handler
    /// in between. The late call of thread 7 compares with the handler at its own rise, whatever
    /// a later rise finds.
    #[test]
    fn routed_park_handler_at_rise() {
        const FIRST: u64 = 0x1000;
        const SECOND: u64 = 0x2000;
        let mut wrong = Vec::new();
        for (name, rises, now, right) in [
            ("same", [(7, FIRST), (7, FIRST)], FIRST, true),
            (
                "changed after both",
                [(7, FIRST), (7, FIRST)],
                SECOND,
                false,
            ),
            ("own later rise", [(7, FIRST), (7, SECOND)], SECOND, false),
            (
                "another's later rise",
                [(7, FIRST), (8, SECOND)],
                SECOND,
                false,
            ),
            (
                "another's earlier rise",
                [(8, FIRST), (7, SECOND)],
                SECOND,
                true,
            ),
        ] {
            let mut memory = vec![0u32; 4096];
            let at = memory.as_mut_ptr();
            peer_case(|b, p| {
                let owner = tid(7, 1);
                let pc = readable_wait(b);
                let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
                let (r, _peer) = Rsp::retirement_test_pair();
                let mut second = session(43, r);
                second.parent = Some(0);
                (second.stopped, second.torn_down) = (true, true);
                b.sessions.push(second);
                b.sessions[1].done = true;
                b.sessions[2].done = true;
                let s = &mut b.sessions[0];
                // This process has a SIGCHLD handler.
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.news.routed = true;
                for (thread, handler) in rises {
                    b.sessions[0].handler_shown(handler);
                    b.rises_for_end(tid(thread, 1));
                }
                let s = &mut b.sessions[0];
                s.news.begun.insert(owner);
                s.news.notice = park::Notice::Due;
                s.stopped = true;
                s.thread = owner;
                s.parked.get_mut(&owner).unwrap().ready = true;
                // The thread's answer is written here: it blocks no signal.
                s.scratch.push((at as u64 + 16, 4096, 0));
                s.handler_shown(now);
                let regs = s.regs(owner).unwrap();
                s.query_mask(owner, pc, regs, at as u64).unwrap();
                b.stop(0, "T05thread:7;".into(), false).unwrap();
                let end = b.sessions[0].late_call_at(owner, now);
                let end = end.map_err(|e| e.to_string());
                let reason = |e: &String| e.contains("another handler is installed");
                if !(right && end.is_ok() || !right && end.as_ref().is_err_and(reason)) {
                    wrong.push(format!("{name}: {end:?}"));
                }
                b.sessions[0].rsp.test_close();
                replies.join().unwrap();
            });
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_handler_at_rise verified");
    }
    /// Thread 7 comes to an `exec`, and thread 8 is in the handler of a lost signal that began
    /// late. The `exec` waits while the handler is open, or while the frames do not tell. At
    /// the limit it cuts off an open one, and the run ends if nothing tells.
    #[test]
    fn routed_park_exec_late_handler() {
        // The record of the thread's first function.
        let memory = [0u64, 8192];
        let fp = memory.as_ptr() as u64;
        let begun = [4096, 512, fp, 8192];
        let open = [8192, 1024, fp, trampoline()];
        // On a stack of its own, with a frame record that is not valid.
        let hidden = [8192, 0x9000, 9, 8192];
        let mut wrong = Vec::new();
        for (name, places, expected) in [
            ("open", [open; 3], ["waits", "waits", "goes on"]),
            ("over", [begun; 3], ["goes on"; 3]),
            ("hidden", [hidden; 3], ["waits", "waits", "ends"]),
            (
                "hidden, then over",
                [hidden, hidden, begun],
                ["waits", "waits", "goes on"],
            ),
        ] {
            peer_case(|b, p| {
                let (caller, second) = (tid(7, 1), tid(8, 1));
                let place = Arc::new(Mutex::new(Some(at_place(begun))));
                answers(p, &place);
                let s = &mut b.sessions[0];
                own_memory(s);
                s.parked.clear();
                s.stopped = true;
                s.thread = caller;
                s.begins_late_on(second);
                begins(s, second, begun);
                let mut exec = rsp::unhex(&context(4096)).unwrap();
                exec[16 * 8] = 59;
                let exec = RegisterSet::new(Architecture::Aarch64, exec).unwrap();
                let start = Instant::now();
                let millis = Duration::from_millis(1);
                let mut seen = Vec::new();
                let times = [start, start + STOP_BUDGET - millis, start + STOP_BUDGET];
                for (at, now) in times.into_iter().zip(places) {
                    at_time(at);
                    *place.lock().unwrap() = Some(at_place(now));
                    seen.push(match s.exec_waits(caller, &exec) {
                        Ok(true) => "waits".to_string(),
                        Ok(false) => "goes on".into(),
                        Err(e) if e.to_string().contains("may still run its handler") => {
                            "ends".into()
                        }
                        Err(e) => e.to_string(),
                    });
                }
                crate::clock::SCRIPT.set(None);
                if seen != expected {
                    wrong.push(format!("{name}: {seen:?}, not {expected:?}"));
                }
            });
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_exec_late_handler verified");
    }
    /// The SIGUSR1 handler of waiting thread 7 is about to begin, and SIGCHLD stops were answered
    /// with no signal before. Each thread that had one is sent it again before the program goes
    /// on, and no other thread is.
    #[test]
    fn routed_park_lost_before_handler() {
        let mut wrong = Vec::new();
        for (losers, expected) in [
            (vec![7], vec![7]),
            (vec![8], vec![8]),
            (vec![8, 7, 8], vec![7, 8]),
            (vec![], vec![]),
        ] {
            let mut memory = vec![0u32; 4096];
            let at = memory.as_mut_ptr();
            let mut seen = Vec::new();
            park::TOLD.with(|told| told.borrow_mut().clear());
            peer_case(|b, p| {
                let owner = tid(7, 1);
                let pc = readable_wait(b);
                let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
                let s = &mut b.sessions[0];
                s.news.routed = true;
                s.stopped = true;
                s.thread = owner;
                s.parked.clear();
                // This process has a SIGCHLD handler.
                s.id.0.native_id = (i32::MAX - 2) as u64;
                s.scratch.push((at as u64 + 16, 4096, 0));
                for &thread in &losers {
                    s.owe(tid(thread, 1)).unwrap();
                }
                let regs = s.regs(owner).unwrap();
                let begins = park::Interrupted {
                    thread: owner,
                    entry: pc,
                    signal: libc::SIGUSR1,
                };
                s.query_restart(begins, regs).unwrap();
                let Some(ReturnKind::SignalAction { address, .. }) =
                    s.pending.get(&owner).map(|w| &w.kind)
                else {
                    panic!("no question about the handler");
                };
                // The kernel's answer: the handler's flags.
                // SAFETY: a zero `sigaction` is valid.
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_flags = libc::SA_RESTART;
                // SAFETY: the question's answer has its place in `memory`.
                unsafe { (*address as *mut libc::sigaction).write_volatile(action) };
                // Nothing is sent while the question is open.
                assert!(park::TOLD.with(|told| told.borrow().is_empty()));
                b.stop(0, "T05thread:7;".into(), false).unwrap();
                let s = &b.sessions[0];
                assert!(s.pending.is_empty());
                assert_eq!(
                    s.news.notice == park::Notice::Sent,
                    !losers.is_empty(),
                    "{losers:?}"
                );
                seen = park::TOLD.with(|told| told.borrow().clone());
                b.sessions[0].rsp.test_close();
                replies.join().unwrap();
            });
            if seen != expected {
                wrong.push(format!("{losers:?}: {seen:?}, not {expected:?}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        eprintln!("\nrouted: routed_park_lost_before_handler verified");
    }
    /// A resume is about to answer a SIGCHLD that no stop reported, and nothing tells which
    /// thread took it. `answer` is as in `late_name`. Returns the end of the run's reason, or
    /// the resume that gives the signal.
    fn child_name(
        mut answer: impl FnMut(u32, &std::sync::atomic::AtomicU64) -> &'static str + Send + 'static,
    ) -> std::result::Result<Option<String>, String> {
        use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
        let mut found = Ok(None);
        peer_case(|b, p| {
            let start = Instant::now();
            let clock = Arc::new(AtomicU64::new(0));
            let shown = clock.clone();
            crate::clock::NOW_CALLBACK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    start + Duration::from_millis(shown.load(SeqCst))
                }));
            });
            let pc = readable_wait(b);
            let replies = helper(p, pc, "m7,8", "", move |asked, _| {
                answer(asked, &clock).into()
            });
            let s = &mut b.sessions[0];
            // This process has a SIGCHLD handler.
            s.id.0.native_id = (i32::MAX - 2) as u64;
            s.stopped = true;
            park::TAKEN.set(Some(libc::SIGCHLD as u32));
            let given = s.unseen(None, start + STOP_BUDGET, "c");
            crate::clock::NOW_CALLBACK.with(|slot| *slot.borrow_mut() = None);
            park::TAKEN.set(None);
            s.rsp.test_close();
            replies.join().unwrap();
            found = given.map_err(|e| e.to_string());
        });
        eprintln!("routed: child signal {found:?}");
        found
    }
    /// The helper names no thread for a SIGCHLD: the run ends and says so.
    #[test]
    fn routed_park_child_unnamed() {
        let end = child_name(|_, clock| {
            clock.fetch_add(500, std::sync::atomic::Ordering::SeqCst);
            "T05thread:8;"
        });
        let reason = end.expect_err("the run must end");
        assert!(reason.contains("named no thread for a SIGCHLD that a resume answers"));
        eprintln!("\nrouted: routed_park_child_unnamed verified");
    }
    /// It names the thread, but only after the limit. That answer does not count.
    #[test]
    fn routed_park_child_named_too_late() {
        let end = child_name(|asked, clock| {
            if asked < 4 {
                clock.store(1000, std::sync::atomic::Ordering::SeqCst);
                return "T05thread:8;";
            }
            clock.store(5100, std::sync::atomic::Ordering::SeqCst);
            "T14thread:8;"
        });
        let reason = end.expect_err("a late answer does not count");
        assert!(reason.contains("named no thread for a SIGCHLD that a resume answers"));
        eprintln!("\nrouted: routed_park_child_named_too_late verified");
    }
    /// Thread 8 is given its SIGUSR1, and the kernel shows a SIGCHLD that thread 7 took. The run
    /// goes on: thread 8 takes one step to its handler, and the lost call stays owed until then.
    #[test]
    fn routed_park_two_signals() {
        peer_case(|b, p| {
            let pc = readable_wait(b);
            let replies = helper(p, pc, "m7,8", "", |_, request| {
                match request.ends_with("7") {
                    true => "T14thread:7;",
                    false => "T1ethread:8;",
                }
                .into()
            });
            let s = &mut b.sessions[0];
            s.parked.clear();
            // This process has handlers for both.
            s.id.0.native_id = (i32::MAX - 2) as u64;
            (s.stopped, s.thread) = (true, tid(8, 1));
            (s.news.routed, s.news.caught, s.news.signal) = (true, true, libc::SIGUSR1);
            let token = s
                .signals
                .issue(s.id, s.thread, s.exec_generation, libc::SIGUSR1)
                .unwrap();
            park::TAKEN.set(Some(libc::SIGCHLD as u32));
            let given = b.resume(ResumeCommand {
                thread: tid(8, 1),
                signal: Some(libc::SIGUSR1),
                mode: ResumeMode::Signal(token),
            });
            park::TAKEN.set(None);
            b.sessions[0].rsp.test_close();
            let seen = replies.join().unwrap();
            eprintln!("routed: two signals {given:?} {seen:?}");
            given.unwrap();
            assert_eq!(seen.last().map(String::as_str), Some("vCont;S1e:8"));
        });
        eprintln!("\nrouted: routed_park_two_signals verified");
    }
    /// Thread 7 lost a SIGCHLD and is sent it again while thread 8 is stopped. It takes the signal
    /// a moment later, as the kernel's record then shows. The resume gives it that signal and does
    /// not answer it with nothing.
    #[test]
    fn routed_park_two_signals_sent_again() {
        peer_case(|b, p| {
            let pc = readable_wait(b);
            let replies = helper(p, pc, "m7,8", "", |_, request| {
                match request.ends_with("7") {
                    true => "T14thread:7;",
                    false => "T05thread:8;",
                }
                .into()
            });
            let s = &mut b.sessions[0];
            s.parked.clear();
            s.id.0.native_id = (i32::MAX - 2) as u64;
            (s.stopped, s.thread) = (true, tid(8, 1));
            (s.news.routed, s.news.caught, s.news.signal) = (true, true, libc::SIGTRAP);
            s.lost_before(tid(7, 1));
            // The first two looks find the thread on its way to the signal.
            let mut looks = 0;
            park::TIMES.with(|t| {
                *t.borrow_mut() = Some(Box::new(move |_| {
                    looks += 1;
                    if looks == 3 {
                        park::TAKEN.set(Some(libc::SIGCHLD as u32));
                    }
                    Some((looks, looks > 2))
                }));
            });
            park::TAKEN.set(Some(0));
            let given = s.go("c");
            park::TIMES.with(|t| *t.borrow_mut() = None);
            park::TAKEN.set(None);
            b.sessions[0].rsp.test_close();
            let seen = replies.join().unwrap();
            eprintln!("routed: sent again {given:?} {seen:?}");
            given.unwrap();
            assert_eq!(seen.last().map(String::as_str), Some("vCont;S14:7"));
        });
        eprintln!("\nrouted: routed_park_two_signals_sent_again verified");
    }
    /// The helper names the thread, but only after the limit of the whole search.
    #[test]
    fn routed_park_named_too_late() {
        let reason = late_name(None, |asked, clock| {
            // The last question begins one second after the search, so its own limit is later.
            clock.store(
                if asked < 4 { 1000 } else { 5100 },
                std::sync::atomic::Ordering::SeqCst,
            );
            if asked < 4 {
                return "T05thread:8;";
            }
            "T1ethread:7;"
        });
        assert!(reason.contains("named no thread for signal 30 within 5."));
        eprintln!("\nrouted: routed_park_named_too_late verified");
    }
    /// Another process's interrupt is due in one second. The search ends then.
    #[test]
    fn routed_park_named_wake_due() {
        let reason = late_name(Some(Duration::from_secs(1)), |_, clock| {
            clock.fetch_add(100, std::sync::atomic::Ordering::SeqCst);
            "T05thread:8;"
        });
        assert!(reason.contains("named no thread for signal 30 within 1."));
        eprintln!("\nrouted: routed_park_named_wake_due verified");
    }

    /// A wait of thread 7 is held while thread 8 stops, twice or three times. At the second
    /// stop thread 9 has taken SIGCHLD, and child 1 may have ended. `time` gives thread 7's CPU time
    /// for each stop and each look in it, both counted from 0, and can move the clock. Returns
    /// the requests up to the first resume of thread 7, and the run's end.
    fn held_time(
        wake: Option<Duration>,
        ready: bool,
        mut time: impl FnMut(u32, u32, &std::sync::atomic::AtomicU64) -> Option<(u64, bool)> + 'static,
    ) -> (Vec<String>, String) {
        use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
        let mut result = (Vec::new(), String::new());
        peer_case(|b, p| {
            static CODE: [u32; 2] = [0xd400_1001; 2];
            let pc = CODE.as_ptr() as u64;
            let start = Instant::now();
            let clock = Arc::new(AtomicU64::new(0));
            let shown = clock.clone();
            crate::clock::NOW_CALLBACK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    start + Duration::from_millis(shown.load(SeqCst))
                }));
            });
            let (stop, look) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
            let (at, count) = (stop.clone(), look.clone());
            park::TIMES.with(|t| {
                *t.borrow_mut() = Some(Box::new(move |_| {
                    time(at.load(SeqCst), count.fetch_add(1, SeqCst), &clock)
                }));
            });
            let s = &mut b.sessions[0];
            s.task = Arc::new(Task::acquire(std::process::id() as i32).unwrap());
            let saved = s.breaks.remove(&4096).unwrap();
            s.breaks.insert(pc, saved);
            s.news.begun.insert(tid(7, 1));
            // The question at the start of the wait has its answer: nothing is pending.
            s.news.old.insert(tid(7, 1), 0);
            s.parked.get_mut(&tid(7, 1)).unwrap().call[0] = pc;
            b.sessions[1].wake_deadline = wake.map(|w| start + w);
            b.sessions[1].news.closed = Some(start);
            let replies = helper(p, pc, "m7,8,9", "", |_, request| {
                let taker = request == "qThreadStopInfo9";
                if taker {
                    "T14thread:9;"
                } else {
                    "T05thread:7;"
                }
                .into()
            });
            let end = b.stop(0, "T05thread:8;".into(), false).and_then(|()| {
                stop.store(1, SeqCst);
                look.store(0, SeqCst);
                park::TAKEN.set(Some(libc::SIGCHLD as u32));
                b.sessions[1].done = ready;
                b.sessions[0].parked.get_mut(&tid(7, 1)).unwrap().ready = ready;
                b.stop(0, "T05thread:8;".into(), false)?;
                if ready {
                    return b.service_waiters(0).map(drop);
                }
                stop.store(2, SeqCst);
                look.store(0, SeqCst);
                park::TAKEN.set(None);
                b.stop(0, "T05thread:8;".into(), false)
            });
            crate::clock::NOW_CALLBACK.with(|slot| *slot.borrow_mut() = None);
            park::TIMES.with(|t| *t.borrow_mut() = None);
            park::TAKEN.set(None);
            b.sessions[0].rsp.test_close();
            let mut seen = replies.join().unwrap();
            let run = seen.iter().position(|r| r == "vCont;c:7");
            seen.truncate(run.map_or(seen.len(), |at| at + 1));
            result = (seen, end.map_or_else(|e| e.to_string(), |()| "none".into()));
        });
        eprintln!("routed: end {}", result.1);
        result
    }
    /// The held thread was asked with `sigpending` (52) before it ran for anything else.
    fn asked_pending(seen: &[String]) -> bool {
        seen.iter().any(|r| r == "P10=3400000000000000;thread:7;")
            && seen.last().is_some_and(|r| r == "vCont;c:7")
    }
    /// The time of a held thread rose while another signal was open, and the next look at it
    /// fails. The rise is still known, so the thread is asked.
    #[test]
    fn routed_park_unread_held() {
        let (seen, end) = held_time(None, false, |stop, look, _| match (stop, look) {
            (0, _) => Some((10, true)),
            (1, 1) => None,
            _ => Some((20, true)),
        });
        assert!(asked_pending(&seen), "{end}: {seen:?}");
        eprintln!("\nrouted: routed_park_unread_held verified");
    }
    /// The same for a thread that is about to run for its wait's answer: the question is first.
    #[test]
    fn routed_park_unread_leaving() {
        let (seen, end) = held_time(None, true, |stop, look, _| match (stop, look) {
            (0, _) => Some((10, true)),
            (_, 1) => None,
            _ => Some((20, true)),
        });
        assert!(asked_pending(&seen), "{end}: {seen:?}");
        eprintln!("\nrouted: routed_park_unread_leaving verified");
    }
    /// A look at the running process finds a rise, so the thread is to be asked. It then takes
    /// SIGUSR2, and thread 8 stops first. The rise from SIGUSR2 is not taken for a new one: it
    /// does not use up the end of child 1, which has a rise of its own to explain.
    #[test]
    fn routed_park_signal_after_rise() {
        use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
        peer_case(|b, p| {
            let pc = readable_wait(b);
            let used = Arc::new(AtomicU64::new(10));
            let shown = used.clone();
            park::TIMES.with(|t| {
                *t.borrow_mut() = Some(Box::new(move |_| Some((shown.load(SeqCst), true))));
            });
            b.sessions[0].news.old.insert(tid(7, 1), 0);
            let replies = helper(p, pc, "m7,8", "", |_, _| unreachable!());
            b.stop(0, "T05thread:8;".into(), false).unwrap();
            assert!(!b.sessions[0].stopped && b.sessions[0].doubted().is_none());
            park::TAKEN.set(Some(0));
            used.store(20, SeqCst);
            let first = b.check_unseen(0);
            let asked = b.sessions[0].doubted();
            b.sessions[1].done = true;
            park::TAKEN.set(Some(libc::SIGUSR2 as u32));
            used.store(30, SeqCst);
            b.sessions[0].stopped = true;
            let second = b.check_unseen(0);
            park::TIMES.with(|t| *t.borrow_mut() = None);
            park::TAKEN.set(None);
            b.sessions[0].rsp.test_close();
            replies.join().unwrap();
            first.and(second).unwrap();
            assert_eq!(asked, Some(tid(7, 1)));
            assert_eq!(b.sessions[0].doubted(), asked);
            assert!(!b.sessions[1].news.explained);
        });
        eprintln!("\nrouted: routed_park_signal_after_rise verified");
    }
    /// The time of a held thread can no longer be read. The run ends and says so.
    #[test]
    fn routed_park_unread_always() {
        let (_, end) = held_time(None, false, |stop, _, clock| {
            clock.fetch_add(100, std::sync::atomic::Ordering::SeqCst);
            (stop == 0).then_some((10, true))
        });
        assert!(
            end.contains(
                "parked thread 7 has a CPU time that cannot be read within the limit of 5.0 s"
            ),
            "{end}"
        );
        eprintln!("\nrouted: routed_park_unread_always verified");
    }
    /// A held thread never comes to rest. The one limit of the search ends the run.
    #[test]
    fn routed_park_no_rest() {
        let (_, end) = held_time(None, false, |_, _, clock| {
            clock.fetch_add(100, std::sync::atomic::Ordering::SeqCst);
            Some((10, false))
        });
        assert!(
            end.contains("parked thread 7 does not rest within the limit of 5.0 s"),
            "{end}"
        );
        eprintln!("\nrouted: routed_park_no_rest verified");
    }
    /// The same while another process's interrupt is due in one second.
    #[test]
    fn routed_park_no_rest_wake_due() {
        let (_, end) = held_time(Some(Duration::from_secs(1)), false, |_, _, clock| {
            clock.fetch_add(100, std::sync::atomic::Ordering::SeqCst);
            Some((10, false))
        });
        assert!(
            end.contains("parked thread 7 does not rest within the limit of 1.0 s"),
            "{end}"
        );
        eprintln!("\nrouted: routed_park_no_rest_wake_due verified");
    }

    /// A reading that comes after the one limit does not count, also when it shows the thread at
    /// rest. The reason names the last failure before it. The limit is this look's own, or the
    /// earlier one of another process's interrupt.
    #[test]
    fn routed_park_read_too_late() {
        use std::sync::atomic::Ordering::SeqCst;
        // The first look fails before the limit, and the second one succeeds after it.
        for (wake, before, after, first, reason) in [
            (
                Some(1),
                900,
                1100,
                Some((10, false)),
                "does not rest within the limit of 1.0 s",
            ),
            (
                None,
                4900,
                5100,
                Some((10, false)),
                "does not rest within the limit of 5.0 s",
            ),
            (
                Some(1),
                900,
                1100,
                None,
                "has a CPU time that cannot be read within the limit of 1.0 s",
            ),
        ] {
            let (_, end) = held_time(
                wake.map(Duration::from_secs),
                false,
                move |_, look, clock| {
                    clock.store(if look == 0 { before } else { after }, SeqCst);
                    if look == 0 {
                        first
                    } else {
                        Some((10, true))
                    }
                },
            );
            assert!(end.contains(&format!("parked thread 7 {reason}")), "{end}");
        }
        // The first reading itself passes the limit.
        for (wake, limit) in [(Some(1), "1.0"), (None, "5.0")] {
            let (_, end) = held_time(wake.map(Duration::from_secs), false, |_, _, clock| {
                clock.fetch_add(5100, SeqCst);
                Some((10, true))
            });
            let reason = format!("parked thread 7 was not read within the limit of {limit} s");
            assert!(end.contains(&reason), "{end}");
        }
        eprintln!("\nrouted: routed_park_read_too_late verified");
    }

    // ---- The read channel, driven as the interposer library drives it (no network) ----

    const READ_FLOOR: u32 = 4096;
    const READ_BYTES: usize = 65536;
    /// What the supervisor calls for a sequential read's bytes.
    fn copy_read(b: &mut MacosTraceBackend, task: TaskId, address: u64, bytes: &[u8]) {
        assert_eq!(
            b.copyout_read(task, address, bytes).unwrap(),
            ReadCopy::Complete
        );
    }
    /// The interposer library itself, loaded inert into this process, and its
    /// control block: magic, floor, slot page, bell page, process id.
    struct Library {
        handle: *mut libc::c_void,
        base: u64,
        control: u64,
        _file: std::path::PathBuf,
    }
    impl Library {
        fn load(name: &str) -> Self {
            let file = std::env::temp_dir().join(format!("{name}-{}.dylib", std::process::id()));
            std::fs::write(&file, interpose::DYLIB).unwrap();
            let path = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
            // SAFETY: a NUL-terminated path; the library has no initializer.
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            assert!(!handle.is_null(), "routed: the library did not load");
            // SAFETY: read-only queries over this process's own image list.
            let base = unsafe {
                (0..mach2::dyld::_dyld_image_count())
                    .find(|&i| {
                        let name = std::ffi::CStr::from_ptr(mach2::dyld::_dyld_get_image_name(i));
                        name.to_bytes()
                            .ends_with(file.file_name().unwrap().as_bytes())
                    })
                    .map(|i| mach2::dyld::_dyld_get_image_header(i) as u64)
                    .unwrap()
            };
            std::fs::remove_file(&file).unwrap();
            Self {
                handle,
                base,
                control: 0,
                _file: file,
            }
        }
        fn word(&self, i: u64) -> u64 {
            // SAFETY: five words of the loaded library's control block.
            unsafe { ((self.control + 8 * i) as *const u64).read_volatile() }
        }
    }
    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: the handle came from dlopen above.
            unsafe { libc::dlclose(self.handle) };
        }
    }
    /// A reader's side of the slot page. The layout is a wire format, shared with
    /// `umbra_interpose.c`: state, gate, slot count, unused, busy and gated counts,
    /// then 64-byte slots of a status word, four arguments, the value and a flag.
    struct Reader(u64);
    const PUBLISHED: u32 = 2;
    const ACCEPTED: u32 = 3;
    const ANSWERED: u32 = 4;
    const RETIRED: u32 = 5;
    impl Reader {
        fn header(&self, i: u64) -> &std::sync::atomic::AtomicU32 {
            // SAFETY: the slot page stays mapped in this process.
            unsafe { &*((self.0 + 4 * i) as *const _) }
        }
        fn status(&self, slot: u64) -> &std::sync::atomic::AtomicU32 {
            self.header(16 + 16 * slot)
        }
        fn field(&self, slot: u64, i: u64) -> *mut u64 {
            (self.0 + 64 + 64 * slot + 8 + 8 * i) as *mut u64
        }
        fn publish(&self, slot: u64, buffer: &mut [u8]) {
            for (i, v) in [
                9 + slot,
                4096,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
            ]
            .into_iter()
            .enumerate()
            {
                // SAFETY: a free slot of the live page.
                unsafe { self.field(slot, i as u64).write_volatile(v) };
            }
            self.status(slot).store(PUBLISHED, Ordering::SeqCst);
        }
        fn value(&self, slot: u64) -> (u64, u64) {
            // SAFETY: as above.
            unsafe {
                (
                    self.field(slot, 4).read_volatile(),
                    self.field(slot, 5).read_volatile(),
                )
            }
        }
    }
    fn open_files() -> usize {
        std::fs::read_dir("/dev/fd").unwrap().count()
    }
    /// One running routed session, armed through the library's real control block.
    fn channel_case(name: &str, f: impl FnOnce(&mut MacosTraceBackend, &Library)) -> FloorCounts {
        arm_case(name, |b, library, armed| {
            armed.unwrap();
            assert_eq!(library.word(0), interpose::ARM_MAGIC);
            assert_eq!(library.word(1), u64::from(READ_FLOOR));
            f(b, library);
        })
    }
    /// The same, with the result of arming.
    fn arm_case(
        name: &str,
        f: impl FnOnce(&mut MacosTraceBackend, &Library, Result<()>),
    ) -> FloorCounts {
        refused_case(name, 0, f)
    }
    /// The same, where the helper refuses some of the arming writes.
    fn refused_case(
        name: &str,
        refused: u16,
        f: impl FnOnce(&mut MacosTraceBackend, &Library, Result<()>),
    ) -> FloorCounts {
        let mut library = Library::load(name);
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(ours));
        let mode = FloorMode::default();
        mode.store(5 | refused, Ordering::SeqCst);
        let helper = floor_helper(theirs, floor_values(3, false), false, mode);
        let mut b = MacosTraceBackend::default();
        b.routed_group = true;
        let mut s = session(std::process::id() as i32, Rsp::test_on_stream(stream));
        s.registers.extend(floor_layout());
        s.stopped = true;
        s.rsp.channel_service = b.read_service();
        b.sessions.push(s);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let section = b.sessions[0]
                .image_section(library.base, ARM_SEGMENT, ARM_SECTION)
                .unwrap()
                .unwrap();
            library.control = section.0;
            assert!(
                section.1 >= 40,
                "routed: channel reads 0, expected some: the control block has no channel"
            );
            let armed = b.sessions[0].arm_interposer(library.base, READ_FLOOR);
            f(&mut b, &library, armed);
        }));
        for s in &mut b.sessions {
            s.torn_down = true;
        }
        drop(b);
        let counts = helper.join().unwrap();
        // SAFETY: leaves the library as it was loaded, for the next case.
        unsafe { std::ptr::write_bytes(library.control as *mut u8, 0, 16) };
        if let Err(e) = result {
            std::panic::resume_unwind(e)
        }
        counts
    }
    fn reader(library: &Library) -> Reader {
        assert_ne!(library.word(2), 0, "routed: no slot page");
        assert_eq!(library.word(4), u64::from(std::process::id()));
        Reader(library.word(2))
    }
    /// The next entry, taken by the ordinary event loop. None once a look at the
    /// published requests has left them, however long the loop took to get to it.
    fn next_read(b: &mut MacosTraceBackend) -> Option<(TaskId, ThreadId, RegisterSet)> {
        loop {
            match b.poll_event(Duration::from_millis(20)).unwrap() {
                umbra_platform::EventPoll::Event(TraceEvent::SyscallEntry {
                    task,
                    thread,
                    registers,
                }) => return Some((task, thread, registers)),
                umbra_platform::EventPoll::Idle => {
                    b.take_request().unwrap();
                    if b.events.is_empty() {
                        return None;
                    }
                }
                other => panic!("routed: unexpected {other:?}"),
            }
        }
    }
    fn answer_read(b: &mut MacosTraceBackend, thread: ThreadId, mut regs: RegisterSet, n: u64) {
        use umbra_platform::SyscallAbi as _;
        abi::DarwinArm64Abi
            .emulate_result(
                &mut regs,
                &EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: n },
                    memory_writes: vec![],
                },
            )
            .unwrap();
        let resume = ResumeCommand {
            thread,
            mode: ResumeMode::Syscall,
            signal: None,
        };
        b.set_registers(thread, &regs).unwrap();
        b.resume(resume.clone()).unwrap();
        assert!(matches!(
            b.events.pop_front(),
            Some(TraceEvent::SyscallExit { thread: t, .. }) if t == thread
        ));
        b.resume(resume).unwrap();
    }

    #[test]
    fn call_floor_sequential_read_task_port() {
        for size in [64, READ_BYTES] {
            let mode = FloorMode::default();
            mode.store(5, Ordering::SeqCst);
            let mut out = vec![0u8; size];
            let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
            let address = out.as_mut_ptr() as u64;
            let c = floor_case_with(
                mode,
                true,
                |values| {
                    let mut values = values.to_vec();
                    values[0] = abi::INTERPOSE_READ;
                    values[16] = abi::INTERPOSE_TRAP;
                    floor_stop(&values, complete)
                },
                false,
                false,
                |b, _| {
                    b.sessions[0].task =
                        Arc::new(Task::acquire(std::process::id() as i32).unwrap());
                    let task = b.sessions[0].id;
                    copy_read(b, task, address, &bytes);
                    false
                },
            );
            assert_eq!(out, bytes);
            floor_report(&format!("read-{size}"), &c);
            let exchanges = c.requests.len() - 1;
            assert!(
                exchanges <= 3,
                "routed: size={size} exchanges={exchanges}, expected at most 3"
            );
            floor_ends_with_one_continue(&c);
        }
        eprintln!("\nrouted: call_floor_sequential_read_task_port verified");
    }

    #[test]
    fn read_channel_no_stop() {
        let mut out = vec![0u8; 64];
        let mut before = 0;
        let c = channel_case("no_stop", |b, library| {
            let r = reader(library);
            b.sessions[0].continue_run().unwrap();
            before = 1;
            r.publish(0, &mut out);
            let (task, thread, regs) = next_read(b).expect("routed: channel reads 0, expected 1");
            assert_eq!(thread.0.native_id, 9);
            assert_eq!(get(&regs, 16).unwrap(), abi::INTERPOSE_TRAP);
            assert_eq!(get(&regs, 0).unwrap(), abi::INTERPOSE_READ);
            assert_eq!(r.status(0).load(Ordering::SeqCst), ACCEPTED);
            copy_read(b, task, get(&regs, 2).unwrap(), &[7; 64]);
            answer_read(b, thread, regs, 64);
            assert_eq!(r.status(0).load(Ordering::SeqCst), ANSWERED);
            assert_eq!(r.value(0), (64, 0));
            assert!(!b.sessions[0].stopped && b.events.is_empty());
        });
        assert_eq!((out, before), (vec![7; 64], 1));
        // Everything after the one continue would be this read's: there is nothing.
        floor_ends_with_one_continue(&c);
        eprintln!("\nrouted: read_channel_no_stop verified");
    }

    /// The gate a window's owner reads is right at every packet that lets the
    /// process run, and one function sends them all.
    #[test]
    fn read_channel_gate_at_every_resume() {
        channel_case("gate", |b, library| {
            let r = reader(library);
            let gate = || r.header(1).load(Ordering::SeqCst);
            let owner = tid(9, 1);
            let window = |s: &mut Session, kind| {
                s.pending.insert(
                    owner,
                    Pending {
                        terminal: None,
                        forwarded: None,
                        keep: false,
                        thread: owner,
                        creation: None,
                        entry: 4096,
                        gate: 4100,
                        entry_breakpoint: Breakpoint {
                            original: [1, 16, 0, 212],
                            interposer: false,
                        },
                        kind,
                        hardware: false,
                    },
                );
            };
            let s = &mut b.sessions[0];
            s.continue_run().unwrap();
            assert_eq!(gate(), 1, "routed: closed with no window");
            for kind in [
                ReturnKind::Syscall,
                ReturnKind::Wait,
                ReturnKind::WaitAfterSignal { handler_sp: None },
            ] {
                window(s, kind);
                s.continue_absorbed().unwrap();
                assert_eq!(gate(), 0, "routed: open for a window's owner");
                s.pending.clear();
                s.continue_run().unwrap();
                assert_eq!(gate(), 1, "routed: closed after the window");
            }
            // A held wait whose own handler runs, then returns.
            s.parked.insert(
                owner,
                park::Wait {
                    handler_sp: Some(1),
                    ..park_wait_for_test()
                },
            );
            s.continue_thread(owner).unwrap();
            assert_eq!(gate(), 0, "routed: open during a held wait's handler");
            s.parked.clear();
        });
        let source = include_str!("native.rs");
        let product = source.split("\nmod tests {").next().unwrap();
        // The attach requests start no program that has a channel.
        let sends = product.matches("rsp.send(").count()
            - product.matches("rsp.send(&format!(\"vAttach").count()
            + product.matches(".send(&format!(\"vCont").count();
        assert_eq!(
            sends, 1,
            "routed: a packet that lets the process run skips the gate"
        );
        eprintln!("\nrouted: read_channel_gate_at_every_resume verified");
    }
    fn park_wait_for_test() -> park::Wait {
        park::Wait {
            child: 1,
            wanted: 42,
            ready: false,
            blocked: None,
            handler_sp: None,
            inner: Some(false),
            why: "",
            again: false,
            exec: 0,
            call: [4096, 7, 42, 0, 0, 0],
        }
    }

    /// The slot count is fixed, and each of a full page's requests is taken once.
    #[test]
    fn read_channel_slots_busy() {
        let mut out = vec![vec![0u8; 8]; 64];
        channel_case("slots", |b, library| {
            let r = reader(library);
            assert_eq!(r.header(2).load(Ordering::SeqCst), 64, "routed: slots");
            b.sessions[0].continue_run().unwrap();
            for (i, buffer) in out.iter_mut().enumerate() {
                r.publish(i as u64, buffer);
            }
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..64 {
                let (task, thread, regs) =
                    next_read(b).expect("routed: channel reads, expected 64");
                assert!(seen.insert(thread.0.native_id));
                copy_read(
                    b,
                    task,
                    get(&regs, 2).unwrap(),
                    &thread.0.native_id.to_le_bytes(),
                );
                answer_read(b, thread, regs, 8);
            }
            assert!(b.events.is_empty());
            assert!((0..64).all(|i| r.status(i).load(Ordering::SeqCst) == ANSWERED));
        });
        assert!(out.iter().zip(9u64..).all(|(o, i)| **o == i.to_le_bytes()));
        eprintln!("\nrouted: read_channel_slots_busy verified");
    }

    /// Close changes the word each reader sleeps on, whatever step it had reached.
    /// Accepted work is not touched, and nothing is accepted from a closed page.
    #[test]
    fn read_channel_close_wakes_readers() {
        let files = open_files();
        let mut out = vec![vec![0u8; 8]; 4];
        channel_case("close", |b, library| {
            let r = reader(library);
            b.sessions[0].continue_run().unwrap();
            r.publish(0, &mut out[0]);
            let (_, thread, regs) = next_read(b).expect("routed: channel reads 0, expected 1");
            r.publish(1, &mut out[1]);
            r.status(2).store(1, Ordering::SeqCst);
            b.stop(0, "W00".into(), false).unwrap();
            b.events.clear();
            let status = |i| r.status(i).load(Ordering::SeqCst);
            assert_eq!(r.header(0).load(Ordering::SeqCst), 2, "routed: still open");
            assert_eq!(status(0), ACCEPTED, "routed: accepted work was changed");
            assert_eq!(
                status(1),
                RETIRED,
                "routed: a published request can sleep for ever"
            );
            assert_eq!(
                status(2),
                RETIRED,
                "routed: a claimed slot can still be published"
            );
            // The call ends without an answer: its process has gone.
            answer_read(b, thread, regs, 8);
            assert_eq!(status(0), ACCEPTED);
        });
        assert_eq!(
            open_files(),
            files,
            "routed: the service's pipe was left behind"
        );
        eprintln!("\nrouted: read_channel_close_wakes_readers verified");
    }

    /// Every failing setup step leaves the original control block and, at once, no
    /// descriptor of the service, whose page and thread go with them. The image is
    /// armed each time. In the last one the clearing write reports an error too.
    #[cfg(feature = "read-path-witness")]
    #[test]
    fn read_channel_partial_setup() {
        let files = open_files();
        let mut without = 0;
        for step in [
            "no-channel",
            "0",
            "1",
            "2",
            "3",
            "4",
            "5",
            "6",
            "7",
            "8",
            "9",
        ] {
            let order = if without == 0 {
                step.into()
            } else {
                format!("setup-{step}")
            };
            std::env::set_var("UMBRA_READ_PATH_CASE", order);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                arm_case("partial", |b, library, armed| {
                    assert!(armed.is_ok(), "routed: step {step}: {armed:?}");
                    let now = open_files();
                    if without == 0 {
                        without = now;
                    }
                    assert_eq!(now, without, "routed: step {step} keeps the service");
                    assert_eq!(crate::read_witness::get("left-behind"), 0);
                    assert_eq!(
                        [2, 3, 4].map(|i| library.word(i)),
                        [0; 3],
                        "routed: step {step}"
                    );
                    assert_eq!(library.word(0), interpose::ARM_MAGIC);
                    b.sessions[0].continue_run().unwrap();
                })
            }));
            std::env::remove_var("UMBRA_READ_PATH_CASE");
            if let Err(e) = result {
                std::panic::resume_unwind(e)
            }
            assert_eq!(open_files(), files, "routed: step {step} left a descriptor");
        }
        // A second image's failed setup takes nothing from the first, which is
        // served before it and after it by the same service.
        let mut out = [[0u8; 8]; 2];
        channel_case("whole", |b, library| {
            let r = reader(library);
            b.sessions[0].continue_run().unwrap();
            let service = b.channel_service.current().map(|s| s.fd());
            let now = open_files();
            for (i, out) in out.iter_mut().enumerate() {
                r.publish(i as u64, out);
                let (task, thread, regs) =
                    next_read(b).expect("routed: channel reads 0, expected 1");
                copy_read(b, task, get(&regs, 2).unwrap(), &[7; 8]);
                answer_read(b, thread, regs, 8);
                assert_eq!(r.status(i as u64).load(Ordering::SeqCst), ANSWERED);
                for step in 5..9 {
                    std::env::set_var("UMBRA_READ_PATH_CASE", format!("setup-{step}"));
                    second_image(b);
                    std::env::remove_var("UMBRA_READ_PATH_CASE");
                    assert_eq!(open_files(), now, "routed: step {step}");
                    assert_eq!(b.channel_service.current().map(|s| s.fd()), service);
                }
            }
        });
        assert_eq!(out, [[7; 8]; 2]);
        eprintln!("\nrouted: read_channel_partial_setup verified");
    }

    /// Arm one more image of the run, whose channel's setup fails, and drop it.
    #[cfg(feature = "read-path-witness")]
    fn second_image(b: &MacosTraceBackend) {
        let mut library = Library::load("second");
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = std::net::TcpStream::from(std::os::fd::OwnedFd::from(ours));
        let mode = FloorMode::default();
        mode.store(5, Ordering::SeqCst);
        let helper = floor_helper(theirs, floor_values(3, false), false, mode);
        let mut s = session(std::process::id() as i32, Rsp::test_on_stream(stream));
        s.stopped = true;
        s.rsp.channel_service = b.read_service();
        let section = s.image_section(library.base, ARM_SEGMENT, ARM_SECTION);
        library.control = section.unwrap().unwrap().0;
        s.arm_interposer(library.base, READ_FLOOR).unwrap();
        assert_eq!([0, 2].map(|i| library.word(i)), [interpose::ARM_MAGIC, 0]);
        s.torn_down = true;
        drop(s);
        helper.join().unwrap();
    }

    /// The arming writes go wrong: the names, the page's address, the zeros that
    /// would clear them, and the ordinary write that arms. After a completed refusal
    /// the control block decides: without the page's address the image is armed and
    /// its reads stop. A write whose reply may still come ends arming at once, with
    /// nothing more sent, so that no later write is taken for made by that reply.
    #[test]
    fn read_channel_refused_writes() {
        const FIRST: u16 = 1 << 3;
        const SECOND: u16 = 1 << 4;
        const THIRD: u16 = 1 << 5;
        const FOURTH: u16 = 1 << 6;
        const SILENT: u16 = 1 << 7;
        const LANDS: u16 = 1 << 8;
        const LATE: u16 = SILENT | LANDS;
        let (sending, waiting) = (libc::POLLOUT, libc::POLLIN);
        let (address, zeros) = (",8:", ",18:");
        let files = open_files();
        let mut seen = Vec::new();
        let mut expected = Vec::new();
        // The helper's part, the polls that fail, whether the image is armed, and the
        // number of writes sent.
        type Poll = (&'static str, i16);
        let cases: [(&str, u16, Vec<Poll>, bool, usize); 12] = [
            ("names", FIRST, vec![], true, 3),
            ("names, zeros", FIRST | SECOND, vec![], true, 3),
            ("address", SECOND, vec![], true, 4),
            ("address, zeros", SECOND | THIRD, vec![], true, 4),
            (
                "made address, zeros",
                SECOND | THIRD | LANDS,
                vec![],
                false,
                3,
            ),
            ("ordinary", THIRD, vec![], false, 3),
            ("no reply to names", FIRST | SILENT, vec![], false, 1),
            ("no reply to address", SECOND | SILENT, vec![], false, 2),
            (
                "no reply to zeros",
                FIRST | SECOND | SILENT,
                vec![],
                false,
                2,
            ),
            ("address not sent", 0, vec![(address, sending)], false, 1),
            (
                "late address, zeros not sent",
                SECOND | LATE,
                vec![(address, waiting), (zeros, sending)],
                false,
                2,
            ),
            (
                "late address, ordinary",
                SECOND | FOURTH | LATE,
                vec![(address, waiting)],
                false,
                2,
            ),
        ];
        for (order, refused, polls, runs, writes) in cases {
            let mut request = String::new();
            rsp::F306_HOOK.with(|hook| {
                hook.replace(Some(Box::new(move |event| {
                    match event {
                        rsp::F306Event::Request(body) => request = body.into(),
                        rsp::F306Event::Ready { event, .. }
                            if polls.iter().any(|p| request.contains(p.0) && p.1 == event) =>
                        {
                            return Err(error("rsp poll", "test"));
                        }
                        _ => {}
                    }
                    Ok(())
                })))
            });
            let mut now = (false, 0, 0);
            let counts = refused_case("refused", refused, |b, library, armed| {
                now = (armed.is_ok(), library.word(0), library.word(2));
                assert!(b.sessions[0].channel.is_none(), "routed: {order}");
                assert!(b.channel_service.current().is_none(), "routed: {order}");
            });
            rsp::F306_HOOK.with(|hook| hook.replace(None));
            assert_eq!(open_files(), files, "routed: {order}");
            let sent = counts.requests.iter().filter(|r| r.starts_with('M'));
            let armed = now.1 == interpose::ARM_MAGIC;
            // The page's address matters only in an image that is armed.
            let named = now.0 && now.2 != 0;
            seen.push((order, now.0, armed, named, sent.count()));
            expected.push((order, runs, runs, false, writes));
        }
        assert_eq!(
            seen, expected,
            "routed: order, arming succeeded, block armed, page named, writes sent"
        );
        eprintln!("\nrouted: read_channel_refused_writes verified");
    }

    /// An accepted read whose image was replaced gets no answer, whether that was
    /// before the copy, the register change, the first resume or the second. Only
    /// the first leaves its buffer alone. Another thread has no hold on the call.
    #[test]
    fn read_channel_stale_image() {
        for before in 0..4 {
            let mut out = vec![0u8; 8];
            channel_case("stale", |b, library| {
                let r = reader(library);
                b.sessions[0].continue_run().unwrap();
                r.publish(0, &mut out);
                let (task, thread, regs) =
                    next_read(b).expect("routed: channel reads 0, expected 1");
                let buffer = get(&regs, 2).unwrap();
                let replace = |b: &mut MacosTraceBackend, step| {
                    b.sessions[0].exec_generation += u64::from(step == before);
                };
                replace(b, 0);
                if before > 0 {
                    copy_read(b, task, buffer, &[7; 8]);
                } else {
                    assert_eq!(
                        b.copyout_read(task, buffer, &[7; 8]).unwrap(),
                        ReadCopy::Exited
                    );
                    assert!(b.copyout_memory(task, buffer, &[7; 8]).is_err());
                    assert!(b.write_memory(task, buffer, &[7; 8]).is_err());
                }
                replace(b, 1);
                let resume = |thread| ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                };
                let other = tid(thread.0.native_id + 1, thread.0.generation);
                assert!(b.set_registers(other, &regs).is_err());
                b.set_registers(thread, &regs).unwrap();
                replace(b, 2);
                assert!(b.resume(resume(other)).is_err());
                b.resume(resume(thread)).unwrap();
                assert!(matches!(
                    b.events.pop_front(),
                    Some(TraceEvent::SyscallExit { thread: t, .. }) if t == thread
                ));
                replace(b, 3);
                assert!(b.resume(resume(other)).is_err());
                assert!(b.channel_call.is_some());
                b.resume(resume(thread)).unwrap();
                assert!(b.channel_call.is_none());
                assert_eq!(
                    r.status(0).load(Ordering::SeqCst),
                    ACCEPTED,
                    "routed: answered, replaced before step {before}"
                );
            });
            assert_eq!(out, vec![if before == 0 { 0 } else { 7 }; 8]);
        }
        eprintln!("\nrouted: read_channel_stale_image verified");
    }
}

/// Only the memory fault of a routed run has its own text (#684).
#[test]
fn mapped_fault_text() {
    for (routed, signal, reply) in [
        (false, 0x91, "T91x"),
        (true, 6, "T06x"),
        (false, 11, "T0bx"),
    ] {
        let text = fatal_stop(routed, signal, reply);
        assert_eq!(text, format!("fatal signal/exception: {reply}"));
    }
    for signal in [0x91, libc::SIGBUS, libc::SIGSEGV] {
        let text = fatal_stop(true, signal, "reply");
        assert!(text.contains("#684") && text.ends_with(": reply"), "{text}");
    }
}

/// While a program maps a lent file, or is in its `msync`, no path can let another of its
/// threads run: not a sibling, not one that is owed a signal, not all of them.
#[test]
fn mapped_window_owner_only() {
    let (rsp, mut peer) = Rsp::retirement_test_pair();
    let mut session = session(i32::MAX, rsp);
    let (owner, sibling) = (tid(0xa1, 1), tid(0xb2, 1));
    session.thread = owner;
    session.loan = Some(owner);
    for packet in [
        "c",
        "vCont;c",
        "vCont;c:b2",
        "vCont;c:a1;c:b2",
        "vCont;C14:b2;c:a1",
        "vCont;S14:b2;c:a1",
        // One step with a signal, which no waiting thread took.
        "vCont;S14:b2",
        "vCont;S14:a1",
        "vCont;s:b2",
    ] {
        let Err(refusal) = session.go(packet) else {
            panic!("{packet} was sent")
        };
        assert!(refusal.context.contains("another thread would run"));
    }
    assert!(session.window_open() && !session.can_ask());
    session.stopped = true;
    session.returned_syscall = Some(sibling);
    session.continue_run().unwrap();
    // A waiting sibling took a signal: its step to the start of its handler, and no other.
    let step = "vCont;S1e:b2";
    for packet in [
        "vCont;c:b2",
        "vCont;C1e:b2",
        "vCont;S1e:b2;c",
        "vCont;S1e:b21",
        "vCont;S14:b2",
    ] {
        session.prepared = Some(step.into());
        assert!(session.go(packet).is_err(), "{packet}");
    }
    session.prepared = Some(step.into());
    session.go(step).unwrap();
    assert!(session.go(step).is_err(), "the step is made once");
    session.loan = None;
    session.go("vCont;c").unwrap();
    session.done = true;
    // Everything that was sent, up to the end of the connection.
    drop(session);
    let mut sent = String::new();
    peer.read_to_string(&mut sent).unwrap();
    let packets: Vec<_> = sent
        .split('$')
        .skip(1)
        .map(|p| p.split('#').next().unwrap())
        .collect();
    assert_eq!(packets, ["vCont;c:a1", "vCont;S1e:b2", "vCont;c"]);
}
