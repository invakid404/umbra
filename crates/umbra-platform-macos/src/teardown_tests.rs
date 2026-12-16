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
            device: None,
            _witness: crate::ownership::Witness::new(later_id.0.native_id, "body"),
            task,
            rsp,
            twin: PathBuf::new(),
            interposer: None,
            spawn: None,
            breaks: crate::ownership::Owned::new(BTreeMap::new(), later_id.0.native_id, "breaks"),
            pending: crate::ownership::Owned::new(BTreeMap::new(), later_id.0.native_id, "pending"),
            parked: BTreeMap::new(),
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
    let mut wait = park::Wait::default();
    wait.ready = true;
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
