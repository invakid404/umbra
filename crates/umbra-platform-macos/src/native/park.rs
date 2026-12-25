//! Waits held at an armed entry site. The kernel still supplies every answer.
use super::*;

pub(super) fn admits(local: bool, number: u64, wanted: i32, options: u64) -> bool {
    local && number == 7 && wanted > 0 && options as u32 == 0
}

// Session indices are permanent, including after child retirement. A positive
// PID selects one unreaped child. Competing callers all go back to the kernel
// after its exit, one at a time, including those that will receive ECHILD.
#[cfg_attr(all(test, feature = "test-park-order"), derive(Default))]
pub(super) struct Wait {
    pub(super) child: usize,
    pub(super) ready: bool,
    pub(super) handled: bool,
    pub(super) notify: bool,
    pub(super) handler_sp: Option<u64>,
    pub(super) exec: u64,
    pub(super) call: [u64; 6],
}

fn call(regs: &RegisterSet) -> Result<[u64; 6]> {
    Ok([
        get(regs, PC)?,
        get(regs, 16)?,
        get(regs, 0)?,
        get(regs, 1)?,
        get(regs, 2)?,
        get(regs, 3)?,
    ])
}

#[cfg(feature = "test-park-order")]
pub(super) fn case(name: &str) -> bool {
    std::env::var("UMBRA_PARK_HELPER").as_deref() == Ok(name)
}

#[cfg(feature = "test-park-order")]
pub(super) fn test(name: &str) -> bool {
    std::env::var("UMBRA_PARK_TEST").as_deref() == Ok(name)
}

/// Test check points for the routed-park fixture's `nest_*` cases (#508).
/// Each places one real SIGCHLD where native code would see it: before a
/// passthrough close of descriptor 173 or 175 runs, while a close of 174 or
/// 176 returns, inside a protected wait4 given a rusage pointer, or at the
/// entry of the handler's own close of 178 (a second notice). Each fires once
/// per process.
#[cfg(feature = "test-park-order")]
pub(super) mod handler_notice {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::Mutex;

    static OWNER: AtomicBool = AtomicBool::new(false);
    /// The process and thread whose close of 174 or 176 armed the gate
    /// notice. One platform process traces the fixture and its children, so
    /// a child's own close gate must not take the notice.
    static GATE: Mutex<Option<(i32, u64)>> = Mutex::new(None);
    static SECOND: AtomicBool = AtomicBool::new(false);
    static STEP: AtomicBool = AtomicBool::new(false);

    fn case() -> Option<String> {
        let case = std::env::var("UMBRA_PARK_TEST").ok()?;
        (super::fixture::selected() && case.starts_with("nest_")).then_some(case)
    }

    /// At a resumed passthrough entry: whether to send the notice now.
    pub(in crate::native) fn at_entry(pid: i32, thread: u64, number: u64, fd: u64) -> bool {
        let Some(case) = case() else { return false };
        if number != 6 {
            return false;
        }
        let second = case.starts_with("nest_repeat_") || case.starts_with("nest_nested_");
        if fd == 178 && second && !SECOND.swap(true, SeqCst) {
            eprintln!("routed: check point notice at the handler's close");
            return true;
        }
        if (173..=176).contains(&fd)
            && !case.starts_with("nest_wait_owner")
            && !OWNER.swap(true, SeqCst)
        {
            if fd == 174 || fd == 176 {
                *GATE.lock().unwrap() = Some((pid, thread));
                return false;
            }
            eprintln!("routed: check point notice position=entry");
            return true;
        }
        false
    }

    /// Before the step off the owner's gate after a handler call: whether to
    /// send SIGUSR1 to the stopped fixture first (the `_gate_sig` cases).
    pub(in crate::native) fn at_step() -> bool {
        if !case().is_some_and(|c| c.ends_with("_gate_sig")) || STEP.swap(true, SeqCst) {
            return false;
        }
        eprintln!("routed: check point SIGUSR1 at the handler step");
        true
    }
    /// At the marked close's return gate: whether to send the notice now.
    pub(in crate::native) fn at_gate(pid: i32, thread: u64) -> bool {
        let mut gate = GATE.lock().unwrap();
        if case().is_some() && gate.is_some_and(|armed| armed != (pid, thread)) {
            eprintln!("routed: check point gate of another task or thread left alone");
        }
        if case().is_some() && *gate == Some((pid, thread)) {
            *gate = None;
            eprintln!("routed: check point notice position=gate");
            return true;
        }
        false
    }

    /// At the entry of a protected wait4 given a rusage pointer, before its
    /// window opens and the owner first resumes.
    pub(in crate::native) fn in_wait(rusage: u64) -> bool {
        let owner = case().is_some_and(|c| c.starts_with("nest_wait_owner"));
        if owner && rusage != 0 && !OWNER.swap(true, SeqCst) {
            eprintln!("routed: check point notice position=wait");
            return true;
        }
        false
    }
}

impl Session {
    pub(super) fn park_wait(
        &mut self,
        thread: ThreadId,
        children: &[usize],
        regs: &RegisterSet,
    ) -> Result<()> {
        let [child] = children else {
            return Err(unsupported("park: expected one matching child"));
        };
        let wait = Wait {
            child: *child,
            ready: false,
            handled: false,
            notify: false,
            handler_sp: None,
            exec: self.exec_generation,
            call: call(regs)?,
        };
        if self.parked.insert(thread, wait).is_some() {
            return Err(unsupported("park: duplicate waiter"));
        }
        #[cfg(feature = "test-park-order")]
        eprintln!(
            "fork: saved tid={} pc={:x} task={:?} exec={}",
            thread.0.native_id,
            get(regs, PC)?,
            self.id,
            self.exec_generation
        );
        #[cfg(feature = "signal-witness")]
        self.signal_probe("park")?;
        #[cfg(feature = "test-park-order")]
        if case("park-resume") {
            assert!(self.interposer.is_some());
            eprintln!(
                "routed: resume {} parked {:x}",
                self.rsp.id, thread.0.native_id
            );
            self.write(get(regs, 1)? + 4, &1i32.to_le_bytes())?;
        } else {
            fixture::saved(self, get(regs, 1)?, *child)?;
        }
        self.continue_run()
    }

    pub(super) fn ready_waiter(&self) -> Option<ThreadId> {
        self.parked
            .iter()
            .find_map(|(&thread, wait)| wait.ready.then_some(thread))
    }

    pub(super) fn in_child_handler(&self) -> bool {
        self.parked.values().any(|w| w.handler_sp.is_some())
            || self
                .pending
                .values()
                .any(|p| matches!(p.kind, ReturnKind::WaitAfterSignal { .. }))
    }

    pub(super) fn can_wake(&self) -> bool {
        self.pending.is_empty()
            && self
                .parked
                .values()
                .all(|w| !w.notify && w.handler_sp.is_none())
            && self.returned_syscall.is_none()
            && self.entry.is_empty()
            && !self.signals.pending()
            && !self.signals.closed()
            && self.spawn.is_none()
            && self.script.is_none()
    }

    pub(super) fn routed_siblings(&mut self, thread: ThreadId) -> Result<bool> {
        if !self.parked.is_empty() {
            return Err(unsupported("park: second parked owner"));
        }
        let ids = self.park_threads(true)?;
        if ids.len() == 1 {
            return Ok(false);
        }
        if !ids.contains(&thread) {
            return Err(unsupported("park: waiter missing"));
        }
        Ok(true)
    }

    fn park_threads(&mut self, first_single: bool) -> Result<std::collections::BTreeSet<ThreadId>> {
        let mut ids = std::collections::BTreeSet::new();
        for page in 0..=64 {
            let raw = self.rsp.request(if page == 0 {
                "qfThreadInfo"
            } else {
                "qsThreadInfo"
            })?;
            if raw == "l" && (!first_single || page != 0) {
                break;
            }
            if page == 64 {
                return Err(unsupported("park: incomplete thread list"));
            }
            for id in raw
                .strip_prefix('m')
                .ok_or_else(|| unsupported("park: unexpected thread list"))?
                .split(',')
            {
                if !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return Err(unsupported("park: invalid thread id"));
                }
                let n = rsp::number(id)?;
                if n == 0 || !ids.insert(tid(n, self.id.0.generation)) {
                    return Err(unsupported("park: invalid thread list"));
                }
            }
            // Master accepts a valid one-ID first page without a continuation.
            if first_single && page == 0 && ids.len() == 1 {
                break;
            }
        }
        Ok(ids)
    }

    // No default action: the list must be complete, unambiguous and fit a
    // single send. Never split the resume or fall back to a general continue.
    pub(super) fn sibling_actions(
        &mut self,
        signal: Option<(ThreadId, i32)>,
    ) -> Result<Option<String>> {
        // A sibling stop also stopped the handler. Resuming only siblings
        // would strand the parked owner before its return trap.
        if self.parked.values().any(|w| w.handler_sp.is_some()) {
            return Err(unsupported("park: sibling resume during SIGCHLD handler"));
        }
        let mut ids = self.park_threads(false)?;
        #[cfg(feature = "test-park-order")]
        if case("park-resume") {
            let list = ids
                .iter()
                .map(|t| format!("{:x}", t.0.native_id))
                .collect::<Vec<_>>();
            eprintln!("routed: resume {} list {}", self.rsp.id, list.join(","));
        }
        for waiter in self.parked.keys() {
            if !ids.remove(waiter) {
                return Err(unsupported("park: waiter missing"));
            }
        }
        let mut cmd = String::from("vCont");
        if let Some((thread, sig)) = signal {
            if !ids.remove(&thread) {
                return Err(unsupported("park: missing signal owner"));
            }
            cmd.push_str(&format!(";C{sig:02x}:{:x}", thread.0.native_id));
        }
        for thread in ids {
            cmd.push_str(&format!(";c:{:x}", thread.0.native_id));
        }
        if cmd.len() > self.rsp.packet_size {
            return Err(unsupported("park: oversize wait resume"));
        }
        Ok((cmd != "vCont").then_some(cmd))
    }

    pub(super) fn validate_park(&self, thread: ThreadId, regs: &RegisterSet) -> Result<()> {
        let wait = self
            .parked
            .get(&thread)
            .ok_or_else(|| unsupported("park: missing owner"))?;
        if thread.0.generation != self.id.0.generation
            || wait.exec != self.exec_generation
            || !self.breaks.contains_key(&wait.call[0])
            || wait.call != call(regs)?
        {
            return Err(unsupported("park: stale owner or changed saved entry"));
        }
        Ok(())
    }

    pub(super) fn wake_waiter(&mut self, thread: ThreadId, routed: Option<bool>) -> Result<()> {
        #[cfg(feature = "test-park-order")]
        if case("park-resume") {
            eprintln!("routed: resume {} wake", self.rsp.id);
        }
        let wait = self
            .parked
            .remove(&thread)
            .ok_or_else(|| unsupported("park: missing owner"))?;
        #[cfg(feature = "test-park-order")]
        if case("mt_park_owner_order") {
            let raw = self.rsp.request("qfThreadInfo")?;
            let other = raw
                .trim_start_matches('m')
                .split(',')
                .filter_map(|x| rsp::number(x).ok())
                .find(|x| *x != thread.0.native_id)
                .ok_or_else(|| unsupported("no sibling"))?;
            self.thread = tid(other, self.id.0.generation);
            eprintln!("fork: injection sibling={other}");
        }
        #[cfg(feature = "test-park-order")]
        let selected = if test("mt_park_wrong_owner") {
            self.thread
        } else {
            thread
        };
        #[cfg(not(feature = "test-park-order"))]
        let selected = thread;
        if selected != thread
            || wait.exec != self.exec_generation
            || wait.call != call(&self.regs(selected)?)?
        {
            return Err(unsupported(
                "park: wrong owner before edits or parked call changed",
            ));
        }
        #[cfg(feature = "read-path-witness")]
        super::read_case::waiter("woken");
        if let Some(first) = routed {
            if thread.0.generation != self.id.0.generation
                || !self.breaks.contains_key(&wait.call[0])
            {
                return Err(unsupported("park: stale owner or disarmed entry"));
            }
            if first {
                self.complete_child(selected, wait.child)?;
            } else {
                self.return_stop(selected, ReturnKind::Wait)?;
            }
        } else {
            self.return_stop(selected, ReturnKind::Wait)?;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("fork: resume waiter tid={}", thread.0.native_id);
        Ok(())
    }

    // A sibling may reach the kernel before a saved owner. Handle the
    // completion once, independently of which wait (if any) reaps the child.
    pub(super) fn complete_child(&mut self, thread: ThreadId, child: usize) -> Result<()> {
        let caught = child_action(self.id.0.native_id as i32)?;
        for wait in self.parked.values_mut().filter(|w| w.child == child) {
            wait.handled = true;
        }
        if !caught {
            return self.return_stop(thread, ReturnKind::Wait);
        }
        self.query_child_action(thread)
    }

    // A different child exited. Use the same disposition checks and targeted
    // delivery, but keep the wait parked when its handler returns.
    pub(super) fn notify_parked(&mut self, thread: ThreadId) -> Result<()> {
        let regs = self.regs(thread)?;
        self.validate_park(thread, &regs)?;
        self.parked.get_mut(&thread).unwrap().notify = false;
        #[cfg(feature = "read-path-witness")]
        super::read_case::waiter("notified");
        self.query_child_action(thread)
    }

    // Only the targeted send closes here. Exec drains the whole map because
    // its stopping thread need not have opened the window.
    pub(super) fn arm_handler_return(
        &mut self,
        thread: ThreadId,
        wait: &RegisterSet,
    ) -> Result<()> {
        let pending = self.pending.remove(&thread).unwrap();
        self.remove_breakpoint(pending.gate)?;
        self.install_breakpoint(pending.entry, pending.entry_breakpoint)?;
        self.parked.get_mut(&thread).unwrap().handler_sp = Some(get(wait, 31)?);
        Ok(())
    }

    fn query_child_action(&mut self, thread: ThreadId) -> Result<()> {
        // KERN_PROC_PID lacks the handler flags. Use the same single-thread
        // return window to query sigaction(SIGCHLD, NULL, &old) in the
        // parent without changing the saved wait or its answer. Darwin SYS_sigaction is 46.
        let original = self.regs(thread)?;
        let address = self.allocate(&[0; std::mem::size_of::<libc::sigaction>()])?;
        let mut query = original.clone();
        set(&mut query, 16, 46)?;
        set(&mut query, 0, libc::SIGCHLD as u64)?;
        set(&mut query, 1, 0)?;
        set(&mut query, 2, address)?;
        self.set_regs(thread, &query)?;
        self.return_stop(thread, ReturnKind::ChildAction { original, address })
    }

    pub(super) fn finish_child_action(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        address: u64,
        regs: &RegisterSet,
    ) -> Result<()> {
        if !matches!(
            abi::outcome(regs)?,
            OperationOutcome::Success { return_value: 0 }
        ) {
            return Err(unsupported("park: SIGCHLD action unavailable"));
        }
        let mut flags = [0; 4];
        self.task.read(
            address + std::mem::offset_of!(libc::sigaction, sa_flags) as u64,
            &mut flags,
        )?;
        let flags = i32::from_ne_bytes(flags);
        if flags & libc::SA_RESTART == 0 {
            return Err(unsupported("park: caught SIGCHLD without SA_RESTART"));
        }
        // A process signal can land on a held sibling. Obtain the waiter's
        // own port name in the parent (Darwin thread_self_trap).
        let mut query = original.clone();
        set(&mut query, PC, entry)?;
        set(&mut query, 16, (-27i64) as u64)?;
        self.set_regs(thread, &query)?;
        self.return_stop(thread, ReturnKind::WaiterPort { original })
    }

    pub(super) fn signal_waiter(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        regs: &RegisterSet,
    ) -> Result<()> {
        let port = get(regs, 0)?;
        if port == 0 || port >= u32::MAX as u64 {
            return Err(unsupported("park: invalid waiter port"));
        }
        // Darwin SYS___pthread_kill. Require the signal stop before the
        // breakpoint so that the handler sees the restored wait registers.
        let mut send = original.clone();
        set(&mut send, PC, entry)?;
        set(&mut send, 16, 328)?;
        set(&mut send, 0, port)?;
        set(&mut send, 1, libc::SIGCHLD as u64)?;
        self.set_regs(thread, &send)?;
        self.return_stop(
            thread,
            ReturnKind::AwaitChildSignal {
                original,
                port: port as u32,
            },
        )
    }
}

impl MacosTraceBackend {
    pub(super) fn stop_limit(&self, limit: Instant) -> Result<Instant> {
        let earliest = self
            .sessions
            .iter()
            .filter_map(|s| s.live.as_ref()?.wake_deadline)
            .min();
        match earliest {
            Some(deadline) if crate::clock::now() >= deadline => {
                Err(error("park wait4", "wake stop deadline expired"))
            }
            Some(deadline) => Ok(deadline.min(limit)),
            None => Ok(limit),
        }
    }

    // Return true when the poller should move on. After sending an interrupt
    // keep polling this connection: its first stop can be a real sibling trap.
    pub(super) fn service_waiters(&mut self, index: usize) -> Result<bool> {
        let s = &mut self.sessions[index];
        let Some(thread) = s.ready_waiter() else {
            return Ok(false);
        };
        if !s.can_wake() || s.wake_deadline.is_some() {
            return Ok(false);
        }
        if s.stopped {
            let routed = self.routed_group.then(|| !s.parked[&thread].handled);
            self.sessions[index].wake_waiter(thread, routed)?;
            return Ok(true);
        }
        #[cfg(feature = "test-park-order")]
        if test("mt_park_wire_order") {
            s.rsp.wait_readable()?;
            rsp::wire::arm();
        }
        let until = crate::clock::clamp_deadline(
            operation_deadline(self.deadline, STOP_BUDGET),
            self.ledger.admission_cutoff()?,
        )?;
        s.rsp.wake_interrupt_until(until)?;
        s.wake_deadline = Some(until);
        #[cfg(feature = "test-park-order")]
        {
            eprintln!("fork: interrupt sent");
            if case("mt_park_quiesce_race") {
                self.quiesce(ProcessHandle(self.sessions[0].id))?;
                return Ok(true);
            }
            if case("mt_park_owner_loss") {
                return Err(unsupported("fork: loss before ack"));
            }
        }
        Ok(false)
    }
}

#[cfg(feature = "test-park-order")]
pub(super) fn force_quiesce() -> bool {
    thread_local! { static FIRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    case("mt_park_quiesce_before_ready") && !FIRED.replace(true)
}

#[cfg(feature = "test-park-order")]
pub(super) mod fixture {
    use super::*;
    thread_local! {
        pub(crate) static EXIT: std::cell::RefCell<Option<String>> = const {std::cell::RefCell::new(None)};
        pub(crate) static POLLED: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
        static PIPE: std::cell::Cell<Option<u64>> = const {std::cell::Cell::new(None)};
        pub(crate) static PAUSED: std::cell::Cell<bool> = const {std::cell::Cell::new(false)};
    }
    pub(crate) fn selected() -> bool {
        case("routed-park")
    }
    pub(crate) fn saved(s: &mut Session, addr: u64, child: usize) -> Result<()> {
        if waits::selected() {
            // The word after each wait's own status says that this wait is parked.
            return s.write(addr + 4, &1i32.to_le_bytes());
        }
        if !selected() {
            return Ok(());
        }
        assert!(s.interposer.is_some());
        let mut words = [0; 8];
        s.task.read(addr + 4, &mut words)?;
        assert_eq!(&words[..4], &[0; 4]);
        if test("exec_reply") {
            PIPE.set(Some(
                u32::from_le_bytes(words[4..].try_into().unwrap()) as u64
            ));
        }
        eprintln!("routed: saved child={child}");
        s.write(addr + 4, &1i32.to_le_bytes())
    }
    pub(crate) fn pause(s: &Session, t: ThreadId, regs: &RegisterSet) -> Result<bool> {
        if !selected()
            || !test("exec_reply")
            || PIPE.get().is_none()
            || !matches!(get(regs, 16)?, 6 | 399)
            || PIPE.get() != Some(get(regs, 0)?)
        {
            return Ok(false);
        }
        assert!(
            s.interposer.is_some()
                && s.stopped
                && s.pending.len() == 1
                && matches!(s.pending[&t].kind, ReturnKind::Syscall)
        );
        assert_eq!(s.parked.len(), 1);
        assert!(!s.parked.contains_key(&t));
        let w = s.parked.values().next().unwrap();
        assert!(!w.ready && w.child == 1);
        PIPE.set(None);
        PAUSED.set(true);
        Ok(true)
    }
}

/// Check points for the `routed-waits` fixture (#603, #609). Each acts once, in the
/// parent, and is an acknowledgement: it lets a child end and goes on when the kernel
/// shows that end, or sends one signal to the stopped program.
#[cfg(feature = "test-park-order")]
pub(super) mod waits {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

    /// The fixture's shared page. Its first word lets the held children end.
    const PAGE: u64 = 0x71_0000_0000;
    const MARK: u64 = 199;
    static HELD: AtomicBool = AtomicBool::new(false);
    static SENT: AtomicBool = AtomicBool::new(false);

    pub(crate) fn selected() -> bool {
        case("routed-waits")
    }

    /// Whether child `i`'s exit report stays unread until a poll has met it.
    pub(crate) fn hides(i: usize) -> bool {
        i == 1
            && selected()
            && (test("early_poll") || test("early_poll_any"))
            && !fixture::POLLED.get()
    }
    pub(crate) fn polled(how: &str) {
        if selected() && !fixture::POLLED.replace(true) {
            eprintln!("routed: check point poll {how}");
        }
    }

    /// The kernel's record of a process (Darwin arm64 `kinfo_proc`).
    fn record(pid: i32) -> Option<[u32; 162]> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
        let mut record = [0u32; 162];
        let mut len = std::mem::size_of_val(&record);
        // SAFETY: four MIB components, writable record with its exact byte length.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                4,
                record.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0 && len != 0).then_some(record)
    }
    /// The signal a stopped process took last (`p_stat`, `p_xstat`).
    fn taken(pid: i32) -> Option<i32> {
        const SSTOP: u32 = 4;
        let r = record(pid)?;
        (r[36 / 4] & 0xff == SSTOP).then_some((r[280 / 4] & 0xffff) as i32)
    }

    /// Children that have ended in the kernel and whose report is not in.
    fn ended(sessions: &[Session], parent: usize) -> usize {
        let open = |s: &&Session| s.parent == Some(parent) && !s.done && !s.reaped;
        sessions
            .iter()
            .filter(open)
            .filter(|s| {
                matches!(
                    lookup(s.id.0.native_id as i32),
                    Lookup::Found { status: SZOMB, .. }
                )
            })
            .count()
    }

    pub(crate) fn hold(
        sessions: &mut [Session],
        index: usize,
        thread: ThreadId,
        at: &str,
    ) -> Result<()> {
        if !selected() || index != 0 || HELD.load(SeqCst) {
            return Ok(());
        }
        let ends = match (at, std::env::var("UMBRA_PARK_TEST").as_deref()) {
            ("call_entry", Ok("notice_call_entry"))
            | ("call_return", Ok("notice_call_return"))
            | ("wait_return", Ok("late_child" | "return_waiting")) => 1,
            ("wait_return", Ok("return_ready")) => 2,
            _ => return Ok(()),
        };
        let regs = sessions[index].regs(thread)?;
        let descriptor = if at == "call_entry" {
            MARK
        } else {
            libc::EBADF as u64
        };
        if at != "wait_return" && (get(&regs, 16)? != 6 || get(&regs, 0)? != descriptor) {
            return Ok(());
        }
        HELD.store(true, SeqCst);
        let before = ended(sessions, index);
        assert_eq!(before, 0, "a held child ended early");
        sessions[index].write(PAGE, &1i32.to_le_bytes())?;
        let limit = Instant::now() + Duration::from_secs(10);
        // A call loses the signal only if a thread takes it before the resume.
        let parent = sessions[index].id.0.native_id as i32;
        let took = |at: &str| at == "wait_return" || taken(parent) == Some(libc::SIGCHLD);
        while ended(sessions, index) < ends || !took(at) {
            if Instant::now() > limit {
                return Err(unsupported("check point: no end or no signal taken"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        eprintln!("routed: check point {at} ended={ends}");
        Ok(())
    }

    /// The `signal_before_*` and `signal_after_*` cases.
    pub(crate) fn signal(at: &str, pid: u64) -> Result<()> {
        let Some(name) = std::env::var("UMBRA_PARK_TEST").ok().filter(|_| selected()) else {
            return Ok(());
        };
        let number = match name
            .strip_prefix("signal_")
            .and_then(|n| n.strip_prefix(at))
        {
            Some("_usr1") => libc::SIGUSR1,
            Some("_alrm") => libc::SIGALRM,
            _ => return Ok(()),
        };
        if !SENT.swap(true, SeqCst) {
            // SAFETY: signals only the stopped fixture.
            assert_eq!(unsafe { libc::kill(pid as i32, number) }, 0);
            eprintln!("routed: check point signal {number} {at}");
        }
        Ok(())
    }
}

// Darwin arm64 SDK kinfo_proc (libc has no Apple definition). The kernel
// sets p_sigignore for default SIGCHLD too. Explicit ignore and SA_NOCLDWAIT
// set P_NOCLDWAIT, which removes the status needed for a native answer.
pub(super) fn child_action(pid: i32) -> Result<bool> {
    #[cfg(all(test, feature = "test-park-order"))]
    if pid == i32::MAX || pid == i32::MAX - 2 {
        // The peer uses synthetic PIDs for default and caught actions.
        return Ok(pid == i32::MAX - 2);
    }
    #[cfg(feature = "test-park-order")]
    if fixture::selected() {
        eprintln!("routed: disposition pid={pid}");
        if test("unavailable") || test("sel_unavailable") {
            return Err(unsupported("park: SIGCHLD action unavailable"));
        }
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
    let mut record = [0u32; 162];
    let mut len = std::mem::size_of_val(&record);
    // SAFETY: four MIB components, writable record with its exact byte length.
    let rc = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            record.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len != std::mem::size_of_val(&record) || record[40 / 4] != pid as u32 {
        return Err(unsupported("park: SIGCHLD action unavailable"));
    }
    if record[32 / 4] & 0x40000000 != 0 {
        return Err(unsupported("park: SIGCHLD ignored or no-child-wait"));
    }
    let mask = 1 << (libc::SIGCHLD - 1);
    let caught = record[236 / 4] & mask != 0;
    if caught && record[232 / 4] & mask != 0 {
        return Err(unsupported("park: ambiguous SIGCHLD action"));
    }
    Ok(caught)
}

/// A page read's lines in the log of the fixture's calls: accepted from
/// descriptor `fd`, or answered. Both name the waits held at that moment.
#[cfg(feature = "test-park-order")]
pub(super) fn page_read(backend: &MacosTraceBackend, index: usize, fd: Option<u64>) {
    if !fixture::selected() {
        return;
    }
    let exec = backend.sessions[index].exec_generation;
    let held = backend.sessions[0].parked.len();
    match fd {
        Some(fd) => eprintln!("routed: op=2 task={index} exec={exec} held={held} fd={fd} page"),
        None => eprintln!("routed: page read answered task={index} exec={exec} held={held}"),
    }
}

/// Forced order for the routed-park fixture's `stat_order*` cases (#520). A
/// child's rewritten path stat or access check stops at its entry, the parent then stops at an
/// entry of its own, and only after that is the child's matching return
/// delivered. A read that waits in its slot page has no entry yet: its published
/// request is then the parent's step, and it is accepted only later. The fault
/// cases replace that return, or the poll that would deliver it, so each refusal
/// can be checked.
#[cfg(feature = "test-park-order")]
pub(super) mod stat_order {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

    static STEP: AtomicU8 = AtomicU8::new(0);
    const LOST: u8 = 4;
    /// The child's and the parent's threads, recorded at their check points,
    /// and how often each has been resumed since.
    static CHILD: std::sync::Mutex<Option<ThreadId>> = std::sync::Mutex::new(None);
    static PARENT: std::sync::Mutex<Option<ThreadId>> = std::sync::Mutex::new(None);
    static CHILD_RESUMES: AtomicU8 = AtomicU8::new(0);
    static PARENT_RESUMES: AtomicU8 = AtomicU8::new(0);

    fn case() -> Option<String> {
        let case = std::env::var("UMBRA_PARK_TEST").ok()?;
        (super::fixture::selected() && case.starts_with("stat_order")).then_some(case)
    }

    /// The parent's call the order waits for: a descriptor path query through
    /// the interposer (its trap number, operation 11) for `_free`, a direct
    /// close (6) for `_close`, a direct close_nocancel (399) for
    /// `_close_nocancel`, a direct getdirentries64 (344) for
    /// `_getdirentries`, a read through the interposer (operation 2) for
    /// `_read`, a working-directory query through the interposer
    /// (operation 6) for `_getcwd`, a close through the interposer
    /// (operation 4) for `_release`, a direct fstatfs64 (346) for `_fstatfs`,
    /// otherwise a direct fstatat64 (470).
    fn parent_call(case: &str, registers: &RegisterSet) -> Option<&'static str> {
        let number = get(registers, 16).ok()?;
        if case.ends_with("_free") {
            (number == 0x554d4252 && get(registers, 0).ok()? == 11).then_some("getpath")
        } else if case.ends_with("_getdirentries") {
            (number == 344).then_some("344")
        } else if case.ends_with("_getcwd") {
            (number == 0x554d4252 && get(registers, 0).ok()? == 6).then_some("getcwd")
        } else if case.ends_with("_read") {
            (number == 0x554d4252 && get(registers, 0).ok()? == 2).then_some("read")
        } else if case.ends_with("_fstatfs") {
            (number == 346).then_some("346")
        } else if case.ends_with("_close_nocancel") {
            (number == 399).then_some("399")
        } else if case.ends_with("_close") {
            (number == 6).then_some("6")
        } else if case.ends_with("_release") {
            (number == 0x554d4252 && get(registers, 0).ok()? == 4).then_some("close")
        } else {
            (number == 470).then_some("470")
        }
    }

    /// The child's call the order starts from: faccessat (466) for a case
    /// with `_access` in its name, otherwise fstatat64 (470).
    fn child_call(case: &str) -> u64 {
        if case.contains("_access") {
            466
        } else {
            470
        }
    }

    /// Whether the parent's page read waits for this order. `_read` counts its
    /// published request as the parent's step; `_stopped_read` closes the page
    /// first, so that the read stops at its call site.
    pub(in crate::native) fn holds_read(backend: &MacosTraceBackend) -> bool {
        let Some(case) = case().filter(|c| c.ends_with("_read")) else {
            return false;
        };
        let root = &backend.sessions[0];
        let live = root.live.as_ref();
        let Some(channel) = live.and_then(|l| l.channel.as_ref()) else {
            return false;
        };
        if case.ends_with("_stopped_read") {
            channel.close();
            return false;
        }
        let returned = backend
            .events
            .iter()
            .any(|e| matches!(e, TraceEvent::SyscallExit { task, .. } if *task != root.id));
        if STEP.load(SeqCst) == 1 && returned && channel.waiting() > 0 {
            STEP.store(2, SeqCst);
            eprintln!("routed: check point parent entry call=read waits in its slot");
        }
        STEP.load(SeqCst) < 3
    }
    /// The parent's page read became an ordinary entry.
    pub(in crate::native) fn accepted(thread: ThreadId) {
        if case().is_some() {
            *PARENT.lock().unwrap() = Some(thread);
        }
    }

    /// Whether `event` must wait for the next step of the order.
    pub(in crate::native) fn defer(
        event: &TraceEvent,
        root: Option<TaskId>,
        sessions: usize,
    ) -> bool {
        let Some(case) = case() else { return false };
        if sessions != 2 {
            return false;
        }
        match (event, STEP.load(SeqCst)) {
            (
                TraceEvent::SyscallEntry {
                    task, registers, ..
                },
                0,
            ) if Some(*task) == root => parent_call(&case, registers).is_some(),
            (TraceEvent::SyscallExit { task, .. }, 1) => Some(*task) != root,
            _ => false,
        }
    }

    /// Advance the order for the event about to be delivered. `Some` replaces
    /// the delivery with the poll answer a fault case needs.
    pub(in crate::native) fn delivered(
        backend: &mut MacosTraceBackend,
        index: usize,
        root: Option<TaskId>,
    ) -> Result<Option<umbra_platform::EventPoll>> {
        let Some(case) = case() else { return Ok(None) };
        if backend.sessions.len() != 2 {
            return Ok(None);
        }
        match (&backend.events[index], STEP.load(SeqCst)) {
            (
                TraceEvent::SyscallEntry {
                    task,
                    thread,
                    registers,
                },
                0,
            ) if Some(*task) != root && get(registers, 16)? == child_call(&case) => {
                STEP.store(1, SeqCst);
                *CHILD.lock().unwrap() = Some(*thread);
                eprintln!("routed: check point child stat entry");
            }
            (
                TraceEvent::SyscallEntry {
                    task,
                    thread,
                    registers,
                },
                1,
            ) if Some(*task) == root && parent_call(&case, registers).is_some() => {
                STEP.store(2, SeqCst);
                *PARENT.lock().unwrap() = Some(*thread);
                let call = parent_call(&case, registers).unwrap_or_default();
                eprintln!("routed: check point parent entry call={call}");
            }
            (TraceEvent::SyscallExit { task, thread, .. }, 2) if Some(*task) != root => {
                STEP.store(3, SeqCst);
                eprintln!("routed: check point child return");
                let (task, mut thread) = (*task, *thread);
                let event = &mut backend.events[index];
                match case.rsplit('_').next().unwrap_or_default() {
                    "wrong" => {
                        thread.0.native_id += 1;
                        if let TraceEvent::SyscallExit { thread: t, .. } = event {
                            *t = thread;
                        }
                    }
                    "task" => {
                        if let TraceEvent::SyscallExit { task: t, .. } = event {
                            *t = root.unwrap();
                        }
                    }
                    "third" => {
                        let registers = backend.sessions[1].regs(thread)?;
                        *event = TraceEvent::SyscallEntry {
                            task,
                            thread,
                            registers,
                        };
                    }
                    "signal" => {
                        let token = umbra_core::SignalToken {
                            task,
                            thread,
                            exec_generation: 0,
                            sequence: 1,
                            signal: libc::SIGUSR1,
                        };
                        *event = TraceEvent::Signal {
                            task,
                            thread,
                            signal: libc::SIGUSR1,
                            token,
                        };
                    }
                    "idle" => return Ok(Some(umbra_platform::EventPoll::Idle)),
                    "poll" => return Err(error("poll_event", "check point poll failure")),
                    "deadline" => {
                        return Err(error("poll_event", "check point stop deadline expired"));
                    }
                    "lost" => STEP.store(LOST, SeqCst),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// Record a resume the supervisor asks for. The child's first resume runs
    /// its rewritten stat; a second one releases it from its return stop. The
    /// parent's first resume releases it from its entry. Teardown does not
    /// come through here.
    pub(in crate::native) fn resumed(thread: ThreadId) {
        if case().is_none() {
            return;
        }
        if *CHILD.lock().unwrap() == Some(thread) && CHILD_RESUMES.fetch_add(1, SeqCst) == 1 {
            eprintln!("routed: check point child resumed from return");
        }
        if *PARENT.lock().unwrap() == Some(thread) && PARENT_RESUMES.fetch_add(1, SeqCst) == 0 {
            eprintln!("routed: check point parent resumed from entry");
        }
    }

    /// The `lost` case: every register read fails once the return is due.
    pub(in crate::native) fn lost() -> bool {
        case().is_some() && STEP.load(SeqCst) == LOST
    }
}

/// Forced order for the routed-park fixture's `root_third*` cases (#601): the
/// root's existence check, one child's close through the interposer, another
/// child's fstat64; a `root_third_reverse*` case delivers the fstat64 before
/// the close. All of them are held back from their first arrival,
/// whichever comes first and however many processes exist, and delivered by
/// step. Once the check has run in the kernel all three processes are stopped,
/// so nothing else can arrive. The first child's call is then the first event of
/// a poll with the full wait, and its followers are queued already.
#[cfg(feature = "test-park-order")]
pub(super) mod root_third {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

    /// 0: collect the three entries. 1: deliver the check. 2: wait for its
    /// kernel return. 3: wait for a full poll. 4, 5, 6: deliver the first
    /// child's call, the second one's, the return. 7: done.
    static STEP: AtomicU8 = AtomicU8::new(0);
    /// The root's, the closing child's and the reading child's threads, each
    /// with the number of resumes asked for since its entry was delivered.
    static THREADS: std::sync::Mutex<[Option<(ThreadId, u8)>; 3]> =
        std::sync::Mutex::new([None; 3]);

    fn case() -> Option<String> {
        let case = std::env::var("UMBRA_PARK_TEST").ok()?;
        (super::fixture::selected() && case.starts_with("root_third")).then_some(case)
    }

    /// The step that delivers `event`, if it is one of the four.
    fn step_of(event: &TraceEvent, root: Option<TaskId>) -> Option<u8> {
        match event {
            TraceEvent::SyscallEntry {
                task, registers, ..
            } => {
                let word = |slot| get(registers, slot).ok();
                let child = Some(*task) != root;
                let reverse = case().is_some_and(|c| c.starts_with("root_third_reverse"));
                match word(16)? {
                    466 if !child && word(3) == Some(0x30) => Some(1),
                    0x554d4252 if child && word(0) == Some(4) => Some(4 + u8::from(reverse)),
                    339 if child => Some(5 - u8::from(reverse)),
                    _ => None,
                }
            }
            TraceEvent::SyscallExit { thread, .. } if STEP.load(SeqCst) >= 2 => {
                (THREADS.lock().unwrap()[0].map(|t| t.0) == Some(*thread)).then_some(6)
            }
            _ => None,
        }
    }

    /// The start of a poll. The first child's call waits for one whose wait is
    /// not cut short by the writer renewal.
    pub(in crate::native) fn poll(max_wait: Duration) {
        if case().is_some() && STEP.load(SeqCst) == 3 && max_wait == Duration::from_millis(100) {
            STEP.store(4, SeqCst);
        }
    }

    /// Look at the queue before an event is chosen.
    pub(in crate::native) fn look(backend: &MacosTraceBackend) {
        if case().is_none() {
            return;
        }
        let root = backend.sessions.first().map(|s| s.id);
        let queued = |step| {
            let of = |e: &&TraceEvent| step_of(e, root) == Some(step);
            backend.events.iter().filter(of).count()
        };
        match STEP.load(SeqCst) {
            0 if (queued(1), queued(4), queued(5)) == (1, 1, 1) => STEP.store(1, SeqCst),
            2 if queued(6) == 1 => {
                let thread = THREADS.lock().unwrap()[0].map(|t| t.0);
                // Set only by a call that ran in the kernel.
                assert_eq!(backend.sessions[0].returned_syscall, thread);
                eprintln!("routed: check point check ran in the kernel");
                STEP.store(3, SeqCst);
            }
            _ => {}
        }
    }

    pub(in crate::native) fn defer(event: &TraceEvent, root: Option<TaskId>) -> bool {
        let now = STEP.load(SeqCst);
        case().is_some() && now < 7 && step_of(event, root).is_some_and(|step| step != now)
    }

    pub(in crate::native) fn delivered(event: &mut TraceEvent, root: Option<TaskId>) {
        let Some(case) = case() else { return };
        let now = STEP.load(SeqCst);
        if now == 7 || step_of(event, root) != Some(now) {
            return;
        }
        let (index, name) = match event {
            TraceEvent::SyscallEntry { .. } if now == 1 => (0, "check entry"),
            TraceEvent::SyscallEntry { registers, .. } if get(registers, 16).ok() == Some(339) => {
                (2, "fstat entry")
            }
            TraceEvent::SyscallEntry { .. } => (1, "close entry"),
            _ => (0, "check return"),
        };
        eprintln!("routed: check point deliver {name}");
        STEP.store(now + 1, SeqCst);
        match event {
            TraceEvent::SyscallEntry { thread, .. } => {
                THREADS.lock().unwrap()[index] = Some((*thread, 0));
            }
            TraceEvent::SyscallExit { task, thread, .. } if case.ends_with("_signal") => {
                let (task, thread) = (*task, *thread);
                *event = TraceEvent::Signal {
                    task,
                    thread,
                    signal: libc::SIGUSR1,
                    token: umbra_core::SignalToken {
                        task,
                        thread,
                        exec_generation: 0,
                        sequence: 1,
                        signal: libc::SIGUSR1,
                    },
                };
            }
            _ => {}
        }
    }

    /// Each call's first resume runs or answers it; the second releases it
    /// from its return.
    pub(in crate::native) fn resumed(thread: ThreadId) {
        if case().is_none() {
            return;
        }
        let names = ["check", "close", "fstat"];
        for (slot, name) in THREADS.lock().unwrap().iter_mut().zip(names) {
            if let Some((owner, count)) = slot {
                if *owner == thread && *count < 2 {
                    *count += 1;
                    let what = ["runs", "is released"][usize::from(*count) - 1];
                    eprintln!("routed: check point {name} {what}");
                }
            }
        }
    }
}
