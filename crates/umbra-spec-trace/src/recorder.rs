//! Bounded, ordered publication to a sink opened by the harness.

use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use crate::sink::Sink;
use serde_json::{json, Value};

const BUDGET: Duration = Duration::from_secs(2);
const MAX_EVENT: usize = 4096;

pub struct Recorder {
    role: String,
    producer: String,
    run: String,
    reservation: Mutex<u64>,
    publication: Mutex<(u64, Sink)>,
    shutdown: Sink,
    turn_changed: Condvar,
    waiting: AtomicU64,
    failed: AtomicBool,
    failures: AtomicU64,
    ended: AtomicBool,
}

/// A reservation captures ordering at the source boundary, before encoding.
pub struct Reservation<'a> {
    recorder: &'a Recorder,
    sequence: u64,
    timestamp: u64,
    deadline: Instant,
    published: bool,
    context: serde_json::Map<String, Value>,
    thread: u64,
}

impl Recorder {
    /// The harness supplies an already connected socket before routing starts.
    pub fn from_stream(stream: UnixStream, producer: String, role: String) -> io::Result<Self> {
        Self::new(Sink::Unix(stream), producer, role, "local".into())
    }

    /// Connect eagerly to the harness. No DNS, retry, or lazy initialization.
    pub fn connect(
        address: SocketAddr,
        run: String,
        producer: String,
        role: String,
    ) -> io::Result<Self> {
        if !address.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trace sink must be local",
            ));
        }
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
        stream.set_nodelay(true)?;
        Self::new(Sink::Tcp(stream), producer, role, run)
    }

    fn new(stream: Sink, producer: String, role: String, run: String) -> io::Result<Self> {
        let size: libc::c_int = 256 * 1024;
        // The socket is owned and live; the option points to a c_int of the
        // exact length passed to setsockopt.
        if unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        stream.set_write_timeout(Some(BUDGET))?;
        let shutdown = stream.try_clone()?;
        Ok(Self {
            role,
            producer,
            run,
            reservation: Mutex::new(0),
            publication: Mutex::new((1, stream)),
            shutdown,
            turn_changed: Condvar::new(),
            waiting: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            failures: AtomicU64::new(0),
            ended: AtomicBool::new(false),
        })
    }

    fn fail(&self) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
        let _ = self.shutdown.shutdown(Shutdown::Write);
        self.turn_changed.notify_all();
    }

    pub fn failures(&self) -> u64 {
        self.failures.load(Ordering::Acquire)
    }

    /// Close an interrupted capture without inventing a normal end record.
    pub fn close(&self) {
        let _ = self.shutdown.shutdown(Shutdown::Write);
    }

    pub fn from_harness(stream: UnixStream, run: String, producer: String) -> io::Result<Self> {
        Self::new(Sink::Unix(stream), producer, "Harness".into(), run)
    }

    fn lock_until<'a, T>(
        &self,
        mutex: &'a Mutex<T>,
        deadline: Instant,
    ) -> Option<MutexGuard<'a, T>> {
        loop {
            if self.failed.load(Ordering::Acquire) || Instant::now() >= deadline {
                self.fail();
                return None;
            }
            match mutex.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::Poisoned(_)) => {
                    self.fail();
                    return None;
                }
                Err(TryLockError::WouldBlock) => std::thread::yield_now(),
            }
        }
    }

    pub fn reserve(&self) -> Option<Reservation<'_>> {
        self.reserve_kind(false)
    }

    fn reserve_kind(&self, ending: bool) -> Option<Reservation<'_>> {
        let deadline = Instant::now() + BUDGET;
        let mut sequence = self.lock_until(&self.reservation, deadline)?;
        if self.ended.load(Ordering::Acquire) {
            self.fail();
            return None;
        }
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // CLOCK_MONOTONIC shares one time domain across processes on the host.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
            self.fail();
            return None;
        }
        let Some(next) = sequence.checked_add(1) else {
            self.fail();
            return None;
        };
        *sequence = next;
        if ending {
            self.ended.store(true, Ordering::Release);
        }
        Some(Reservation {
            recorder: self,
            sequence: *sequence,
            timestamp: time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64,
            deadline,
            published: false,
            context: crate::context::snapshot(),
            thread: thread_id(),
        })
    }

    pub fn record(&self, name: &str, fields: Value) {
        if let Some(reservation) = self.reserve() {
            reservation.publish(name, fields);
        }
    }

    /// Call after all producer threads join. End counts all preceding records.
    /// A concurrent or subsequent observation fails capture.
    pub fn finish(&self) -> u64 {
        if let Some(end) = self.reserve_kind(true) {
            let count = end.sequence - 1;
            end.publish(
                "trace.End",
                json!({"count": count, "failures": self.failures()}),
            );
        }
        if let Some(output) = self.lock_until(&self.publication, Instant::now() + BUDGET) {
            if output.1.shutdown(Shutdown::Write).is_err() {
                drop(output);
                self.fail();
            }
        }
        self.failures()
    }
}

impl Reservation<'_> {
    pub fn publish(mut self, name: &str, fields: Value) {
        let Some((model, action)) = name.split_once('.') else {
            return;
        };
        let event = json!({
            "model": model, "action": action, "seq": self.sequence,
            "monotonic_ns": self.timestamp, "pid": std::process::id(),
            "producer": self.recorder.producer, "role": self.recorder.role,
            "run": self.recorder.run,
            "thread": self.thread,
            "context": self.context,
            "fields": fields,
        });
        let Ok(mut bytes) = serde_json::to_vec(&event) else {
            return;
        };
        bytes.push(b'\n');
        if bytes.len() > MAX_EVENT {
            return;
        }
        loop {
            let Some(mut output) = self
                .recorder
                .lock_until(&self.recorder.publication, self.deadline)
            else {
                return;
            };
            if output.0 != self.sequence {
                self.recorder.waiting.fetch_add(1, Ordering::Release);
                let remaining = self.deadline.saturating_duration_since(Instant::now());
                let waited = self.recorder.turn_changed.wait_timeout(output, remaining);
                self.recorder.waiting.fetch_sub(1, Ordering::Release);
                match waited {
                    Ok((guard, timeout)) => {
                        drop(guard);
                        if timeout.timed_out() {
                            self.recorder.fail();
                            return;
                        }
                    }
                    Err(_) => {
                        self.recorder.fail();
                        return;
                    }
                }
                continue;
            }
            let result = (|| -> io::Result<()> {
                let mut pending = bytes.as_slice();
                while !pending.is_empty() {
                    let remaining = self
                        .deadline
                        .checked_duration_since(Instant::now())
                        .filter(|value| !value.is_zero())
                        .ok_or_else(|| io::Error::from(io::ErrorKind::TimedOut))?;
                    output.1.set_write_timeout(Some(remaining))?;
                    let written = output.1.write(pending)?;
                    if written == 0 {
                        return Err(io::ErrorKind::WriteZero.into());
                    }
                    pending = &pending[written..];
                }
                Ok(())
            })();
            if result.is_err() || self.recorder.failed.load(Ordering::Acquire) {
                let _ = output.1.shutdown(Shutdown::Write);
                drop(output);
                self.recorder.fail();
                return;
            }
            output.0 += 1;
            self.published = true;
            self.recorder.turn_changed.notify_all();
            return;
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.published {
            self.recorder.fail();
        }
    }
}

fn thread_id() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut id = 0;
        // A null pthread selects the calling thread.
        unsafe { libc::pthread_threadid_np(0, &mut id) };
        id
    }
    #[cfg(target_os = "linux")]
    {
        // gettid takes no pointer arguments.
        unsafe { libc::syscall(libc::SYS_gettid) as u64 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    fn recorder() -> (Recorder, UnixStream) {
        let (writer, reader) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        (
            Recorder::from_stream(writer, "test-process".into(), "Harness".into()).unwrap(),
            reader,
        )
    }

    #[test]
    fn recorder_forced_reverse_encode_publishes_reserved_order() {
        let (recorder, reader) = recorder();
        let first = recorder.reserve().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let second = recorder.reserve().unwrap();
                let fields = json!({"order": 2});
                ready_tx.send(()).unwrap();
                second.publish("example.Second", fields);
            });
            ready_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            while recorder.waiting.load(Ordering::Acquire) == 0 {
                assert!(Instant::now() < deadline, "second reservation did not wait");
                std::thread::yield_now();
            }
            first.publish("example.First", json!({"order": 1}));
        });
        let mut reader = BufReader::new(reader);
        let mut events = Vec::new();
        for _ in 0..2 {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            events.push(serde_json::from_str::<Value>(&line).unwrap());
        }
        assert_eq!(events[0]["action"], "First");
        assert_eq!(events[1]["action"], "Second");
        assert_eq!(events[0]["seq"], 1);
        assert_eq!(events[1]["seq"], 2);
        assert!(events[0]["monotonic_ns"].as_u64() <= events[1]["monotonic_ns"].as_u64());
        assert_eq!(recorder.failures(), 0);
    }

    #[test]
    fn recorder_reservation_contention_deadline_no_verdict() {
        let (recorder, _) = recorder();
        let held = recorder.reservation.lock().unwrap();
        let started = Instant::now();
        assert!(recorder.reserve().is_none());
        assert!(started.elapsed() >= BUDGET);
        assert_eq!(recorder.failures(), 1);
        drop(held);
        assert!(recorder.reserve().is_none());
        assert_eq!(recorder.failures(), 1);
    }

    #[test]
    fn recorder_missing_prior_reservation_fails_stream() {
        let (recorder, mut reader) = recorder();
        let first = recorder.reserve().unwrap();
        let second = recorder.reserve().unwrap();
        drop(first);
        second.publish("example.Second", json!({}));
        assert_eq!(recorder.failures(), 1);
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
        assert!(bytes.is_empty());
    }

    #[test]
    fn end_counts_events_and_closes_stream() {
        let (recorder, mut reader) = recorder();
        recorder.record("example.Action", json!({"value": 7}));
        assert_eq!(recorder.finish(), 0);
        let mut bytes = String::new();
        std::io::Read::read_to_string(&mut reader, &mut bytes).unwrap();
        let events: Vec<Value> = bytes
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1]["action"], "End");
        assert_eq!(events[1]["fields"]["count"], 1);
        assert_eq!(events[1]["seq"], 2);
        recorder.record("example.Late", json!({}));
        assert_eq!(recorder.failures(), 1);
    }

    #[test]
    fn broken_sink_fails_once_and_never_resumes() {
        let (recorder, reader) = recorder();
        drop(reader);
        recorder.record("example.Action", json!({}));
        assert_eq!(recorder.failures(), 1);
        let sequence = *recorder.reservation.lock().unwrap();
        for _ in 0..10 {
            recorder.record("example.Action", json!({}));
        }
        assert_eq!(*recorder.reservation.lock().unwrap(), sequence);
        assert_eq!(recorder.finish(), 1);
    }

    #[test]
    fn oversized_event_closes_without_partial_record() {
        let (recorder, mut reader) = recorder();
        recorder.record("example.Action", json!({"large": "x".repeat(MAX_EVENT)}));
        assert_eq!(recorder.failures(), 1);
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut bytes).unwrap();
        assert!(bytes.is_empty());
    }

    #[test]
    fn reservation_keeps_source_context_after_scope_returns() {
        let (recorder, reader) = recorder();
        let reservation = {
            let _context =
                crate::context::enter(json!({"peer": "ABIClient"}).as_object().unwrap().clone());
            recorder.reserve().unwrap()
        };
        assert!(crate::context::snapshot().is_empty());
        reservation.publish("example.Action", json!({}));
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["model"], "example");
        assert_eq!(event["action"], "Action");
        assert_eq!(event["seq"], 1);
        assert!(event["monotonic_ns"].as_u64().unwrap() > 0);
        assert_eq!(event["pid"], std::process::id());
        assert_eq!(event["role"], "Harness");
        assert_eq!(event["fields"], json!({}));
        assert_eq!(event["context"]["peer"], "ABIClient");
        assert!(event["thread"].as_u64().unwrap() > 0);
    }

    #[test]
    fn startup_connects_to_harness_and_preserves_run() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let recorder = Recorder::connect(
            listener.local_addr().unwrap(),
            "run-one".into(),
            "producer-one".into(),
            "Harness".into(),
        )
        .unwrap();
        let (reader, _) = listener.accept().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        recorder.record("trace.Start", json!({}));
        assert_eq!(recorder.finish(), 0);
        let mut line = String::new();
        BufReader::new(reader).read_line(&mut line).unwrap();
        let event: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(event["run"], "run-one");
        assert_eq!(event["producer"], "producer-one");
        assert!(Recorder::connect(
            "192.0.2.1:9".parse().unwrap(),
            "r".into(),
            "p".into(),
            "Harness".into()
        )
        .is_err());
    }
}
