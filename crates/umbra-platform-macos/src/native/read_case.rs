//! Test-only orders for the read channel, and the counts taken inside it.
//!
//! `UMBRA_READ_PATH_CASE` names one order. Each is reached by holding acceptance
//! until the state it needs exists, never by a delay, and is counted when reached.
//! A handler's request left waiting and a live reader left without an answer are
//! counted too, and the program is told or ended. An order that is never reached
//! holds the run until the test's outer alarm.
use super::*;
use crate::read_witness::{add, case, get, once};

fn send(pid: u64, signal: i32) {
    // SAFETY: signals only the run's own fixture.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}
/// Tell a process of the run's own fixture, which looks at its priority, to go on.
fn tell(pid: u64) {
    // SAFETY: an integer change to the run's own fixture.
    let result = unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as u32, 19) };
    assert_eq!(result, 0);
}
/// Whether the lookup after a failed copy is to fail as well.
pub(super) fn lookup_fails() -> bool {
    let fails = case() == "lookup";
    if fails {
        add((0, 0), "lookup-failed", 1);
    }
    fails
}
/// Where a channel's setup writes its names, the page's address and the clearing
/// zeros. A case sends one of the first two, and the zeros, to an unmapped address,
/// so that the helper itself refuses them.
pub(super) fn setup_writes([names, slots, clear]: [u64; 3]) -> [u64; 3] {
    const UNMAPPED: u64 = 4096;
    match case() {
        "write-names" => [UNMAPPED, slots, UNMAPPED],
        "write-slots" => [names, UNMAPPED, UNMAPPED],
        _ => [names, slots, clear],
    }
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
    /// The packets from the start of a held waiter's handler until the request that
    /// waited through it is accepted, as one number with a digit for each: 1 starts
    /// the handler, 2 runs the waiter alone in a window, 3 runs the reader alone
    /// outside one, 4 starts the handler with one step of the waiter alone, and 9 is any
    /// other packet.
    pub(super) fn case_packet(&self, packet: &str) {
        let waiter = self.parked.keys().next().map(|t| t.0.native_id);
        let (Some(waiter), "notice") = (waiter, case()) else {
            return;
        };
        if get("handler-with-request") == 0 || get("served-after-handler") > 0 {
            return;
        }
        let reader = get("reader-thread");
        let digit = if packet == format!("vCont;C14:{waiter:x}") {
            1
        } else if packet == format!("vCont;c:{waiter:x}") && self.window_open() {
            2
        } else if packet == format!("vCont;c:{reader:x}") && !self.window_open() {
            3
        } else if packet == format!("vCont;S14:{waiter:x}") {
            4
        } else {
            9
        };
        let before = get("packets");
        // Far more digits than an expected order has.
        if before < 10_u64.pow(12) {
            add((0, 0), "packets", before * 9 + digit);
        }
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
    /// The running child has reads left and only this thread answers them, so it
    /// publishes one or ends.
    fn wait_for_child_request(&self) -> bool {
        let child = &self.sessions[1];
        while child.requests() == 0 {
            if !child.task.identifies(child.id.0.native_id as i32) {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }
    /// Tell the process to end, and wait until it has.
    fn depart(&self, index: usize) {
        let s = &self.sessions[index];
        tell(s.id.0.native_id);
        while s.task.identifies(s.id.0.native_id as i32) {
            std::thread::yield_now();
        }
        add(s.image(index), "departed", 1);
    }
    /// The requests a child handler of another process may be waiting for.
    pub(super) fn case_handler_requests(&self) -> usize {
        if !self.sessions.iter().any(Session::handler_open) {
            return 0;
        }
        let free = self.sessions.iter().filter(|s| !s.call_open());
        free.map(Session::requests).sum()
    }
    /// A look during a handler left the requests it found. The handler is told, so
    /// that it ends without its answer.
    pub(super) fn case_handler_looked(&self, before: usize) {
        if before > 0 && self.case_handler_requests() > 0 {
            add((0, 0), "kept-in-handler", 1);
            let s = self.sessions.iter().find(|s| s.handler_open()).unwrap();
            tell(s.id.0.native_id);
        }
    }
    /// A stopped read is about to be written through the helper: how much of it
    /// another process, which shares the page, can already see.
    pub(super) fn case_helper_write(&self, index: usize, address: u64) {
        if case() == "hole" && self.sessions.len() == 2 {
            let mut seen = [0; 10];
            self.sessions[1 - index]
                .task
                .read(address, &mut seen)
                .unwrap();
            let early = seen.iter().filter(|&&b| b != 0xee).count() as u64;
            add((0, 0), "shared-before-write", early);
            add((0, 0), "helper-write", 1);
        }
    }
    /// An accepted read's effect is done, and its reader is next.
    pub(super) fn case_replies(&self, call: &ChannelCall) {
        let s = &self.sessions[call.index];
        let pid = s.id.0.native_id;
        if case() == "departed-copied" && once() {
            self.depart(call.index);
        }
        // Nothing would wake this reader again, so end its program.
        if call.gone && s.exec_generation == call.exec && s.task.identifies(pid as i32) {
            add(s.image(call.index), "live-unanswered", 1);
            send(pid, libc::SIGKILL);
        }
    }
    /// Just before the return window of an ordinary call opens.
    pub(super) fn case_window_opens(&self, index: usize, number: u64) {
        match case() {
            "stat-before" if index == 0 && number == 470 && self.child_reads() => {
                // The child makes 400 reads.
                let reading = (1..400).contains(&get("served"));
                if reading && get("stat-before") == 0 && self.wait_for_child_request() {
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
                tell(self.sessions[1].id.0.native_id);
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
            // Until every slot has a request and 36 reads have stopped. A stopped read
            // is answered meanwhile, so its thread can come back and stop again.
            "busy" if get("slots-full") == 0 => {
                let full = requests == 64 && get("stopped") >= 36;
                add((0, 0), "slots-full", u64::from(full));
                if full {
                    add((0, 0), "stopped-when-full", get("stopped"));
                }
                !full
            }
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
                    tell(self.sessions.last().unwrap().id.0.native_id);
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
        if call.index == 0 && get("reader-thread") == 0 {
            add((0, 0), "reader-thread", call.thread.0.native_id);
        }
        if call.index == 0 && get("handler-with-request") > 0 {
            add((0, 0), "served-after-handler", 1);
        }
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
            "departed" if once() => self.depart(call.index),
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
