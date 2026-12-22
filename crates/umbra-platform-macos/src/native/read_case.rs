//! Test-only orders for the read channel, and the counts taken inside it.
//!
//! `UMBRA_READ_PATH_CASE` names one order. Each is reached by holding acceptance
//! until the state it needs exists, never by a delay, and is counted when reached.
//! The waits below end by themselves only so that a broken case fails its count.
use super::*;
use crate::read_witness::{add, case, get, once};

fn send(pid: u64, signal: i32) {
    // SAFETY: signals only the run's own fixture.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}
impl Session {
    fn image(&self, index: usize) -> (usize, u64) {
        (index, self.exec_generation)
    }
    fn requests(&self) -> usize {
        let live = self.live.as_ref();
        live.and_then(|l| l.channel.as_ref())
            .map_or(0, Channel::waiting)
    }
    /// Counts the channel's own page and its unanswered requests as it ends.
    pub(super) fn case_channel_ends(&self, index: usize) {
        let Some(channel) = self.live.as_ref().and_then(|l| l.channel.as_ref()) else {
            return;
        };
        for (name, count) in channel.fallbacks() {
            add(self.image(index), name, count);
        }
        add(
            self.image(index),
            "waiting-at-close",
            channel.waiting() as u64,
        );
    }
    /// A held wait's own handler is about to run.
    pub(super) fn case_handler_runs(&self, index: usize) {
        if case() == "notice" && self.requests() > 0 && once() {
            add(self.image(index), "handler-with-request", 1);
        }
    }
}
/// A step of a held wait: its handler's query, or its wake.
pub(super) fn waiter(name: &str) {
    if name == "woken" && get("notified") > 0 {
        add((0, 0), "woken-after-notice", 1);
    }
    add((0, 0), name, 1);
}
impl MacosTraceBackend {
    /// The child has a channel, has opened its file and is running.
    fn child_reads(&self) -> bool {
        let Some(child) = self.sessions.get(1) else {
            return false;
        };
        child.readable_channel().is_some() && get("child-open") > 0 && child.entry.is_empty()
    }
    fn wait_for_child_request(&self) -> bool {
        let end = crate::clock::now() + Duration::from_secs(5);
        while self.sessions[1].requests() == 0 && crate::clock::now() < end {
            std::thread::yield_now();
        }
        self.sessions[1].requests() > 0
    }
    /// Just before the return window of an ordinary call opens.
    pub(super) fn case_window_opens(&self, index: usize, number: u64) {
        match case() {
            "stat-before" if index == 0 && number == 470 && self.child_reads() => {
                if get("served") > 0 && get("stat-before") == 0 && self.wait_for_child_request() {
                    add((0, 0), "stat-before", 1);
                }
            }
            "owner" if index == 0 && number == 6 && get("served") > 0 && once() => {
                send(self.sessions[0].id.0.native_id, libc::SIGCHLD);
                add((0, 0), "owner", 1);
            }
            _ => {}
        }
    }
    /// Just after it opened. The one look taken here cannot miss the window.
    pub(super) fn case_window_open(&mut self, index: usize, number: u64) -> Result<()> {
        match case() {
            "window" if self.sessions[index].requests() > 0 && once() => {
                add((0, 0), "window-opened-with-request", 1);
            }
            "stat-before" if get("stat-before") == 1 && once() => {}
            "stat-during" if index == 0 && number == 470 && self.child_reads() && once() => {
                assert_eq!(self.sessions[1].requests(), 0);
                let pid = self.sessions[1].id.0.native_id as u32;
                // SAFETY: an integer change to the run's own fixture.
                assert_eq!(unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, 19) }, 0);
                if self.wait_for_child_request() {
                    add((0, 0), "stat-during", 1);
                }
            }
            _ => return Ok(()),
        }
        self.take_request()
    }
    /// Before a look at the waiting requests: whether to accept none this time.
    pub(super) fn case_holds(&self) -> bool {
        let root = &self.sessions[0];
        let (requests, served) = (root.requests(), get("served"));
        for (index, s) in self.sessions.iter().enumerate() {
            if s.requests() > 0 && self.sessions.iter().any(Session::call_open) {
                add(s.image(index), "held", 1);
            }
        }
        match case() {
            "window" => get("window-opened-with-request") == 0,
            "exit" if served >= 40 => {
                if requests == 4 && once() {
                    send(root.id.0.native_id, libc::SIGUSR1);
                }
                true
            }
            "closed" if served == 50 => {
                if requests > 0 && once() {
                    root.case_channel_ends(0);
                    root.channel.as_ref().unwrap().close();
                }
                true
            }
            "notice" if served >= 100 && !root.parked.is_empty() && requests > 0 => {
                if get("released") == 0 {
                    let pid = self.sessions.last().unwrap().id.0.native_id as u32;
                    // SAFETY: an integer change to the run's own fixture.
                    assert_eq!(unsafe { libc::setpriority(libc::PRIO_PROCESS, pid, 19) }, 0);
                    add((0, 0), "released", 1);
                }
                get("handler-with-request") == 0
            }
            "signal-published" if requests > 0 && once() => {
                send(root.id.0.native_id, libc::SIGUSR1);
                add((0, 0), "signal-published", 1);
                false
            }
            _ => false,
        }
    }
    /// A request was accepted; nothing has been done for it yet.
    pub(super) fn case_accepted(&self) {
        let call = self.channel_call.as_ref().unwrap();
        let s = &self.sessions[call.index];
        let image = s.image(call.index);
        if self
            .sessions
            .iter()
            .any(|s| s.live.is_some() && s.window_open())
        {
            add(image, "served-in-window", 1);
        }
        if !s.parked.is_empty() {
            add(image, "served-while-parked", 1);
        }
        let pid = s.id.0.native_id;
        match case() {
            "signal-accepted" if once() => {
                send(pid, libc::SIGUSR1);
                add(image, "signal-accepted", 1);
            }
            "lost" if once() => {
                let page = abi::get(&call.registers, 2).unwrap() + 16384;
                // SAFETY: a page of the run's own fixture.
                let result = unsafe { mach2::vm::mach_vm_deallocate(s.task.0, page, 16384) };
                assert_eq!(result, 0);
                add(image, "lost", 1);
            }
            "departed" if once() => {
                // SAFETY: an integer change to the run's own fixture.
                assert_eq!(
                    unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as u32, 19) },
                    0
                );
                let end = crate::clock::now() + Duration::from_secs(5);
                while s.task.identifies(pid as i32) && crate::clock::now() < end {
                    std::thread::yield_now();
                }
                add(image, "departed", u64::from(!s.task.identifies(pid as i32)));
            }
            _ => {}
        }
    }
    /// The read has had its effect; its reader is about to be answered.
    pub(super) fn case_answers(&self, call: &ChannelCall) {
        if case() == "signal-answered" && once() {
            send(call.task.0.native_id, libc::SIGUSR1);
            add((0, 0), "signal-answered", 1);
        }
    }
}
