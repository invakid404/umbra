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
        fixture::saved(self, get(regs, 1)?, *child)?;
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
        if cmd.len() > 1024 {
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
