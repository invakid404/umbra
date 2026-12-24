//! The bounded event loop on the debug-control thread.
//!
//! Ordering per ordinary stopped syscall entry is: decode through the negotiated ABI,
//! resolve through the namespace, prepare (which journals intent and performs any
//! copy-up or creation), ask the platform to prepare a physical rewrite, apply it,
//! and only then resume to the matching exit. At the exit the observed outcome is
//! recorded, the transaction is committed or aborted, and the thread is resumed.
//! A LocalHost action instead retains only a transient operand plan, preserves
//! the kernel result at exit, and never enters namespace preparation.
//!
//! Preparation and transaction failures poison the run: nothing is resumed afterwards, the
//! tree is terminated by the caller, and the original error is preserved. A
//! mutation is never allowed to proceed because a step could not be completed.

use std::time::{Duration, Instant};

use umbra_core::{
    AbortReason, EmulatedResult, ErrorKind, ExitStatus, FsOp, LaunchSpec, OperationId,
    OperationOutcome, ProcessContext, ProcessHandle, ResolvedAction, Result, ResumeCommand,
    ResumeMode, TaskId, TerminationPolicy, ThreadId, TraceEvent, UmbraError,
};
use umbra_platform::{ReadCopy, TraceControl, TraceMemory};
use uuid::Uuid;

use crate::{
    ChildCaptureState, ProcessLifecycle, ProcessState, RoutedEffect, RunBudget, RunLifecycle,
    StopReason, Supervisor, ThreadState,
};

/// Adapter binding the ABI decoder to one stopped task for the length of a decode.
struct TaskMemory<'a> {
    control: &'a mut dyn TraceControl,
    task: TaskId,
    namespace: &'a mut dyn umbra_overlay::NamespaceSession,
    renew_at: &'a mut Option<Instant>,
    interval: Option<Duration>,
}

/// A second process's routed entry, of any call, held at the overlay binding
/// while another process's rewritten path stat (#520) or existence check
/// (#597) still waits for its kernel return, or its fstatfs on a routed
/// descriptor held before the filesystem query.
/// Its handling resumes from that binding (or that query), once, after the
/// first call's matching return has been handled. While it waits, one more
/// entry may be kept behind it; see [`ThirdEntry`].
pub(super) struct HeldStat {
    task: TaskId,
    thread: ThreadId,
    registers: umbra_core::RegisterSet,
    operation: FsOp,
    context: ProcessContext,
    /// `None` for a held fstatfs, which resumes in the filesystem query.
    routing: Option<umbra_core::RoutedRequest>,
    mutation: bool,
    stat_buffer: Option<umbra_core::RoutedInput<umbra_core::IoBuffer>>,
    /// The bound of the poll that delivered the held entry, never extended.
    /// It limits only how long the hold waits to accept the matching return;
    /// handling that return and the held call afterwards is not timed by it.
    end: Instant,
}

/// One more entry that arrived while a call was held behind the root process's
/// existence check (#601), in one of the two measured orders: a second
/// process's close through the interposer is held and a third process's
/// fstat64 arrives, or the fstat64 is held and the close arrives. No other
/// caller or call is kept.
/// It is kept as it arrived, not decoded. The held call's own operation is
/// pending once that call resumes, so this entry is handled, through the
/// ordinary entry path, only after the held call's return.
pub(super) struct ThirdEntry {
    task: TaskId,
    thread: ThreadId,
    registers: umbra_core::RegisterSet,
    /// The held call's process and thread.
    after: (TaskId, ThreadId),
}

/// A call's number for refusal messages; a call through the interposer's trap
/// is named by its interposer operation.
fn call_name(registers: &umbra_core::RegisterSet) -> String {
    match (darwin_word(registers, 16), darwin_word(registers, 0)) {
        (Some(0x554d_4252), Some(operation)) => format!("interposer operation {operation}"),
        (Some(number), _) => number.to_string(),
        _ => "unknown".to_owned(),
    }
}

/// The two calls of the measured third-entry orders (#601): a close through the
/// interposer (its operation 4) and fstat64.
fn measured_call(registers: &umbra_core::RegisterSet) -> Option<&'static str> {
    match (darwin_word(registers, 16), darwin_word(registers, 0)) {
        (Some(umbra_platform::INTERPOSE_TRAP), Some(4)) => Some("close"),
        (Some(339), _) => Some("fstat64"),
        _ => None,
    }
}

/// A pending call for refusal messages: its number and, for a stat or an
/// access check, its directory argument and flags (#520).
fn call_detail(operation: &FsOp, registers: &umbra_core::RegisterSet) -> String {
    let name = call_name(registers);
    match operation {
        FsOp::Stat { dir, .. } | FsOp::Access { dir, .. } => {
            let dir = match dir {
                umbra_core::DirRef::Cwd => "current".to_owned(),
                umbra_core::DirRef::Fd(fd) => format!("descriptor {}", fd.0),
            };
            let flags = darwin_word(registers, 3).unwrap_or_default();
            format!("{name} (directory {dir}, flags {flags:#x})")
        }
        _ => name,
    }
}

/// A run that ends while a call is held. The wording is the same when the
/// pending call is an existence check rather than a stat (#597).
fn held_refusal(reason: &str) -> UmbraError {
    error(
        ErrorKind::InvalidState,
        "pending stat",
        format!("{reason} while a held call waits for another process's stat return"),
    )
}

fn renew_due(
    namespace: &mut dyn umbra_overlay::NamespaceSession,
    renew_at: &mut Option<Instant>,
    interval: Option<Duration>,
) -> Result<()> {
    let (Some(deadline), Some(interval)) = (*renew_at, interval) else {
        return Ok(());
    };
    let now = Instant::now();
    if now >= deadline {
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark("renew");
        namespace.renew_writer()?;
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark("renewed");
        #[cfg(feature = "probe-idle-renewal")]
        eprintln!("umbra-probe: writer-renewed");
        // Account for renewal's own provider latency, rather than adding it to
        // the next interval after the call returns.
        *renew_at = Some(now + interval);
    }
    Ok(())
}

impl TraceMemory for TaskMemory<'_> {
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
        renew_due(self.namespace, self.renew_at, self.interval)?;
        self.control.read_memory(self.task, address, out)
    }
}

fn error(kind: ErrorKind, operation: &str, context: impl Into<String>) -> UmbraError {
    UmbraError::new(kind, operation, context)
}

fn admission_collision(reason: &str, launch: Option<&umbra_core::BytePath>) -> UmbraError {
    let context = match launch {
        Some(path) => format!("{reason}: cannot launch {}", path.as_bytes().escape_ascii()),
        None => reason.to_owned(),
    };
    error(ErrorKind::InvalidState, "supervisor.admission", context)
}

/// An open-file-description bookkeeping fault is umbra's own inconsistency,
/// never something the tracee asked for.
fn ofd_error(context: &str) -> UmbraError {
    error(ErrorKind::InvalidState, "supervisor.ofd", context)
}

fn darwin_word(registers: &umbra_core::RegisterSet, slot: usize) -> Option<u64> {
    if registers.architecture() != &umbra_core::Architecture::Aarch64
        || registers.as_bytes().len() != 272
    {
        return None;
    }
    Some(u64::from_le_bytes(
        registers
            .as_bytes()
            .get(slot * 8..slot * 8 + 8)?
            .try_into()
            .ok()?,
    ))
}

/// Whether a descriptor is one umbra issued, rather than one the kernel did.
///
/// The range half of the interposer's `umbra_owns` test. Both compare a
/// nonnegative number against the configured descriptor fence. Below that
/// fence, dispatch also checks the process descriptor table for explicit
/// dup2 aliases. The C wrappers use a fork-inherited set for those numbers.
/// The ABI source pin checks the C expression, while the redirect caller
/// exercises both halves with an actual write and a kernel restore.
///
/// `floor` is `None` on a rewrite-backed run, which has no virtual descriptors
/// at all: every descriptor is the kernel's, so nothing is owned and every
/// `fstat` passes through exactly as it did before the call was breakpointed.
///
/// Negative descriptors are excluded rather than wrapped. `fd` is a signed
/// `int` and `-1` is what a failed `open` returns; casting it to `u32` would
/// make it `0xffff_ffff`, which is above any plausible floor and would have
/// umbra answer for a descriptor that does not exist.
fn umbra_owns_descriptor(floor: Option<u32>, fd: umbra_core::TracedFd) -> bool {
    matches!(floor, Some(floor) if fd.0 >= 0 && (fd.0 as u32) >= floor)
}

impl Supervisor {
    /// Launch a fully prepared command under tracing and take ownership of its tree.
    ///
    /// Preparation — storage, writer authority, journal, namespace binding and the
    /// rendered profile inside `spec` — has already happened. The platform returns
    /// only once the target is stopped, so the first resume is ours.
    pub fn launch_prepared(
        &mut self,
        spec: LaunchSpec,
        budget: RunBudget,
    ) -> Result<ProcessHandle> {
        if self.state.lifecycle != RunLifecycle::Created {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.launch_prepared",
                "this supervisor has already started a run",
            ));
        }
        self.state.lifecycle = RunLifecycle::Starting;
        // **The production directory encoder, injected here and nowhere else.**
        //
        // `Engine::resolve_directory` refuses without one, so a routed run whose
        // tracee reads a directory depends on this call having happened. It is
        // on `launch_prepared` rather than beside each `standard_namespace`
        // because this is the single path every launched run takes -- one site
        // cannot drift from another the way `install()`'s symbol list drifted
        // from `intercept()`'s number list ([#116]), which is the defect this
        // whole slice is a second instance of.
        //
        // Gated on the run being *routed* and on the ABI the encoder's wire
        // format was measured against. A rewrite-backed run's directory
        // descriptors are kernel descriptors that never reach the namespace, so
        // injecting there would add an encoder nothing calls; a future ABI would
        // get Darwin's `getattrlistbulk` records, which is worse than getting
        // the refusal.
        //
        // [#116]: https://github.com/invakid404/umbra/issues/116
        if budget.descriptor_floor.is_some()
            && budget.abi == umbra_platform::dirents::DARWIN_ARM64_ABI
        {
            self.namespace.set_directory_encoder(Box::new(
                crate::directory::AbiDirectoryEncoder::new(self.directory.clone()),
            ))?;
        }
        self.namespace
            .set_local_descriptors(budget.local_descriptors);
        if budget.routed_chdir
            && (!spec.policy.interpose
                || spec.policy.persistence != umbra_core::PersistencePolicy::NfsClientFsync)
        {
            return Err(ofd_error("inconsistent routed starting directory policy"));
        }
        self.namespace.set_routed_chdir(budget.routed_chdir);
        let process = self.platform.control.launch(spec)?;
        self.renew_at = Some(Instant::now() + budget.renew_after);
        self.budget = Some(budget);
        self.state.processes.root = Some(process);
        self.track_process(process.0, None);
        self.live = 1;
        self.state.lifecycle = RunLifecycle::Running;
        Ok(process)
    }

    /// Drive the tree to completion.
    ///
    /// The loop ends when every supervised process has exited, never merely when
    /// the root does: a descendant outliving its parent still holds writable
    /// descriptors into the run.
    pub fn run(&mut self) -> Result<()> {
        if self.state.lifecycle != RunLifecycle::Running {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.run",
                "no launched tree to drive",
            ));
        }
        while self.live > 0 {
            self.step()?;
        }
        if !matches!(
            self.native_admission.slot,
            crate::native_admission::Slot::Idle
        ) || !self.native_admission.held.is_empty()
        {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.run",
                "native admission remains at run end",
            ));
        }
        self.state.lifecycle = RunLifecycle::Stopped;
        Ok(())
    }

    /// Service renewal, then process at most one event.
    pub fn step(&mut self) -> Result<()> {
        if self.poisoned {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.step",
                "run is poisoned; no further events may be serviced",
            ));
        }
        let result = self.poll_once();
        // Neither a held call nor the entry kept behind it is answered after a
        // failure: one while either waits ends the run exactly as a failed
        // event does.
        if result.is_err() {
            let held = self.held_stat.take().is_some();
            let third = self.third_entry.take().is_some();
            if (held || third) && !self.poisoned {
                self.fail_event();
            }
        }
        result
    }

    fn poll_once(&mut self) -> Result<()> {
        self.service_renewal()?;
        let mut max_wait = self
            .renew_at
            .map(|deadline| deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_millis(100))
            .min(Duration::from_millis(100));
        if let Some(held) = &self.held_stat {
            max_wait = max_wait.min(held.end.saturating_duration_since(Instant::now()));
            if max_wait.as_micros() == 0 {
                return Err(held_refusal("bound expired"));
            }
        }
        if max_wait.as_micros() == 0 {
            if !max_wait.is_zero() {
                std::thread::sleep(max_wait);
            }
            return self.service_renewal();
        }
        self.poll_end = Some(Instant::now() + max_wait);
        let event = self
            .platform
            .control
            .poll_event(max_wait)
            .inspect_err(|_| {
                // A lost or timed-out event channel means we can no longer prove what
                // the tree is doing. Nothing may be resumed after this point.
                self.poisoned = true;
                self.filesystem_queries.clear();
                self.native_admission.slot = crate::native_admission::Slot::Closing;
                self.native_admission.held.clear();
                self.state.lifecycle = RunLifecycle::RecoveryRequired;
            })?;
        match event {
            umbra_platform::EventPoll::Event(event) => self.handle_event(event),
            umbra_platform::EventPoll::Idle
                if self.held_stat.is_some() || self.third_entry.is_some() =>
            {
                self.service_renewal()?;
                Err(held_refusal("idle"))
            }
            umbra_platform::EventPoll::Idle => self.service_renewal(),
        }
    }

    /// Dispatch one event and issue at most one resume for it, except that the
    /// matching return of a held call's owner also resumes the held call, and
    /// the held call's own return also handles the entry kept behind it (#601).
    pub fn handle_event(&mut self, event: TraceEvent) -> Result<()> {
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark("event");
        let result = self.service_renewal().and_then(|()| self.ordered(event));
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark("event-end");
        if result.is_err() {
            self.fail_event();
        }
        result
    }

    fn fail_event(&mut self) {
        self.third_entry = None;
        self.filesystem_queries.clear();
        self.native_admission.slot = crate::native_admission::Slot::Closing;
        self.native_admission.held.clear();
        self.poisoned = true;
        self.state.lifecycle = RunLifecycle::RecoveryRequired;
    }

    /// When the overlay refuses a routed entry because another operation is
    /// still pending, name both calls, whether they come from different
    /// processes and why the entry was not held (#520). `early` marks the
    /// overlay checks that run before the hold can be considered (getcwd,
    /// directory-listing duplication, shared-mapping registration); fstatfs
    /// on a routed descriptor is held like a binding entry, so it is not one.
    /// Only runs with routed storage and NFS persistence get the detail; the
    /// refusal itself is unchanged.
    fn name_pending_pair(
        &self,
        mut refusal: UmbraError,
        task: TaskId,
        registers: &umbra_core::RegisterSet,
        early: bool,
    ) -> UmbraError {
        if !self.budget.as_ref().is_some_and(|b| b.routed_chdir) {
            return refusal;
        }
        let Some((owner, owner_thread, id, call)) = &self.pending_call else {
            return refusal;
        };
        if refusal.kind == ErrorKind::InvalidState && self.operations.get(owner_thread) == Some(id)
        {
            let processes = if *owner == task {
                "same process"
            } else {
                "different processes"
            };
            let rule = if early {
                "before the hold"
            } else {
                self.hold_check(task).err().unwrap_or("held")
            };
            refusal.context = format!(
                "{}; pending call {call}, new entry call {}, {processes}; outside the held case: {rule}",
                refusal.context,
                call_name(registers)
            );
        }
        refusal
    }

    /// The pending calls a hold may wait behind, neither one a mutation, in a
    /// run with routed storage and NFS persistence:
    /// - fstatat64(AT_FDCWD, path, buf, flags) with flags 0 or
    ///   AT_SYMLINK_NOFOLLOW (0x20) (#520);
    /// - the existence check faccessat(AT_FDCWD, path, F_OK, flags) with
    ///   flags AT_EACCESS | AT_SYMLINK_NOFOLLOW (0x30) (#597).
    ///
    /// Each shape was measured in routed Codex runs; any other mask, flags or
    /// directory argument stays outside. Its caller also requires a kernel
    /// rewrite and no descriptor effect. Local development with interposition
    /// also has a descriptor floor, so the floor alone is not enough. A wider pending
    /// case (any stat, any directory argument and flags) ended a routed Codex
    /// run earlier, at a refusal that was not reproduced, so it was
    /// withdrawn; a stat relative to a directory descriptor stays outside.
    fn measured_stat(
        &self,
        mutation: bool,
        operation: &FsOp,
        registers: &umbra_core::RegisterSet,
    ) -> bool {
        self.budget.as_ref().is_some_and(|b| b.routed_chdir)
            && !mutation
            && match operation {
                FsOp::Stat {
                    dir: umbra_core::DirRef::Cwd,
                    ..
                } => {
                    darwin_word(registers, 16) == Some(470)
                        && matches!(darwin_word(registers, 3), Some(0 | 0x20))
                }
                FsOp::Access {
                    dir: umbra_core::DirRef::Cwd,
                    mode,
                    ..
                } => {
                    !(mode.read || mode.write || mode.execute)
                        && darwin_word(registers, 16) == Some(466)
                        && darwin_word(registers, 3) == Some(0x30)
                }
                _ => false,
            }
    }

    /// The bound to hold an entry from `task` to (#520), if it is held:
    /// another process's measured stat or existence check still waits for its
    /// kernel return, with no routed descriptor effect in flight. The entry's
    /// call does not matter; it would otherwise meet the overlay's pending-operation
    /// refusal at the binding.
    fn hold_end(&self, task: TaskId) -> Option<Instant> {
        self.hold_check(task).ok()
    }

    /// [`Self::hold_end`], or the rule that keeps the entry from being held.
    fn hold_check(&self, task: TaskId) -> std::result::Result<Instant, &'static str> {
        const OTHER: &str = "the pending call is not the measured stat";
        let Some((owner, owner_thread, id, access)) = self.stat_owner else {
            return Err(OTHER);
        };
        if self.operations.get(&owner_thread) != Some(&id) {
            return Err(OTHER);
        }
        // Behind an access check, an entry that is not held keeps the
        // refusal it met before any access check could own a hold (#597).
        let rule = |rule| if access { OTHER } else { rule };
        if owner == task {
            return Err(rule("same process"));
        }
        if !self.routed.is_empty() {
            return Err(rule("a descriptor effect is in flight"));
        }
        self.poll_end.ok_or(rule("no poll bound"))
    }

    /// The refusal of an entry that arrives while another one waits (#601). It
    /// names the pending call and whether the root process made it, the waiting
    /// entry's call and the new one's, and whether the new one's process is one
    /// of theirs.
    fn third_refusal(
        &self,
        pending: TaskId,
        held: (TaskId, &umbra_core::RegisterSet),
        new: (TaskId, &umbra_core::RegisterSet),
    ) -> UmbraError {
        let call = match &self.pending_call {
            Some((task, _, _, call)) if *task == pending => call.as_str(),
            _ => "unknown",
        };
        let owner = if self.state.processes.root == Some(ProcessHandle(pending)) {
            "the root process"
        } else {
            "a child process"
        };
        let process = match new.0 {
            task if task == pending => "the pending call's process",
            task if task == held.0 => "the held call's process",
            _ => "another process",
        };
        let mut refusal = held_refusal("third entry");
        refusal.context.push_str(&format!(
            "; pending call {call} from {owner}, held call {}, new call {} from {process}",
            call_name(held.1),
            call_name(new.1),
        ));
        refusal
    }

    /// Dispatch `event`. While a call is held, accept only the matching
    /// return of the stat or existence check it waits for, then resume the
    /// held call's handling once. One further entry is kept, only in the
    /// two measured orders of [`ThirdEntry`] (#601), and handled once the held
    /// call's own return has been. Anything else ends the run.
    fn ordered(&mut self, event: TraceEvent) -> Result<()> {
        let Some(held) = self.held_stat.take() else {
            let third = self.third_entry.take();
            if let Some(third) = &third {
                match &event {
                    TraceEvent::SyscallExit { task, thread, .. }
                        if (*task, *thread) == third.after => {}
                    TraceEvent::SyscallExit { .. } => return Err(held_refusal("wrong return")),
                    TraceEvent::SyscallEntry {
                        task, registers, ..
                    } => {
                        return Err(self.third_refusal(
                            third.after.0,
                            (third.task, &third.registers),
                            (*task, registers),
                        ))
                    }
                    TraceEvent::Signal { .. } => return Err(held_refusal("signal")),
                    _ => return Err(held_refusal("other event")),
                }
            }
            if let (Some(owner), TraceEvent::SyscallExit { task, thread, .. }) =
                (self.stat_owner, &event)
            {
                if (owner.0, owner.1) == (*task, *thread) {
                    self.stat_owner = None;
                }
            }
            self.dispatch(event)?;
            let Some(third) = third else { return Ok(()) };
            self.service_renewal()?;
            if self.platform.control.registers(third.thread)? != third.registers {
                return Err(held_refusal("changed stop"));
            }
            return self.dispatch(TraceEvent::SyscallEntry {
                task: third.task,
                thread: third.thread,
                registers: third.registers,
            });
        };
        let (task, thread, id, access) = self
            .stat_owner
            .take()
            .ok_or_else(|| held_refusal("missing owner"))?;
        match &event {
            TraceEvent::SyscallExit {
                task: t, thread: u, ..
            } if (*t, *u) == (task, thread) && self.operations.get(&thread) == Some(&id) => {}
            TraceEvent::SyscallExit { .. } => return Err(held_refusal("wrong return")),
            TraceEvent::SyscallEntry {
                task: t,
                thread: u,
                registers,
            } if access
                && self.state.processes.root == Some(ProcessHandle(task))
                && self.third_entry.is_none()
                && *t != task
                && *t != held.task
                && matches!(
                    (measured_call(&held.registers), measured_call(registers)),
                    (Some("close"), Some("fstat64")) | (Some("fstat64"), Some("close"))
                ) =>
            {
                self.third_entry = Some(ThirdEntry {
                    task: *t,
                    thread: *u,
                    registers: registers.clone(),
                    after: (held.task, held.thread),
                });
                self.stat_owner = Some((task, thread, id, access));
                self.held_stat = Some(held);
                return Ok(());
            }
            TraceEvent::SyscallEntry {
                task: t, registers, ..
            } => {
                return Err(self.third_refusal(task, (held.task, &held.registers), (*t, registers)))
            }
            TraceEvent::Signal { .. } => return Err(held_refusal("signal")),
            _ => return Err(held_refusal("other event")),
        }
        if Instant::now() >= held.end {
            return Err(held_refusal("bound expired"));
        }
        let still_stopped = self
            .process(held.task)?
            .threads
            .get(&held.thread)
            .and_then(|record| record.stop_reason)
            == Some(StopReason::SyscallEntry);
        if !still_stopped || self.platform.control.registers(held.thread)? != held.registers {
            return Err(held_refusal("changed stop"));
        }
        self.dispatch(event)?;
        self.service_renewal()?;
        let Some(routing) = held.routing else {
            let mut registers = held.registers;
            return self.filesystem_query(
                held.task,
                held.thread,
                &mut registers,
                &held.context,
                &held.operation,
            );
        };
        self.namespace.set_routed_request(routing)?;
        self.finish_entry(
            held.task,
            held.thread,
            held.registers,
            held.operation,
            held.context,
            held.mutation,
            true,
            held.stat_buffer,
        )
    }

    /// Refuse any event that would interleave with a routed operation in flight.
    ///
    /// A routed operation resolves at its entry -- reading the position of the
    /// open file description it names -- and applies its effect at its exit,
    /// after the outcome has been observed (`apply_routed_effect`, the one place
    /// a position moves). The entry-through-exit interval must be indivisible
    /// with respect to every other dispatched event: one dispatched inside it
    /// could advance, close, sweep or release the description the pending effect
    /// was resolved against, and a second entry on the same description would
    /// resolve at the position the first has not yet advanced.
    ///
    /// **The contract this relies on, and who must keep it.** The macOS backend
    /// delivers that order, by construction rather than by luck: its
    /// `next_event` polls only while its queue is empty and stops polling after
    /// the first stop that queued anything; a routed entry is the only event its
    /// stop queues; and `resume` of an emulated entry queues the matching exit
    /// synchronously, without polling another process. So the exit is always the
    /// next event. That is a property of that backend, not of the trait. A future
    /// backend must re-establish it, and until it does this refuses -- the run
    /// stops, fail-closed -- rather than tolerating an interleaving and sharing a
    /// stale position.
    ///
    /// **What it checks.** While an effect is pending, exactly one may be, and
    /// the only admitted event is a `SyscallExit` naming the *thread* that owns
    /// it. It matches thread identity only: it is a check that a correct
    /// backend's events arrive in the proved order, not a validator for a
    /// backend that misattributes them.
    fn admit_during_routed_effect(&self, event: &TraceEvent) -> Result<()> {
        let Some(owner) = self.routed.keys().next() else {
            return Ok(());
        };
        if self.routed.len() == 1
            && matches!(event, TraceEvent::SyscallExit { thread, .. } if thread == owner)
        {
            return Ok(());
        }
        Err(error(
            ErrorKind::InvalidState,
            "supervisor.routing",
            "an event arrived between a routed operation's entry and its exit",
        ))
    }

    fn dispatch(&mut self, event: TraceEvent) -> Result<()> {
        if matches!(
            self.native_admission.slot,
            crate::native_admission::Slot::Closing
        ) {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.admission",
                "native admission is closed",
            ));
        }
        self.admit_during_routed_effect(&event)?;
        match event {
            TraceEvent::ScriptLookup { task, thread, path } => {
                self.admit_entry(task, thread, crate::native_admission::Request::Script(path))
            }
            TraceEvent::SpawnPrepare { token, mut plan } => {
                self.check_image_aliases(token.parent)?;
                if !self.state.processes.processes.contains_key(&token.parent) {
                    return Err(ofd_error("spawn parent is not registered"));
                }
                // A secondary thread may first stop at the packed spawn trap.
                // Register it with the same platform trust as SyscallEntry.
                self.track_thread(token.parent, token.thread, StopReason::SyscallEntry)?;
                let process = &self.state.processes.processes[&token.parent];
                if !self
                    .budget
                    .as_ref()
                    .is_some_and(|b| b.local_descriptors || b.routed_chdir)
                {
                    for action in &mut plan.actions {
                        if matches!(action, umbra_core::SpawnAction::Chdir(_)) {
                            *action = umbra_core::SpawnAction::Unsupported(5);
                        }
                    }
                }
                let authorization = self.spawns.prepare(token, plan, &process.context)?;
                if let Some(message) = self.spawns.directories(
                    authorization,
                    &process.context,
                    !self.unverified_cwd.contains(&token.parent),
                    &mut *self.namespace,
                )? {
                    self.platform.control.prepare_spawn_directories(message)?;
                }
                self.resume_checked(ResumeCommand {
                    thread: token.thread,
                    mode: ResumeMode::SpawnAuthorize(authorization),
                    signal: None,
                })
            }
            TraceEvent::SpawnAbort { authorization } => {
                self.spawns.consume(authorization)?;
                self.resume_checked(ResumeCommand {
                    thread: authorization.token.thread,
                    mode: ResumeMode::SpawnAbortReady(authorization),
                    signal: None,
                })
            }
            TraceEvent::SpawnChild {
                authorization,
                child,
            } => {
                let parent = authorization.token.parent;
                self.check_stopped_image(parent, child.0)?;
                let plan = self.spawns.plan(authorization)?.clone();
                if self.state.processes.processes.contains_key(&child.0) {
                    return Err(ofd_error("spawn child already published"));
                }
                let mut context = self.process_mut(parent)?.context.clone();
                if context.exec_generation != authorization.token.exec_generation {
                    return Err(ofd_error("spawn parent image changed"));
                }
                crate::spawn::validate(&plan, &context)?;
                let mut uncertain = self.unverified_cwd.contains(&parent);
                let start = self.spawns.directory(authorization)?;
                let routed = self.budget.as_ref().is_some_and(|b| b.routed_chdir);
                if let Some(binding) = start {
                    if !routed {
                        let current =
                            self.namespace
                                .starting_directory(&context, &binding.logical, None)?;
                        if !matches!(current, umbra_overlay::StartLookup::Found(ref d) if d == binding)
                        {
                            return Err(ofd_error("spawn starting directory changed"));
                        }
                    }
                    context.cwd = binding.logical.clone();
                    uncertain = false;
                }
                context.task = child.0;
                context.parent = Some(parent);
                if plan.close_on_exec_default {
                    context.fds.clear();
                } else {
                    Self::sweep_close_on_exec(&mut context);
                }
                // Stage references in a private copy. A failure cannot publish
                // a partial child table or leak acquired OFD references.
                let mut ofds = self.ofds.clone();
                for fd in context.fds.keys() {
                    ofds.share((parent, *fd), (child.0, *fd))
                        .map_err(ofd_error)?;
                }
                if let Some(binding) = start.filter(|_| routed) {
                    self.namespace.install_routed_directory(child.0, binding)?;
                    self.publish_process(child.0, Some(parent));
                } else {
                    self.track_process(child.0, Some(parent));
                }
                self.namespace
                    .inherit_listings(parent, context.exec_generation, &context);
                self.process_mut(child.0)?.context = context;
                if let Some(records) = self.local_descriptors.get(&parent).cloned() {
                    self.local_descriptors.insert(child.0, records);
                }
                if uncertain {
                    self.unverified_cwd.insert(child.0);
                }
                self.ofds = ofds;
                self.live += 1;
                self.process_mut(parent)?.children.insert(child.0);
                self.spawns.consume(authorization)?;
                #[cfg(all(feature = "mutation-probe-spawn-lifecycle", unix))]
                crate::spawn::before_ready(child.0)?;
                self.resume_checked(ResumeCommand {
                    thread: authorization.token.thread,
                    mode: ResumeMode::SpawnChildReady(authorization),
                    signal: None,
                })
            }
            TraceEvent::ThreadStarted { task, thread } => {
                self.track_thread(task, thread, StopReason::Launch)?;
                self.resume_thread(thread)
            }
            TraceEvent::ThreadExited { task, thread } => {
                self.retire_native_entries(task, Some(thread))?;
                self.filesystem_queries.cancel_task(task);
                if let Some(process) = self.state.processes.processes.get_mut(&task) {
                    process.threads.remove(&thread);
                }
                self.operations.remove(&thread);
                Ok(())
            }
            TraceEvent::Child {
                parent,
                child,
                kind,
            } => {
                // No backend constructs `Clone` today. A Linux `clone` with
                // `CLONE_FILES` shares the descriptor *table*, not just its open
                // file descriptions, so treating it as a fork would be wrong in a
                // way nothing would notice. Refuse it until a backend emits it
                // and it gets its own arm.
                if kind == umbra_core::ChildKind::Clone {
                    return Err(error(
                        ErrorKind::UnsupportedCapability,
                        "supervisor.child",
                        "a clone child's descriptor sharing is not modelled",
                    ));
                }
                // The child is stopped before its first instruction; count it
                // exactly once even if ThreadStarted arrives for it separately.
                if !self.state.processes.processes.contains_key(&child.0) {
                    // Plain posix_spawn has no preparation event. Its new image
                    // loses the interposer's low aliases just as exec does.
                    if kind == umbra_core::ChildKind::Spawn {
                        self.check_stopped_image(parent, child.0)?;
                    }
                    self.track_process(child.0, Some(parent));
                    self.inherit_descriptors(parent, child.0, kind)?;
                    if let Some(records) = self.local_descriptors.get(&parent).cloned() {
                        self.local_descriptors.insert(child.0, records);
                    }
                    if self.unverified_cwd.contains(&parent) {
                        self.unverified_cwd.insert(child.0);
                    }
                    self.live += 1;
                }
                if let Some(process) = self.state.processes.processes.get_mut(&parent) {
                    process.children.insert(child.0);
                }
                Ok(())
            }
            TraceEvent::Exec {
                task,
                thread,
                exec_generation,
            } => {
                self.retire_native_entries(task, None)?;
                self.filesystem_queries.cancel_task(task);
                self.check_stopped_image(task, task)?;
                let process = self.process_mut(task)?;
                let previous = process.context.exec_generation;
                process.context.exec_generation = exec_generation;
                // Close-on-exec descriptors are gone and mappings are replaced;
                // the backend re-arms interception before exposing this stop.
                let swept = Self::sweep_close_on_exec(&mut process.context);
                process.mappings.clear();
                process.breakpoints.clear();
                // A swept descriptor's reference to its open file description
                // goes with it; a description the parent still holds survives.
                for fd in swept {
                    self.ofds.release((task, fd)).map_err(ofd_error)?;
                }
                self.namespace.inherit_listings(
                    task,
                    previous,
                    &self.state.processes.processes[&task].context,
                );
                self.track_thread(task, thread, StopReason::Exec)?;
                self.resume_thread(thread)
            }
            TraceEvent::Exit { task, status } => {
                self.local_descriptors.remove(&task);
                self.unverified_cwd.remove(&task);
                self.retire_native_entries(task, None)?;
                self.filesystem_queries.cancel_task(task);
                let process = self
                    .state
                    .processes
                    .processes
                    .get_mut(&task)
                    .ok_or_else(|| {
                        error(
                            ErrorKind::InvalidState,
                            "supervisor.exit",
                            "exit for an uncaptured task",
                        )
                    })?;
                if matches!(process.lifecycle, ProcessLifecycle::Exited(_)) {
                    return Ok(());
                }
                process.lifecycle = ProcessLifecycle::Exited(status);
                for thread in process.threads.keys() {
                    self.operations.remove(thread);
                }
                process.threads.clear();
                // An exit closes every descriptor the process held, so its table
                // is emptied and each one's open file description is released. A
                // description another process still refers to survives. Nothing
                // can be in flight here: `admit_during_routed_effect` refuses an
                // exit that arrives while a routed effect is pending.
                process.context.fds.clear();
                self.ofds.release_task(task);
                self.namespace.release_routed_directory(task);
                if Some(ProcessHandle(task)) == self.state.processes.root {
                    self.root_status = Some(status);
                }
                self.exited += 1;
                debug_assert!(self.live > 0, "known process exit must have been counted");
                self.live = self.live.saturating_sub(1);
                Ok(())
            }
            TraceEvent::Signal {
                task,
                thread,
                signal,
                token,
            } => {
                if self.device_open.remove(&thread).is_some() {
                    return Err(error(
                        ErrorKind::UnsupportedCapability,
                        "device",
                        "signal during device handoff",
                    ));
                }
                self.track_thread(task, thread, StopReason::Signal(signal))?;
                self.resume_checked(ResumeCommand {
                    thread,
                    mode: ResumeMode::Signal(token),
                    signal: Some(signal),
                })
            }
            TraceEvent::SyscallEntry {
                task,
                thread,
                registers,
            } => self.syscall_entry(task, thread, registers),
            TraceEvent::SyscallExit {
                task,
                thread,
                outcome,
            } => self.syscall_exit(task, thread, outcome),
        }
    }

    fn retire_native_entries(&mut self, task: TaskId, thread: Option<ThreadId>) -> Result<()> {
        self.device_open.retain(|owner, (owner_task, _, _)| {
            *owner_task != task || thread.is_some_and(|thread| thread != *owner)
        });
        self.local_cwd.retain(|owner, pending| {
            pending.task != task || thread.is_some_and(|thread| thread != *owner)
        });
        self.local_open.retain(|owner, pending| {
            pending.task != task || thread.is_some_and(|thread| thread != *owner)
        });
        self.local_host.retain(|owner, (owner_task, _)| {
            *owner_task != task || thread.is_some_and(|thread| thread != *owner)
        });
        let matches = |entry: &crate::native_admission::Entry| {
            entry.task == task && thread.is_none_or(|thread| thread == entry.thread)
        };
        if self.native_admission.slot.entry().is_some_and(matches) {
            self.native_admission.slot = crate::native_admission::Slot::Closing;
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.admission",
                "owner ended without an outcome",
            ));
        }
        self.native_admission.held.retain(|entry| !matches(entry));
        Ok(())
    }

    fn check_image_aliases(&self, task: TaskId) -> Result<()> {
        let Some(floor) = self.budget.as_ref().and_then(|b| b.descriptor_floor) else {
            return Ok(());
        };
        if self.process(task)?.context.fds.iter().any(|(fd, state)| {
            fd.0 < floor as i32 && (state.directory || !state.flags.close_on_exec)
        }) {
            return Err(Self::alias_refusal());
        }
        Ok(())
    }

    fn alias_refusal() -> UmbraError {
        error(
            ErrorKind::UnsupportedCapability,
            "dup2",
            "exec or spawn with a routed alias below the descriptor fence",
        )
    }

    // Check the previous table before sweeping it, but inspect the kernel
    // descriptors of the actual new image, including a spawn child.
    fn check_stopped_image(&mut self, previous: TaskId, image: TaskId) -> Result<()> {
        self.check_image_aliases(previous)?;
        let Some(floor) = self.budget.as_ref().and_then(|b| b.descriptor_floor) else {
            return Ok(());
        };
        let fds = &self.process(previous)?.context.fds;
        if !fds.keys().any(|fd| fd.0 < floor as i32) {
            return Ok(());
        }
        let list = self
            .platform
            .control
            .kernel_descriptors(image)
            .map_err(|_| Self::alias_refusal())?;
        let fds = &self.process(previous)?.context.fds;
        if list.iter().any(|number| {
            *number < floor as i32 && fds.contains_key(&umbra_core::TracedFd(*number))
        }) {
            return Err(Self::alias_refusal());
        }
        Ok(())
    }

    fn dispatch_script_lookup(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        path: umbra_core::BytePath,
    ) -> Result<()> {
        self.track_thread(task, thread, StopReason::SyscallEntry)?;
        let process = self
            .state
            .processes
            .processes
            .get(&task)
            .ok_or_else(|| ofd_error("script parent is not registered"))?;
        let base = self
            .namespace
            .base_script(&process.context, &path)
            .map_err(|mut e| {
                e.context = format!("script lookup {path:?}: {}", e.context);
                e
            })?;
        self.resume_checked(ResumeCommand {
            thread,
            mode: ResumeMode::ScriptBase(base),
            signal: None,
        })
    }

    fn syscall_entry(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        registers: umbra_core::RegisterSet,
    ) -> Result<()> {
        self.admit_entry(
            task,
            thread,
            crate::native_admission::Request::Syscall(registers),
        )
    }

    fn dispatch_entry(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        request: crate::native_admission::Request,
    ) -> Result<()> {
        use crate::native_admission::Request;
        match request {
            Request::Syscall(registers) => self.dispatch_syscall_entry(task, thread, registers),
            Request::Script(path) => self.dispatch_script_lookup(task, thread, path),
        }
    }

    fn admit_entry(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        request: crate::native_admission::Request,
    ) -> Result<()> {
        use crate::native_admission::{lock_at_open, Entry, Request, Slot};
        if self
            .budget
            .as_ref()
            .and_then(|b| b.descriptor_floor)
            .is_some()
        {
            return self.dispatch_entry(task, thread, request);
        }
        if matches!(self.native_admission.slot, Slot::Closing)
            || self
                .native_admission
                .slot
                .entry()
                .is_some_and(|e| e.thread == thread || e.lock_at_open)
            || self
                .native_admission
                .held
                .iter()
                .any(|e| e.thread == thread)
        {
            return Err(admission_collision(
                "native entry collision",
                request.launch_path(),
            ));
        }
        self.track_thread(task, thread, StopReason::SyscallEntry)?;
        let entry = Entry {
            task,
            thread,
            image: self.process(task)?.context.exec_generation,
            lock_at_open: matches!(&request, Request::Syscall(registers) if lock_at_open(registers)),
            request,
        };
        self.native_admission.held.push_back(entry);
        self.drive_native_admission()
    }

    fn drive_native_admission(&mut self) -> Result<()> {
        use crate::native_admission::Slot;
        while matches!(self.native_admission.slot, Slot::Idle) {
            let Some(entry) = self.native_admission.held.pop_front() else {
                break;
            };
            if entry.lock_at_open && !self.native_admission.held.is_empty() {
                self.native_admission.slot = Slot::Closing;
                let launch = self
                    .native_admission
                    .held
                    .iter()
                    .find_map(|e| e.request.launch_path());
                return Err(admission_collision("lock-at-open collision", launch));
            }
            if self.process(entry.task)?.context.exec_generation != entry.image {
                self.native_admission.slot = Slot::Closing;
                return Err(error(
                    ErrorKind::InvalidState,
                    "supervisor.admission",
                    "entry image changed",
                ));
            }
            self.native_admission.slot = Slot::Dispatching(entry.clone());
            if let Err(error) = self.dispatch_entry(entry.task, entry.thread, entry.request) {
                self.native_admission.slot = Slot::Closing;
                return Err(error);
            }
            // Lookups and non-file calls have no matching file return.
            if matches!(self.native_admission.slot, Slot::Dispatching(_)) {
                self.native_admission.slot = Slot::Idle;
            }
        }
        Ok(())
    }

    fn dispatch_syscall_entry(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        mut registers: umbra_core::RegisterSet,
    ) -> Result<()> {
        if self.operations.contains_key(&thread) {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.syscall_entry",
                "entry received while an operation is still awaiting its exit",
            ));
        }
        self.track_thread(task, thread, StopReason::SyscallEntry)?;
        let delegated = self.device_open.remove(&thread);
        if delegated.is_some() && !matches!(darwin_word(&registers, 16), Some(5 | 398)) {
            return Err(error(
                ErrorKind::InvalidState,
                "device",
                "expected matching open stub",
            ));
        }
        // A reserved instruction must never fall through to native resume.
        // Validate the full register before narrowing it to a descriptor.
        if darwin_word(&registers, 16) == Some(umbra_platform::INTERPOSE_TRAP)
            && matches!(
                darwin_word(&registers, 0),
                Some(
                    umbra_platform::INTERPOSE_SETFD
                        | umbra_platform::INTERPOSE_SEEK
                        | umbra_platform::INTERPOSE_PREAD
                        | umbra_platform::INTERPOSE_GETPATH
                        | umbra_platform::INTERPOSE_REFUSE_MAP
                        | umbra_platform::INTERPOSE_DUP
                        | umbra_platform::INTERPOSE_DUP2
                )
            )
        {
            let raw = darwin_word(&registers, 1).unwrap();
            let floor = self.budget.as_ref().and_then(|b| b.descriptor_floor);
            let context = &self.process(task)?.context;
            if !i32::try_from(raw).is_ok_and(|number| {
                let fd = umbra_core::TracedFd(number);
                umbra_owns_descriptor(floor, fd)
                    || (floor.is_some() && number >= 0 && context.fds.contains_key(&fd))
            }) {
                return Err(error(
                    ErrorKind::UnsupportedCapability,
                    "supervisor.routing",
                    "invalid reserved descriptor",
                ));
            }
            if darwin_word(&registers, 0) == Some(umbra_platform::INTERPOSE_SETFD) {
                let fd = umbra_core::TracedFd(raw as i32);
                let mark = darwin_word(&registers, 2).unwrap();
                if floor.is_none_or(|f| raw >= u64::from(f)) || mark > 1 {
                    return Err(error(
                        ErrorKind::UnsupportedCapability,
                        "fcntl",
                        "unsupported low alias flags",
                    ));
                }
                self.process_mut(task)?
                    .context
                    .fds
                    .get_mut(&fd)
                    .unwrap()
                    .flags
                    .close_on_exec = mark != 0;
                return self.descriptor_success(thread, &mut registers, 0);
            }
            if matches!(
                darwin_word(&registers, 0),
                Some(umbra_platform::INTERPOSE_DUP | umbra_platform::INTERPOSE_DUP2)
            ) {
                let source = umbra_core::TracedFd(raw as i32);
                let Some(mut view) = context.fds.get(&source).cloned() else {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
                };
                let target = if darwin_word(&registers, 0) == Some(umbra_platform::INTERPOSE_DUP2) {
                    let number = darwin_word(&registers, 2).unwrap();
                    if number >= u64::from(floor.unwrap()) * 2 {
                        return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
                    }
                    let target = umbra_core::TracedFd(number as i32);
                    if source == target {
                        return self.descriptor_success(thread, &mut registers, number);
                    }
                    target
                } else {
                    match self.allocate_descriptor(context)? {
                        Ok(fd) => fd,
                        Err(errno) => return self.deny_to_tracee(thread, &mut registers, errno),
                    }
                };
                let old = context.fds.get(&target).map(|state| state.directory);
                if view.directory || old == Some(true) {
                    self.namespace
                        .duplicate_listing(
                            &self.state.processes.processes[&task].context,
                            source,
                            target,
                        )
                        .map_err(|refusal| {
                            self.name_pending_pair(refusal, task, &registers, true)
                        })?;
                }
                if old.is_some() {
                    self.ofds.release((task, target)).map_err(ofd_error)?;
                }
                view.flags.close_on_exec = false;
                self.ofds
                    .share((task, source), (task, target))
                    .map_err(ofd_error)?;
                self.process_mut(task)?.context.fds.insert(target, view);
                self.namespace.descriptor_alias_changed();
                return self.descriptor_success(thread, &mut registers, target.0 as u64);
            }
            if darwin_word(&registers, 0) == Some(umbra_platform::INTERPOSE_REFUSE_MAP) {
                let fd = umbra_core::TracedFd(raw as i32);
                let Some(state) = self.process(task)?.context.fds.get(&fd).cloned() else {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
                };
                // Darwin MAP_SHARED and PROT_READ are both 1; PROT_WRITE is 2.
                let mode = darwin_word(&registers, 2).unwrap();
                let (flags, prot) = (mode >> 32, mode as u32);
                if flags & 1 != 0 && prot & 2 == 0 {
                    let offset = darwin_word(&registers, 3).unwrap();
                    let length = darwin_word(&registers, 4).unwrap();
                    let size = self
                        .namespace
                        .register_host_mapping(&state, (flags, prot) == (1, 1), offset, length)
                        .map_err(|refusal| {
                            self.name_pending_pair(refusal, task, &registers, true)
                        })?;
                    let path = state.logical_path.ok_or_else(|| {
                        error(ErrorKind::InvalidState, "mmap", "missing mapped path")
                    })?;
                    let addr = self.platform.control.map_host(
                        task,
                        umbra_platform::HostMapping {
                            path,
                            object: state.object,
                            offset,
                            length,
                            size,
                        },
                    )?;
                    return self.descriptor_success(thread, &mut registers, addr);
                }
                let reason = match (flags & 1, prot & 2) {
                    (1, 2) => "shared writable mapping of routed file",
                    (0, 2) => "writable mapping of routed file",
                    _ => "invalid routed mapping request",
                };
                return Err(error(ErrorKind::UnsupportedCapability, "mmap", reason));
            }
            if darwin_word(&registers, 0) == Some(umbra_platform::INTERPOSE_GETPATH) {
                let fd = umbra_core::TracedFd(raw as i32);
                let Some(state) = self.process(task)?.context.fds.get(&fd) else {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
                };
                // The binding already holds the run's absolute logical name.
                // Never derive this from the provider's physical location.
                let Some(path) = &state.logical_path else {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(2));
                };
                if path.as_bytes().len() >= 1024 {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(63));
                }
                let mut name = path.as_bytes().to_vec();
                name.push(0);
                let address = darwin_word(&registers, 2).unwrap();
                if address == 0 || address.checked_add(name.len() as u64).is_none() {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(14));
                }
                if let Err(e) = self.platform.control.copyout_memory(task, address, &name) {
                    if e.errno == Some(umbra_core::Errno(14)) {
                        return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(14));
                    }
                    return Err(e);
                }
                return self.descriptor_success(thread, &mut registers, 0);
            }
        }
        // The interposer's flock request changes only the open description,
        // never the namespace or journal. Do not send it to the path decoder.
        if darwin_word(&registers, 16) == Some(umbra_platform::INTERPOSE_TRAP)
            && darwin_word(&registers, 0) == Some(umbra_platform::INTERPOSE_FLOCK)
        {
            let fd = umbra_core::TracedFd(darwin_word(&registers, 1).unwrap() as i32);
            let floor = self.budget.as_ref().and_then(|b| b.descriptor_floor);
            let op = darwin_word(&registers, 2).unwrap();
            let refuse = |reason: &str| error(ErrorKind::UnsupportedCapability, "flock", reason);
            let Some(state) = self.process(task)?.context.fds.get(&fd) else {
                if !umbra_owns_descriptor(floor, fd) {
                    return Err(refuse("unowned descriptor"));
                }
                return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
            };
            if state.directory && matches!(op, 2 | 6) {
                return Err(refuse("exclusive directory lock"));
            }
            match op {
                0 | 4 | 16 | 32 => {
                    return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9))
                }
                1 | 2 | 5 | 6 | 8 | 12 => (),
                _ => return Err(refuse("unsupported lock flags")),
            }
            if !self.ofds.flock((task, fd), op).map_err(refuse)? {
                if matches!(op, 1 | 2) {
                    return Err(refuse("blocking lock would wait"));
                }
                return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(35));
            }
            return self.descriptor_success(thread, &mut registers, 0);
        }
        let operation = {
            let mut memory = TaskMemory {
                control: &mut *self.platform.control,
                task,
                namespace: &mut *self.namespace,
                renew_at: &mut self.renew_at,
                interval: self.budget.as_ref().map(|b| b.renew_after),
            };
            self.platform.abi.decode_entry(&registers, &mut memory)?
        };
        if let Some((owner, raw, physical)) = delegated {
            if owner != task
                || darwin_word(&registers, 1).map(|v| v as u32) != Some(raw)
                || !matches!((&physical.operation, &operation),
                    (FsOp::Open { path, mode, .. }, Some(FsOp::Open {path: actual, mode: supplied, ..}))
                    if path == actual && (raw & 0x200 == 0 || mode == supplied))
            {
                return Err(error(
                    ErrorKind::InvalidState,
                    "device",
                    "device handoff mismatch",
                ));
            }
            // The interposer resumed between resolution and this stub. Check
            // again here: no other event can change the table while we hand
            // the open to the platform, which keeps sibling threads stopped.
            if let FsOp::Open { path, .. } = &physical.operation {
                if let Some(name) = path.as_bytes().strip_prefix(b"/dev/fd/") {
                    let fd = std::str::from_utf8(name)
                        .ok()
                        .and_then(|n| n.parse::<i32>().ok())
                        .ok_or_else(|| {
                            error(
                                ErrorKind::InvalidState,
                                "device",
                                "invalid descriptor handoff",
                            )
                        })?;
                    if self
                        .process(task)?
                        .context
                        .fds
                        .contains_key(&umbra_core::TracedFd(fd))
                    {
                        return Err(error(
                            ErrorKind::UnsupportedCapability,
                            "device",
                            "cannot open a routed descriptor binding through /dev/fd",
                        ));
                    }
                }
            }
            return self.native_operand(task, thread, registers, physical);
        }
        // `None` is a positively classified non-filesystem call, never an unknown
        // syscall: the decoder errors on anything it cannot classify.
        let Some(operation) = operation else {
            return self.resume_thread(thread);
        };
        if let crate::native_admission::Slot::Dispatching(entry) = &self.native_admission.slot {
            self.native_admission.slot =
                crate::native_admission::Slot::AwaitingUnpreparedReturn(entry.clone());
        }
        let mutation = matches!(
            umbra_overlay::dispatch(&operation),
            umbra_overlay::Dispatch::Materialise | umbra_overlay::Dispatch::Whiteout
        );
        let mut context = self.process(task)?.context.clone();
        if let FsOp::Seek { fd, .. }
        | FsOp::Read {
            fd,
            offset: Some(_),
            ..
        } = &operation
        {
            if !context.fds.contains_key(fd) {
                return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(9));
            }
        }
        if matches!(operation, FsOp::FstatFs { .. }) {
            return self.filesystem_query(task, thread, &mut registers, &context, &operation);
        }
        // **The descriptor fence, applied to the one descriptor-relative call
        // the tracer carries rather than the interposer.**
        //
        // `read`, `write` and `close` reach umbra through the interposer, which
        // passes through numbers below the floor unless dup2 bound an alias.
        // At or above the floor the descriptor is umbra's (`umbra_interpose.c`, VIRTUAL DESCRIPTORS). `fstat` has no
        // interposed entry point -- libsystem calls its own -- so it is
        // breakpointed at the libc stub instead, and *every* `fstat` in the
        // process traps here, including libsystem's own on kernel descriptors.
        //
        // Measured: XPC bundle resolution and `_os_feature_table_once` `fstat`
        // fd 3 during startup, and `cat` `fstat`s fd 1. Resolving those through
        // the namespace would answer `EBADF` for descriptors the kernel owns and
        // is perfectly able to answer -- turning a working program into a broken
        // one, which is the opposite of what routing this call is for.
        //
        // So the same test is applied here, against the same constant: the run's
        // `descriptor_floor`, which is `DESCRIPTOR_FENCE` and is also the
        // tracee's `RLIMIT_NOFILE`. No second allocator and no second number
        // space -- this reads the one the fence already established. A
        // rewrite-backed run has no floor and therefore no virtual descriptors
        // at all, so every `fstat` on one passes through, which is exactly what
        // it did before this call was breakpointed.
        //
        // **This is the twin of `umbra_owns` in `umbra_interpose.c`**, and the
        // two must agree. The value cannot drift -- one `DESCRIPTOR_FENCE`, one
        // assignment tree-wide -- but the comparison is written twice, in two
        // languages, and nothing the compiler does links them. What links them
        // is `abi.rs`'s
        // `the_interposers_descriptor_test_is_the_one_the_supervisor_applies`,
        // which pins the C's text and names this site. Change one, change both.
        //
        // The predicate is `umbra_owns_descriptor`, named after its twin so the
        // correspondence is nominal rather than only semantic, and tested over
        // both branches -- which matters because only one of them is reachable
        // on a registry that can run without a live NFSv4 fixture.
        //
        // Local cwd publication runs below before this native-answer gate.
        // Observed local close prunes provenance without changing its answer.
        // The same ownership test covers the routed getdirentries64 refill.
        // `fstat` was the first call breakpointed at a libc stub rather than
        // interposed; `getattrlistbulk`, `fchdir` and the two `close` forms
        // joined it for the same reason -- `fts` issues all of them from inside
        // `libsystem_c`, where `DYLD_INTERPOSE` cannot reach. Every one of them
        // therefore traps for *every* descriptor in the process, umbra's and the
        // kernel's alike, and every one of them must pass the kernel's through
        // untouched.
        //
        // This is also what keeps `/bin/ls` working on the rewrite-backed
        // registries, where it already worked before this slice: those runs have
        // no `descriptor_floor`, so `umbra_owns_descriptor` is false for every
        // descriptor and these calls resume into the kernel exactly as they
        // did when they were not breakpointed at all.
        //
        // **That sentence was false when it was first written, and what made it
        // false is worth keeping rather than quietly deleting.** It was true of
        // three calls. `getattrlistbulk` also carries an *attribute request*,
        // and this slice first refused an unserved one inside `decode_entry` --
        // which runs before this test. So the refusal fired for every descriptor
        // in the process, on runs with no floor at all, and `ls -l`/`-t`/`-i`/
        // `-p`/`-S`/`-F`/`-s`/`-n` went from exit 0 on `--local-dev` to a
        // stopped run. The invariant now holds because the
        // attribute refusal moved *below* this test, to
        // `unserved_directory_request`. Anything later that can refuse a
        // breakpointed call before this point breaks it again, and the way to
        // tell is that these calls have no other ownership gate: this is it.
        let local_descriptors = self.budget.as_ref().is_some_and(|b| b.local_descriptors);
        #[cfg(target_os = "macos")]
        if local_descriptors {
            let candidate = match &operation {
                FsOp::Chdir { dir, path } => {
                    let logical = if self.unverified_cwd.contains(&task) && !path.is_absolute() {
                        None
                    } else {
                        match self.namespace.local_cwd_path(&context, *dir, path) {
                            Ok(path) => path,
                            Err(cause) => {
                                if cause.kind != ErrorKind::NotFound {
                                    eprintln!("umbra: cwd lookup unavailable: {cause}");
                                }
                                None
                            }
                        }
                    };
                    Some(crate::local_descriptors::PendingCwd {
                        task,
                        logical,
                        descriptor: None,
                    })
                }
                FsOp::Fchdir { fd } => {
                    let identity = match self.platform.control.inspect_descriptor(thread, *fd) {
                        Ok(umbra_core::DescriptorInspection::Directory(identity)) => Some(identity),
                        _ => None,
                    };
                    let logical = identity
                        .and_then(|identity| {
                            self.local_descriptors.get(&task).and_then(|records| {
                                crate::local_descriptors::select(records, identity)
                            })
                        })
                        .and_then(|record| {
                            // The native directory can outlive its logical name.
                            // Resolve "." through the descriptor so the overlay
                            // checks the object, including parent materialization.
                            context.fds.insert(*fd, record);
                            let dot = umbra_core::BytePath::new(b".".to_vec()).ok()?;
                            self.namespace
                                .local_cwd_path(&context, umbra_core::DirRef::Fd(*fd), &dot)
                                .ok()
                                .flatten()
                        });
                    Some(crate::local_descriptors::PendingCwd {
                        task,
                        logical,
                        descriptor: identity.map(|identity| (*fd, identity)),
                    })
                }
                _ => None,
            };
            if let Some(candidate) = candidate {
                if self.local_cwd.insert(thread, candidate).is_some() {
                    return Err(error(
                        ErrorKind::InvalidState,
                        "local cwd",
                        "pending cwd already exists",
                    ));
                }
                return self.resume_thread(thread);
            }
            if self.unverified_cwd.contains(&task) && crate::local_descriptors::uses_cwd(&operation)
            {
                return Err(error(
                    ErrorKind::StaleHandle,
                    "local cwd",
                    "unverified working directory",
                ));
            }
        }
        if let FsOp::GetDescriptorFlags { fd }
        | FsOp::Fstat { fd }
        | FsOp::ReadDir { fd, .. }
        | FsOp::Fchdir { fd }
        | FsOp::Close { fd } = &operation
        {
            let floor = self.budget.as_ref().and_then(|b| b.descriptor_floor);
            // Only the public wrapper can both clear its alias bit and close
            // the reserved pipe. Never complete just the logical close when
            // libc calls a traced close stub directly.
            if matches!(operation, FsOp::Close { .. })
                && floor.is_some()
                && !umbra_owns_descriptor(floor, *fd)
                && context.fds.contains_key(fd)
                && darwin_word(&registers, 16) != Some(umbra_platform::INTERPOSE_TRAP)
            {
                return Err(error(
                    ErrorKind::UnsupportedCapability,
                    "close",
                    "internal close of routed low alias",
                ));
            }
            if floor.is_none()
                || (!umbra_owns_descriptor(floor, *fd) && !context.fds.contains_key(fd))
            {
                if matches!(operation, FsOp::Close { .. }) {
                    if let Some(records) = self.local_descriptors.get_mut(&task) {
                        records.remove(fd);
                    }
                }
                return self.resume_thread(thread);
            }
        }
        // Mounted NFS and platforms without local cwd tracking retain native passthrough.
        // Local development on macOS stages publication after success.
        if matches!(&operation, FsOp::Chdir { .. })
            && self
                .budget
                .as_ref()
                .and_then(|b| b.descriptor_floor)
                .is_none()
        {
            return self.resume_thread(thread);
        }
        // **The `fstat` output buffer, bound once and here.** An `fstat` this
        // far in will be answered by umbra, so the `struct stat` has to be
        // written into the tracee -- and where it goes is the tracee's own
        // argument, which the tracee can get wrong.
        //
        // `fstat(vfd, NULL)` is an ordinary program bug and Darwin answers it
        // `EFAULT`. Binding it through `io_binding` carries that errno as a
        // *value* instead of an error, so the refusal is answered to the tracee
        // below rather than stopping the run -- the rule `routing_for`'s doc
        // comment states, reached from a second entry point. Measured before
        // that rule existed: `read(fd, NULL, 4)` ended the run.
        //
        // Bound *before* `set_routed_request` so a refusal can skip `resolve`
        // without stranding a routing binding the namespace consumes on
        // resolution, and bound once so the seam below needs no second call --
        // the ABI is a subprocess behind IPC and `fstat` is issued by every
        // locale open in every process.
        let stat_buffer = match &operation {
            FsOp::Fstat { .. } => Self::io_binding(&*self.platform.abi, &registers)?,
            _ => None,
        };
        if let Some(Err(errno)) = stat_buffer {
            return self.deny_to_tracee(thread, &mut registers, errno);
        }
        // **The directory output buffer, bound here for `fstat`'s reasons and
        // published rather than carried.** `FsOp::ReadDir` names a byte bound
        // and no address, so the address has to travel beside it; the encoder
        // the namespace calls during `resolve` reads it from the cell this sets.
        //
        // Cleared on every other operation, not merely overwritten on the next
        // directory read: a binding left behind is one a later `ReadDir` could
        // answer from after this call was refused, writing one directory's
        // entries into another call's buffer. That is the rule
        // `routing_for` states for `set_routed_request` and
        // `set_readlink_buffer`, reached from a third entry point.
        match &operation {
            FsOp::ReadDir { fd, .. } if !context.fds.contains_key(fd) => {
                // **A descriptor umbra never issued is `EBADF` before it is
                // anything else, and that is the kernel's own precedence.**
                //
                // The attribute check runs at the syscall entry and
                // `routed_binding`'s `EBADF` inside `resolve`, so without this
                // an unserved request on a stale descriptor answered `ENOTSUP` —
                // telling a program probing a dead descriptor "Operation not
                // supported" when the kernel, and umbra's own `fstat`,
                // `fchdir` and `close`, all say "Bad file descriptor". Skipping
                // the validation here lets `resolve` answer, which is where the
                // other three already answer it.
                //
                // Reading `context.fds` here is the descriptor allocator's own
                // idiom (`allocate_descriptor`), not a new channel.
                self.directory.clear()?
            }
            FsOp::ReadDir { .. } => match Self::io_binding(&*self.platform.abi, &registers)? {
                Some(Ok(buffer)) => {
                    // **The attribute request, refused here and not one function
                    // earlier, and that placement is the whole of finding F1.**
                    //
                    // `getattrlistbulk` declares the layout of its own reply in
                    // an `attrlist` block, so a set umbra cannot encode has to be
                    // refused -- but this slice first refused it inside
                    // `decode_entry`, which runs *before* the descriptor test
                    // above. Measured side by side against master: `ls -l`,
                    // `-t`, `-i`, `-p`, `-S`, `-F`, `-s` and `-n` exited 0 on
                    // `--local-dev` and stopped the run afterwards, on kernel
                    // descriptors, on runs with no `descriptor_floor` at all.
                    //
                    // Being *after* the fence is what makes the refusal correct
                    // rather than merely survivable, and an errno alone would not
                    // have done it: measured, the kernel **serves** the wider set
                    // (`common=0x82079e0b file=0x0000022d` returns records,
                    // errno 0). On a descriptor umbra does not own the only right
                    // answer is to get out of the way, which the fence now does.
                    // On one umbra *does* own, `ENOTSUP` is umbra's own answer
                    // and is bound to the tracee rather than ending the run.
                    let refill = darwin_word(&registers, 16) == Some(344);
                    if !refill {
                        if let Some(errno) = self.unserved_directory_request(task, &registers)? {
                            return self.deny_to_tracee(thread, &mut registers, errno);
                        }
                    }
                    self.directory.bind(buffer, refill)?
                }
                // The tracee's own null, overflowing or empty buffer. Answered
                // to it as an errno rather than raised, exactly as
                // `fstat(vfd, NULL)` is.
                Some(Err(errno)) => return self.deny_to_tracee(thread, &mut registers, errno),
                None => {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "supervisor.directory",
                        "the ABI reported no output buffer for a directory read",
                    ))
                }
            },
            _ => self.directory.clear()?,
        }
        // Routed descriptors use the virtual table. Only local development
        // validates native directory operands before entering the resolver.
        let routed = self
            .budget
            .as_ref()
            .and_then(|b| b.descriptor_floor)
            .is_some();
        if local_descriptors {
            for fd in crate::local_descriptors::operands(&operation) {
                match self.platform.control.inspect_descriptor(thread, fd)? {
                    umbra_core::DescriptorInspection::Closed
                    | umbra_core::DescriptorInspection::NonDirectory => {
                        return self.resume_thread(thread);
                    }
                    umbra_core::DescriptorInspection::Directory(identity) => {
                        let descriptor = self
                            .local_descriptors
                            .get(&task)
                            .and_then(|records| crate::local_descriptors::select(records, identity))
                            .ok_or_else(|| {
                                error(
                                    ErrorKind::StaleHandle,
                                    "local directory descriptor",
                                    format!("unverified directory descriptor {}", fd.0),
                                )
                            })?;
                        context.fds.insert(fd, descriptor);
                    }
                }
            }
        }
        if routed {
            let routing = self.routing_for(task, thread, &operation, &registers, &context)?;
            self.service_renewal()?;
            if matches!(operation, FsOp::GetCwd) {
                let result = match self
                    .namespace
                    .query_routed_cwd(&context, routing)
                    .map_err(|refusal| self.name_pending_pair(refusal, task, &registers, true))?
                {
                    ResolvedAction::Deny(errno) => {
                        return self.deny_to_tracee(thread, &mut registers, errno);
                    }
                    ResolvedAction::Emulate(answer) => answer,
                    _ => {
                        return Err(error(
                            ErrorKind::InvalidState,
                            "getcwd",
                            "unexpected cwd action",
                        ))
                    }
                };
                for write in &result.memory_writes {
                    self.service_renewal()?;
                    if let Err(e) =
                        self.platform
                            .control
                            .copyout_memory(task, write.address, &write.bytes)
                    {
                        if e.errno == Some(umbra_core::Errno(14)) {
                            return Err(error(
                                ErrorKind::UnsupportedCapability,
                                "getcwd",
                                "invalid routed getcwd output mapping",
                            ));
                        }
                        return Err(e);
                    }
                }
                self.platform.abi.emulate_result(&mut registers, &result)?;
                self.service_renewal()?;
                self.platform.control.set_registers(thread, &registers)?;
                return self.resume_thread(thread);
            }
            // Another process's rewritten path stat or existence check still
            // waits for its kernel return, so the binding below would be
            // refused. Hold this entry, whatever its call, until that return
            // instead (#520, #597); any other pending operation meets the binding's refusal as before.
            if let Some(end) = self.hold_end(task) {
                if Instant::now() >= end {
                    return Err(held_refusal("bound expired"));
                }
                self.held_stat = Some(HeldStat {
                    task,
                    thread,
                    registers,
                    operation,
                    context,
                    routing: Some(routing),
                    mutation,
                    stat_buffer,
                    end,
                });
                return Ok(());
            }
            self.namespace
                .set_routed_request(routing)
                .map_err(|refusal| self.name_pending_pair(refusal, task, &registers, false))?;
        }
        self.finish_entry(
            task,
            thread,
            registers,
            operation,
            context,
            mutation,
            routed,
            stat_buffer,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_entry(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        mut registers: umbra_core::RegisterSet,
        operation: FsOp,
        context: ProcessContext,
        mutation: bool,
        routed: bool,
        stat_buffer: Option<umbra_core::RoutedInput<umbra_core::IoBuffer>>,
    ) -> Result<()> {
        if matches!(operation, FsOp::ReadLink { .. }) {
            if let Some(buffer) = self.platform.abi.io_buffer(&registers)? {
                // Leave wrapping ranges unbound so native routes, absence and
                // non-symlink denial retain their resolution precedence.
                if buffer
                    .address
                    .checked_add(u64::from(buffer.length))
                    .is_some()
                {
                    self.namespace
                        .set_readlink_buffer(buffer.address, buffer.length)?;
                }
            }
        }
        self.service_renewal()?;
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark(&format!(
            "entry {} {}",
            match &operation {
                FsOp::Open { .. } => "open",
                FsOp::Close { .. } => "close",
                FsOp::Read { .. } => "read",
                FsOp::Fstat { .. } => "stat",
                FsOp::Seek { .. } => "seek",
                _ => "other",
            },
            call_name(&registers)
        ));
        #[cfg(feature = "descriptor-work")]
        if let FsOp::Open { path, .. } = &operation {
            umbra_overlay::descriptor_mark(&format!("open-path {:?}", path.as_bytes()));
        }
        let action = match self.namespace.resolve(&context, &operation) {
            Ok(action) => action,
            // **A routed operation must never be resumed.** The fallback below
            // resumes the tracee's own syscall; for a routed operation that
            // syscall is umbra's reserved trap, which Darwin's `nosys` answers
            // with `ENOSYS` (78) while posting `SIGSYS`. Measured: a tracee
            // opening an absent path exited **78**, where POSIX says `ENOENT`
            // (2) -- the most common file-operation failure there is, and one
            // programs branch on.
            //
            // The routed answer is produced by `resolve` itself, as
            // `Deny(ENOENT)`, and arrives on the `Ok` path below. **This used to
            // be an arm here matching `NotFound` on a routed run, and that was
            // too wide:** it also caught a `NotFound` raised by `Storage` for an
            // object the overlay's own journal says it committed, and reported a
            // namespace/store disagreement to the program as an ordinary missing
            // file. The engine now decides where it knows -- `hidden_or` and
            // `routed_binding` -- so a `Storage` `NotFound` still reaches the arm
            // below and still stops the run.
            Err(e) if e.kind == ErrorKind::NotFound && !mutation && !routed => {
                // Preserve the local read fallback, including descriptor operands.
                // Storage-origin NotFound is not distinguished here. A live native
                // directory can expose a different view from the overlay.
                return self.resume_thread(thread);
            }
            Err(e) => return Err(e),
        };
        // A denial executes no syscall, touches no storage and mutates nothing, so
        // it needs no journaled preparation and no operation slot: answer the
        // tracee here, before minting an OperationId.
        //
        // The cases below reach it, and the list is kept current because it is
        // the only place they are enumerated together. Every one names the
        // `umbra-overlay` *function* that produces it, never a line: this block
        // carried twelve line citations that were all correct on master and all
        // wrong the moment this change grew `engine.rs`, and one of them landed
        // on a different `Deny` -- which reads as a confirmation and is not.
        // A function name survives an insertion above it; see the note on that
        // remedy's limits over `citations_in_this_file_name_items_not_lines`.
        //
        // 1. A whiteout-hidden non-mutating path -> `ENOENT`, from
        //    `Overlay::hidden_or`.
        // 2. A routed run whose *name does not resolve* -> `ENOENT`, from
        //    `Overlay::hidden_or` for a path operation and
        //    `Overlay::routed_binding` for a descriptor whose name stopped
        //    resolving. Narrower than it reads: this is name resolution only,
        //    never a `NotFound` the `Storage` raised for an object the journal
        //    says it committed -- that one reaches the `Err(e)` arm and stops
        //    the run, which is the whole point of deciding it in the engine
        //    rather than here.
        // 3. `EBADF` on a routed run -- a descriptor umbra never issued or one
        //    carrying no logical path (`Overlay::routed_binding`), a directory
        //    or one opened without the access the operation needs
        //    (`resolve_routed_read`, `resolve_routed_write`), or one an `fstat`,
        //    an `fchdir` or a directory read named that none of those resolves
        //    (`resolve_routed_fstat`, `resolve_routed_fchdir`,
        //    `resolve_directory`). The last two are this slice's, and
        //    `resolve_directory` reached `routed_binding` only after review:
        //    it resolved the descriptor itself and raised `StaleHandle`, which
        //    is an `Err` that stopped the run where its three siblings answered
        //    the tracee.
        // 4. A routing input the tracee could not supply, carried as a value
        //    through `RoutedInput` rather than as an error: `EFAULT` for a bad
        //    transfer buffer (`resolve_routed_read`, `resolve_routed_write`)
        //    and `EMFILE` for an exhausted fenced descriptor range (the routed
        //    `FsOp::Open` arm of `Overlay::resolve`).
        // 5. `ENOTSUP` for an intercepted path operation on a routed run that
        //    `rewrite` would have had to name a shadow path for. This includes
        //    path stat and permission checks on stored files and directories,
        //    and renames and ownership changes needing a rewrite even on base
        //    objects. `Overlay::resolve` answers stored existence checks with
        //    0 before reaching this refusal.
        // 6. `ENOTDIR` for a descriptor-relative call that needs a directory and
        //    did not get one -- `fchdir` onto a non-directory
        //    (`resolve_routed_fchdir`) and a directory read on one
        //    (`resolve_directory`). A **seventh errno class**, added by this
        //    slice; before it, the only descriptor refusals were `EBADF` and
        //    `ENOENT`.
        // 7. `ENOTSUP` for a directory read whose caller asked for an attribute
        //    set this ABI cannot encode -- `Supervisor::unserved_directory_request`
        //    here, not the engine. It is the one entry on this list the
        //    *namespace* never sees, and the one that must be evaluated after
        //    the descriptor floor test rather than before it: the kernel serves
        //    the wider set, so a descriptor umbra does not own has to reach it.
        // 8. `ENOTSUP` for an `FsOp::SetTimes` whose storage cannot set times --
        //    the `STORAGE_TIMESTAMP_FIDELITY_V1` check in `Overlay::resolve`'s
        //    validation match. **Added by the same change that added this
        //    line**, and it belongs here for the reason the header gives: three
        //    of the four backends refuse a timestamp update, and reaching that
        //    refusal from inside `prepare` would flush an intent for a change
        //    that never happened and stop the run.
        // 9. `ELOOP` for a path whose logical symlink expansion exhausted its
        //    bound -- `Overlay::walk` raises the refusal with the errno already
        //    attached and `Overlay::hidden_or` translates it, the third class
        //    that one function produces. **Added by the change that added this
        //    line**; before it the bound raised an errno-less `Err` and ended
        //    the run, which is the disposition the `O_NOFOLLOW` symlink-leaf
        //    refusal had already shed. Two properties of it are deliberate and
        //    neither is obvious from the call site. The translation is gated on
        //    `ErrorKind::SymlinkLoop`, *not* on an errno being present at all:
        //    name resolution reaches the backing store and every `Storage`
        //    attaches the host's errno to its io errors, so an errno-only gate
        //    would answer an unreachable store, a stale handle or a
        //    backing-store `EIO` to the program instead of stopping the run --
        //    the hazard item 2 describes, one layer down. And it is the only
        //    entry here that is not confined to non-mutating operations: a
        //    denial mutates nothing, so a mutating open of a looping path gets
        //    the same answer.
        //
        // 10. `EEXIST` for an exclusive create, mkdir or symlink create on an
        //     existing target, including the namespace root. Overlay answers
        //     before operation-ID allocation and prepare, so no collision
        //     intent is journaled and the existing object remains unchanged.
        // 11. `EXDEV` for a local rename or link crossing a selected mount
        //     boundary, after ordinary operand validation in `resolve_special`.
        //     Its special-link probe also uses `hidden_or` for `ELOOP`.
        //
        // 12. `EINVAL` for readlink of an ordinary non-symlink, before target
        //     lookup and operation preparation. Typed target lookups keep their errors.
        //
        // Another tracee-visible refusal exists and deliberately does *not*
        // reach this point: a bad `fstat` output pointer is bound and answered
        // above, before `set_routed_request`, because skipping `resolve` after
        // binding a routing request would strand it. It answers through the
        // same `deny_to_tracee` and is named here so the enumeration is whole.
        //
        // On a rewrite-backed run every other `NotFound` still resumes the
        // tracee's own syscall in the arm above.
        if let ResolvedAction::Deny(errno) = action {
            return self.deny_to_tracee(thread, &mut registers, errno);
        }
        if let ResolvedAction::LocalHost(physical) = action {
            if routed && darwin_word(&registers, 16) == Some(umbra_platform::INTERPOSE_TRAP) {
                let raw = darwin_word(&registers, 2).unwrap() as u32;
                self.platform.abi.emulate_result(
                    &mut registers,
                    &EmulatedResult {
                        outcome: OperationOutcome::Success {
                            return_value: 0x1_0000_0000,
                        },
                        memory_writes: vec![],
                    },
                )?;
                self.platform.control.set_registers(thread, &registers)?;
                self.device_open.insert(thread, (task, raw, physical));
                return self.resume_thread(thread);
            }
            return self.native_operand(task, thread, registers, physical);
        }
        let id = OperationId(Uuid::new_v4());
        self.service_renewal()?;
        let prepared = self.namespace.prepare(id, &action)?;
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark(&format!("prepared {id:?}"));
        self.operations.insert(thread, id);
        self.pending_call = Some((task, thread, id, call_detail(&operation, &registers)));
        if let Some(provenance) = prepared.local_open {
            let FsOp::Open { flags, .. } = &operation else {
                return Err(error(
                    ErrorKind::InvalidState,
                    "local open",
                    "provenance on a non-open operation",
                ));
            };
            if self
                .local_open
                .insert(
                    thread,
                    crate::local_descriptors::PendingOpen {
                        task,
                        operation: id,
                        provenance,
                        flags: *flags,
                    },
                )
                .is_some()
            {
                return Err(error(
                    ErrorKind::InvalidState,
                    "local open",
                    "pending open already exists",
                ));
            }
        }
        if let crate::native_admission::Slot::AwaitingUnpreparedReturn(entry) =
            &self.native_admission.slot
        {
            self.native_admission.slot =
                crate::native_admission::Slot::PreparedOwner(entry.clone(), id);
        }
        match &prepared.action {
            ResolvedAction::LocalHost(_) => Err(error(
                ErrorKind::InvalidState,
                "supervisor.local_host",
                "native operation reached namespace preparation",
            )),
            ResolvedAction::Rewrite(physical) => {
                // Only a measured stat or existence check with no descriptor
                // effect can own a held call; the kernel answers it.
                if routed
                    && self.routed.is_empty()
                    && self.measured_stat(mutation, &operation, &registers)
                {
                    let access = matches!(operation, FsOp::Access { .. });
                    self.stat_owner = Some((task, thread, id, access));
                }
                self.apply_rewrite(task, thread, &mut registers, physical, &operation)?;
                self.resume_thread(thread)
            }
            ResolvedAction::AllowBaseRead => self.resume_thread(thread),
            // Emulation requires the platform to skip the original trap. Rewriting
            // return registers alone would resume the very syscall the namespace
            // answered, so a backend whose `emulate_result` cannot step past the
            // trap (the Linux stub) fails here rather than running it.
            //
            // The exit is not synthesised here and does not need to be: the macOS
            // backend's `resume` observes that the PC has moved past the entry it
            // recorded and emits the matching `SyscallExit` itself, carrying the
            // outcome out of the registers this call just set. So the transaction
            // this entry opened is observed and committed by the ordinary exit
            // path, in the ordinary order, and `self.operations` is drained there
            // like every other intercepted call's.
            ResolvedAction::Emulate(result) => {
                let sequential = match &operation {
                    FsOp::Read {
                        fd, offset: None, ..
                    } if self.budget.as_ref().is_some_and(|b| {
                        b.routed_chdir && b.abi == umbra_platform::dirents::DARWIN_ARM64_ABI
                    }) =>
                    {
                        Some(*fd)
                    }
                    _ => None,
                };
                for write in self
                    .routed_stat_write(&operation, stat_buffer)?
                    .iter()
                    .chain(&result.memory_writes)
                {
                    self.service_renewal()?;
                    if let Some(fd) = sequential {
                        let copied = match self.platform.control.copyout_read(
                            task,
                            write.address,
                            &write.bytes,
                        )? {
                            ReadCopy::Complete => continue,
                            ReadCopy::Unmapped => {
                                // The answer #126 records for an unmapped page.
                                self.platform.control.write_memory(
                                    task,
                                    write.address,
                                    &write.bytes,
                                )?;
                                continue;
                            }
                            ReadCopy::Fault { copied } => copied,
                            // No answer can arrive, so the position stays.
                            ReadCopy::Exited => 0,
                        };
                        self.routed
                            .insert(thread, RoutedEffect::Faulted(fd, copied));
                        return self.deny_to_tracee(thread, &mut registers, umbra_core::Errno(14));
                    }
                    if matches!(
                        operation,
                        FsOp::Read {
                            offset: Some(_),
                            ..
                        }
                    ) {
                        if let Err(e) =
                            self.platform
                                .control
                                .copyout_memory(task, write.address, &write.bytes)
                        {
                            if e.errno == Some(umbra_core::Errno(14)) {
                                // Keep the prepared ID until SyscallExit observes
                                // this failure and aborts the read normally.
                                return self.deny_to_tracee(
                                    thread,
                                    &mut registers,
                                    umbra_core::Errno(14),
                                );
                            }
                            return Err(e);
                        }
                        continue;
                    }
                    if matches!(operation, FsOp::ReadDir { .. })
                        && darwin_word(&registers, 16) == Some(344)
                    {
                        self.platform
                            .control
                            .copyout_memory(task, write.address, &write.bytes)?;
                        continue;
                    }
                    self.platform
                        .control
                        .write_memory(task, write.address, &write.bytes)?;
                }
                if matches!(operation, FsOp::ReadDir { .. })
                    && darwin_word(&registers, 16) == Some(344)
                {
                    let (start, eof) = self.namespace.directory_page(id)?;
                    let position = darwin_word(&registers, 3).unwrap();
                    if position != 0 {
                        // Position is an opaque continuation cookie. The end sentinel
                        // belongs only to a zero-byte reply, not the last full page.
                        let offset = if result.memory_writes.is_empty() {
                            i32::MAX as u64
                        } else if start == 0 {
                            0
                        } else {
                            // For the measured continuation, set the high word to 1
                            // and use the consumed entry count in the low word.
                            // Surviving aliases share the cursor across exec
                            // within this process.
                            (1u64 << 32) | start
                        };
                        self.platform.control.copyout_memory(
                            task,
                            position,
                            &offset.to_le_bytes(),
                        )?;
                    }
                    let size = darwin_word(&registers, 2).unwrap();
                    if size >= 1024 {
                        let flags = darwin_word(&registers, 1)
                            .unwrap()
                            .checked_add(size - 4)
                            .ok_or_else(|| {
                                error(
                                    ErrorKind::InvalidInput,
                                    "getdirentries64",
                                    "flags address overflow",
                                )
                            })?;
                        self.platform.control.copyout_memory(
                            task,
                            flags,
                            &u32::from(eof).to_le_bytes(),
                        )?;
                    }
                }
                // The writes above already delivered the bytes. This ABI needs only
                // the count for a sequential read; keep the prepared answer intact.
                let registers_only;
                let result = if sequential.is_some()
                    && matches!(result.outcome, OperationOutcome::Success { .. })
                {
                    registers_only = EmulatedResult {
                        outcome: result.outcome.clone(),
                        memory_writes: vec![],
                    };
                    &registers_only
                } else {
                    result
                };
                self.platform.abi.emulate_result(&mut registers, result)?;
                self.service_renewal()?;
                self.platform.control.set_registers(thread, &registers)?;
                self.record_routed_effect(thread, &operation)?;
                self.resume_thread(thread)
            }
            // `Deny` is answered above, before an operation ID is minted, and
            // never reaches here.
            ResolvedAction::Deny(_) => Err(error(
                ErrorKind::InvalidState,
                "supervisor.syscall_entry",
                "a denial reached the prepared-action dispatch",
            )),
        }
    }

    /// Build the routing binding for one entry on a routed run.
    ///
    /// Three operations need one and the rest need an empty binding rather than
    /// no call: `set_routed_request` consumes on resolution, so leaving a stale
    /// binding in place for the next operation is the failure mode this avoids.
    ///
    /// **A refusal the tracee caused is bound, not returned.** This runs before
    /// `resolve`, and `resolve` is the only thing that can produce an answer the
    /// tracee sees -- so returning `Err` for a bad pointer or a full descriptor
    /// range stopped the whole run over an ordinary program bug. Measured, before
    /// this: `read(fd, NULL, 4)` ended the run where Darwin answers `EFAULT`.
    /// `Err` is now reserved for a failure of *interception* rather than of the
    /// request.
    fn routing_for(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        operation: &FsOp,
        registers: &umbra_core::RegisterSet,
        context: &ProcessContext,
    ) -> Result<umbra_core::RoutedRequest> {
        let mut routing = umbra_core::RoutedRequest::default();
        match operation {
            FsOp::Open { .. } => routing.descriptor = Some(self.allocate_descriptor(context)?),
            // `None` is a zero-length read, which the namespace answers without a
            // buffer; `Some(Err(..))` is the tracee's own bad pointer.
            FsOp::Read { .. } | FsOp::GetCwd => {
                routing.read_buffer = Self::io_binding(&*self.platform.abi, registers)?
            }
            FsOp::Write { length, .. } => {
                // The bytes, read out of the stopped tracee. `FsOp::Write` carries
                // their count and never their content, and the namespace is what
                // persists them, so this is the one place they cross.
                let buffer = match Self::io_binding(&*self.platform.abi, registers)? {
                    Some(Err(errno)) => {
                        routing.write_bytes = Some(Err(errno));
                        return Ok(routing);
                    }
                    Some(Ok(buffer)) => buffer,
                    None => {
                        // A zero-length write. The namespace still needs a binding
                        // whose length matches the operation, which for zero bytes
                        // is an empty one rather than an absent one.
                        if *length == 0 {
                            routing.write_bytes = Some(Ok(Vec::new()));
                            return Ok(routing);
                        }
                        return Err(error(
                            ErrorKind::ProtocolMismatch,
                            "supervisor.routing",
                            "the ABI reported no source buffer for a nonempty routed write",
                        ));
                    }
                };
                if buffer.length as u64 != *length {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "supervisor.routing",
                        "the ABI's write buffer length disagrees with the decoded operation",
                    ));
                }
                let mut bytes = vec![0u8; buffer.length as usize];
                self.service_renewal()?;
                let read = self
                    .platform
                    .control
                    .read_memory(task, buffer.address, &mut bytes);
                routing.write_bytes = Some(match read {
                    Ok(()) => Ok(bytes),
                    Err(e) => Err(self.address_fault_or(thread, e)?),
                });
            }
            _ => {}
        }
        Ok(routing)
    }

    /// Decide whether a failed read of the tracee's own transfer buffer was the
    /// tracee's bad pointer or umbra's broken tracer, and answer only the first.
    ///
    /// A source buffer umbra cannot read *is* the tracee's bad pointer, and
    /// `EFAULT` is what the kernel would have answered for the same `write` --
    /// but only when the tracer is otherwise healthy. An earlier shape mapped
    /// **every** failure of that read to `EFAULT`, so a provider-IPC failure, a
    /// dead debugger port or an expired session deadline during it was reported
    /// to the program as a bad pointer and the run carried on to die one syscall
    /// later somewhere else. That is the diagnosis-destroying misattribution
    /// this slice fixed in the other direction for `ENOSYS`.
    ///
    /// So the tracer is probed before the errno is believed: reading the
    /// stopped thread's registers needs the same provider connection, the same
    /// debugger port and the same unexpired deadline, and names no tracee
    /// address at all. If that succeeds, the failure was specific to the address
    /// the tracee supplied; if it does not, the original error propagates and
    /// stops the run. One extra round trip, on the failure path only.
    ///
    /// A kind other than `Io` propagates too: the memory proxy answers
    /// `ProtocolMismatch` for a malformed request, which is umbra's own wiring
    /// rather than anything the program did.
    fn address_fault_or(
        &mut self,
        thread: ThreadId,
        error: UmbraError,
    ) -> Result<umbra_core::Errno> {
        if error.kind != ErrorKind::Io {
            return Err(error);
        }
        match self.platform.control.registers(thread) {
            Ok(_) => Ok(umbra_core::Errno(14)),
            Err(_) => Err(error),
        }
    }

    /// The ABI's buffer binding for this entry, with a tracee-caused refusal
    /// carried as a value.
    ///
    /// `io_buffer` already knows the POSIX answer for a null or overflowing
    /// transfer buffer -- it attaches `Errno(14)` to the error it returns. This
    /// separates that from a genuine interception failure, which carries no
    /// errno and still stops the run.
    fn io_binding(
        abi: &dyn umbra_platform::SyscallAbi,
        registers: &umbra_core::RegisterSet,
    ) -> Result<Option<umbra_core::RoutedInput<umbra_core::IoBuffer>>> {
        match abi.io_buffer(registers) {
            Ok(Some(buffer)) => Ok(Some(Ok(buffer))),
            Ok(None) => Ok(None),
            Err(e) => match e.errno {
                Some(errno) => Ok(Some(Err(errno))),
                None => Err(e),
            },
        }
    }

    /// `Some(errno)` if the stopped directory read asks for an attribute set
    /// this ABI cannot encode, having read the request block out of the tracee.
    ///
    /// Split across the two layers that own the two halves: the ABI answers
    /// where the block is and checks the part of the request that lives in a
    /// register, and this reads the block and checks the attribute bitmaps
    /// against the one shape the encoder produces. Both are consulted only for a
    /// descriptor that passed the fence above, which is the ordering F1 was.
    ///
    /// A refusal carries its errno as a *value*, exactly as `io_binding` does
    /// and for the same reason: asking for attributes umbra does not model is
    /// something an ordinary program does, not a failure of interception.
    ///
    /// **Every exit, and which of them may end the run.** This enumeration
    /// exists because the pass that added this function gave an errno to one of
    /// the validation's two refusal arms and not the other, and nothing here
    /// said what the set of exits was. Fixing the arm the reviewer found would
    /// have left the next one to be found the same way.
    ///
    /// 1. The ABI reports no block. **Ends the run** -- and that is a wiring
    ///    fault, not a tracee's. The default `directory_request` refuses rather
    ///    than reporting `None` for exactly this reason, so an ABI that decodes
    ///    461 without modelling the request cannot reach here silently; this arm
    ///    survives for an ABI that returns `Ok(None)` for a `ReadDir` anyway,
    ///    which is the same wiring fault `io_binding`'s `None` is already a
    ///    `ProtocolMismatch` for.
    /// 2. The ABI refuses **with** an errno -- a bad `attrlist` pointer
    ///    (`EFAULT`) or an unserved `options` word (`ENOTSUP`). Answered.
    /// 3. The ABI refuses **without** one -- a register read that failed, i.e.
    ///    interception itself broke. **Ends the run**, correctly.
    /// 4. The block is the wrong width. **Ends the run**: a provider
    ///    contradicting its own ABI's fixed-width struct, and the bound is
    ///    checked *before* the read so a bad width cannot make this copy an
    ///    arbitrary span out of the tracee.
    /// 5. Reading the block faults. **Ends the run.** This is the pre-existing
    ///    tree-wide unmapped-pointer class -- `fstat`, `open` and `read` all do
    ///    the same, measured -- tracked as its own issue rather than fixed here.
    /// 6. The bitmaps are unserved. Answered `ENOTSUP`; the sweep
    ///    `every_attribute_request_refusal_carries_a_bindable_errno` is what
    ///    keeps this arm from becoming (3).
    /// 7. Served. `Ok(None)`, and the read proceeds.
    ///
    /// So the run-ending exits are exactly: no block, a broken register read, a
    /// provider lying about the width, and a faulting read. **None of them is
    /// reachable by a tracee's choice of attribute list** -- which is the
    /// property the defect broke and the sweep test now pins.
    ///
    /// **That claim is about this check, and it was once written about the
    /// request, which is a different and false thing.** A `getattrlistbulk`
    /// request carries more tracee-supplied values than the attribute list, and
    /// the one this function never sees is the output buffer's size: it reaches
    /// `Overlay::resolve_directory`'s bound check and `dirents::encode`'s
    /// capacity arm, both **downstream of here**, and both ended the run until
    /// the pass that corrected this sentence. An enumeration scoped to one
    /// function cannot speak for a request that outlives it.
    ///
    /// The enumeration that does speak for the whole request is the input table
    /// over `umbra_platform_macos::abi`'s `directory_bytes`, which walks all six
    /// tracee-supplied values of a 461 to their dispositions. This list and that
    /// table are the two halves: exits here, inputs there.
    fn unserved_directory_request(
        &mut self,
        task: TaskId,
        registers: &umbra_core::RegisterSet,
    ) -> Result<Option<umbra_core::Errno>> {
        let block = match self.platform.abi.directory_request(registers) {
            Ok(Some(block)) => block,
            // Exit 1. **A hard failure, matching `io_binding`'s `None` on this
            // same operation**, which is already a `ProtocolMismatch`. Two
            // optional methods answering for one syscall, one treated as a
            // wiring fault and the other as "nothing to check", is how a
            // validation gets skipped silently -- and skipping this one serves
            // umbra's own record layout for whatever bitmap the tracee actually
            // asked for.
            Ok(None) => {
                return Err(error(
                    ErrorKind::ProtocolMismatch,
                    "supervisor.directory",
                    "the ABI reported no attribute request block for a directory read",
                ))
            }
            Err(e) => {
                return match e.errno {
                    Some(errno) => Ok(Some(errno)),
                    None => Err(e),
                }
            }
        };
        if block.length as usize != umbra_platform::dirents::ATTRLIST_BYTES {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "supervisor.directory",
                "the ABI reported an attribute request block of the wrong width",
            ));
        }
        let mut attrlist = [0u8; umbra_platform::dirents::ATTRLIST_BYTES];
        self.service_renewal()?;
        self.platform
            .control
            .read_memory(task, block.address, &mut attrlist)?;
        match umbra_platform::dirents::RequestedAttributes::decode(&attrlist) {
            Ok(_) => Ok(None),
            Err(e) => match e.errno {
                Some(errno) => Ok(Some(errno)),
                None => Err(e),
            },
        }
    }

    /// The descriptor number a routed `open` will be answered with.
    ///
    /// The lowest free number in `[floor, floor + floor)`, which is POSIX's own
    /// rule applied to umbra's half of the descriptor space. Free is decided
    /// against this process's own bindings only, and that is sufficient rather
    /// than approximate: the fence lowered the tracee's `RLIMIT_NOFILE` -- soft
    /// and hard -- to exactly this floor before the target exec'd, so the kernel
    /// cannot issue a number at or above it to this process or any descendant,
    /// and the tracee cannot raise the boundary back.
    ///
    /// Exhausting the range is **bound as `EMFILE`**, not returned as an error.
    /// That is the honest POSIX answer to "no descriptor is available", and it
    /// reaches the tracee because `resolve` turns a bound refusal into a
    /// `Deny` -- an earlier shape returned `Err` here and stopped the whole run.
    /// `Err` from this function means the run has no descriptor fence at all,
    /// which is a wiring fault rather than a request the tracee made.
    fn allocate_descriptor(
        &self,
        context: &ProcessContext,
    ) -> Result<umbra_core::RoutedInput<umbra_core::TracedFd>> {
        let floor = self
            .budget
            .as_ref()
            .and_then(|budget| budget.descriptor_floor)
            .ok_or_else(|| {
                error(
                    ErrorKind::InvalidState,
                    "supervisor.routing",
                    "a routed open needs this run's descriptor fence",
                )
            })?;
        // Ordinary allocations search [4096, 8192) independently of low
        // dup2 targets. Those bindings also live in ProcessContext::fds,
        // but each reserves a kernel slot below the fence instead.
        let ceiling = i64::from(floor) * 2;
        let mut candidate = i64::from(floor);
        // A descriptor is an `i32`; the fence keeps this range far below that
        // ceiling, and the assertion is that nothing widened it.
        debug_assert!(ceiling <= i64::from(i32::MAX));
        while candidate < ceiling {
            let fd = umbra_core::TracedFd(candidate as i32);
            if !context.fds.contains_key(&fd) {
                return Ok(Ok(fd));
            }
            candidate += 1;
        }
        // `EMFILE` is 24 on Darwin and on Linux alike, which is what makes it
        // safe to name here; see `Overlay::routed_binding` for the same argument
        // about `EBADF`.
        Ok(Err(umbra_core::Errno(24)))
    }

    /// Capture a routed descriptor's immutable filesystem binding and retain its
    /// output buffer until a validated reply is ready. Native descriptors resume
    /// their original syscall; descriptor errors precede output validation.
    fn filesystem_query(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        registers: &mut umbra_core::RegisterSet,
        context: &umbra_core::ProcessContext,
        operation: &FsOp,
    ) -> Result<()> {
        let floor = self.budget.as_ref().and_then(|b| b.descriptor_floor);
        if floor.is_none() {
            return self.resume_thread(thread);
        }
        let binding = match operation {
            FsOp::FstatFs { fd } => {
                if !umbra_owns_descriptor(floor, *fd) && !context.fds.contains_key(fd) {
                    return self.resume_thread(thread);
                }
                let Some(state) = context.fds.get(fd) else {
                    return self.deny_to_tracee(thread, registers, umbra_core::Errno(9));
                };
                let Some(binding) = state.filesystem.clone() else {
                    return self.deny_to_tracee(thread, registers, umbra_core::Errno(45));
                };
                // Another process's measured stat or existence check still
                // waits for its kernel return, so the query below would be
                // refused. Hold this fstatfs until that return, as the
                // binding holds other entries (#520).
                if let Some(end) = self.hold_end(task) {
                    if Instant::now() >= end {
                        return Err(held_refusal("bound expired"));
                    }
                    self.held_stat = Some(HeldStat {
                        task,
                        thread,
                        registers: registers.clone(),
                        operation: operation.clone(),
                        context: context.clone(),
                        routing: None,
                        mutation: false,
                        stat_buffer: None,
                        end,
                    });
                    return Ok(());
                }
                binding
            }
            _ => umbra_core::FilesystemBinding::overlay(self.state.run_id),
        };
        self.filesystem_sequence = self.filesystem_sequence.checked_add(1).ok_or_else(|| {
            error(
                ErrorKind::InvalidState,
                "filesystem.query",
                "request identity exhausted",
            )
        })?;
        let token = umbra_core::FilesystemQueryToken {
            request: self.filesystem_sequence,
            task,
            thread,
            image_generation: context.exec_generation,
        };
        // Decoding retains the address; it must not probe or reject it.
        let buffer = self.platform.abi.io_buffer(registers)?.ok_or_else(|| {
            error(
                ErrorKind::ProtocolMismatch,
                "filesystem.query",
                "missing output descriptor",
            )
        })?;
        if !self
            .filesystem_queries
            .begin(crate::filesystem::PendingFilesystem {
                token: token.clone(),
                binding,
                output: buffer,
            })
        {
            return Err(error(
                ErrorKind::InvalidState,
                "filesystem.query",
                "query already pending",
            ));
        }
        self.service_renewal()?;
        let reply = match self
            .namespace
            .filesystem_metadata(context, operation, token.clone())
            .map_err(|refusal| {
                // An fstatfs is considered for the hold, so its refusal names
                // the hold's rule (#520).
                let early = !matches!(operation, FsOp::FstatFs { .. });
                self.name_pending_pair(refusal, task, registers, early)
            })? {
            Ok(reply) => reply,
            Err(errno) => {
                self.filesystem_queries.clear();
                return self.deny_to_tracee(thread, registers, errno);
            }
        };
        self.complete_filesystem_query(task, thread, registers, reply)
    }

    fn complete_filesystem_query(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        registers: &mut umbra_core::RegisterSet,
        reply: umbra_core::FilesystemReply,
    ) -> Result<()> {
        let generation = self.process(task)?.context.exec_generation;
        let buffer = self
            .filesystem_queries
            .finish(&reply, generation)
            .ok_or_else(|| {
                error(
                    ErrorKind::ProtocolMismatch,
                    "filesystem.query",
                    "stale or mismatched reply",
                )
            })?;
        if !self
            .namespace
            .filesystem_metadata_capabilities()
            .contains(&umbra_core::capabilities::NAMESPACE_FILESYSTEM_METADATA_V1)
        {
            return self.deny_to_tracee(thread, registers, umbra_core::Errno(45));
        }
        let bytes = match self
            .platform
            .abi
            .encode_filesystem_metadata(&reply.metadata)
        {
            Ok(bytes) => bytes,
            Err(e) if e.errno == Some(umbra_core::Errno(84)) => {
                return self.deny_to_tracee(thread, registers, umbra_core::Errno(84));
            }
            Err(e) => return Err(e),
        };
        if bytes.len() != buffer.length as usize {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "filesystem.query",
                "output size mismatch",
            ));
        }
        if buffer.address == 0 || buffer.address.checked_add(bytes.len() as u64).is_none() {
            return self.deny_to_tracee(thread, registers, umbra_core::Errno(14));
        }
        self.service_renewal()?;
        if let Err(e) = self
            .platform
            .control
            .copyout_memory(task, buffer.address, &bytes)
        {
            if e.errno == Some(umbra_core::Errno(14)) {
                return self.deny_to_tracee(thread, registers, umbra_core::Errno(14));
            }
            return Err(e);
        }
        self.platform.abi.emulate_result(
            registers,
            &EmulatedResult {
                outcome: OperationOutcome::Success { return_value: 0 },
                memory_writes: vec![],
            },
        )?;
        self.platform.control.set_registers(thread, registers)?;
        self.resume_thread(thread)
    }

    fn descriptor_success(
        &mut self,
        thread: ThreadId,
        registers: &mut umbra_core::RegisterSet,
        return_value: u64,
    ) -> Result<()> {
        self.platform.abi.emulate_result(
            registers,
            &EmulatedResult {
                outcome: OperationOutcome::Success { return_value },
                memory_writes: vec![],
            },
        )?;
        self.service_renewal()?;
        self.platform.control.set_registers(thread, registers)?;
        self.resume_thread(thread)
    }

    /// Answer an errno without executing the trapped syscall. The ABI must skip
    /// the trap before the thread resumes; replacing registers alone is insufficient.
    fn deny_to_tracee(
        &mut self,
        thread: ThreadId,
        registers: &mut umbra_core::RegisterSet,
        errno: umbra_core::Errno,
    ) -> Result<()> {
        let result = EmulatedResult {
            outcome: OperationOutcome::Failure(errno),
            memory_writes: vec![],
        };
        self.platform.abi.emulate_result(registers, &result)?;
        self.service_renewal()?;
        self.platform
            .control
            .set_registers(thread, registers)
            .and_then(|()| self.resume_thread(thread))
    }

    /// The `struct stat` image a routed `fstat` must leave in the tracee, if
    /// this operation is one.
    ///
    /// **Two halves of one answer, and neither side can produce it alone.** The
    /// namespace resolved the descriptor to a logical object and knows its
    /// metadata; only the ABI knows what that metadata looks like in a tracee's
    /// memory. `EmulatedResult` carries bytes, so the join has to happen on this
    /// side of the namespace boundary -- which is also why `FsOp::Fstat`'s
    /// resolution deliberately returns no memory write of its own.
    ///
    /// It is the same shape as `record_routed_effect`: a supervisor-side step
    /// that completes a routed operation using something the namespace exposed
    /// beside the action rather than inside it.
    ///
    /// Every *remaining* failure is an `Err` rather than a skipped write, and
    /// the word remaining is load-bearing: the one failure the **tracee** can
    /// cause -- a bad output pointer -- was already bound as an errno and
    /// answered before `resolve` ran, so nothing that reaches here is the
    /// program's fault. What is left is umbra's own wiring: a resolution that
    /// answered `Emulate` for an `fstat` and then produced no metadata, an ABI
    /// with no stat layout, or an entry naming no output buffer. Each would
    /// leave the tracee's `struct stat` holding whatever was there before while
    /// the call reported success -- a wrong answer rather than a refusal.
    fn routed_stat_write(
        &mut self,
        operation: &FsOp,
        buffer: Option<umbra_core::RoutedInput<umbra_core::IoBuffer>>,
    ) -> Result<Option<umbra_core::MemoryWrite>> {
        if !matches!(operation, FsOp::Fstat { .. }) {
            return Ok(None);
        }
        let stat = self.namespace.routed_stat()?.ok_or_else(|| {
            error(
                ErrorKind::ProtocolMismatch,
                "supervisor.routed_stat",
                "the namespace emulated an fstat without resolving its metadata",
            )
        })?;
        let bytes = self.platform.abi.encode_stat(&stat)?;
        let buffer = match buffer {
            Some(Ok(buffer)) => buffer,
            // Answered to the tracee before `resolve`; an `Emulate` cannot be
            // reached with one outstanding.
            Some(Err(errno)) => {
                return Err(error(
                    ErrorKind::InvalidState,
                    "supervisor.routed_stat",
                    format!("a refused stat buffer ({errno:?}) reached the emulated answer"),
                ))
            }
            None => {
                return Err(error(
                    ErrorKind::ProtocolMismatch,
                    "supervisor.routed_stat",
                    "the ABI decoded an fstat but reports no output buffer for it",
                ))
            }
        };
        // The encoding and the buffer are produced by the same ABI from the same
        // entry, so a disagreement is umbra's own wiring rather than anything the
        // tracee did -- and writing the shorter of the two would leave a partly
        // stale `struct stat` behind.
        if bytes.len() != buffer.length as usize {
            return Err(error(
                ErrorKind::ProtocolMismatch,
                "supervisor.routed_stat",
                "the ABI's stat encoding and its output buffer disagree in length",
            ));
        }
        Ok(Some(umbra_core::MemoryWrite {
            address: buffer.address,
            bytes,
        }))
    }

    /// Record what this routed operation's observed success must do to the
    /// issuing process's descriptor table. Applied at the exit, never here.
    fn record_routed_effect(&mut self, thread: ThreadId, operation: &FsOp) -> Result<()> {
        if self
            .budget
            .as_ref()
            .and_then(|b| b.descriptor_floor)
            .is_none()
        {
            return Ok(());
        }
        let effect = match operation {
            FsOp::Open { .. } => match self.namespace.routed_descriptor()? {
                Some((fd, state)) => RoutedEffect::Opened(fd, state),
                // An `Open` the namespace answered without binding a descriptor:
                // a logical-symlink stat or another emulated answer on a run that
                // also routes. Nothing to record.
                None => return Ok(()),
            },
            FsOp::Read {
                fd, offset: None, ..
            }
            | FsOp::Write {
                fd, offset: None, ..
            } => RoutedEffect::Advanced(*fd),
            FsOp::Seek { fd, .. } => RoutedEffect::Sought(*fd),
            FsOp::Close { fd } => RoutedEffect::Closed(*fd),
            FsOp::Fchdir { fd } => RoutedEffect::ChangedCwd(*fd),
            FsOp::Chdir { .. } => match self.namespace.routed_cwd()? {
                Some(logical) => RoutedEffect::MovedCwd(logical),
                // **A `Chdir` the namespace is about to report successful while
                // naming no directory is refused here, not tolerated.**
                //
                // This used to return `Ok(())`, on the reasoning that
                // `Overlay::resolve_routed_chdir` sets the `Emulate` action and
                // the resolved path together, so the combination cannot arise.
                // That reasoning is true of *that* resolver and is not enforced
                // at *this* seam -- and this seam is a trait, so the resolver on
                // the other side of it is not necessarily that one. A provider
                // that answered `None` here would have the tracee told its
                // `chdir` worked while `ProcessContext::cwd` stayed where it
                // was: the split anchor the whole of P0 exists to close,
                // arriving silently and by the one route P0 does not cover.
                //
                // `Opened` above cross-checks the namespace's answer against the
                // observed result rather than trusting it; this is the same
                // check for the same reason, and its absence was the asymmetry.
                None => {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "supervisor.routing",
                        "the namespace emulated a chdir without resolving a working \
                         directory for it",
                    ))
                }
            },
            _ => return Ok(()),
        };
        self.routed.insert(thread, effect);
        Ok(())
    }

    /// Show an open file description's position in every table that names it.
    fn move_views(
        &mut self,
        position: u64,
        views: Vec<(TaskId, umbra_core::TracedFd)>,
    ) -> Result<()> {
        for (holder, number) in views {
            let view = self
                .state
                .processes
                .processes
                .get_mut(&holder)
                .and_then(|process| process.context.fds.get_mut(&number))
                .ok_or_else(|| {
                    ofd_error("an open file description names a descriptor no process holds")
                })?;
            view.offset = position;
        }
        Ok(())
    }

    /// Apply a routed operation's descriptor effect, after its success, or after
    /// the one failure that moves a position.
    fn apply_routed_effect(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        outcome: &OperationOutcome,
    ) -> Result<()> {
        let Some(effect) = self.routed.remove(&thread) else {
            return Ok(());
        };
        if let RoutedEffect::Faulted(fd, copied) = effect {
            // Native leaves the position after the last whole 16 KiB file page it
            // copied, and never behind where the read started.
            let start = self
                .process(task)?
                .context
                .fds
                .get(&fd)
                .ok_or_else(|| ofd_error("a faulted read's descriptor is no longer bound"))?
                .offset;
            let by = ((start + copied) & !0x3fff).saturating_sub(start);
            let (position, views) = self.ofds.advance((task, fd), by).map_err(ofd_error)?;
            return self.move_views(position, views);
        }
        let OperationOutcome::Success { return_value } = outcome else {
            // A refused routed operation changes nothing: no descriptor was
            // issued, no position moved, no binding was released.
            return Ok(());
        };
        let context = &mut self.process_mut(task)?.context;
        match effect {
            RoutedEffect::Opened(fd, state) => {
                if *return_value != fd.0 as u64 {
                    return Err(error(
                        ErrorKind::ProtocolMismatch,
                        "supervisor.routing",
                        "the observed open result is not the descriptor the namespace bound",
                    ));
                }
                let position = state.offset;
                let object = state.object;
                let origin = self.namespace.lock_origin(&state);
                self.process_mut(task)?.context.fds.insert(fd, state);
                // Every routed open is a new open file description: two opens of
                // one object never share a position.
                self.ofds
                    .open((task, fd), position, object, origin)
                    .map_err(ofd_error)?;
            }
            RoutedEffect::Advanced(fd) | RoutedEffect::Sought(fd) => {
                if !context.fds.contains_key(&fd) {
                    return Err(error(
                        ErrorKind::InvalidState,
                        "supervisor.routing",
                        "a routed transfer succeeded on a descriptor that is no longer bound",
                    ));
                }
                // A transfer advances by the observed byte count, even on a
                // short return. A seek sets the absolute position it returned.
                //
                // The position belongs to the open file description, so it moves
                // for every descriptor that refers to it -- a forked or spawned
                // relative's view included (#172, #190).
                let (position, views) = if matches!(effect, RoutedEffect::Sought(_)) {
                    self.ofds.seek((task, fd), *return_value)
                } else {
                    self.ofds.advance((task, fd), *return_value)
                }
                .map_err(ofd_error)?;
                self.move_views(position, views)?;
            }
            RoutedEffect::Faulted(..) => unreachable!("returned above"),
            RoutedEffect::Closed(fd) => {
                if context.fds.remove(&fd).is_some() {
                    self.ofds.release((task, fd)).map_err(ofd_error)?;
                }
            }
            // **One of two routed effects that move `ProcessContext::cwd` after
            // launch; `MovedCwd` below is the other.** This one was the first:
            // the field was populated once, from `command.cwd`, and read for
            // `DirRef::Cwd` resolution, while `FsOp::Chdir`/`Fchdir`/`GetCwd`
            // were classified by `dispatch` and had no handler anywhere, so the
            // logical working directory could not move at all. Routing
            // `fchdir` made this arm the only mover; routing `chdir`(12) added
            // the second. The public `getcwd` query reads this state.
            //
            // **The two differ only in where the path comes from**, and the
            // difference is forced by what each call is handed -- a descriptor
            // that is already bound here, against a path operand that only the
            // namespace can resolve. Everything after that is the same, checks
            // included, which is why they are written to read as a pair.
            //
            // The path comes from the descriptor's own binding, resolved now
            // rather than at the entry, and an absolute one is required: `cwd`
            // is what relative resolution is anchored against, so a relative
            // value here would anchor against itself.
            //
            // **Measured, and worth stating because it bounds what this buys:**
            // `/bin/ls` never moves anywhere. `fts` `fchdir`s only back to
            // descriptors it opened on the directory it was already in, and
            // calls neither `chdir` nor `getcwd` -- so for `ls` this
            // arm is an identity. It is here because `fchdir` had to be *routed*
            // for its virtual descriptor's sake, and a routed call that reported
            // success while silently declining to do the thing it names would be
            // a worse answer than the refusal it replaced.
            //
            // `Chdir` (12) is decoded
            // and routed now -- see the arm below -- because it is the call the
            // measurements found actually moving a real program's working
            // directory: `git status --short` issues one and forks nothing at
            // all, and `bash -c 'cd ... && ...'` issues one too. Leaving it
            // undecoded meant the kernel moved the host working directory while
            // this field stayed at the launch directory, and every later
            // relative path resolved against the wrong anchor.
            //
            // Public `getcwd` arrives through the armed interposer. The
            // overlay verifies this field against the pinned directory before
            // the supervisor copies the answer to the caller.
            RoutedEffect::ChangedCwd(fd) => {
                let state = context.fds.get(&fd).ok_or_else(|| {
                    error(
                        ErrorKind::InvalidState,
                        "supervisor.routing",
                        "a routed fchdir succeeded on a descriptor that is no longer bound",
                    )
                })?;
                let logical = state
                    .logical_path
                    .clone()
                    .filter(|p| p.is_absolute())
                    .ok_or_else(|| {
                        error(
                            ErrorKind::InvalidState,
                            "supervisor.routing",
                            "a routed fchdir succeeded on a descriptor with no absolute \
                             logical path to make the working directory",
                        )
                    })?;
                context.cwd = logical;
            }
            // The `chdir` twin of the arm above, and the checks are the same
            // ones for the same reason -- only the source of the path differs.
            // The namespace resolved this operand through symlink expansion and
            // the logical-root containment check and handed the answer over at
            // `resolve`; what is left here is to refuse a value that cannot be a
            // working directory, because `cwd` is what relative resolution
            // anchors against and a relative one would anchor against itself.
            RoutedEffect::MovedCwd(logical) => {
                if !logical.is_absolute() {
                    return Err(error(
                        ErrorKind::InvalidState,
                        "supervisor.routing",
                        "a routed chdir succeeded with a working directory that is not \
                         an absolute logical path",
                    ));
                }
                context.cwd = logical;
            }
        }
        Ok(())
    }

    fn apply_rewrite(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        registers: &mut umbra_core::RegisterSet,
        physical: &umbra_core::PhysicalOperation,
        original: &FsOp,
    ) -> Result<()> {
        let [target] = physical.paths.as_slice() else {
            return Err(error(
                ErrorKind::UnsupportedCapability,
                "supervisor.rewrite",
                "multi-path rewrites are not supported on this surface",
            ));
        };
        // The prepared operation, not the one the tracee issued: the namespace has
        // already created or copied up the target and cleared create/exclusive, so
        // replacing only the path pointer would re-run stale O_EXCL semantics.
        let _ = original;
        self.service_renewal()?;
        let plan = self.platform.control.prepare_rewrite(
            thread,
            &target.path.0,
            physical.operation.clone(),
        )?;
        for write in &plan.memory_writes {
            self.service_renewal()?;
            self.platform
                .control
                .write_memory(task, write.address, &write.bytes)?;
        }
        self.platform.abi.apply_rewrite(registers, &plan)?;
        self.service_renewal()?;
        self.platform.control.set_registers(thread, registers)
    }

    fn native_operand(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        mut registers: umbra_core::RegisterSet,
        physical: umbra_core::PhysicalOperation,
    ) -> Result<()> {
        self.service_renewal()?;
        let plan = self.platform.control.prepare_local_host(thread, physical)?;
        for write in &plan.memory_writes {
            self.service_renewal()?;
            self.platform
                .control
                .write_memory(task, write.address, &write.bytes)?;
        }
        self.platform.abi.apply_rewrite(&mut registers, &plan)?;
        self.platform.control.set_registers(thread, &registers)?;
        if self.local_host.insert(thread, (task, plan)).is_some() {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.local_host",
                "thread already owns a native completion frame",
            ));
        }
        self.resume_thread(thread)
    }

    fn syscall_exit(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        outcome: OperationOutcome,
    ) -> Result<()> {
        use crate::native_admission::Slot;
        let owner = self
            .native_admission
            .slot
            .entry()
            .filter(|e| e.thread == thread)
            .cloned();
        if let Some(entry) = &owner {
            if entry.task != task || self.process(task)?.context.exec_generation != entry.image {
                return Err(error(
                    ErrorKind::InvalidState,
                    "supervisor.admission",
                    "return identity mismatch",
                ));
            }
            if let Slot::PreparedOwner(_, id) = self.native_admission.slot {
                if self.operations.get(&thread) != Some(&id) {
                    return Err(error(
                        ErrorKind::InvalidState,
                        "supervisor.admission",
                        "return operation mismatch",
                    ));
                }
            }
        } else if self
            .native_admission
            .held
            .iter()
            .any(|e| e.thread == thread)
        {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.admission",
                "held entry returned before admission",
            ));
        }
        if let Err(error) = self.finish_syscall_exit(task, thread, outcome) {
            if owner.is_some() {
                self.native_admission.slot = Slot::Closing;
            }
            return Err(error);
        }
        if owner.is_some() {
            self.native_admission.slot = Slot::Idle;
            self.drive_native_admission()?;
        }
        Ok(())
    }

    fn finish_syscall_exit(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        outcome: OperationOutcome,
    ) -> Result<()> {
        self.track_thread(task, thread, StopReason::SyscallExit)?;
        if let Some(mut pending) = self.local_cwd.remove(&thread) {
            if pending.task != task {
                return Err(error(
                    ErrorKind::InvalidState,
                    "local cwd",
                    "return owner mismatch",
                ));
            }
            if matches!(outcome, OperationOutcome::Success { .. }) {
                if let Some((fd, expected)) = pending.descriptor {
                    let valid = matches!(self.platform.control.inspect_descriptor(thread, fd),
                        Ok(umbra_core::DescriptorInspection::Directory(identity)) if identity == expected);
                    if !valid {
                        pending.logical = None;
                    }
                }
                if let Some(path) = pending.logical {
                    self.process_mut(task)?.context.cwd = path;
                    self.unverified_cwd.remove(&task);
                } else {
                    self.unverified_cwd.insert(task);
                }
            }
            return self.resume_thread(thread);
        }

        if let Some((owner, _frame)) = self.local_host.remove(&thread) {
            if owner != task || self.operations.contains_key(&thread) {
                return Err(error(
                    ErrorKind::InvalidState,
                    "supervisor.local_host",
                    "native completion ownership mismatch",
                ));
            }
            // The kernel return registers, including errno/carry, stand untouched.
            return self.resume_thread(thread);
        }
        let Some(id) = self.operations.remove(&thread) else {
            // An exit for a call we never intercepted: nothing was rewritten, so
            // the kernel result stands as-is.
            return self.resume_thread(thread);
        };
        #[cfg(feature = "descriptor-work")]
        umbra_overlay::descriptor_mark(&format!("exit {id:?}"));
        self.capture_local_open(task, thread, id, &outcome)?;
        self.service_renewal()?;
        self.namespace.observe_result(id, &outcome)?;
        self.service_renewal()?;
        match outcome {
            OperationOutcome::Success { .. } => {
                self.namespace.commit(id)?;
                #[cfg(feature = "descriptor-work")]
                umbra_overlay::descriptor_mark(&format!("commit {id:?}"));
                // After the commit, deliberately: the descriptor table must not
                // record a binding for a transaction that failed to commit, and a
                // failed commit stops the run before the tracee sees either.
                self.apply_routed_effect(task, thread, &outcome)?;
            }
            // A kernel errno is an observed syscall outcome, not an interception
            // failure: reconcile the transaction and let the tracee see it.
            // `KernelRefused` is what makes the namespace agree — it names the
            // observed fact instead of synthesising an interception failure, so
            // the namespace reconciles instead of poisoning, the `resume_thread`
            // below is reached, and the tracee's own return register, already
            // carrying the kernel's errno, stands
            // ([#53](https://github.com/invakid404/umbra/issues/53)). No register
            // work is needed here: the rewritten syscall executed, unlike the
            // `Deny` path above, where nothing ran and the result is emulated.
            OperationOutcome::Failure(errno) => {
                self.namespace
                    .abort(id, &AbortReason::KernelRefused(errno))?;
                self.apply_routed_effect(task, thread, &outcome)?;
            }
        }
        self.resume_thread(thread)
    }

    fn capture_local_open(
        &mut self,
        task: TaskId,
        thread: ThreadId,
        id: OperationId,
        outcome: &OperationOutcome,
    ) -> Result<()> {
        if let Some(pending) = self.local_open.remove(&thread) {
            if pending.task != task || pending.operation != id {
                return Err(error(
                    ErrorKind::InvalidState,
                    "local open",
                    "return owner mismatch",
                ));
            }
            if let OperationOutcome::Success { return_value } = outcome {
                let fd = umbra_core::TracedFd(i32::try_from(*return_value).map_err(|_| {
                    error(
                        ErrorKind::InvalidState,
                        "local open",
                        "invalid returned descriptor",
                    )
                })?);
                self.local_descriptors.entry(task).or_default().remove(&fd);
                if let Some(object) = pending.provenance.directory {
                    match self.platform.control.inspect_descriptor(thread, fd) {
                        Ok(umbra_core::DescriptorInspection::Directory(identity)) => {
                            self.local_descriptors.entry(task).or_default().insert(
                                fd,
                                crate::local_descriptors::Record {
                                    identity,
                                    descriptor: umbra_core::FdState {
                                        filesystem: None,
                                        object,
                                        logical_path: Some(pending.provenance.logical_path),
                                        directory: true,
                                        flags: pending.flags,
                                        offset: 0,
                                    },
                                },
                            );
                        }
                        result => eprintln!(
                            "umbra: directory identity capture unavailable for {}: {result:?}",
                            fd.0
                        ),
                    }
                }
            }
        }
        Ok(())
    }

    fn service_renewal(&mut self) -> Result<()> {
        renew_due(
            &mut *self.namespace,
            &mut self.renew_at,
            self.budget.as_ref().map(|b| b.renew_after),
        )
        .inspect_err(|_| {
            self.poisoned = true;
            self.state.lifecycle = RunLifecycle::RecoveryRequired;
        })
    }

    fn resume_thread(&mut self, thread: ThreadId) -> Result<()> {
        self.resume_checked(ResumeCommand {
            thread,
            mode: ResumeMode::Syscall,
            signal: None,
        })
    }

    fn resume_checked(&mut self, command: ResumeCommand) -> Result<()> {
        self.service_renewal()?;
        if self.poisoned {
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.resume",
                "refusing to resume a poisoned run",
            ));
        }
        self.platform.control.resume(command)
    }

    /// What a new child keeps of its parent's routed descriptors, and the open
    /// file descriptions it shares with it.
    ///
    /// `track_process` has already cloned the parent's table into the child.
    /// A spawned image drops the close-on-exec entries first, because XNU's
    /// `posix_spawn` execs the new image through `fdt_exec`, which closes them,
    /// and this child arrives as a `Child` event rather than an `Exec` (#189).
    /// Every entry left then refers to its parent's description, as XNU's
    /// `fdt_fork` shares `fp_glob` (#172 for fork, #190 for spawn).
    ///
    /// `Vfork` is never constructed by a backend today; it is handled as fork,
    /// which is vfork's descriptor semantics. `Clone` is refused before this is
    /// reached (see the `Child` arm).
    fn inherit_descriptors(
        &mut self,
        parent: TaskId,
        child: TaskId,
        kind: umbra_core::ChildKind,
    ) -> Result<()> {
        let context = &mut self.process_mut(child)?.context;
        if kind == umbra_core::ChildKind::Spawn {
            Self::sweep_close_on_exec(context);
        }
        let generation = context.exec_generation;
        let inherited = context.fds.keys().copied().collect::<Vec<_>>();
        self.namespace.inherit_listings(
            parent,
            generation,
            &self.state.processes.processes[&child].context,
        );
        for fd in inherited {
            self.ofds
                .share((parent, fd), (child, fd))
                .map_err(ofd_error)?;
        }
        Ok(())
    }

    /// Drop every close-on-exec descriptor from `context`, returning their
    /// numbers so the caller can release what they referred to.
    fn sweep_close_on_exec(context: &mut ProcessContext) -> Vec<umbra_core::TracedFd> {
        let swept = context
            .fds
            .iter()
            .filter(|(_, fd)| fd.flags.close_on_exec)
            .map(|(number, _)| *number)
            .collect::<Vec<_>>();
        context.fds.retain(|_, fd| !fd.flags.close_on_exec);
        swept
    }

    fn track_process(&mut self, task: TaskId, parent: Option<TaskId>) {
        self.namespace.inherit_routed_directory(task, parent);
        self.publish_process(task, parent);
    }

    fn publish_process(&mut self, task: TaskId, parent: Option<TaskId>) {
        let budget = self.budget.clone();
        let inherited = parent
            .and_then(|p| self.state.processes.processes.get(&p))
            .map(|p| p.context.clone());
        let context = match inherited {
            // A child starts from a clone of the parent's logical context; the
            // `Child` arm then drops what a spawn does not inherit and makes every
            // remaining descriptor share its parent's open file description
            // (`inherit_descriptors`), so the cloned offsets are views, not copies.
            Some(mut context) => {
                context.task = task;
                context.parent = parent;
                context
            }
            None => ProcessContext {
                task,
                parent,
                architecture: budget
                    .as_ref()
                    .map(|b| b.architecture.clone())
                    .unwrap_or(umbra_core::Architecture::Unsupported("unnegotiated".into())),
                abi: budget.as_ref().map(|b| b.abi.clone()).unwrap_or_default(),
                exec_generation: 0,
                cwd: budget
                    .as_ref()
                    .map(|b| b.cwd.clone())
                    .unwrap_or_else(|| umbra_core::BytePath::new(b"/".to_vec()).expect("root")),
                root: umbra_core::BytePath::new(b"/".to_vec()).expect("root"),
                fds: Default::default(),
            },
        };
        self.state.processes.processes.insert(
            task,
            ProcessState {
                context,
                children: Default::default(),
                threads: Default::default(),
                mappings: Vec::new(),
                breakpoints: Default::default(),
                child_capture: ChildCaptureState::Armed,
                lifecycle: ProcessLifecycle::Stopped,
            },
        );
    }

    fn track_thread(&mut self, task: TaskId, thread: ThreadId, reason: StopReason) -> Result<()> {
        if !self.state.processes.processes.contains_key(&task) {
            // A stop for a task we never captured means descendant capture was
            // missed; that is exactly the condition that must not be resumed.
            return Err(error(
                ErrorKind::InvalidState,
                "supervisor.track_thread",
                "event for an uncaptured task",
            ));
        }
        let process = self.process_mut(task)?;
        process.lifecycle = ProcessLifecycle::Stopped;
        process
            .threads
            .entry(thread)
            .or_insert_with(|| ThreadState {
                thread,
                stop_reason: None,
                current_syscall: None,
                scratch: None,
                saved_instruction: None,
                saved_registers: None,
            })
            .stop_reason = Some(reason);
        Ok(())
    }

    fn process(&self, task: TaskId) -> Result<&ProcessState> {
        self.state.processes.processes.get(&task).ok_or_else(|| {
            error(
                ErrorKind::InvalidState,
                "supervisor.process",
                "unknown supervised task",
            )
        })
    }

    fn process_mut(&mut self, task: TaskId) -> Result<&mut ProcessState> {
        self.state
            .processes
            .processes
            .get_mut(&task)
            .ok_or_else(|| {
                error(
                    ErrorKind::InvalidState,
                    "supervisor.process",
                    "unknown supervised task",
                )
            })
    }

    /// Root process outcome, once observed.
    pub fn root_status(&self) -> Option<ExitStatus> {
        self.root_status
    }

    /// Number of supervised processes observed exiting.
    pub fn processes_exited(&self) -> u64 {
        self.exited
    }

    /// Whether a failure has made further resumes unsafe.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Terminate the whole supervised tree and reap it.
    ///
    /// Returns the platform's preliminary termination result. Final shutdown
    /// inventory and parent collection are still required before releasing writer
    /// authority; this result alone cannot establish closure.
    pub fn terminate_tree(&mut self, policy: TerminationPolicy) -> Result<()> {
        if self
            .budget
            .as_ref()
            .and_then(|budget| budget.descriptor_floor)
            .is_none()
        {
            // Cancellation ends volatile admission before disposing of the tree.
            // Leave the prepared call with the overlay. Only confirmed managed
            // cleanup can settle an interrupted local call at finish.
            self.native_admission.slot = crate::native_admission::Slot::Closing;
            self.native_admission.held.clear();
        }
        self.filesystem_queries.clear();
        self.device_open.clear();
        let Some(process) = self.state.processes.root else {
            return Ok(());
        };
        self.state.lifecycle = RunLifecycle::Stopping;
        self.platform.control.terminate(process, policy)?;
        self.live = 0;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use umbra_core::*;
    use umbra_overlay::{NamespaceResolver, NamespaceSession};
    use umbra_platform::{PlatformSession, SyscallAbi, TraceBackend};

    include!("shutdown_journal_tests.rs");
    include!("readlink_tests.rs");

    struct Fake;
    impl TraceBackend for Fake {
        fn prepare_spawn_directories(
            &mut self,
            message: umbra_core::SpawnDirectories,
        ) -> Result<()> {
            assert!(!message.paths.is_empty());
            if message.paths[0].original == b"/fail-prepare" {
                return Err(ofd_error("forced preparation failure"));
            }
            Ok(())
        }
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            panic!("renewal failure must precede memory read")
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("unexpected syscall copyout in this test")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            unreachable!()
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            Ok(())
        }
    }
    impl TraceControl for Fake {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for Fake {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            unreachable!()
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            unreachable!()
        }
    }
    impl NamespaceResolver for Fake {
        fn starting_directory(
            &mut self,
            context: &ProcessContext,
            name: &BytePath,
            _previous: Option<&umbra_overlay::StartingDirectory>,
        ) -> Result<umbra_overlay::StartLookup> {
            let logical = if name.is_absolute() {
                name.clone()
            } else {
                assert_eq!(context.cwd.as_bytes(), b"/new");
                BytePath::new([b"/new/".as_slice(), name.as_bytes()].concat())?
            };
            // A second lookup of the canonical name sees the replacement.
            let id = umbra_core::ObjectId(if logical.as_bytes() == b"/replaced" {
                Uuid::new_v4()
            } else {
                Uuid::nil()
            });
            Ok(umbra_overlay::StartLookup::Found(
                umbra_overlay::StartingDirectory {
                    physical: umbra_core::PhysicalPath(logical.clone()),
                    logical,
                    object: id,
                    kernel_object: id,
                    ancestors: None,
                },
            ))
        }
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            unreachable!()
        }
    }
    impl NamespaceSession for Fake {
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            unreachable!()
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            unreachable!()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            unreachable!()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            Err(UmbraError::new(
                ErrorKind::LeaseLost,
                "test",
                "renewal failed",
            ))
        }
    }
    #[derive(Clone)]
    struct Pace(
        std::sync::Arc<std::sync::Mutex<Vec<usize>>>,
        OperationOutcome,
        bool,
        /// The platform call that carried each copy.
        std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    );
    impl Pace {
        fn copy(&mut self, call: &'static str, addr: u64, data: &[u8]) -> Result<()> {
            assert_eq!(addr, 4096);
            assert_eq!(data, &[123; 4097]);
            self.0.lock().unwrap().push(data.len());
            self.3.lock().unwrap().push(call);
            if self.2 {
                return Err(error(ErrorKind::Io, "test.write", "failed write"));
            }
            Ok(())
        }
    }
    impl TraceBackend for Pace {
        fn prepare_spawn_directories(
            &mut self,
            message: umbra_core::SpawnDirectories,
        ) -> Result<()> {
            assert!(!message.paths.is_empty());
            if message.paths[0].original == b"/fail-prepare" {
                return Err(ofd_error("forced preparation failure"));
            }
            Ok(())
        }
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            panic!("renewal failure must precede memory read")
        }
        fn write_memory(&mut self, _: TaskId, addr: u64, data: &[u8]) -> Result<()> {
            self.copy("write", addr, data)
        }
        fn copyout_memory(&mut self, _: TaskId, addr: u64, data: &[u8]) -> Result<()> {
            self.copy("copyout", addr, data)
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            Ok(())
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            Ok(())
        }
    }
    impl TraceControl for Pace {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for Pace {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            unreachable!()
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, reply: &EmulatedResult) -> Result<()> {
            assert_eq!(reply.outcome, self.1);
            self.0
                .lock()
                .unwrap()
                .push(reply.memory_writes.iter().map(|w| w.bytes.len()).sum());
            Ok(())
        }
    }
    impl NamespaceResolver for Pace {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            Ok(ResolvedAction::Emulate(EmulatedResult {
                outcome: self.1.clone(),
                memory_writes: if matches!(self.1, OperationOutcome::Success { return_value: 4097 })
                {
                    vec![MemoryWrite {
                        address: 4096,
                        bytes: vec![123; 4097],
                    }]
                } else {
                    vec![]
                },
            }))
        }
    }
    impl NamespaceSession for Pace {
        fn prepare(&mut self, id: OperationId, action: &ResolvedAction) -> Result<PreparedAction> {
            Ok(PreparedAction {
                operation_id: id,
                action: action.clone(),
                local_open: None,
            })
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            unreachable!()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            unreachable!()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            Err(UmbraError::new(
                ErrorKind::LeaseLost,
                "test",
                "renewal failed",
            ))
        }
    }
    fn pace_dispatch(abi: &str, routed: bool) -> Vec<usize> {
        pace_answer(
            abi,
            routed,
            OperationOutcome::Success { return_value: 4097 },
            false,
            None,
        )
    }
    fn pace_answer(
        abi: &str,
        routed: bool,
        outcome: OperationOutcome,
        fail_write: bool,
        offset: Option<u64>,
    ) -> Vec<usize> {
        pace_copies(abi, routed, outcome, fail_write, offset).0
    }
    /// The bytes sent, then the platform call that carried each copy.
    fn pace_copies(
        abi: &str,
        routed: bool,
        outcome: OperationOutcome,
        fail_write: bool,
        offset: Option<u64>,
    ) -> (Vec<usize>, Vec<&'static str>) {
        let mut s = supervisor();
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let backend = Pace(log.clone(), outcome, fail_write, calls.clone());
        s.platform.control = Box::new(backend.clone());
        s.platform.abi = Box::new(backend.clone());
        s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(backend));
        let mut b = routed_budget(100);
        b.routed_chdir = routed;
        b.abi = abi.into();
        s.budget = Some(b);
        let context = s.process(task(1)).unwrap().context.clone();
        let result = s.finish_entry(
            task(1),
            ThreadId(task(1).0),
            stat_registers(3, 0),
            FsOp::Read {
                fd: TracedFd(4096),
                length: 4097,
                offset,
            },
            context,
            false,
            routed,
            None,
        );
        assert_eq!(result.is_err(), fail_write);
        let answer = log.lock().unwrap().clone();
        let calls = calls.lock().unwrap().clone();
        println!("routed: {abi} routed={routed} bytes={answer:?} copies={calls:?}");
        (answer, calls)
    }
    #[test]
    fn routed_pace_abi() {
        let abi = umbra_platform::dirents::DARWIN_ARM64_ABI;
        assert_eq!(
            pace_answer(
                abi,
                true,
                OperationOutcome::Success { return_value: 0 },
                false,
                None
            ),
            [0]
        );
        assert_eq!(
            pace_answer(
                abi,
                true,
                OperationOutcome::Failure(umbra_core::Errno(14)),
                false,
                None
            ),
            [0]
        );
        assert_eq!(
            pace_answer(
                abi,
                true,
                OperationOutcome::Success { return_value: 4097 },
                true,
                None
            ),
            [4097]
        );
        assert_eq!(
            pace_answer(
                abi,
                true,
                OperationOutcome::Success { return_value: 4097 },
                false,
                Some(0)
            ),
            [4097, 4097]
        );
        for abi in ["darwin-arm64-abi-v2", "other"] {
            assert_eq!(pace_dispatch(abi, true), [4097, 4097]);
        }
        assert_eq!(
            pace_dispatch(umbra_platform::dirents::DARWIN_ARM64_ABI, false),
            [4097, 4097]
        );
        // A routed sequential read's bytes go in one copy that respects the
        // destination's protection, like a positioned read's.
        let (_, calls) = pace_copies(
            umbra_platform::dirents::DARWIN_ARM64_ABI,
            true,
            OperationOutcome::Success { return_value: 4097 },
            false,
            None,
        );
        assert_eq!(calls, ["copyout"], "routed: sequential read copies");
    }
    /// Every other caller keeps the copy it had, and that copy's errors.
    #[test]
    fn routed_read_copy_modes() {
        let darwin = umbra_platform::dirents::DARWIN_ARM64_ABI;
        for (abi, routed, offset, call) in [
            (darwin, false, None, "write"),
            ("other", true, None, "write"),
            (darwin, false, Some(0), "copyout"),
            (darwin, true, Some(0), "copyout"),
        ] {
            for fail in [false, true] {
                let (_, calls) = pace_copies(
                    abi,
                    routed,
                    OperationOutcome::Success { return_value: 4097 },
                    fail,
                    offset,
                );
                assert_eq!(calls, [call], "routed: {abi} {routed} {offset:?}");
            }
        }
        println!("routed: routed_read_copy_modes verified");
    }
    #[test]
    fn routed_pace_request_bytes() {
        assert_eq!(
            pace_dispatch(umbra_platform::dirents::DARWIN_ARM64_ABI, true),
            [4097, 0]
        );
    }
    fn task(id: u64) -> TaskId {
        TaskId(TaskIdentity {
            native_id: id,
            generation: 1,
        })
    }
    fn supervisor() -> Supervisor {
        let mut s = Supervisor::with_namespace(
            RunId(Uuid::new_v4()),
            PlatformSession {
                control: Box::new(Fake),
                abi: Box::new(Fake),
            },
            Box::new(Fake),
            None,
        );
        s.track_process(task(1), None);
        s.state.processes.root = Some(ProcessHandle(task(1)));
        s.live = 1;
        s.state.lifecycle = RunLifecycle::Running;
        s
    }

    /// A platform whose only working calls are register reads, returning a
    /// fixed set, and resumes. Polls stay unreachable.
    struct ReadsRegisters(RegisterSet);
    impl TraceBackend for ReadsRegisters {
        fn prepare_spawn_directories(&mut self, _: umbra_core::SpawnDirectories) -> Result<()> {
            unreachable!()
        }
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            Ok(self.0.clone())
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            unreachable!()
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            Ok(())
        }
    }
    impl TraceControl for ReadsRegisters {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }

    fn stat_registers(number: u64, flags: u64) -> RegisterSet {
        let mut bytes = vec![0; 272];
        bytes[16 * 8..17 * 8].copy_from_slice(&number.to_le_bytes());
        bytes[3 * 8..4 * 8].copy_from_slice(&flags.to_le_bytes());
        RegisterSet::new(Architecture::Aarch64, bytes).unwrap()
    }

    fn stat_at(dir: DirRef) -> FsOp {
        FsOp::Stat {
            dir,
            path: BytePath::new(b"seed.txt".to_vec()).unwrap(),
            follow: true,
        }
    }

    /// Task 1's thread owns a pending stat; task 2's thread is held behind it
    /// with `end` as its bound and stopped at a call entry.
    fn held_stat(end: Instant) -> (Supervisor, ThreadId, OperationId) {
        let mut s = supervisor();
        s.track_process(task(2), Some(task(1)));
        let (owner, held) = (ThreadId(task(1).0), ThreadId(task(2).0));
        s.process_mut(task(2)).unwrap().threads.insert(
            held,
            ThreadState {
                thread: held,
                stop_reason: Some(StopReason::SyscallEntry),
                current_syscall: None,
                scratch: None,
                saved_instruction: None,
                saved_registers: None,
            },
        );
        let id = OperationId(Uuid::new_v4());
        s.operations.insert(owner, id);
        s.stat_owner = Some((task(1), owner, id, false));
        let context = s.process(task(2)).unwrap().context.clone();
        s.held_stat = Some(HeldStat {
            task: task(2),
            thread: held,
            registers: stat_registers(470, 0),
            operation: stat_at(DirRef::Cwd),
            context,
            routing: Some(RoutedRequest::default()),
            mutation: false,
            stat_buffer: None,
            end,
        });
        (s, owner, id)
    }

    fn owner_return(owner: ThreadId) -> TraceEvent {
        TraceEvent::SyscallExit {
            task: task(1),
            thread: owner,
            outcome: OperationOutcome::Success { return_value: 0 },
        }
    }

    fn assert_held_refusal(s: &Supervisor, result: Result<()>, reason: &str) {
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains(&format!("pending stat: {reason}")),
            "{error}"
        );
        assert!(s.poisoned && s.held_stat.is_none());
    }

    #[test]
    fn held_stat_owner_needs_routed_nfs_persistence() {
        let mut s = supervisor();
        // The four run modes from `run_budget`: only interposition with NFS
        // persistence may hold. Local development with interposition has a
        // descriptor floor too, and must still answer as master does.
        for (floor, nfs, holds) in [
            (None, false, false),
            (Some(100), false, false),
            (None, true, false),
            (Some(100), true, true),
        ] {
            let mut budget = routed_budget(100);
            budget.descriptor_floor = floor;
            budget.routed_chdir = floor.is_some() && nfs;
            budget.local_descriptors = floor.is_none() && !nfs;
            s.budget = Some(budget);
            assert_eq!(
                s.measured_stat(false, &stat_at(DirRef::Cwd), &stat_registers(470, 0)),
                holds
            );
        }
    }

    #[test]
    fn held_stat_only_the_measured_stat_may_be_pending() {
        let mut s = supervisor();
        s.budget = Some(routed_budget(100));
        s.budget.as_mut().unwrap().routed_chdir = true;
        let registers = stat_registers(470, 0);
        assert!(s.measured_stat(false, &stat_at(DirRef::Cwd), &registers));
        // No-follow (0x20) is measured too (#520).
        assert!(s.measured_stat(false, &stat_at(DirRef::Cwd), &stat_registers(470, 0x20)));
        // Every other call shape stays outside.
        assert!(!s.measured_stat(true, &stat_at(DirRef::Cwd), &registers));
        assert!(!s.measured_stat(false, &stat_at(DirRef::Fd(TracedFd(3))), &registers));
        assert!(!s.measured_stat(false, &stat_at(DirRef::Cwd), &stat_registers(469, 0)));
        assert!(!s.measured_stat(false, &stat_at(DirRef::Cwd), &stat_registers(470, 0x10)));
        assert!(!s.measured_stat(false, &FsOp::Close { fd: TracedFd(4096) }, &registers));
    }

    #[test]
    fn held_stat_refusal_names_the_rule() {
        let refusal = || {
            error(
                ErrorKind::InvalidState,
                "overlay",
                "transaction pending or recovery required",
            )
        };
        let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
        s.held_stat = None;
        s.poll_end = Some(Instant::now() + Duration::from_secs(60));
        let mut budget = routed_budget(100);
        budget.routed_chdir = true;
        s.budget = Some(budget);
        let stat = FsOp::Stat {
            dir: DirRef::Fd(TracedFd(4096)),
            path: BytePath::new(b"seed.txt".to_vec()).unwrap(),
            follow: false,
        };
        let detail = call_detail(&stat, &stat_registers(470, 0x20));
        assert_eq!(detail, "470 (directory descriptor 4096, flags 0x20)");
        s.pending_call = Some((task(1), owner, id, detail));
        // The stat's own process is not held.
        let named = s.name_pending_pair(refusal(), task(1), &stat_registers(344, 0), false);
        assert_eq!(
            named.context,
            "transaction pending or recovery required; pending call 470 (directory descriptor 4096, flags 0x20), new entry call 344, same process; outside the held case: same process"
        );
        // Another kind of pending call is outside the held case.
        s.stat_owner = None;
        let access = FsOp::Access {
            dir: DirRef::Cwd,
            path: BytePath::new(b"seed.txt".to_vec()).unwrap(),
            mode: umbra_core::AccessMode {
                read: true,
                write: false,
                execute: false,
            },
            flags: umbra_core::AccessFlags {
                effective_ids: false,
                follow: true,
            },
        };
        s.pending_call = Some((
            task(1),
            owner,
            id,
            call_detail(&access, &stat_registers(466, 0)),
        ));
        let named = s.name_pending_pair(refusal(), task(2), &stat_registers(470, 0), false);
        assert_eq!(
            named.context,
            "transaction pending or recovery required; pending call 466 (directory current, flags 0x0), new entry call 470, different processes; outside the held case: the pending call is not the measured stat"
        );
        // A check that runs before the hold says so.
        let named = s.name_pending_pair(refusal(), task(2), &stat_registers(0x554d_4252, 0), true);
        assert!(
            named
                .context
                .ends_with("different processes; outside the held case: before the hold"),
            "{}",
            named.context
        );
        // Local development with interposition has a descriptor floor but no
        // hold: its refusal stays as it was.
        s.budget.as_mut().unwrap().routed_chdir = false;
        let named = s.name_pending_pair(refusal(), task(2), &stat_registers(470, 0), false);
        assert_eq!(named.context, "transaction pending or recovery required");
    }

    fn existence(dir: DirRef, bits: u32) -> FsOp {
        FsOp::Access {
            dir,
            path: BytePath::new(b"seed.txt".to_vec()).unwrap(),
            mode: umbra_core::AccessMode {
                read: bits & 4 != 0,
                write: bits & 2 != 0,
                execute: bits & 1 != 0,
            },
            flags: umbra_core::AccessFlags {
                effective_ids: true,
                follow: false,
            },
        }
    }

    #[test]
    fn held_stat_access_only_the_measured_check_may_be_pending() {
        let mut s = supervisor();
        s.budget = Some(routed_budget(100));
        s.budget.as_mut().unwrap().routed_chdir = true;
        let check = existence(DirRef::Cwd, 0);
        let registers = stat_registers(466, 0x30);
        assert!(s.measured_stat(false, &check, &registers));
        assert!(!s.measured_stat(true, &check, &registers));
        for bits in 1..8 {
            assert!(!s.measured_stat(false, &existence(DirRef::Cwd, bits), &registers));
        }
        for flags in [0, 0x10, 0x20] {
            assert!(!s.measured_stat(false, &check, &stat_registers(466, flags)));
        }
        assert!(!s.measured_stat(false, &existence(DirRef::Fd(TracedFd(3)), 0), &registers));
        assert!(!s.measured_stat(false, &check, &stat_registers(470, 0)));
        assert!(!s.measured_stat(false, &stat_at(DirRef::Cwd), &registers));
        s.budget.as_mut().unwrap().routed_chdir = false;
        assert!(!s.measured_stat(false, &check, &registers));
    }

    #[test]
    fn held_stat_access_outside_the_hold_keeps_its_refusal() {
        let end = Instant::now() + Duration::from_secs(60);
        let set = |access: bool| {
            let (mut s, owner, id) = held_stat(end);
            s.held_stat = None;
            s.stat_owner = Some((task(1), owner, id, access));
            let mut budget = routed_budget(100);
            budget.routed_chdir = true;
            s.budget = Some(budget);
            s.poll_end = Some(end);
            let detail = call_detail(&existence(DirRef::Cwd, 0), &stat_registers(466, 0x30));
            s.pending_call = Some((task(1), owner, id, detail));
            s
        };
        let named = |s: &Supervisor, from: u32, early: bool| {
            let refusal = error(
                ErrorKind::InvalidState,
                "overlay",
                "transaction pending or recovery required",
            );
            s.name_pending_pair(refusal, task(from.into()), &stat_registers(344, 0), early)
                .context
        };
        const HEAD: &str = "transaction pending or recovery required; pending call 466 (directory current, flags 0x30), new entry call 344, ";
        const TAIL: &str = "; outside the held case: the pending call is not the measured stat";
        // The check's own process.
        let s = set(true);
        assert_eq!(s.hold_end(task(2)), Some(end));
        assert_eq!(named(&s, 1, false), format!("{HEAD}same process{TAIL}"));
        // No poll bound.
        let mut s = set(true);
        s.poll_end = None;
        assert_eq!(
            named(&s, 2, false),
            format!("{HEAD}different processes{TAIL}")
        );
        // A descriptor effect in flight, at the binding and at the fstatfs
        // query, which asks the overlay itself.
        let mut s = set(true);
        let (operation, context) = routed_fstatfs(&mut s);
        s.budget.as_mut().unwrap().routed_chdir = true;
        s.routed
            .insert(ThreadId(task(2).0), RoutedEffect::Closed(TracedFd(4096)));
        assert_eq!(s.hold_end(task(2)), None);
        assert_eq!(
            named(&s, 2, false),
            format!("{HEAD}different processes{TAIL}")
        );
        let queries = counted_query(&mut s, true);
        let refusal = s
            .filesystem_query(
                task(2),
                ThreadId(task(2).0),
                &mut stat_registers(346, 0),
                &context,
                &operation,
            )
            .unwrap_err();
        assert_eq!(
            refusal.context,
            format!("{HEAD}different processes{TAIL}").replace("entry call 344", "entry call 346")
        );
        assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(s.held_stat.is_none());
        // A check that runs before the hold.
        assert_eq!(
            named(&s, 2, true),
            format!("{HEAD}different processes; outside the held case: before the hold")
        );
        // A pending stat still names its own rule.
        let s = set(false);
        assert!(named(&s, 1, false).ends_with("outside the held case: same process"));
    }

    #[test]
    fn held_stat_access_failures_end_the_run_before_any_answer() {
        let wrong = TraceEvent::SyscallExit {
            task: task(1),
            thread: ThreadId(task(8).0),
            outcome: OperationOutcome::Success { return_value: 0 },
        };
        let third = TraceEvent::SyscallEntry {
            task: task(1),
            thread: ThreadId(task(1).0),
            registers: stat_registers(466, 0x30),
        };
        for (event, reason) in [(wrong, "wrong return"), (third, "third entry")] {
            let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
            s.stat_owner = Some((task(1), owner, id, true));
            let result = s.handle_event(event);
            assert_held_refusal(&s, result, reason);
            assert_eq!(s.operations.get(&owner), Some(&id));
        }
        let (mut s, owner, id) = held_stat(Instant::now() - Duration::from_millis(1));
        s.stat_owner = Some((task(1), owner, id, true));
        let result = s.handle_event(owner_return(owner));
        assert_held_refusal(&s, result, "bound expired");
    }

    #[test]
    fn held_stat_any_call_from_another_process() {
        let end = Instant::now() + Duration::from_secs(60);
        let (mut s, owner, id) = held_stat(end);
        s.held_stat = None;
        s.poll_end = Some(end);
        // Whatever the entry's call, another process is held to the bound;
        // the stat's own process is not.
        assert_eq!(s.hold_end(task(2)), Some(end));
        assert_eq!(s.hold_end(task(1)), None);
        // Not with a routed descriptor effect in flight.
        s.routed
            .insert(ThreadId(task(2).0), RoutedEffect::Closed(TracedFd(4096)));
        assert_eq!(s.hold_end(task(2)), None);
        s.routed.clear();
        // Not without a poll bound, and not once the stat's operation is gone.
        s.poll_end = None;
        assert_eq!(s.hold_end(task(2)), None);
        s.poll_end = Some(end);
        s.operations.remove(&owner);
        assert_eq!(s.hold_end(task(2)), None);
        s.operations.insert(owner, id);
        // Not when the pending operation is not a measured stat.
        s.stat_owner = None;
        assert_eq!(s.hold_end(task(2)), None);
    }

    #[test]
    fn held_stat_directory_read_refusals() {
        // A held entry of another call keeps the same refusals.
        for (event, reason) in [
            (None, "wrong return"),
            (
                Some(TraceEvent::SyscallEntry {
                    task: task(1),
                    thread: ThreadId(task(1).0),
                    registers: stat_registers(3, 0),
                }),
                "third entry",
            ),
        ] {
            let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
            let held = s.held_stat.as_mut().unwrap();
            held.registers = stat_registers(344, 0);
            held.operation = FsOp::ReadDir {
                fd: TracedFd(4096),
                max_bytes: 8192,
            };
            let event = event.unwrap_or(TraceEvent::SyscallExit {
                task: task(1),
                thread: ThreadId(task(8).0),
                outcome: OperationOutcome::Success { return_value: 0 },
            });
            let result = s.handle_event(event);
            assert_held_refusal(&s, result, reason);
            assert_eq!(s.operations.get(&owner), Some(&id));
        }
    }

    /// Task 2 has a routed descriptor with a filesystem binding.
    fn routed_fstatfs(s: &mut Supervisor) -> (FsOp, ProcessContext) {
        s.budget = Some(routed_budget(100));
        let fd = TracedFd(4096);
        let mut state = bound_fd(b"/seed.txt");
        state.filesystem = Some(FilesystemBinding::overlay(RunId(Uuid::from_u128(1))));
        open_routed(s, task(2), fd, state);
        (
            FsOp::FstatFs { fd },
            s.process(task(2)).unwrap().context.clone(),
        )
    }

    #[test]
    fn held_stat_holds_a_routed_fstatfs() {
        // Another process's fstatfs on a routed descriptor waits behind the
        // measured stat instead of meeting the overlay's early refusal (#520).
        let end = Instant::now() + Duration::from_secs(60);
        let (mut s, _, _) = held_stat(end);
        s.held_stat = None;
        s.poll_end = Some(end);
        let (operation, context) = routed_fstatfs(&mut s);
        let mut registers = stat_registers(346, 0);
        let thread = ThreadId(task(2).0);
        let result = s.filesystem_query(task(2), thread, &mut registers, &context, &operation);
        assert!(result.is_ok(), "{result:?}");
        let held = s.held_stat.as_ref().expect("the fstatfs is held");
        assert_eq!((held.task, held.thread, held.end), (task(2), thread, end));
        assert!(matches!(
            held.operation,
            FsOp::FstatFs { fd: TracedFd(4096) }
        ));
        // The bound of the poll that delivered it is never extended.
        let (mut s, _, _) = held_stat(end);
        s.held_stat = None;
        s.poll_end = Some(Instant::now() - Duration::from_millis(1));
        let (operation, context) = routed_fstatfs(&mut s);
        let result = s.filesystem_query(task(2), thread, &mut registers, &context, &operation);
        let error = result.unwrap_err().to_string();
        assert!(error.contains("pending stat: bound expired"), "{error}");
        assert!(s.held_stat.is_none());
    }

    #[test]
    fn held_stat_fstatfs_keeps_the_refusals() {
        // A held fstatfs keeps #524's refusals before it is released.
        for (expired, event, reason) in [
            (false, None, "wrong return"),
            (
                false,
                Some(TraceEvent::SyscallEntry {
                    task: task(1),
                    thread: ThreadId(task(1).0),
                    registers: stat_registers(3, 0),
                }),
                "third entry",
            ),
            (true, None, "bound expired"),
        ] {
            let end = if expired {
                Instant::now() - Duration::from_millis(1)
            } else {
                Instant::now() + Duration::from_secs(60)
            };
            let (mut s, owner, id) = held_stat(end);
            let held = s.held_stat.as_mut().unwrap();
            held.registers = stat_registers(346, 0);
            held.operation = FsOp::FstatFs { fd: TracedFd(4096) };
            let event = event.unwrap_or(if expired {
                owner_return(owner)
            } else {
                TraceEvent::SyscallExit {
                    task: task(1),
                    thread: ThreadId(task(8).0),
                    outcome: OperationOutcome::Success { return_value: 0 },
                }
            });
            let result = s.handle_event(event);
            assert_held_refusal(&s, result, reason);
            assert_eq!(s.operations.get(&owner), Some(&id));
        }
    }

    /// A namespace that counts filesystem queries and answers each one with
    /// the overlay's pending-operation refusal, or with a marker error.
    struct CountedQuery(Arc<std::sync::atomic::AtomicUsize>, bool);
    impl NamespaceResolver for CountedQuery {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            unreachable!()
        }
    }
    impl NamespaceSession for CountedQuery {
        fn filesystem_metadata_capabilities(&self) -> &'static [&'static str] {
            &[umbra_core::capabilities::NAMESPACE_FILESYSTEM_METADATA_V1]
        }
        fn filesystem_metadata(
            &mut self,
            _: &ProcessContext,
            _: &FsOp,
            _: FilesystemQueryToken,
        ) -> Result<std::result::Result<FilesystemReply, Errno>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(if self.1 {
                error(
                    ErrorKind::InvalidState,
                    "overlay",
                    "transaction pending or recovery required",
                )
            } else {
                error(ErrorKind::Io, "test.provider", "query reached")
            })
        }
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            unreachable!()
        }
        // The owner's measured stat completes before the held fstatfs.
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            Ok(())
        }
        fn commit(&mut self, operation_id: OperationId) -> Result<CommitReceipt> {
            Ok(CommitReceipt {
                operation_id,
                sequence: umbra_core::Sequence(1),
            })
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
    }

    fn counted_query(s: &mut Supervisor, refuse: bool) -> Arc<std::sync::atomic::AtomicUsize> {
        let queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        s.platform.abi = Box::new(FilesystemFault(0, None));
        s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(CountedQuery(
            queries.clone(),
            refuse,
        )));
        queries
    }

    #[test]
    fn held_stat_releases_a_held_fstatfs_once() {
        // The owner's matching return releases a held fstatfs once, into the
        // filesystem query it was held before (#520).
        let end = Instant::now() + Duration::from_secs(60);
        let (mut s, owner, _) = held_stat(end);
        s.held_stat = None;
        s.poll_end = Some(end);
        let (operation, context) = routed_fstatfs(&mut s);
        let mut registers = stat_registers(346, 0);
        let thread = ThreadId(task(2).0);
        let queries = counted_query(&mut s, false);
        s.filesystem_query(task(2), thread, &mut registers, &context, &operation)
            .unwrap();
        assert!(s.held_stat.is_some());
        assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 0);
        s.platform.control = Box::new(ReadsRegisters(stat_registers(346, 0)));
        let error = s.handle_event(owner_return(owner)).unwrap_err().to_string();
        assert!(error.contains("query reached"), "{error}");
        assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(s.held_stat.is_none() && s.stat_owner.is_none());
    }

    #[test]
    fn held_stat_fstatfs_behind_a_descriptor_stat_names_the_rule() {
        // Behind a stat relative to a directory descriptor, another process's
        // fstatfs is not held; its refusal at the query names the hold's rule,
        // not "before the hold" (#520).
        let end = Instant::now() + Duration::from_secs(60);
        let (mut s, owner, id) = held_stat(end);
        s.held_stat = None;
        s.stat_owner = None;
        s.poll_end = Some(end);
        let (operation, context) = routed_fstatfs(&mut s);
        s.budget.as_mut().unwrap().routed_chdir = true;
        let stat = FsOp::Stat {
            dir: DirRef::Fd(TracedFd(4096)),
            path: BytePath::new(b"seed.txt".to_vec()).unwrap(),
            follow: false,
        };
        let detail = call_detail(&stat, &stat_registers(470, 0x20));
        s.pending_call = Some((task(1), owner, id, detail));
        let queries = counted_query(&mut s, true);
        let mut registers = stat_registers(346, 0);
        let result = s.filesystem_query(
            task(2),
            ThreadId(task(2).0),
            &mut registers,
            &context,
            &operation,
        );
        assert_eq!(
            result.unwrap_err().context,
            "transaction pending or recovery required; pending call 470 (directory descriptor 4096, flags 0x20), new entry call 346, different processes; outside the held case: the pending call is not the measured stat"
        );
        assert_eq!(queries.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(s.held_stat.is_none());
    }

    /// An entry of task `id`'s own thread.
    fn entry(id: u64, number: u64) -> TraceEvent {
        TraceEvent::SyscallEntry {
            task: task(id),
            thread: ThreadId(task(id).0),
            registers: stat_registers(number, 0),
        }
    }

    /// A platform, ABI and namespace for one run of the kept entry. Polls answer
    /// from a script, and resuming an answered call queues its return, as the
    /// macOS backend does. `fail` names the one step that fails.
    #[derive(Clone)]
    struct Kept(Arc<std::sync::Mutex<KeptState>>);
    #[derive(Default)]
    struct KeptState {
        polls: std::collections::VecDeque<umbra_platform::EventPoll>,
        log: Vec<String>,
        fail: &'static str,
        /// The fstat64 is held and the close is kept.
        reverse: bool,
    }
    impl Kept {
        fn step(&self, name: &str) -> Result<()> {
            let mut state = self.0.lock().unwrap();
            state.log.push(name.to_owned());
            if state.fail == name {
                return Err(error(ErrorKind::Io, "test", format!("failed {name}")));
            }
            Ok(())
        }
    }
    fn close_registers() -> RegisterSet {
        let mut bytes = vec![0; 272];
        bytes[..8].copy_from_slice(&4_u64.to_le_bytes());
        bytes[128..136].copy_from_slice(&umbra_platform::INTERPOSE_TRAP.to_le_bytes());
        RegisterSet::new(Architecture::Aarch64, bytes).unwrap()
    }
    impl TraceBackend for Kept {
        fn prepare_spawn_directories(&mut self, _: umbra_core::SpawnDirectories) -> Result<()> {
            unreachable!()
        }
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            self.step("poll")?;
            Ok(self.0.lock().unwrap().polls.pop_front().expect("a poll"))
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            self.step("write 2")
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn registers(&mut self, thread: ThreadId) -> Result<RegisterSet> {
            let id = thread.0.native_id;
            self.step(&format!("registers {id}"))?;
            let (changed, reverse) = {
                let state = self.0.lock().unwrap();
                (state.fail == format!("changed {id}"), state.reverse)
            };
            Ok(if changed {
                stat_registers(339, 1)
            } else if (id == 2) != reverse {
                close_registers()
            } else {
                stat_registers(339, 0)
            })
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            Ok(())
        }
        fn resume(&mut self, command: ResumeCommand) -> Result<()> {
            // The held call's first resume answers it and queues its return;
            // the second releases it.
            let id = command.thread.0.native_id;
            let again = self.0.lock().unwrap().log.iter().any(|l| l == "resume 2");
            if id == 2 && again {
                return self.step("release 2");
            }
            self.step(&format!("resume {id}"))?;
            if id == 2 {
                self.0
                    .lock()
                    .unwrap()
                    .polls
                    .push_front(umbra_platform::EventPoll::Event(call_return(2)));
            }
            Ok(())
        }
    }
    impl TraceControl for Kept {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for Kept {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            self.step("decode 3")?;
            let fd = TracedFd(5);
            Ok(Some(if self.0.lock().unwrap().reverse {
                FsOp::Close { fd }
            } else {
                FsOp::Fstat { fd }
            }))
        }
        fn encode_stat(&self, _: &umbra_core::BlobStat) -> Result<Vec<u8>> {
            Ok(vec![0; 8])
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            Ok(())
        }
    }
    impl NamespaceResolver for Kept {
        fn resolve(&mut self, _: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
            assert!(matches!(
                (operation, self.0.lock().unwrap().reverse),
                (FsOp::Close { .. }, false) | (FsOp::Fstat { .. }, true)
            ));
            self.step("resolve 2")?;
            Ok(ResolvedAction::Emulate(EmulatedResult {
                outcome: OperationOutcome::Success { return_value: 0 },
                memory_writes: vec![],
            }))
        }
    }
    impl NamespaceSession for Kept {
        fn renew_writer(&mut self) -> Result<WriterLease> {
            let state = self.0.lock().unwrap();
            let last = state.log.last().map(String::as_str).unwrap_or_default();
            if state.fail.strip_prefix("renewal after ") == Some(last) {
                return Err(error(ErrorKind::LeaseLost, "test", "failed renewal"));
            }
            Ok(WriterLease {
                run_id: RunId(Uuid::nil()),
                writer_id: umbra_core::WriterId("test".into()),
                epoch: umbra_core::LeaseEpoch(1),
                renewal_token: vec![],
                renew_after_millis: 1,
            })
        }
        fn set_routed_request(&mut self, _: RoutedRequest) -> Result<()> {
            Ok(())
        }
        fn routed_stat(&self) -> Result<Option<umbra_core::BlobStat>> {
            Ok(Some(umbra_core::BlobStat {
                object_id: umbra_core::ObjectId(Uuid::nil()),
                kind: umbra_core::ObjectKind::File,
                len: 5,
                link_count: 1,
                mode: 0o644,
                uid: 0,
                gid: 0,
                modified_nanos: 0,
            }))
        }
        fn prepare(&mut self, id: OperationId, action: &ResolvedAction) -> Result<PreparedAction> {
            Ok(PreparedAction {
                operation_id: id,
                action: action.clone(),
                local_open: None,
            })
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            Ok(())
        }
        fn commit(&mut self, operation_id: OperationId) -> Result<CommitReceipt> {
            let first = !self.0.lock().unwrap().log.iter().any(|l| l == "commit 1");
            self.step(if first { "commit 1" } else { "commit 2" })?;
            Ok(CommitReceipt {
                operation_id,
                sequence: umbra_core::Sequence(1),
            })
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
    }

    /// A close through the interposer, from task `id`'s own thread.
    fn close_entry(id: u64) -> TraceEvent {
        TraceEvent::SyscallEntry {
            task: task(id),
            thread: ThreadId(task(id).0),
            registers: close_registers(),
        }
    }
    fn call_return(id: u64) -> TraceEvent {
        TraceEvent::SyscallExit {
            task: task(id),
            thread: ThreadId(task(id).0),
            outcome: OperationOutcome::Success { return_value: 0 },
        }
    }

    /// The root's existence check is pending, task 2's close through the
    /// interposer is held, and task 3's fstat64 arrives; `reverse` swaps the
    /// two calls.
    fn kept_third(
        fail: &'static str,
        reverse: bool,
    ) -> (Supervisor, Kept, OperationId, Result<()>) {
        let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
        s.budget = Some(routed_budget(100));
        s.track_process(task(3), Some(task(1)));
        s.stat_owner = Some((task(1), owner, id, true));
        open_routed(&mut s, task(2), TracedFd(4096), bound_fd(b"/seed.txt"));
        let context = s.process(task(2)).unwrap().context.clone();
        let held = s.held_stat.as_mut().unwrap();
        held.registers = close_registers();
        held.operation = FsOp::Close { fd: TracedFd(4096) };
        held.context = context;
        if reverse {
            held.registers = stat_registers(339, 0);
            held.operation = FsOp::Fstat { fd: TracedFd(4096) };
            held.stat_buffer = Some(Ok(umbra_core::IoBuffer {
                address: 0,
                length: 8,
            }));
        }
        let kept = Kept(Arc::new(std::sync::Mutex::new(KeptState {
            fail,
            reverse,
            ..KeptState::default()
        })));
        s.platform.control = Box::new(kept.clone());
        s.platform.abi = Box::new(kept.clone());
        s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(kept.clone()));
        let third = if reverse {
            close_entry(3)
        } else {
            entry(3, 339)
        };
        let result = s.handle_event(third);
        (s, kept, id, result)
    }

    #[test]
    fn held_stat_third_runs_after_the_held_calls_return() {
        for reverse in [false, true] {
            let (mut s, kept, _, result) = kept_third("", reverse);
            result.unwrap();
            assert!(s.held_stat.is_some() && s.third_entry.is_some());
            assert!(kept.0.lock().unwrap().log.is_empty(), "nothing is answered");
            kept.0
                .lock()
                .unwrap()
                .polls
                .push_back(umbra_platform::EventPoll::Event(call_return(1)));
            s.step().unwrap();
            assert!(s.held_stat.is_none() && s.third_entry.is_some());
            s.step().unwrap();
            assert!(s.third_entry.is_none() && s.stat_owner.is_none() && !s.poisoned);
            // The held close took effect; the held fstat64 changes nothing.
            let fds = &s.process(task(2)).unwrap().context.fds;
            assert_eq!(fds.contains_key(&TracedFd(4096)), reverse);
            let mut steps = vec!["poll", "registers 2", "commit 1", "resume 1", "resolve 2"];
            // Only the held fstat64 writes an answer to the program's memory.
            steps.extend(reverse.then_some("write 2"));
            steps.extend(["resume 2", "poll", "commit 2", "release 2"]);
            steps.extend(["registers 3", "decode 3", "resume 3"]);
            assert_eq!(kept.0.lock().unwrap().log, steps);
        }
    }

    #[test]
    fn held_stat_third_refusal_names_the_calls() {
        const TEXT: &str = "pending stat: third entry while a held call waits for another process's stat return; pending call ";
        const CHECK: &str = "466 (directory current, flags 0x30) from the root process";
        const CLOSE: &str = "interposer operation 4";
        const FSTAT: &str = "339";
        const CLOSING: &str = "interposer operation 4 from a child process";
        const FSTATTING: &str = "339 from a child process";
        // What waits when the entry arrives: the held call; also the kept one;
        // the kept one after the check's return.
        for (reverse, waiting, id, number, pending, held, new, process) in [
            (false, 0, 3, 470, CHECK, CLOSE, "470", "another process"),
            (
                false,
                0,
                1,
                339,
                CHECK,
                CLOSE,
                "339",
                "the pending call's process",
            ),
            (
                false,
                0,
                2,
                339,
                CHECK,
                CLOSE,
                "339",
                "the held call's process",
            ),
            (false, 1, 4, 339, CHECK, CLOSE, "339", "another process"),
            (false, 2, 4, 5, CLOSING, FSTAT, "5", "another process"),
            (
                false,
                2,
                2,
                5,
                CLOSING,
                FSTAT,
                "5",
                "the pending call's process",
            ),
            (
                false,
                2,
                3,
                5,
                CLOSING,
                FSTAT,
                "5",
                "the held call's process",
            ),
            (true, 0, 3, 470, CHECK, FSTAT, "470", "another process"),
            (true, 1, 4, 5, CHECK, FSTAT, "5", "another process"),
            (true, 2, 4, 5, FSTATTING, CLOSE, "5", "another process"),
        ] {
            let (mut s, _, id_, first) = kept_third("", reverse);
            first.unwrap();
            let detail = call_detail(&existence(DirRef::Cwd, 0), &stat_registers(466, 0x30));
            s.pending_call = Some((task(1), ThreadId(task(1).0), id_, detail));
            match waiting {
                0 => s.third_entry = None,
                1 => {}
                _ => s.handle_event(call_return(1)).unwrap(),
            }
            let error = s.handle_event(entry(id, number)).unwrap_err();
            let text = format!("{TEXT}{pending}, held call {held}, new call {new} from {process}");
            assert!(
                error.to_string().contains(&text) && error.context.ends_with(process),
                "{error}"
            );
            assert!(s.poisoned && s.held_stat.is_none() && s.third_entry.is_none());
        }
        // The other refusals keep their text.
        for (poll, reason) in ending_events() {
            let umbra_platform::EventPoll::Event(event) = poll else {
                continue;
            };
            if reason == "third entry" {
                continue;
            }
            let (mut s, _, _, first) = kept_third("", false);
            first.unwrap();
            let error = s.handle_event(event).unwrap_err();
            assert!(
                error.context.ends_with(&format!(
                    "{reason} while a held call waits for another process's stat return"
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn held_stat_third_keeps_only_the_measured_order() {
        type Change = fn(&mut Supervisor);
        let same: Change = |_| {};
        for (what, change, id, number, reason) in [
            // The pending call is a stat, or belongs to a child process.
            (
                "stat",
                (|s| s.stat_owner.as_mut().unwrap().3 = false) as Change,
                3,
                339,
                "third entry",
            ),
            (
                "not root",
                |s| s.state.processes.root = Some(ProcessHandle(task(9))),
                3,
                339,
                "third entry",
            ),
            // The held call is not a close, or not one through the interposer.
            (
                "held fstat",
                |s| {
                    let held = s.held_stat.as_mut().unwrap();
                    held.operation = FsOp::Fstat { fd: TracedFd(4096) };
                    held.registers = stat_registers(339, 0);
                },
                3,
                339,
                "third entry",
            ),
            (
                "direct close",
                |s| s.held_stat.as_mut().unwrap().registers = stat_registers(6, 0),
                3,
                339,
                "third entry",
            ),
            // The entry is another call, or comes from one of the two processes.
            ("stat third", same, 3, 470, "third entry"),
            ("pending process", same, 1, 339, "third entry"),
            ("held process", same, 2, 339, "third entry"),
            // An fstat64 is held, and the entry is another interposer call.
            (
                "another interposer call",
                |s| {
                    let held = s.held_stat.as_mut().unwrap();
                    held.operation = FsOp::Fstat { fd: TracedFd(4096) };
                    held.registers = stat_registers(339, 0);
                },
                3,
                umbra_platform::INTERPOSE_TRAP,
                "third entry",
            ),
        ] {
            let (mut s, kept, operation, first) = kept_third("", false);
            first.unwrap();
            s.third_entry = None;
            change(&mut s);
            let result = s.handle_event(entry(id, number));
            assert_held_refusal(&s, result, reason);
            assert!(s.third_entry.is_none(), "{what}");
            assert_eq!(s.operations.get(&ThreadId(task(1).0)), Some(&operation));
            assert!(kept.0.lock().unwrap().log.is_empty(), "{what}");
        }
        // A close arrives while an fstat64 is held, outside the measured order,
        // or while another close is held.
        for (what, reverse, change, id) in [
            (
                "stat",
                true,
                (|s| s.stat_owner.as_mut().unwrap().3 = false) as Change,
                3,
            ),
            (
                "not root",
                true,
                |s| s.state.processes.root = Some(ProcessHandle(task(9))),
                3,
            ),
            ("pending process", true, same, 1),
            ("held process", true, same, 2),
            ("two closes", false, same, 3),
        ] {
            let (mut s, kept, _, first) = kept_third("", reverse);
            first.unwrap();
            s.third_entry = None;
            change(&mut s);
            let result = s.handle_event(close_entry(id));
            assert_held_refusal(&s, result, "third entry");
            assert!(s.third_entry.is_none(), "{what}");
            assert!(kept.0.lock().unwrap().log.is_empty(), "{what}");
        }
    }

    fn ending_events() -> [(umbra_platform::EventPoll, &'static str); 5] {
        use umbra_platform::EventPoll::{Event, Idle};
        let thread = ThreadId(task(2).0);
        [
            (Event(entry(4, 339)), "third entry"),
            (Event(call_return(4)), "wrong return"),
            (
                Event(TraceEvent::Signal {
                    task: task(2),
                    thread,
                    signal: 30,
                    token: umbra_core::SignalToken {
                        task: task(2),
                        thread,
                        exec_generation: 0,
                        sequence: 1,
                        signal: 30,
                    },
                }),
                "signal",
            ),
            (
                Event(TraceEvent::Exit {
                    task: task(2),
                    status: ExitStatus::Code(0),
                }),
                "other event",
            ),
            (Idle, "idle"),
        ]
    }

    #[test]
    fn held_stat_third_is_dropped_when_the_run_ends() {
        for reverse in [false, true] {
            for released in [false, true] {
                for (poll, reason) in ending_events() {
                    let (mut s, kept, _, result) = kept_third("", reverse);
                    result.unwrap();
                    if released {
                        kept.0
                            .lock()
                            .unwrap()
                            .polls
                            .push_back(umbra_platform::EventPoll::Event(call_return(1)));
                        s.step().unwrap();
                    }
                    kept.0.lock().unwrap().polls = [poll].into();
                    let result = s.step();
                    assert_held_refusal(&s, result, reason);
                    assert!(s.third_entry.is_none());
                    assert!(s.step().unwrap_err().to_string().contains("poisoned"));
                    let state = kept.0.lock().unwrap();
                    assert_eq!(state.log.contains(&"resume 1".to_owned()), released);
                    assert!(!state.log.contains(&"resume 3".to_owned()));
                }
            }
            // A failed poll or renewal after the pending return.
            for renewal in [false, true] {
                let (mut s, kept, _, result) = kept_third("", reverse);
                result.unwrap();
                kept.0
                    .lock()
                    .unwrap()
                    .polls
                    .push_back(umbra_platform::EventPoll::Event(call_return(1)));
                s.step().unwrap();
                assert!(s.third_entry.is_some());
                if renewal {
                    kept.0.lock().unwrap().fail = "renewal after resume 2";
                    s.renew_at = Some(Instant::now());
                } else {
                    kept.0.lock().unwrap().fail = "poll";
                }
                s.step().unwrap_err();
                assert!(s.poisoned && s.third_entry.is_none());
                assert!(!kept.0.lock().unwrap().log.contains(&"resume 3".to_owned()));
            }
            // The first bound still ends the wait with an entry kept.
            let (mut s, kept, _, result) = kept_third("", reverse);
            result.unwrap();
            s.held_stat.as_mut().unwrap().end = Instant::now() - Duration::from_millis(1);
            let result = s.step();
            assert_held_refusal(&s, result, "bound expired");
            assert!(s.third_entry.is_none() && kept.0.lock().unwrap().log.is_empty());
        }
    }

    #[test]
    fn held_stat_third_failures_drop_it() {
        // Each step from the pending return to the kept entry's own handling
        // fails once. The second field counts the calls that had answered: the
        // root's check, then the held call.
        for (fail, released, text) in [
            ("poll", 0, "failed poll"),
            ("registers 2", 0, "failed registers 2"),
            ("changed 2", 0, "pending stat: changed stop"),
            ("lost stop 2", 0, "pending stat: changed stop"),
            ("lost process 2", 0, "unknown supervised task"),
            ("lost owner", 0, "pending stat: missing owner"),
            ("commit 1", 0, "failed commit 1"),
            ("resume 1", 0, "failed resume 1"),
            ("renewal after resume 1", 1, "failed renewal"),
            ("resolve 2", 1, "failed resolve 2"),
            ("write 2", 1, "failed write 2"),
            ("resume 2", 1, "failed resume 2"),
            ("commit 2", 1, "failed commit 2"),
            ("release 2", 1, "failed release 2"),
            ("renewal after release 2", 2, "failed renewal"),
            ("registers 3", 2, "failed registers 3"),
            ("changed 3", 2, "pending stat: changed stop"),
            ("decode 3", 2, "failed decode 3"),
            ("resume 3", 2, "failed resume 3"),
        ] {
            for reverse in [false, true] {
                // The close writes nothing to the program's memory.
                if fail == "write 2" && !reverse {
                    continue;
                }
                let (mut s, kept, _, result) = kept_third(fail, reverse);
                result.unwrap();
                match fail {
                    "lost stop 2" => {
                        let threads = &mut s.process_mut(task(2)).unwrap().threads;
                        threads.values_mut().next().unwrap().stop_reason = None;
                    }
                    "lost process 2" => {
                        s.state.processes.processes.remove(&task(2));
                    }
                    "lost owner" => s.stat_owner = None,
                    _ => {}
                }
                let renewal = fail.starts_with("renewal");
                if renewal {
                    // Every renewal check from here on renews.
                    s.budget.as_mut().unwrap().renew_after = Duration::ZERO;
                    s.renew_at = Some(Instant::now());
                }
                let result = if fail == "poll" {
                    s.step()
                } else {
                    s.handle_event(call_return(1))
                        .and_then(|()| s.handle_event(call_return(2)))
                };
                let error = result.unwrap_err().to_string();
                assert!(error.contains(text), "{fail}: {error}");
                // A failed step clears what waits, as the loop around it does.
                assert!(
                    s.poisoned && s.held_stat.is_none() && s.third_entry.is_none(),
                    "{fail}"
                );
                assert_eq!(s.state.lifecycle, RunLifecycle::RecoveryRequired);
                let before = kept.0.lock().unwrap().log.len();
                assert!(s.step().unwrap_err().to_string().contains("poisoned"));
                let log = &kept.0.lock().unwrap().log;
                assert_eq!(log.len(), before, "{fail}: nothing runs afterwards");
                // The failed step is the last one; what it names did not happen.
                let done = |name: &str| fail != name && log.iter().any(|l| l == name);
                assert_eq!(
                    usize::from(done("resume 1")) + usize::from(done("release 2")),
                    released,
                    "{fail}: {log:?}"
                );
                assert!(!done("resume 3"), "{fail}");
            }
        }
    }

    #[test]
    fn held_stat_bound_expired_before_poll() {
        // Fake's poll is unreachable: the step must refuse without polling.
        let (mut s, _, _) = held_stat(Instant::now() - Duration::from_millis(1));
        let result = s.step();
        assert_held_refusal(&s, result, "bound expired");
    }

    #[test]
    fn held_stat_bound_expired_at_matching_return() {
        // Fake's register read is unreachable: the refusal comes first, and
        // the owner's return is not handled (its operation stays recorded).
        let (mut s, owner, id) = held_stat(Instant::now() - Duration::from_millis(1));
        let result = s.handle_event(owner_return(owner));
        assert_held_refusal(&s, result, "bound expired");
        assert_eq!(s.operations.get(&owner), Some(&id));
    }

    #[test]
    fn held_stat_changed_registers_are_refused() {
        let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
        s.platform.control = Box::new(ReadsRegisters(stat_registers(470, 0x20)));
        let result = s.handle_event(owner_return(owner));
        assert_held_refusal(&s, result, "changed stop");
        assert_eq!(s.operations.get(&owner), Some(&id));
    }

    #[test]
    fn held_stat_changed_stop_reason_is_refused() {
        let (mut s, owner, id) = held_stat(Instant::now() + Duration::from_secs(60));
        s.platform.control = Box::new(ReadsRegisters(stat_registers(470, 0)));
        let held = ThreadId(task(2).0);
        s.process_mut(task(2))
            .unwrap()
            .threads
            .get_mut(&held)
            .unwrap()
            .stop_reason = None;
        let result = s.handle_event(owner_return(owner));
        assert_held_refusal(&s, result, "changed stop");
        assert_eq!(s.operations.get(&owner), Some(&id));
    }

    #[test]
    fn directory_capture_failure_records_nothing() {
        let mut s = supervisor();
        let thread = ThreadId(task(1).0);
        let fd = TracedFd(8);
        let id = OperationId(Uuid::new_v4());
        let object = ObjectId(Uuid::new_v4());
        let path = BytePath::new(b"/directory".to_vec()).unwrap();
        let identity = DescriptorIdentity {
            device: 1,
            inode: 2,
            birth_seconds: 3,
            birth_nanoseconds: 4,
            file_type: 0o040000,
        };
        s.local_descriptors.entry(task(1)).or_default().insert(
            fd,
            crate::local_descriptors::Record {
                identity,
                descriptor: FdState {
                    filesystem: None,
                    object,
                    logical_path: Some(path.clone()),
                    directory: true,
                    flags: OpenFlags::default(),
                    offset: 0,
                },
            },
        );
        s.local_open.insert(
            thread,
            crate::local_descriptors::PendingOpen {
                task: task(1),
                operation: id,
                provenance: PreparedOpen {
                    logical_path: path,
                    directory: Some(object),
                },
                flags: OpenFlags::default(),
            },
        );
        // Fake control refuses inspection with UnsupportedCapability. A native
        // successful open must still continue, and no old record may survive.
        s.capture_local_open(
            task(1),
            thread,
            id,
            &OperationOutcome::Success { return_value: 8 },
        )
        .unwrap();
        assert!(!s.local_descriptors[&task(1)].contains_key(&fd));
        assert!(!s.local_open.contains_key(&thread));
    }

    #[test]
    fn shutdown_failed_journal_finish_does_not_notify_observer_success() {
        use crate::run::{RunObserver, RunOutcome};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        struct Observer(Arc<AtomicUsize>);
        impl RunObserver for Observer {
            fn prepared(&mut self, _: RunId) -> Result<()> {
                Ok(())
            }
            fn finished(&mut self, _: &RunOutcome) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn teardown_warning(&mut self, _: &UmbraError) {}
        }
        let finished = Arc::new(AtomicUsize::new(0));
        let mut observer: Option<Box<dyn RunObserver>> = Some(Box::new(Observer(finished.clone())));
        let mut supervisor = supervisor();
        supervisor.platform.control = Box::new(shutdown_journal::ScriptedControl(
            Some(shutdown_journal::confirmed()),
            false,
        ));
        supervisor
            .handle_event(TraceEvent::Exit {
                task: task(1),
                status: ExitStatus::Code(0),
            })
            .unwrap();
        // Fake's default finish_run refuses completion. This small ordering
        // regression complements the persisted-journal closure matrix.
        let result = crate::run::finish_supervision(supervisor, Ok(()), &mut observer);
        assert!(result.is_err());
        assert_eq!(finished.load(Ordering::SeqCst), 0);
    }

    struct QuietControl(std::sync::Arc<std::sync::atomic::AtomicUsize>, bool);
    struct RenewalCounter {
        count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail: bool,
        polls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TraceBackend for QuietControl {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, wait: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.1 {
                return Err(UmbraError::new(
                    ErrorKind::StorageUnavailable,
                    "provider.transport",
                    "request deadline exceeded",
                ));
            }
            // Always outlast the test lease interval, even if the pre-poll
            // check renewed it. Descheduling can only make it more overdue.
            std::thread::sleep(wait.max(Duration::from_millis(10)));
            Ok(umbra_platform::EventPoll::Idle)
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            panic!("renewal failure must precede memory read")
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("unexpected syscall copyout in this test")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            unreachable!()
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            Ok(())
        }
    }
    impl TraceControl for QuietControl {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl NamespaceResolver for RenewalCounter {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            unreachable!()
        }
    }
    impl NamespaceSession for RenewalCounter {
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            unreachable!()
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            unreachable!()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            unreachable!()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            // Pre-poll renewal is allowed regardless of scheduling. Only a
            // completed poll makes renewal an observation for this oracle.
            let after_poll = self.polls.load(std::sync::atomic::Ordering::SeqCst)
                > self.count.load(std::sync::atomic::Ordering::SeqCst);
            if after_poll && self.fail {
                return Err(UmbraError::new(
                    ErrorKind::LeaseLost,
                    "test",
                    "renewal failed",
                ));
            }
            if after_poll {
                self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(WriterLease {
                run_id: RunId(Uuid::nil()),
                writer_id: umbra_core::WriterId("test".into()),
                epoch: umbra_core::LeaseEpoch(1),
                renewal_token: vec![],
                renew_after_millis: 20,
            })
        }
    }

    #[test]
    fn fix_262_poll_error_poisoning_prevents_further_poll_or_resume() {
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut s = supervisor();
        s.platform.control = Box::new(QuietControl(polls.clone(), true));
        assert_eq!(s.step().unwrap_err().kind, ErrorKind::StorageUnavailable);
        assert!(s.poisoned);
        assert!(s.step().is_err());
        assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(s.resume_thread(ThreadId(task(1).0)).is_err());
        s.terminate_tree(TerminationPolicy::Immediate).unwrap();
    }

    #[test]
    fn fix_262_idle_renews_and_renewal_failure_poisoning_is_terminal() {
        for fail in [false, true] {
            let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let renewals = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut s = supervisor();
            s.platform.control = Box::new(QuietControl(polls.clone(), false));
            s.namespace =
                crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(RenewalCounter {
                    count: renewals.clone(),
                    fail,
                    polls: polls.clone(),
                }));
            let mut budget = routed_budget(100);
            budget.renew_after = Duration::from_millis(10);
            s.budget = Some(budget);
            s.renew_at = Some(Instant::now());
            // A descheduled step may service an expired lease without polling.
            // Such steps are not Idle replies; wait for the first actual poll.
            let first = loop {
                let result = s.step();
                if polls.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                    break result;
                }
                result.unwrap();
            };
            assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 1);
            if fail {
                assert_eq!(first.unwrap_err().kind, ErrorKind::LeaseLost);
                assert!(s.poisoned);
                assert!(s.step().is_err());
                assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 1);
                assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 0);
                assert!(s.resume_thread(ThreadId(task(1).0)).is_err());
            } else {
                first.unwrap();
                assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 1);
                while polls.load(std::sync::atomic::Ordering::SeqCst) < 2 {
                    s.step().unwrap();
                }
                assert_eq!(renewals.load(std::sync::atomic::Ordering::SeqCst), 2);
                assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 2);
                assert!(!s.poisoned);
            }
        }
    }

    #[test]
    fn f284_poisoned_signal_refuses_resume() {
        let mut s = supervisor();
        let thread = ThreadId(task(1).0);
        let token = SignalToken {
            task: task(1),
            thread,
            exec_generation: 0,
            sequence: 1,
            signal: 30,
        };
        s.poisoned = true;
        let error = s
            .handle_event(TraceEvent::Signal {
                task: task(1),
                thread,
                signal: 30,
                token,
            })
            .unwrap_err();
        assert_eq!(error.operation, "supervisor.resume");
        assert!(s.is_poisoned());
    }

    fn directory_request(
        s: &Supervisor,
        sequence: u64,
        actions: Vec<umbra_core::SpawnAction>,
    ) -> (TraceEvent, SpawnAuthorization) {
        let parent = task(1);
        let token = SpawnToken {
            run_generation: 1,
            parent,
            exec_generation: s.process(parent).unwrap().context.exec_generation,
            thread: ThreadId(task(2).0),
            sequence,
        };
        let plan = SpawnPlan {
            digest: [42; 32],
            actions,
            close_on_exec_default: false,
        };
        (
            TraceEvent::SpawnPrepare { token, plan },
            SpawnAuthorization {
                token,
                digest: [42; 32],
                table_generation: sequence,
            },
        )
    }

    fn routed_spawn() -> Supervisor {
        let mut s = supervisor();
        let mut budget = routed_budget(4096);
        budget.routed_chdir = true;
        s.budget = Some(budget);
        s
    }

    #[test]
    fn low_alias_marked_action_collision() {
        use SpawnAction::{Close, Dup2, Inherit};
        for action in [
            Close(255),
            Dup2(255, 1),
            Dup2(255, 255),
            Dup2(1, 255),
            Inherit(255),
        ] {
            let mut s = routed_spawn();
            s.process_mut(task(1))
                .unwrap()
                .context
                .fds
                .insert(TracedFd(255), routed_file(true));
            let (request, _) = directory_request(&s, 1, vec![action]);
            assert!(s
                .dispatch(request)
                .unwrap_err()
                .to_string()
                .contains("spawn virtual descriptor action"));
        }
    }

    #[test]
    fn low_alias_child_rechecks_parent() {
        let mut s = routed_spawn();
        let (request, authorization) = directory_request(&s, 1, vec![]);
        s.dispatch(request).unwrap();
        s.process_mut(task(1))
            .unwrap()
            .context
            .fds
            .insert(TracedFd(255), routed_file(false));
        let child = TraceEvent::SpawnChild {
            authorization,
            child: ProcessHandle(task(3)),
        };
        assert!(s
            .dispatch(child)
            .unwrap_err()
            .to_string()
            .contains("below the descriptor fence"));
        assert!(s.process(task(3)).is_err());
    }

    #[test]
    fn low_alias_marked_directory() {
        let mut s = routed_spawn();
        let mut file = routed_file(true);
        file.directory = true;
        s.process_mut(task(1))
            .unwrap()
            .context
            .fds
            .insert(TracedFd(255), file);
        assert!(s
            .check_image_aliases(task(1))
            .unwrap_err()
            .to_string()
            .contains("below the descriptor fence"));
    }

    #[test]
    fn chdir_mixed_virtual_order() {
        use SpawnAction::{Chdir, Dup2};
        for actions in [
            vec![Chdir(b"/new".to_vec()), Dup2(4096, 1)],
            vec![Dup2(4096, 1), Chdir(b"/new".to_vec())],
        ] {
            let mut s = routed_spawn();
            s.process_mut(task(1))
                .unwrap()
                .context
                .fds
                .insert(TracedFd(4096), routed_file(false));
            let (request, _) = directory_request(&s, 1, actions);
            assert!(s
                .dispatch(request)
                .unwrap_err()
                .to_string()
                .contains("spawn virtual descriptor action"));
        }
    }

    #[test]
    fn chdir_unverified_parent() {
        let mut s = routed_spawn();
        s.unverified_cwd.insert(task(1));
        let (request, _) = directory_request(&s, 1, vec![SpawnAction::Chdir(b"sub".to_vec())]);
        assert_eq!(
            s.dispatch(request).unwrap_err().kind,
            ErrorKind::StaleHandle
        );
    }

    #[test]
    fn chdir_forced_prepare_failure() {
        let mut s = routed_spawn();
        let old = s.process(task(1)).unwrap().context.cwd.clone();
        let (request, _) =
            directory_request(&s, 1, vec![SpawnAction::Chdir(b"/fail-prepare".to_vec())]);
        assert!(s
            .dispatch(request)
            .unwrap_err()
            .to_string()
            .contains("forced preparation failure"));
        assert_eq!(s.process(task(1)).unwrap().context.cwd, old);
        assert_eq!(s.live, 1);
        assert!(s.process(task(1)).unwrap().children.is_empty());
    }

    #[test]
    fn chdir_policy_order() {
        use umbra_core::SpawnAction::{Chdir, Unsupported};
        for (actions, first) in [
            (vec![Chdir(vec![]), Unsupported(6)], "CHDIR"),
            (vec![Unsupported(6), Chdir(vec![])], "FCHDIR"),
            (vec![Unsupported(5)], "CHDIR"),
        ] {
            let mut s = supervisor();
            let (request, _) = directory_request(&s, 1, actions);
            assert!(s
                .dispatch(request)
                .unwrap_err()
                .to_string()
                .contains(&format!("spawn unsupported action {first}")));
        }
    }

    #[test]
    fn chdir_publish_or_abort() {
        use umbra_core::SpawnAction::Chdir;
        let mut s = supervisor();
        let mut budget = routed_budget(4096);
        budget.local_descriptors = true;
        budget.descriptor_floor = None;
        s.budget = Some(budget);
        let parent = task(1);
        s.unverified_cwd.insert(parent);
        let old = s.process(parent).unwrap().context.cwd.clone();
        for seq in 1..=4 {
            let actions = match seq {
                3 => vec![],
                4 => vec![Chdir(b"sub".to_vec())],
                _ => vec![Chdir(b"/new".to_vec()), Chdir(b"sub".to_vec())],
            };
            let (request, authorization) = directory_request(&s, seq, actions);
            let result = s.dispatch(request);
            if seq == 4 {
                assert_eq!(result.unwrap_err().kind, ErrorKind::StaleHandle);
                break;
            }
            result.unwrap();
            if seq == 2 {
                s.dispatch(TraceEvent::SpawnAbort { authorization })
                    .unwrap();
                assert!(s.spawns.directory(authorization).is_err());
                continue;
            }
            let child = task(seq + 3);
            s.dispatch(TraceEvent::SpawnChild {
                authorization,
                child: ProcessHandle(child),
            })
            .unwrap();
            assert_eq!(
                s.process(child).unwrap().context.cwd.as_bytes(),
                if seq == 1 {
                    b"/new/sub"
                } else {
                    old.as_bytes()
                }
            );
            assert_eq!(s.unverified_cwd.contains(&child), seq == 3);
            assert_eq!(s.process(parent).unwrap().context.cwd, old);
            assert!(s.unverified_cwd.contains(&parent));
        }
    }

    #[test]
    fn chdir_replaced_before_ready() {
        let mut s = supervisor();
        let mut budget = routed_budget(4096);
        budget.local_descriptors = true;
        budget.descriptor_floor = None;
        s.budget = Some(budget);
        let (request, authorization) = directory_request(
            &s,
            1,
            vec![umbra_core::SpawnAction::Chdir(b"/replaced".to_vec())],
        );
        s.dispatch(request).unwrap();
        assert!(s
            .dispatch(TraceEvent::SpawnChild {
                authorization,
                child: ProcessHandle(task(4))
            })
            .unwrap_err()
            .to_string()
            .contains("starting directory changed"));
        assert!(s.process(task(4)).is_err());
    }

    fn poisoned_spawn_event(arm: u8) {
        let mut s = supervisor();
        let token = SpawnToken {
            run_generation: 1,
            parent: task(1),
            exec_generation: s.state.processes.processes[&task(1)]
                .context
                .exec_generation,
            thread: ThreadId(TaskIdentity {
                native_id: 2,
                generation: 1,
            }),
            sequence: 1,
        };
        let plan = SpawnPlan {
            digest: [42; 32],
            actions: vec![],
            close_on_exec_default: false,
        };
        let event = if arm == 0 {
            TraceEvent::SpawnPrepare { token, plan }
        } else {
            let authorization = s
                .spawns
                .prepare(token, plan, &s.state.processes.processes[&task(1)].context)
                .unwrap();
            if arm == 1 {
                TraceEvent::SpawnAbort { authorization }
            } else {
                TraceEvent::SpawnChild {
                    authorization,
                    child: ProcessHandle(task(3)),
                }
            }
        };
        s.poisoned = true;
        let error = s.handle_event(event).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("refusing to resume a poisoned run"),
            "{error}"
        );
        assert!(s.is_poisoned());
    }

    #[test]
    fn poisoned_spawn_prepare_refuses_resume() {
        poisoned_spawn_event(0);
    }
    #[test]
    fn poisoned_spawn_abort_refuses_resume() {
        poisoned_spawn_event(1);
    }
    #[test]
    fn poisoned_spawn_child_refuses_resume() {
        poisoned_spawn_event(2);
    }

    #[test]
    fn spawn_prepare_registers_first_stop_like_main_thread() {
        for previously_registered in [true, false] {
            let mut s = supervisor();
            let thread = ThreadId(TaskIdentity {
                native_id: 2,
                generation: 1,
            });
            if previously_registered {
                s.track_thread(task(1), thread, StopReason::Launch).unwrap();
            }
            let token = SpawnToken {
                run_generation: 1,
                parent: task(1),
                exec_generation: s.state.processes.processes[&task(1)]
                    .context
                    .exec_generation,
                thread,
                sequence: 1,
            };
            let plan = SpawnPlan {
                digest: [42; 32],
                actions: vec![],
                close_on_exec_default: false,
            };
            s.dispatch(TraceEvent::SpawnPrepare {
                token,
                plan: plan.clone(),
            })
            .unwrap_or_else(|e| panic!("previously_registered={previously_registered}: {e}"));
            let authorization = SpawnAuthorization {
                token,
                digest: plan.digest,
                table_generation: 1,
            };
            assert_eq!(s.spawns.plan(authorization).unwrap(), &plan);
            assert!(s.state.processes.processes[&task(1)]
                .threads
                .contains_key(&thread));
        }
    }
    /// A platform double whose `directory_request` and tracee memory are the
    /// test's to choose, so `unserved_directory_request` can be driven over
    /// every exit it has.
    ///
    /// The shipped `Fake` cannot do this: its `read_memory` panics by design, to
    /// prove a renewal precedes it. This one serves bytes.
    struct DirectoryFake {
        block: Option<IoBuffer>,
        refusal: Option<UmbraError>,
        attrlist: [u8; umbra_platform::dirents::ATTRLIST_BYTES],
    }
    impl DirectoryFake {
        fn serving() -> Self {
            let mut attrlist = [0u8; umbra_platform::dirents::ATTRLIST_BYTES];
            attrlist[0..2]
                .copy_from_slice(&umbra_platform::dirents::ATTR_BIT_MAP_COUNT.to_le_bytes());
            attrlist[4..8]
                .copy_from_slice(&umbra_platform::dirents::SERVED_COMMONATTR.to_le_bytes());
            attrlist[16..20]
                .copy_from_slice(&umbra_platform::dirents::SERVED_FILEATTR.to_le_bytes());
            Self {
                block: Some(IoBuffer {
                    address: 4096,
                    length: umbra_platform::dirents::ATTRLIST_BYTES as u32,
                }),
                refusal: None,
                attrlist,
            }
        }
        fn into_session(self) -> PlatformSession {
            PlatformSession {
                control: Box::new(DirectoryControl {
                    attrlist: self.attrlist,
                }),
                abi: Box::new(self),
            }
        }
    }
    struct DirectoryControl {
        attrlist: [u8; umbra_platform::dirents::ATTRLIST_BYTES],
    }
    impl TraceBackend for DirectoryControl {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, out: &mut [u8]) -> Result<()> {
            out.copy_from_slice(&self.attrlist[..out.len()]);
            Ok(())
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("unexpected syscall copyout in this test")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            unreachable!()
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            Ok(())
        }
    }
    impl TraceControl for DirectoryControl {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for DirectoryFake {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            unreachable!()
        }
        fn directory_request(&self, _: &RegisterSet) -> Result<Option<IoBuffer>> {
            match &self.refusal {
                Some(e) => Err(e.clone()),
                None => Ok(self.block),
            }
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            unreachable!()
        }
    }

    /// **Every exit of `unserved_directory_request`, driven.**
    ///
    /// There was no supervisor-level coverage of this function at all -- no ABI
    /// double in the tree produced a directory read -- which is why its two
    /// refusal arms could disagree about carrying an errno and only a live
    /// routed run with a malformed header would have shown it.
    ///
    /// The distinction under test is not "refused or served" but **"answered to
    /// the tracee or fatal to the run"**, because that is the one the defect got
    /// wrong: `Ok(Some(errno))` is answered, `Err` ends the run.
    #[test]
    fn every_exit_of_the_directory_request_check_is_answered_or_deliberately_fatal() {
        let registers = RegisterSet::new(umbra_core::Architecture::Aarch64, vec![0; 272]).unwrap();
        let drive = |fake: DirectoryFake| {
            let mut s = supervisor();
            s.platform = fake.into_session();
            s.unserved_directory_request(task(1), &registers)
        };

        // 7. Served: no refusal, the read proceeds.
        assert_eq!(drive(DirectoryFake::serving()).unwrap(), None);

        // 6. Unserved bitmaps -> answered. The attribute-set arm.
        let mut wide = DirectoryFake::serving();
        wide.attrlist[4..8].copy_from_slice(
            &(umbra_platform::dirents::SERVED_COMMONATTR | 0x0002_0000).to_le_bytes(),
        );
        assert_eq!(drive(wide).unwrap(), Some(Errno(45)));

        // 6. The header arm, which is the defect this test exists for. A
        // `bitmapcount` umbra does not model is answered, never fatal.
        let mut counted = DirectoryFake::serving();
        counted.attrlist[0..2].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(drive(counted).unwrap(), Some(Errno(45)));

        // And `reserved` is a don't-care: garbage there must not refuse at all,
        // because the kernel serves it and a program can leave it uninitialised.
        let mut reserved = DirectoryFake::serving();
        reserved.attrlist[2..4].copy_from_slice(&0x1234u16.to_le_bytes());
        assert_eq!(drive(reserved).unwrap(), None);

        // 2. The ABI refuses with an errno -> answered.
        let mut refused = DirectoryFake::serving();
        refused.refusal = Some(
            UmbraError::new(ErrorKind::UnsupportedCapability, "abi", "options")
                .with_errno(Errno(45)),
        );
        assert_eq!(drive(refused).unwrap(), Some(Errno(45)));

        // 3. The ABI refuses without one -> fatal, correctly: interception broke.
        let mut broke = DirectoryFake::serving();
        broke.refusal = Some(UmbraError::new(
            ErrorKind::Io,
            "abi",
            "register read failed",
        ));
        assert!(drive(broke).is_err());

        // 1. No block at all -> fatal. A wiring fault, not a tracee's.
        let mut absent = DirectoryFake::serving();
        absent.block = None;
        assert!(drive(absent).is_err());

        // 4. A block of the wrong width -> fatal, and refused *before* the read,
        // so a provider cannot make the supervisor copy an arbitrary span.
        let mut wrong = DirectoryFake::serving();
        wrong.block = Some(IoBuffer {
            address: 4096,
            length: 8,
        });
        assert!(drive(wrong).is_err());
    }

    /// This file cites **items**, not lines, and this is what keeps it that way.
    ///
    /// The `Deny` taxonomy above carried twelve citations into
    /// `umbra-overlay`'s `engine.rs`. All twelve were correct when they were
    /// written and all twelve were wrong once this slice grew that file, and
    /// one of them landed on a *different* `Deny` -- which reads as a
    /// confirmation and is not. It happened in the same round that diagnosed
    /// the class elsewhere and abandoned line ranges for it, which is why a
    /// comment saying "name items here" was demonstrably not enough.
    ///
    /// **What this covers:** the reintroduction of a line-number citation
    /// anywhere in `events.rs`. That is one file -- the one where the defect
    /// occurred, twice.
    ///
    /// **What it does not cover, stated because the round-1 report overclaimed
    /// the remedy:**
    ///
    /// * **Renames.** A citation naming `routed_binding` breaks silently if
    ///   that function is renamed, exactly as a line range breaks on an
    ///   insertion. Naming makes the citation survive edits *above* it, not
    ///   edits *to* it. Nothing here checks that a named item exists;
    ///   `include_str!` across a crate boundary would, at the cost of a
    ///   build-time relative path between crates, which was judged the worse
    ///   trade.
    /// * **Other files.** Several in this slice still carry line citations
    ///   deliberately -- `run_fixtures.rs` quotes two stale ranges while
    ///   explaining why ranges were abandoned -- so a blanket ban is not
    ///   expressible as one test.
    /// * **Prose.** The largest stale-documentation class this slice produced
    ///   was claims *about behaviour*, not citations. No citation policy
    ///   reaches those; `memoria check` does, and cannot run in a jj workspace
    ///   with no colocated `.git`.
    #[test]
    fn citations_in_this_file_name_items_not_lines() {
        // Assembled rather than written out, so this test's own message cannot
        // match the pattern it bans.
        let marker = format!("{}{}", ".rs", ':');
        let source = include_str!("events.rs");
        let offenders: Vec<&str> = source
            .lines()
            .filter(|line| {
                line.match_indices(&marker).any(|(at, _)| {
                    line[at + marker.len()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_digit())
                })
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "this file cites a source line by number, which goes stale the next \
             time the cited file grows and gives no signal when it does. Name the \
             function, type or test instead. Offending line(s):\n{}",
            offenders.join("\n")
        );
    }

    /// Both branches of the descriptor fence, including the one no registry
    /// runnable without a live NFSv4 fixture can reach.
    ///
    /// The routed arm -- `floor.is_some()` and `fd >= floor` -- is only taken on
    /// a run whose storage advertises userspace routing, so a rewrite-backed
    /// fixture matrix exercises the *other* arm and nothing else. That asymmetry
    /// is why this is a unit test of the predicate rather than a claim resting
    /// on the end-to-end matrices: as shipped in round 0 the fence was not
    /// merely untested but unreachable, and being able to point at which branch
    /// is proven by what matters more than the total.
    ///
    /// `umbra_owns_descriptor` is the twin of `umbra_owns` in
    /// `umbra_interpose.c`; the C side is pinned by a test in
    /// `umbra-platform-macos`. The cases below are the four the C's three
    /// conjuncts produce, plus the negative-descriptor case that a `u32` cast
    /// would get wrong.
    #[test]
    fn the_descriptor_fence_owns_exactly_the_fenced_range() {
        // No fence: a rewrite-backed run has no virtual descriptors, so umbra
        // owns nothing and every `fstat` resumes to the kernel.
        for fd in [-1, 0, 1, 3, 4095, 4096, 8192, i32::MAX] {
            assert!(
                !umbra_owns_descriptor(None, TracedFd(fd)),
                "an unfenced run must own no descriptor, but claimed {fd}"
            );
        }
        // Fenced: below the floor is the kernel's, at or above it is umbra's.
        // 3 is not arbitrary -- libSystem's pre-`main` `fstat` is on fd 3, and
        // `cat` stats fd 1. Answering either from the namespace would break a
        // working program.
        for fd in [0, 1, 2, 3, 4094, 4095] {
            assert!(
                !umbra_owns_descriptor(Some(4096), TracedFd(fd)),
                "a kernel descriptor must pass through, but umbra claimed {fd}"
            );
        }
        for fd in [4096, 4097, 8191, 8192, i32::MAX] {
            assert!(
                umbra_owns_descriptor(Some(4096), TracedFd(fd)),
                "a fenced descriptor must be umbra's, but it disclaimed {fd}"
            );
        }
        // A negative descriptor is never umbra's, however high the `u32` cast
        // would put it. `-1` casts to `0xffff_ffff`, which is above every
        // plausible floor.
        for fd in [-1, -2, i32::MIN] {
            assert!(
                !umbra_owns_descriptor(Some(4096), TracedFd(fd)),
                "a negative descriptor must never be umbra's, but it claimed {fd}"
            );
        }
    }

    type FilesystemFailureRecords = std::sync::Arc<std::sync::Mutex<Vec<(bool, String)>>>;

    /// A routed budget with a deliberately tiny fence, so the range can be
    /// exhausted in a test rather than only in principle.
    struct FilesystemFault(u8, Option<FilesystemFailureRecords>);
    impl NamespaceResolver for FilesystemFault {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            unreachable!()
        }
    }
    impl NamespaceSession for FilesystemFault {
        fn fail_run(&mut self, request: &FailedRunRequest) -> Result<()> {
            self.1
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .push((request.tree_terminated, request.reason.clone()));
            Ok(())
        }
        fn filesystem_metadata_capabilities(&self) -> &'static [&'static str] {
            &[umbra_core::capabilities::NAMESPACE_FILESYSTEM_METADATA_V1]
        }
        fn filesystem_metadata(
            &mut self,
            context: &ProcessContext,
            _: &FsOp,
            token: FilesystemQueryToken,
        ) -> Result<std::result::Result<FilesystemReply, Errno>> {
            if self.0 == 5 || self.0 == 6 {
                let (client, peer) = std::os::unix::net::UnixStream::pair().unwrap();
                let mut connection =
                    umbra_core::provider::Connection::new(client, Duration::from_millis(20));
                // Hold a silent peer for a real receive deadline, or close it
                // before receive for an actual transport disconnect.
                let _peer = if self.0 == 5 {
                    drop(peer);
                    None
                } else {
                    Some(peer)
                };
                let failure = connection.receive::<u8>().unwrap_err();
                let closed = connection.receive::<u8>().unwrap_err();
                assert_eq!(closed.kind, ErrorKind::StorageUnavailable);
                assert_eq!(
                    closed.context,
                    "provider connection: this side gave up: connection is closed"
                );
                return Err(failure);
            }
            if self.0 == 4 {
                return Err(UmbraError::new(
                    ErrorKind::Io,
                    "provider.call",
                    "request deadline expired",
                ));
            }
            if self.0 < 2 {
                return Err(UmbraError::new(
                    if self.0 == 0 {
                        ErrorKind::Io
                    } else {
                        ErrorKind::ProtocolMismatch
                    },
                    "test.provider",
                    "provider failed before reply",
                ));
            }
            let mut metadata = context.fds[&TracedFd(8)]
                .filesystem
                .as_ref()
                .unwrap()
                .metadata()?;
            if self.0 == 2 {
                metadata.binding.run = RunId(Uuid::new_v4());
            } else {
                metadata.counts[0] = FilesystemStatistic::Known(0);
            }
            Ok(Ok(FilesystemReply { token, metadata }))
        }
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            unreachable!()
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            unreachable!()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            unreachable!()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
    }
    impl SyscallAbi for FilesystemFault {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            Ok(Some(FsOp::FstatFs { fd: TracedFd(8) }))
        }
        fn io_buffer(&self, _: &RegisterSet) -> Result<Option<IoBuffer>> {
            Ok(Some(IoBuffer {
                address: 1,
                length: 2168,
            }))
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            panic!("provider failure must never return syscall success or EFAULT")
        }
    }

    #[test]
    fn f214_lifecycle_events_discard_pending_output() {
        for event in [
            TraceEvent::Exec {
                task: task(1),
                thread: ThreadId(task(1).0),
                exec_generation: 2,
            },
            TraceEvent::ThreadExited {
                task: task(1),
                thread: ThreadId(task(1).0),
            },
            TraceEvent::Exit {
                task: task(1),
                status: ExitStatus::Code(0),
            },
        ] {
            let mut s = supervisor();
            let token = FilesystemQueryToken {
                request: 1,
                task: task(1),
                thread: ThreadId(task(1).0),
                image_generation: 0,
            };
            let binding = FilesystemBinding::overlay(s.state.run_id);
            let reply = FilesystemReply {
                token: token.clone(),
                metadata: binding.metadata().unwrap(),
            };
            assert!(s
                .filesystem_queries
                .begin(crate::filesystem::PendingFilesystem {
                    token,
                    binding,
                    output: IoBuffer {
                        address: 0x1000,
                        length: 2168
                    },
                }));
            s.handle_event(event).unwrap();
            // Use the old generation deliberately: cancellation itself must
            // remove the output, independently of generation validation.
            assert!(s.filesystem_queries.finish(&reply, 0).is_none());
            // Fake panics on memory/register writes, so lifecycle processing
            // cannot have touched the former image's output buffer.
        }
    }

    #[test]
    fn f214_pending_reply_survives_supervisor_close_and_reuse() {
        // Exercise the real descriptor/OFD transitions while a deterministic
        // responder holds the captured reply. Production dispatch is synchronous;
        // this deliberately drives its ownership components separately.
        let mut s = supervisor();
        let fd = TracedFd(8);
        let a = FilesystemBinding::overlay(RunId(Uuid::from_u128(1)));
        let b = FilesystemBinding::overlay(RunId(Uuid::from_u128(2)));
        let mut state = bound_fd(b"/original");
        state.filesystem = Some(a.clone());
        open_routed(&mut s, task(1), fd, state);
        let token = FilesystemQueryToken {
            request: 1,
            task: task(1),
            thread: ThreadId(task(1).0),
            image_generation: 0,
        };
        let captured = s.process(task(1)).unwrap().context.fds[&fd]
            .filesystem
            .clone()
            .unwrap();
        assert!(s
            .filesystem_queries
            .begin(crate::filesystem::PendingFilesystem {
                token: token.clone(),
                binding: captured.clone(),
                output: IoBuffer {
                    address: 0x1000,
                    length: 2168
                },
            }));
        let (release, paused) = std::sync::mpsc::channel();
        let responder = std::thread::spawn(move || {
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            FilesystemReply {
                token,
                metadata: captured.metadata().unwrap(),
            }
        });
        routed_outcome(
            &mut s,
            task(1),
            RoutedEffect::Closed(fd),
            OperationOutcome::Success { return_value: 0 },
        );
        assert!(s.ofds.is_empty());
        let mut replacement = bound_fd(b"/replacement");
        replacement.filesystem = Some(b.clone());
        open_routed(&mut s, task(1), fd, replacement);
        release.send(()).unwrap();
        let reply = responder.join().unwrap();
        assert_eq!(reply.metadata.binding, a);
        assert_eq!(
            s.filesystem_queries.finish(&reply, 0).unwrap().address,
            0x1000
        );
        let current = s.process(task(1)).unwrap().context.fds[&fd]
            .filesystem
            .clone()
            .unwrap();
        assert_eq!(current, b);
        let token = FilesystemQueryToken {
            request: 2,
            ..reply.token
        };
        assert!(s
            .filesystem_queries
            .begin(crate::filesystem::PendingFilesystem {
                token: token.clone(),
                binding: current.clone(),
                output: IoBuffer {
                    address: 0x2000,
                    length: 2168
                },
            }));
        let next = FilesystemReply {
            token,
            metadata: current.metadata().unwrap(),
        };
        assert_eq!(next.metadata.binding, b);
        assert_eq!(
            s.filesystem_queries.finish(&next, 0).unwrap().address,
            0x2000
        );
        assert_eq!(s.ofds.references((task(1), fd)), Some(1));
    }

    #[test]
    fn f214_exec_cancels_delayed_completion_before_replacement_copyout() {
        use std::sync::{Arc, Mutex};

        struct Canary(Arc<Mutex<Vec<u8>>>);
        impl TraceBackend for Canary {
            fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
                unreachable!()
            }
            fn next_event(&mut self) -> Result<TraceEvent> {
                unreachable!()
            }
            fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
                unreachable!()
            }
            fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
                unreachable!()
            }
            fn write_memory(&mut self, _: TaskId, address: u64, bytes: &[u8]) -> Result<()> {
                assert_eq!(address, 0x1000);
                self.0.lock().unwrap()[..bytes.len()].copy_from_slice(bytes);
                Ok(())
            }
            fn copyout_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()> {
                self.write_memory(task, address, bytes)
            }
            fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
                unreachable!()
            }
            fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
                Ok(())
            }
            fn resume(&mut self, _: ResumeCommand) -> Result<()> {
                Ok(())
            }
        }
        impl TraceControl for Canary {
            fn capabilities(&self) -> PlatformCapabilities {
                PlatformCapabilities::default()
            }
            fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
                unreachable!()
            }
            fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
                Ok(())
            }
        }
        impl SyscallAbi for Canary {
            fn decode_entry(
                &self,
                _: &RegisterSet,
                _: &mut dyn TraceMemory,
            ) -> Result<Option<FsOp>> {
                unreachable!()
            }
            fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
                unreachable!()
            }
            fn encode_filesystem_metadata(&self, _: &FilesystemMetadata) -> Result<Vec<u8>> {
                Ok(vec![0x55; 2168])
            }
            fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
                Ok(())
            }
        }

        let mut s = supervisor();
        let memory = Arc::new(Mutex::new(vec![0; 2168]));
        s.platform.control = Box::new(Canary(memory.clone()));
        s.platform.abi = Box::new(Canary(memory.clone()));
        s.namespace =
            crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(FilesystemFault(0, None)));
        let binding = FilesystemBinding::overlay(s.state.run_id);
        let token = FilesystemQueryToken {
            request: 1,
            task: task(1),
            thread: ThreadId(task(1).0),
            image_generation: 0,
        };
        assert!(s
            .filesystem_queries
            .begin(crate::filesystem::PendingFilesystem {
                token: token.clone(),
                binding: binding.clone(),
                output: IoBuffer {
                    address: 0x1000,
                    length: 2168
                },
            }));
        let (release, paused) = std::sync::mpsc::channel();
        let responder = std::thread::spawn(move || {
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            FilesystemReply {
                token,
                metadata: binding.metadata().unwrap(),
            }
        });
        s.handle_event(TraceEvent::Exec {
            task: task(1),
            thread: ThreadId(task(1).0),
            exec_generation: 1,
        })
        .unwrap();
        // The replacement image deliberately reuses the old virtual address.
        // Its memory backend accepts writes, so a stale copyout changes this.
        memory.lock().unwrap().fill(0xa7);
        release.send(()).unwrap();
        let reply = responder.join().unwrap();
        let mut registers = RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap();
        let error = s
            .complete_filesystem_query(task(1), ThreadId(task(1).0), &mut registers, reply)
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
        assert_eq!(error.context, "stale or mismatched reply");
        assert_eq!(*memory.lock().unwrap(), vec![0xa7; 2168]);
        // Independently exercise generation validation with retained pending
        // state, then prove that this backend actually accepts valid copyout.
        for generation in [0, 1] {
            let binding = FilesystemBinding::overlay(s.state.run_id);
            let token = FilesystemQueryToken {
                request: 2 + generation,
                task: task(1),
                thread: ThreadId(task(1).0),
                image_generation: generation,
            };
            let reply = FilesystemReply {
                token: token.clone(),
                metadata: binding.metadata().unwrap(),
            };
            assert!(s
                .filesystem_queries
                .begin(crate::filesystem::PendingFilesystem {
                    token,
                    binding,
                    output: IoBuffer {
                        address: 0x1000,
                        length: 2168
                    },
                }));
            let result =
                s.complete_filesystem_query(task(1), ThreadId(task(1).0), &mut registers, reply);
            if generation == 0 {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ProtocolMismatch);
                assert_eq!(*memory.lock().unwrap(), vec![0xa7; 2168]);
            } else {
                result.unwrap();
                assert_eq!(*memory.lock().unwrap(), vec![0x55; 2168]);
            }
        }
    }

    #[test]
    fn f214_provider_errors() {
        for fault in 0..7 {
            let mut s = supervisor();
            s.budget = Some(routed_budget(8));
            let cleanup = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(
                FilesystemFault(fault, Some(cleanup.clone())),
            ));
            s.platform.abi = Box::new(FilesystemFault(fault, None));
            let mut fd = bound_fd(b"/gone");
            fd.filesystem = Some(FilesystemBinding::overlay(s.state.run_id));
            s.process_mut(task(1))
                .unwrap()
                .context
                .fds
                .insert(TracedFd(8), fd);
            let result = s.handle_event(TraceEvent::SyscallEntry {
                task: task(1),
                thread: ThreadId(task(1).0),
                registers: RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap(),
            });
            let failure = result.unwrap_err();
            assert_eq!(
                failure.kind,
                if fault >= 5 {
                    ErrorKind::StorageUnavailable
                } else if fault == 0 || fault == 4 {
                    ErrorKind::Io
                } else {
                    ErrorKind::ProtocolMismatch
                }
            );
            let (operation, context) = match fault {
                0 | 1 => ("test.provider", "provider failed before reply"),
                2 | 3 => ("filesystem.query", "stale or mismatched reply"),
                4 => ("provider.call", "request deadline expired"),
                5 => ("provider.transport", "provider connection: the other side closed the connection: provider disconnected"),
                6 => ("provider.transport", "provider connection: this side gave up: request deadline exceeded"),
                _ => unreachable!(),
            };
            assert_eq!(failure.operation, operation);
            assert_eq!(failure.context, context);
            assert_eq!(
                failure.errno, None,
                "fatal failures must not become syscall errnos"
            );
            assert!(s.is_poisoned());
            assert_eq!(s.state.lifecycle, RunLifecycle::RecoveryRequired);
            let stopped = s.step().unwrap_err();
            assert_eq!(stopped.kind, ErrorKind::InvalidState);
            assert_eq!(
                stopped.context,
                "run is poisoned; no further events may be serviced"
            );
            // Fake's memory write and register-write methods panic: reaching
            // this point proves neither copyout nor syscall completion occurred.
            let token = FilesystemQueryToken {
                request: 1,
                task: task(1),
                thread: ThreadId(task(1).0),
                image_generation: 0,
            };
            let late = FilesystemReply {
                token,
                metadata: FilesystemBinding::overlay(s.state.run_id)
                    .metadata()
                    .unwrap(),
            };
            assert!(s.filesystem_queries.finish(&late, 0).is_none());
            let reason = failure.to_string();
            // This case has no native resources and explicitly confirms closure.
            // Other uses of Fake retain its unsupported-shutdown behavior.
            s.platform.control = Box::new(shutdown_journal::ScriptedControl(
                Some(shutdown_journal::confirmed()),
                false,
            ));
            let returned = crate::run::finish_supervision(s, Err(failure), &mut None).unwrap_err();
            assert_eq!(returned.to_string(), reason);
            assert_eq!(*cleanup.lock().unwrap(), vec![(true, reason)]);
        }
    }

    fn routed_budget(fence: u32) -> RunBudget {
        RunBudget {
            renew_after: Duration::from_secs(1),
            cwd: BytePath::new(b"/".to_vec()).unwrap(),
            architecture: Architecture::Aarch64,
            abi: "test-abi".to_owned(),
            descriptor_floor: Some(fence),
            local_descriptors: false,
            routed_chdir: false,
        }
    }

    fn bound_fd(path: &[u8]) -> FdState {
        FdState {
            filesystem: None,
            object: ObjectId(Uuid::new_v4()),
            logical_path: Some(BytePath::new(path.to_vec()).unwrap()),
            directory: false,
            flags: OpenFlags::default(),
            offset: 0,
        }
    }

    /// Routed descriptors come from `[floor, floor + floor)` and nowhere else.
    ///
    /// The upper bound is what makes the fence mean anything. Without it the
    /// allocator scanned to `i32::MAX`, so the tracee was told
    /// `getrlimit = <floor>` while umbra would hand out far more, and the map it
    /// keeps per open grew unbounded.
    #[test]
    fn a_routed_descriptor_comes_from_the_fenced_range() {
        let mut s = supervisor();
        s.budget = Some(routed_budget(8));
        let mut context = s.process(task(1)).unwrap().context.clone();
        assert_eq!(
            s.allocate_descriptor(&context).unwrap(),
            Ok(TracedFd(8)),
            "the first routed descriptor is the floor itself"
        );
        // Never below the floor, however empty the table is: below it is the
        // kernel's range, and handing one out would be a wrong-object read.
        context.fds.insert(TracedFd(8), bound_fd(b"/held"));
        assert_eq!(s.allocate_descriptor(&context).unwrap(), Ok(TracedFd(9)));
    }

    /// Exhausting the range answers `EMFILE`, and the run survives it.
    ///
    /// `EMFILE` was converted from a run-stopping `Err` into a bound refusal in
    /// round 1, but the range it guarded was unbounded, so nothing could reach
    /// it: measured, a tracee held **400** routed descriptors with no refusal at
    /// all. With the range capped the refusal is reachable, which is what makes
    /// it worth having.
    #[test]
    fn exhausting_the_routed_range_answers_emfile_rather_than_stopping_the_run() {
        let mut s = supervisor();
        s.budget = Some(routed_budget(8));
        {
            let context = &mut s.process_mut(task(1)).unwrap().context;
            // The whole of `[8, 16)`.
            for number in 8..16 {
                context.fds.insert(TracedFd(number), bound_fd(b"/held"));
            }
        }
        let context = s.process(task(1)).unwrap().context.clone();
        assert_eq!(
            s.allocate_descriptor(&context).unwrap(),
            // 24 is `EMFILE` on Darwin and on Linux alike.
            Err(Errno(24)),
            "a full routed range must refuse rather than issue a number outside it"
        );

        // And releasing one makes exactly that number available again.
        let mut context = context;
        context.fds.remove(&TracedFd(11));
        assert_eq!(s.allocate_descriptor(&context).unwrap(), Ok(TracedFd(11)));
    }

    /// A run that routes nothing has no fence, and asking for a descriptor is a
    /// wiring fault rather than a refusal the tracee should see.
    #[test]
    fn allocating_a_routed_descriptor_without_a_fence_is_an_error_not_an_errno() {
        let s = supervisor();
        let context = s.process(task(1)).unwrap().context.clone();
        assert_eq!(
            s.allocate_descriptor(&context).unwrap_err().kind,
            ErrorKind::InvalidState
        );
    }

    /// Bind a routed descriptor exactly as an observed-successful routed open
    /// does, open file description included.
    fn open_routed(s: &mut Supervisor, owner: TaskId, fd: TracedFd, state: FdState) {
        let thread = ThreadId(owner.0);
        s.routed.insert(thread, RoutedEffect::Opened(fd, state));
        s.apply_routed_effect(
            owner,
            thread,
            &OperationOutcome::Success {
                return_value: fd.0 as u64,
            },
        )
        .unwrap();
    }

    /// Apply one routed effect with the given outcome.
    fn routed_outcome(
        s: &mut Supervisor,
        owner: TaskId,
        effect: RoutedEffect,
        outcome: OperationOutcome,
    ) {
        let thread = ThreadId(owner.0);
        s.routed.insert(thread, effect);
        s.apply_routed_effect(owner, thread, &outcome).unwrap();
    }

    fn transferred(s: &mut Supervisor, owner: TaskId, fd: i32, count: u64) {
        routed_outcome(
            s,
            owner,
            RoutedEffect::Advanced(TracedFd(fd)),
            OperationOutcome::Success {
                return_value: count,
            },
        );
    }

    fn view(s: &Supervisor, owner: TaskId, fd: i32) -> u64 {
        s.process(owner).unwrap().context.fds[&TracedFd(fd)].offset
    }

    fn child_of(s: &mut Supervisor, parent: TaskId, child: TaskId, kind: ChildKind) {
        s.handle_event(TraceEvent::Child {
            parent,
            child: ProcessHandle(child),
            kind,
        })
        .unwrap();
    }

    fn routed_file(close_on_exec: bool) -> FdState {
        FdState {
            flags: OpenFlags {
                write: true,
                close_on_exec,
                ..OpenFlags::default()
            },
            ..bound_fd(b"/out.txt")
        }
    }

    #[test]
    fn seek_shared_views() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        transferred(&mut s, task(1), 8, 5);
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        for (outcome, position) in [
            (OperationOutcome::Failure(Errno(22)), 5),
            (OperationOutcome::Success { return_value: 2 }, 2),
        ] {
            routed_outcome(&mut s, task(2), RoutedEffect::Sought(TracedFd(8)), outcome);
            assert_eq!(
                (view(&s, task(1), 8), view(&s, task(2), 8)),
                (position, position)
            );
        }
    }

    #[test]
    fn positional_no_advance() {
        let mut s = supervisor();
        s.budget = Some(routed_budget(8));
        let thread = ThreadId(task(1).0);
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        for (offset, expected) in [(None, 2), (Some(3), 2), (None, 4)] {
            s.record_routed_effect(
                thread,
                &FsOp::Read {
                    fd: TracedFd(8),
                    length: 4,
                    offset,
                },
            )
            .unwrap();
            s.apply_routed_effect(
                task(1),
                thread,
                &OperationOutcome::Success { return_value: 2 },
            )
            .unwrap();
            assert_eq!(view(&s, task(1), 8), expected);
        }
    }

    #[test]
    fn reserved_range() {
        for opcode in [
            umbra_platform::INTERPOSE_SEEK,
            umbra_platform::INTERPOSE_PREAD,
        ] {
            for (floor, raw) in [
                (None, 8),
                (Some(8), u64::MAX),
                (Some(8), 7),
                (Some(8), (1 << 32) + 8),
                (Some(8), 8),
            ] {
                let fd = TracedFd(raw as i32);
                let operation = if opcode == umbra_platform::INTERPOSE_SEEK {
                    FsOp::Seek {
                        fd,
                        delta: 0,
                        whence: 0,
                    }
                } else {
                    FsOp::Read {
                        fd,
                        length: 0,
                        offset: Some(0),
                    }
                };
                let (mut s, log) =
                    scripted_supervisor(operation, Ok(ResolvedAction::AllowBaseRead));
                s.budget = floor.map(routed_budget);
                let mut bytes = vec![0; 272];
                for (slot, value) in [(16, umbra_platform::INTERPOSE_TRAP), (0, opcode), (1, raw)] {
                    bytes[slot * 8..slot * 8 + 8].copy_from_slice(&value.to_le_bytes());
                }
                let result = s.handle_event(TraceEvent::SyscallEntry {
                    task: task(1),
                    thread: ThreadId(task(1).0),
                    registers: RegisterSet::new(Architecture::Aarch64, bytes).unwrap(),
                });
                let log = log.lock().unwrap();
                if floor.is_some() && raw == 8 {
                    result.unwrap();
                    assert_eq!(log.order(), ["emulate", "set_registers", "resume"]);
                    assert_eq!(
                        log.emulated()[0].outcome,
                        OperationOutcome::Failure(Errno(9))
                    );
                } else {
                    assert_eq!(result.unwrap_err().kind, ErrorKind::UnsupportedCapability);
                    assert!(log.order().is_empty());
                }
                assert!(s.operations.is_empty() && s.routed.is_empty());
            }
        }
    }

    /// A forked child and its parent share one position, in both directions
    /// (#172).
    #[test]
    fn a_forked_child_and_its_parent_share_one_position() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        transferred(&mut s, task(1), 8, 4);
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        transferred(&mut s, task(2), 8, 5);
        assert_eq!((view(&s, task(1), 8), view(&s, task(2), 8)), (9, 9));
        transferred(&mut s, task(1), 8, 6);
        assert_eq!((view(&s, task(1), 8), view(&s, task(2), 8)), (15, 15));
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(2));
    }

    /// A spawned child drops close-on-exec entries (#189) and shares the rest
    /// (#190).
    #[test]
    fn a_spawned_child_drops_close_on_exec_and_shares_the_rest() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(true));
        transferred(&mut s, task(1), 8, 11);
        open_routed(&mut s, task(1), TracedFd(9), routed_file(false));
        transferred(&mut s, task(1), 9, 2);
        child_of(&mut s, task(1), task(2), ChildKind::Spawn);
        assert_eq!(
            s.process(task(2))
                .unwrap()
                .context
                .fds
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            vec![TracedFd(9)]
        );
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(1));
        assert_eq!(s.ofds.references((task(1), TracedFd(9))), Some(2));
        transferred(&mut s, task(2), 9, 3);
        assert_eq!(view(&s, task(1), 9), 5);
    }

    #[test]
    fn twinsign_round3_lookup_admission() {
        let mut h = crate::native_test_support::Harness::new(&[(b"file", b"contents")]);
        let a = h.child(2);
        let b = h.child(3);
        let retired = h.child(4);
        let c = h.child(5);
        let exited = h.child(6);
        let earlier = h.child(7);
        let path = BytePath::new(b"/file".to_vec()).unwrap();
        let open = || FsOp::Open {
            dir: DirRef::Cwd,
            path: path.clone(),
            flags: OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
            mode: 0,
        };
        let lookup = |task: TaskId| TraceEvent::ScriptLookup {
            task,
            thread: ThreadId(task.0),
            path: path.clone(),
        };
        h.entry_for(a, open()).unwrap();
        assert!(matches!(
            h.supervisor.native_admission.slot,
            crate::native_admission::Slot::PreparedOwner(..)
        ));
        let mark = h.mark();
        h.entry_for(earlier, open()).unwrap();
        h.supervisor.handle_event(lookup(b)).unwrap();
        h.supervisor.handle_event(lookup(retired)).unwrap();
        h.supervisor.handle_event(lookup(exited)).unwrap();
        h.entry_for(c, open()).unwrap();
        h.supervisor
            .handle_event(TraceEvent::Exit {
                task: exited,
                status: ExitStatus::Code(0),
            })
            .unwrap();
        h.supervisor
            .handle_event(TraceEvent::ThreadExited {
                task: retired,
                thread: ThreadId(retired.0),
            })
            .unwrap();
        assert!(h.resumes_since(mark).is_empty());
        h.outcome_for(a, OperationOutcome::Success { return_value: 7 })
            .unwrap();
        let first = h.resumes_since(mark);
        assert_eq!(first.last().unwrap().thread, ThreadId(earlier.0));
        assert!(!first
            .iter()
            .any(|r| matches!(r.mode, ResumeMode::ScriptBase(_))));
        let mark = h.mark();
        h.outcome_for(earlier, OperationOutcome::Success { return_value: 7 })
            .unwrap();
        let resumes = h.resumes_since(mark);
        let peers: Vec<_> = resumes
            .iter()
            .filter(|r| r.thread != ThreadId(earlier.0))
            .collect();
        assert_eq!(
            peers.iter().map(|r| r.thread).collect::<Vec<_>>(),
            [ThreadId(b.0), ThreadId(c.0)]
        );
        assert!(matches!(
            peers[0].mode,
            ResumeMode::ScriptBase(umbra_core::ScriptView::Base)
        ));
        h.outcome_for(c, OperationOutcome::Success { return_value: 8 })
            .unwrap();
        // A lock owner must not wait on a launch it might itself block.
        h.entry_with_flags(a, open(), 0x20).unwrap();
        assert_eq!(
            h.supervisor.handle_event(lookup(b)).unwrap_err().kind,
            ErrorKind::InvalidState
        );
    }

    #[test]
    fn f311_inheritance_preserves_context_with_held_entry() {
        use crate::native_admission::{Entry, Slot};
        for kind in [ChildKind::Spawn, ChildKind::Fork] {
            let mut s = supervisor();
            open_routed(&mut s, task(1), TracedFd(8), routed_file(true));
            open_routed(&mut s, task(1), TracedFd(9), routed_file(false));
            transferred(&mut s, task(1), 9, 2);
            s.process_mut(task(1)).unwrap().context.cwd =
                BytePath::new(b"/inherited".to_vec()).unwrap();
            child_of(&mut s, task(1), task(3), ChildKind::Spawn);
            let entry = |task_id| Entry {
                task: task_id,
                thread: ThreadId(task_id.0),
                image: 0,
                request: crate::native_admission::Request::Syscall(
                    RegisterSet::new(Architecture::Aarch64, vec![0; 272]).unwrap(),
                ),
                lock_at_open: false,
            };
            s.native_admission.slot = Slot::AwaitingUnpreparedReturn(entry(task(3)));
            child_of(&mut s, task(1), task(2), kind);
            s.native_admission.held.push_back(entry(task(2)));
            s.process_mut(task(1)).unwrap().context.cwd =
                BytePath::new(b"/later".to_vec()).unwrap();
            transferred(&mut s, task(1), 9, 3);
            let child = &s.process(task(2)).unwrap().context;
            assert_eq!(child.cwd.as_bytes(), b"/inherited");
            assert_eq!(
                child.fds.contains_key(&TracedFd(8)),
                kind == ChildKind::Fork
            );
            assert_eq!(view(&s, task(2), 9), 5);
            assert_eq!(s.ofds.references((task(1), TracedFd(9))), Some(3));
            if kind == ChildKind::Fork {
                s.handle_event(TraceEvent::Exec {
                    task: task(2),
                    thread: ThreadId(task(2).0),
                    exec_generation: 1,
                })
                .unwrap();
                assert!(s.native_admission.held.is_empty());
                assert!(!s
                    .process(task(2))
                    .unwrap()
                    .context
                    .fds
                    .contains_key(&TracedFd(8)));
                assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(1));
                assert_eq!(view(&s, task(2), 9), 5);
            }
            assert_eq!(s.native_admission.slot.entry().unwrap().task, task(3));
        }
    }

    fn inherited_native_entry(kind: ChildKind) {
        let mut h =
            crate::native_test_support::Harness::with_receipts(&[(b"inherited/file", b"contents")]);
        let root = TaskId(h.thread().0);
        open_routed(&mut h.supervisor, root, TracedFd(8), routed_file(true));
        open_routed(&mut h.supervisor, root, TracedFd(9), routed_file(false));
        transferred(&mut h.supervisor, root, 9, 2);
        h.supervisor.process_mut(root).unwrap().context.cwd =
            BytePath::new(b"/inherited".to_vec()).unwrap();
        let owner = h.child(3);
        let operation = || FsOp::Open {
            dir: DirRef::Cwd,
            path: BytePath::new(b"file".to_vec()).unwrap(),
            flags: OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
            mode: 0,
        };
        h.entry_for(owner, operation()).unwrap();
        let child = h.child_kind(2, kind);
        h.entry_for(child, operation()).unwrap();
        h.supervisor.process_mut(root).unwrap().context.cwd =
            BytePath::new(b"/later".to_vec()).unwrap();
        transferred(&mut h.supervisor, root, 9, 3);
        assert_eq!(
            h.supervisor
                .process(child)
                .unwrap()
                .context
                .fds
                .contains_key(&TracedFd(8)),
            kind == ChildKind::Fork
        );
        if kind == ChildKind::Fork {
            h.supervisor
                .handle_event(TraceEvent::Exec {
                    task: child,
                    thread: ThreadId(child.0),
                    exec_generation: 1,
                })
                .unwrap();
            h.entry_for(child, operation()).unwrap();
        }
        h.outcome_for(owner, OperationOutcome::Success { return_value: 7 })
            .unwrap();
        h.outcome_for(child, OperationOutcome::Success { return_value: 8 })
            .unwrap();
        let contexts = h.resolved_contexts();
        assert_eq!(contexts.len(), 2);
        let observed = &contexts[1];
        assert_eq!(observed.task, child);
        assert_eq!(observed.cwd.as_bytes(), b"/inherited");
        assert!(!observed.fds.contains_key(&TracedFd(8)));
        assert_eq!(observed.fds[&TracedFd(9)].offset, 5);
        assert_eq!(observed.exec_generation, u64::from(kind == ChildKind::Fork));
        assert_eq!(
            h.receipts()
                .iter()
                .filter(|s| s.starts_with("commit ok"))
                .count(),
            2
        );
        assert!(!h.supervisor.is_poisoned());
    }

    #[test]
    fn f311_spawn_context_while_held() {
        inherited_native_entry(ChildKind::Spawn);
    }

    #[test]
    fn f311_fork_exec_context_while_held() {
        inherited_native_entry(ChildKind::Fork);
    }

    #[test]
    fn f311_routed_admission_unchanged() {
        let mut h =
            crate::native_test_support::Harness::with_routed_receipts(&[(b"file", b"contents")]);
        let root = TaskId(h.thread().0);
        let peer = h.child(2);
        h.supervisor.budget.as_mut().unwrap().descriptor_floor = Some(64);
        let operation = || FsOp::Open {
            dir: DirRef::Cwd,
            path: BytePath::new(b"file".to_vec()).unwrap(),
            flags: OpenFlags {
                read: true,
                ..OpenFlags::default()
            },
            mode: 0,
        };
        h.entry_for(root, operation()).unwrap();
        let mark = h.mark();
        let error = h.entry_for(peer, operation()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidState);
        assert_eq!(error.operation, "supervisor.routing");
        assert_eq!(
            error.context,
            "an event arrived between a routed operation's entry and its exit"
        );
        assert!(h.resumes_since(mark).is_empty());
        assert_eq!(
            h.receipts()
                .iter()
                .filter(|s| s.starts_with("prepare ok"))
                .count(),
            1
        );
    }

    #[test]
    fn writer_exec_last_reference() {
        let mut s = supervisor();
        let state = routed_file(true);

        let a = (task(1), TracedFd(8));
        let b = (task(1), TracedFd(9));
        open_routed(&mut s, a.0, a.1, state.clone());
        assert!(s.ofds.flock(a, 6).unwrap());
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        routed_outcome(
            &mut s,
            task(1),
            RoutedEffect::Closed(a.1),
            OperationOutcome::Success { return_value: 0 },
        );
        open_routed(&mut s, b.0, b.1, state);
        assert!(!s.ofds.flock(b, 6).unwrap());
        s.handle_event(TraceEvent::Exec {
            task: task(2),
            thread: ThreadId(task(2).0),
            exec_generation: 1,
        })
        .unwrap();
        assert!(s.ofds.flock(b, 6).unwrap());
    }

    /// The exec sweep releases the swept descriptor's reference and leaves the
    /// parent's view where it was.
    #[test]
    fn an_exec_sweep_releases_the_child_s_reference() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(true));
        transferred(&mut s, task(1), 8, 4);
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(2));
        s.handle_event(TraceEvent::Exec {
            task: task(2),
            thread: ThreadId(task(2).0),
            exec_generation: 1,
        })
        .unwrap();
        assert!(s.process(task(2)).unwrap().context.fds.is_empty());
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(1));
        assert_eq!(view(&s, task(1), 8), 4);
    }

    /// Exit releases every reference the process held; the last close frees
    /// the description.
    #[test]
    fn exit_releases_and_the_last_close_frees_the_description() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        s.handle_event(TraceEvent::Exit {
            task: task(2),
            status: ExitStatus::Code(0),
        })
        .unwrap();
        assert!(s.process(task(2)).unwrap().context.fds.is_empty());
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(1));
        routed_outcome(
            &mut s,
            task(1),
            RoutedEffect::Closed(TracedFd(8)),
            OperationOutcome::Success { return_value: 0 },
        );
        assert!(s.ofds.is_empty());
    }

    /// A refused transfer moves no position and a refused close releases
    /// nothing.
    #[test]
    fn a_refused_routed_operation_changes_no_open_file_description() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        transferred(&mut s, task(1), 8, 4);
        child_of(&mut s, task(1), task(2), ChildKind::Fork);
        routed_outcome(
            &mut s,
            task(2),
            RoutedEffect::Advanced(TracedFd(8)),
            OperationOutcome::Failure(Errno(5)),
        );
        assert_eq!((view(&s, task(1), 8), view(&s, task(2), 8)), (4, 4));
        routed_outcome(
            &mut s,
            task(1),
            RoutedEffect::Closed(TracedFd(8)),
            OperationOutcome::Failure(Errno(9)),
        );
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(2));
        assert!(s
            .process(task(1))
            .unwrap()
            .context
            .fds
            .contains_key(&TracedFd(8)));
    }

    /// Two opens of one object are two descriptions with two positions.
    #[test]
    fn independent_opens_of_one_object_do_not_share_a_position() {
        let mut s = supervisor();
        let file = routed_file(false);
        open_routed(&mut s, task(1), TracedFd(8), file.clone());
        open_routed(&mut s, task(1), TracedFd(9), file);
        transferred(&mut s, task(1), 8, 7);
        assert_eq!((view(&s, task(1), 8), view(&s, task(1), 9)), (7, 0));
    }

    /// While a routed effect is pending, only its own thread's exit is admitted;
    /// with nothing pending, everything is.
    #[test]
    fn only_the_owning_exit_is_admitted_while_a_routed_effect_is_pending() {
        let mut s = supervisor();
        let others = |owner: ThreadId| {
            vec![
                TraceEvent::SyscallExit {
                    task: task(2),
                    thread: ThreadId(task(2).0),
                    outcome: OperationOutcome::Success { return_value: 0 },
                },
                TraceEvent::SyscallEntry {
                    task: task(2),
                    thread: ThreadId(task(2).0),
                    registers: RegisterSet::new(Architecture::Aarch64, vec![]).unwrap(),
                },
                TraceEvent::Child {
                    parent: task(1),
                    child: ProcessHandle(task(3)),
                    kind: ChildKind::Fork,
                },
                TraceEvent::Exit {
                    task: task(1),
                    status: ExitStatus::Code(0),
                },
                TraceEvent::Exec {
                    task: task(1),
                    thread: owner,
                    exec_generation: 1,
                },
            ]
        };
        let owner = ThreadId(task(1).0);
        let own_exit = TraceEvent::SyscallExit {
            task: task(1),
            thread: owner,
            outcome: OperationOutcome::Success { return_value: 6 },
        };
        // Nothing pending: everything is admitted.
        for event in others(owner).iter().chain([&own_exit]) {
            assert!(s.admit_during_routed_effect(event).is_ok(), "{event:?}");
        }
        s.routed.insert(owner, RoutedEffect::Advanced(TracedFd(8)));
        assert!(s.admit_during_routed_effect(&own_exit).is_ok());
        for event in others(owner) {
            assert_eq!(
                s.admit_during_routed_effect(&event).unwrap_err().kind,
                ErrorKind::InvalidState,
                "{event:?}"
            );
        }
    }

    /// A clone child is refused, not treated as a fork: `CLONE_FILES` would share
    /// the table, not its descriptions.
    #[test]
    fn a_clone_child_is_refused_rather_than_treated_as_a_fork() {
        let mut s = supervisor();
        let refused = s.handle_event(TraceEvent::Child {
            parent: task(1),
            child: ProcessHandle(task(2)),
            kind: ChildKind::Clone,
        });
        assert_eq!(refused.unwrap_err().kind, ErrorKind::UnsupportedCapability);
        assert!(s.process(task(2)).is_err());
    }

    /// The guard is wired into `dispatch`, not only correct in isolation: an
    /// event that arrives while a routed effect is pending is refused through
    /// `handle_event`, poisons the run, and changes no descriptor state. The
    /// test above pins the predicate; this one pins its use, so removing the
    /// call from `dispatch` turns it red.
    #[test]
    fn an_event_between_a_routed_entry_and_its_exit_is_refused_by_dispatch() {
        let mut s = supervisor();
        open_routed(&mut s, task(1), TracedFd(8), routed_file(false));
        s.routed
            .insert(ThreadId(task(1).0), RoutedEffect::Advanced(TracedFd(8)));
        let refused = s.handle_event(TraceEvent::Child {
            parent: task(1),
            child: ProcessHandle(task(2)),
            kind: ChildKind::Fork,
        });
        assert_eq!(refused.unwrap_err().kind, ErrorKind::InvalidState);
        assert!(s.poisoned);
        assert!(s.process(task(2)).is_err());
        let refused = s.handle_event(TraceEvent::Exit {
            task: task(1),
            status: ExitStatus::Code(0),
        });
        assert_eq!(refused.unwrap_err().kind, ErrorKind::InvalidState);
        assert!(s
            .process(task(1))
            .unwrap()
            .context
            .fds
            .contains_key(&TracedFd(8)));
        assert_eq!(s.ofds.references((task(1), TracedFd(8))), Some(1));
    }

    #[test]
    fn fork_keeps_cloexec_dirfd_until_child_exec() {
        let mut s = supervisor();
        open_routed(
            &mut s,
            task(1),
            TracedFd(3),
            FdState {
                filesystem: None,
                object: ObjectId(Uuid::new_v4()),
                logical_path: Some(BytePath::new(b"/directory".to_vec()).unwrap()),
                directory: true,
                flags: OpenFlags {
                    close_on_exec: true,
                    ..OpenFlags::default()
                },
                offset: 0,
            },
        );
        s.handle_event(TraceEvent::Child {
            parent: task(1),
            child: ProcessHandle(task(2)),
            kind: ChildKind::Fork,
        })
        .unwrap();
        assert_eq!(
            s.process(task(2)).unwrap().context.fds,
            s.process(task(1)).unwrap().context.fds
        );
        s.handle_event(TraceEvent::Exec {
            task: task(2),
            thread: ThreadId(task(2).0),
            exec_generation: 1,
        })
        .unwrap();
        assert!(s.process(task(2)).unwrap().context.fds.is_empty());
        assert!(s
            .process(task(1))
            .unwrap()
            .context
            .fds
            .contains_key(&TracedFd(3)));
    }
    #[test]
    fn unknown_exit_cannot_complete_a_live_tree_and_duplicates_do_not_count() {
        let mut s = supervisor();
        assert_eq!(
            s.handle_event(TraceEvent::Exit {
                task: task(99),
                status: ExitStatus::Code(0)
            })
            .unwrap_err()
            .kind,
            ErrorKind::InvalidState
        );
        assert_eq!((s.live, s.exited), (1, 0));
        assert!(s.poisoned);
        assert!(s.run().is_err());
        let mut s = supervisor();
        for _ in 0..2 {
            s.handle_event(TraceEvent::Exit {
                task: task(1),
                status: ExitStatus::Code(0),
            })
            .unwrap();
        }
        assert_eq!((s.live, s.exited), (0, 1));
    }
    #[test]
    fn decoder_callback_renews_before_another_provider_read() {
        let mut control = Fake;
        let mut namespace = Fake;
        let mut deadline = Some(Instant::now());
        let mut memory = TaskMemory {
            control: &mut control,
            namespace: &mut namespace,
            task: task(1),
            renew_at: &mut deadline,
            interval: Some(Duration::from_secs(1)),
        };
        assert_eq!(
            memory.read(0, &mut [0]).unwrap_err().kind,
            ErrorKind::LeaseLost
        );
    }

    use std::sync::{Arc, Mutex};

    // What the platform was asked to do, in order, so a test can pin both the
    // emulated value and that registers were installed before the thread ran.
    enum Recorded {
        Emulate(EmulatedResult),
        SetRegisters(ThreadId),
        Resume(ResumeCommand),
    }
    #[derive(Default)]
    struct Recording {
        events: Vec<Recorded>,
    }
    impl Recording {
        fn order(&self) -> Vec<&'static str> {
            self.events
                .iter()
                .map(|e| match e {
                    Recorded::Emulate(_) => "emulate",
                    Recorded::SetRegisters(_) => "set_registers",
                    Recorded::Resume(_) => "resume",
                })
                .collect()
        }
        fn emulated(&self) -> Vec<EmulatedResult> {
            self.events
                .iter()
                .filter_map(|e| match e {
                    Recorded::Emulate(r) => Some(r.clone()),
                    _ => None,
                })
                .collect()
        }
        fn set_register_threads(&self) -> Vec<ThreadId> {
            self.events
                .iter()
                .filter_map(|e| match e {
                    Recorded::SetRegisters(t) => Some(*t),
                    _ => None,
                })
                .collect()
        }
        fn resumes(&self) -> Vec<ResumeCommand> {
            self.events
                .iter()
                .filter_map(|e| match e {
                    Recorded::Resume(c) => Some(c.clone()),
                    _ => None,
                })
                .collect()
        }
    }

    // A platform double that records what the supervisor drives it to do. Its
    // `decode_entry` returns a fixed `FsOp`, so no real register decoding is
    // needed; every other unused entry point is `unreachable!`.
    struct Recorder {
        op: FsOp,
        log: Arc<Mutex<Recording>>,
    }
    impl TraceBackend for Recorder {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("unexpected syscall copyout in this test")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, thread: ThreadId, _: &RegisterSet) -> Result<()> {
            self.log
                .lock()
                .unwrap()
                .events
                .push(Recorded::SetRegisters(thread));
            Ok(())
        }
        fn resume(&mut self, command: ResumeCommand) -> Result<()> {
            self.log
                .lock()
                .unwrap()
                .events
                .push(Recorded::Resume(command));
            Ok(())
        }
    }
    impl TraceControl for Recorder {
        fn prepare_local_host(
            &mut self,
            _: ThreadId,
            operation: PhysicalOperation,
        ) -> Result<PreparedRewrite> {
            Ok(PreparedRewrite {
                operation,
                arguments: Vec::new(),
                memory_writes: Vec::new(),
            })
        }
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for Recorder {
        fn decode_entry(&self, _: &RegisterSet, _: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
            Ok(Some(self.op.clone()))
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            unreachable!()
        }
        fn emulate_result(&self, _: &mut RegisterSet, result: &EmulatedResult) -> Result<()> {
            self.log
                .lock()
                .unwrap()
                .events
                .push(Recorded::Emulate(result.clone()));
            Ok(())
        }
    }

    // A namespace double that answers `resolve` with a scripted result. Every
    // journaled entry point panics: a denial or a resumed passthrough must never
    // mint an operation, so reaching one is the bug the tests guard against.
    struct Scripted {
        answer: Result<ResolvedAction>,
        readlink_history: Option<Arc<Mutex<Vec<Option<IoBuffer>>>>>,
        readlink_buffer: Option<IoBuffer>,
    }
    impl NamespaceResolver for Scripted {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            if let Some(history) = &self.readlink_history {
                history.lock().unwrap().push(self.readlink_buffer.take());
            }
            self.answer.clone()
        }
    }
    impl NamespaceSession for Scripted {
        fn set_readlink_buffer(&mut self, address: u64, length: u32) -> Result<()> {
            assert!(
                self.readlink_history.is_some(),
                "unexpected readlink binding"
            );
            assert!(address.checked_add(u64::from(length)).is_some());
            self.readlink_buffer = Some(IoBuffer { address, length });
            Ok(())
        }
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            panic!("a denial or passthrough must not reach journaled preparation")
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            panic!("no operation was minted to observe")
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            panic!("no operation was minted to commit")
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            panic!("no operation was minted to abort")
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            unreachable!()
        }
    }

    fn scripted_supervisor(
        op: FsOp,
        answer: Result<ResolvedAction>,
    ) -> (Supervisor, Arc<Mutex<Recording>>) {
        let log = Arc::new(Mutex::new(Recording::default()));
        let mut s = Supervisor::with_namespace(
            RunId(Uuid::new_v4()),
            PlatformSession {
                control: Box::new(Recorder {
                    op: op.clone(),
                    log: log.clone(),
                }),
                abi: Box::new(Recorder {
                    op,
                    log: log.clone(),
                }),
            },
            Box::new(Scripted {
                answer,
                readlink_history: None,
                readlink_buffer: None,
            }),
            None,
        );
        s.track_process(task(1), None);
        s.state.processes.root = Some(ProcessHandle(task(1)));
        s.live = 1;
        s.state.lifecycle = RunLifecycle::Running;
        (s, log)
    }

    #[test]
    fn routed_device_fd_bound_before_stub() {
        let path = BytePath::new(b"/dev/fd/63".to_vec()).unwrap();
        let operation = FsOp::Open {
            dir: DirRef::Cwd,
            path: path.clone(),
            flags: OpenFlags::default(),
            mode: 0,
        };
        let (mut s, log) =
            scripted_supervisor(operation.clone(), Ok(ResolvedAction::Deny(Errno(9))));
        s.budget = Some(routed_budget(4096));
        let thread = ThreadId(task(1).0);
        // Resolution accepted an unbound 63. Install a low alias before
        // delivering the matching open stub, as a sibling dup2 could do.
        let physical = umbra_core::PhysicalOperation {
            operation,
            paths: vec![umbra_core::PathRewrite {
                operand: umbra_core::PathOperand::Path,
                path: umbra_core::PhysicalPath(path),
            }],
        };
        s.device_open.insert(thread, (task(1), 0, physical));
        s.process_mut(task(1))
            .unwrap()
            .context
            .fds
            .insert(TracedFd(63), bound_fd(b"/held"));
        let mut bytes = vec![0; 272];
        bytes[16 * 8] = 5;
        let registers = RegisterSet::new(Architecture::Aarch64, bytes).unwrap();
        let failure = s
            .dispatch_syscall_entry(task(1), thread, registers)
            .unwrap_err();
        assert_eq!(failure.kind, ErrorKind::UnsupportedCapability);
        assert!(failure.to_string().contains("routed descriptor binding"));
        assert!(log.lock().unwrap().events.is_empty());
        println!("routed: bound-before-stub checked=1");
    }

    // A non-mutating `Stat` (dispatch => ReadThrough); (a) and (b) differ only in
    // the scripted resolve answer.
    fn stat_entry() -> (FsOp, TraceEvent) {
        let op = FsOp::Stat {
            dir: DirRef::Cwd,
            path: BytePath::new(b"/probe".to_vec()).unwrap(),
            follow: true,
        };
        let event = TraceEvent::SyscallEntry {
            task: task(1),
            thread: ThreadId(task(1).0),
            registers: RegisterSet::new(Architecture::Aarch64, vec![]).unwrap(),
        };
        (op, event)
    }

    #[test]
    fn absent_not_found_still_resumes_the_tracees_own_syscall() {
        let (op, event) = stat_entry();
        let (mut s, log) = scripted_supervisor(
            op,
            Err(UmbraError::new(
                ErrorKind::NotFound,
                "overlay.resolve",
                "target absent",
            )),
        );
        assert!(s.handle_event(event).is_ok());
        let log = log.lock().unwrap();
        // The tracee's own unrewritten syscall is resumed byte-for-byte: nothing
        // is emulated and no register is installed.
        assert_eq!(log.order(), vec!["resume"]);
        assert!(log.set_register_threads().is_empty());
        assert_eq!(
            log.resumes(),
            vec![ResumeCommand {
                thread: ThreadId(task(1).0),
                mode: ResumeMode::Syscall,
                signal: None,
            }]
        );
        // No operation slot was minted (the Scripted panics did not fire).
        assert!(s.operations.is_empty());
        assert!(!s.is_poisoned());
    }

    // What the namespace was asked to journal on the exit path, so a test can
    // pin the abort *reason* and not merely that abort was called.
    #[derive(Default)]
    struct Journaled {
        observed: Vec<OperationOutcome>,
        aborts: Vec<AbortReason>,
    }

    // A namespace double for the syscall-exit path, reporting a **scripted
    // verdict**. It deliberately does not model `Overlay::abort`'s rule: the
    // supervisor only ever *reads* the namespace's verdict and never computes
    // it, so a verdict handed in per construction is the whole of what these
    // tests need from a namespace.
    //
    // The real rule is pinned against a real `Overlay` over real storage by
    // `crates/umbra-supervisor/tests/kernel_refusal.rs`
    // ([#57](https://github.com/invakid404/umbra/issues/57)). That file is the
    // authority; **deleting it un-pins `Overlay::abort`'s rule**, because this
    // double no longer carries a copy of it to fall back on. The copy it used to
    // carry drifted twice — the `created` gate in #53's review, the
    // error-kind flattening in #69's — which is why it is gone.
    //
    // What the tests below therefore cover is the supervisor's half alone: that
    // it sends the observed fact as the abort reason, that it propagates
    // whatever verdict it gets back, and that it fails closed on a refusal.
    struct Journaling {
        log: Arc<Mutex<Journaled>>,
        // What the namespace answers this abort with, decided by whoever built
        // the double rather than computed from the reason or the recorded
        // outcome. `Ok(())` is a reconciliation, `Err(..)` a refusal; the
        // supervisor branches on neither the kind nor the context.
        verdict: Result<()>,
    }
    // The refusal the poison test scripts. Its kind and context are the real
    // overlay's uncorroborated-abort refusal; its operation string is this
    // helper's own, because the engine stamps every error it raises with the
    // operation `"overlay"`. Nothing here is a claim about production — the
    // harness asserts the real error, including the two kinds this one cannot
    // be both of at once.
    fn unreconcilable() -> UmbraError {
        UmbraError::new(
            ErrorKind::InvalidState,
            "overlay.abort",
            "aborted effects require reconciliation",
        )
    }
    impl NamespaceResolver for Journaling {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            panic!("only the syscall exit is driven; the entry already resolved")
        }
    }
    impl NamespaceSession for Journaling {
        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            panic!("only the syscall exit is driven; the entry already prepared")
        }
        fn observe_result(&mut self, _: OperationId, outcome: &OperationOutcome) -> Result<()> {
            self.log.lock().unwrap().observed.push(outcome.clone());
            Ok(())
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            panic!("an observed kernel failure must never commit")
        }
        fn abort(&mut self, _: OperationId, reason: &AbortReason) -> Result<()> {
            self.log.lock().unwrap().aborts.push(reason.clone());
            self.verdict.clone()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            unreachable!()
        }
    }

    fn exit_supervisor(
        op: FsOp,
        verdict: Result<()>,
    ) -> (Supervisor, Arc<Mutex<Recording>>, Arc<Mutex<Journaled>>) {
        let log = Arc::new(Mutex::new(Recording::default()));
        let journaled = Arc::new(Mutex::new(Journaled::default()));
        let mut s = Supervisor::with_namespace(
            RunId(Uuid::new_v4()),
            PlatformSession {
                control: Box::new(Recorder {
                    op: op.clone(),
                    log: log.clone(),
                }),
                abi: Box::new(Recorder {
                    op,
                    log: log.clone(),
                }),
            },
            Box::new(Journaling {
                log: journaled.clone(),
                verdict,
            }),
            None,
        );
        s.track_process(task(1), None);
        s.state.processes.root = Some(ProcessHandle(task(1)));
        s.live = 1;
        s.state.lifecycle = RunLifecycle::Running;
        (s, log, journaled)
    }

    // The shared body of the kernel-refusal cases. The entry path is covered
    // elsewhere, so only the exit is driven: the operation slot the entry would
    // have minted is seeded, which keeps the recorded platform calls below the
    // exit's behaviour alone.
    fn a_refused_syscall_reconciles_and_resumes(op: FsOp, errno: Errno) {
        assert!(
            matches!(
                umbra_overlay::dispatch(&op),
                umbra_overlay::Dispatch::Materialise | umbra_overlay::Dispatch::Whiteout
            ),
            "the contract under test is the Materialise/Whiteout class"
        );
        let thread = ThreadId(task(1).0);
        let (mut s, log, journaled) = exit_supervisor(op, Ok(()));
        s.operations.insert(thread, OperationId(Uuid::new_v4()));
        s.handle_event(TraceEvent::SyscallExit {
            task: task(1),
            thread,
            outcome: OperationOutcome::Failure(errno),
        })
        .unwrap();
        // The run continues: no poison latch and no recovery lifecycle.
        assert!(!s.is_poisoned());
        assert_eq!(s.state.lifecycle, RunLifecycle::Running);
        // The slot is released, so the thread's next entry is not rejected as
        // one still awaiting its exit.
        assert!(s.operations.is_empty());
        let journaled = journaled.lock().unwrap();
        // Assert the reason's value, not just the call: a synthetic
        // `Failed(..)` here is exactly the pre-#53 behaviour, and a bare count
        // would not notice it coming back.
        assert!(
            matches!(journaled.aborts.as_slice(), [AbortReason::KernelRefused(e)] if *e == errno),
            "the observed errno must reach the namespace as the abort reason"
        );
        assert_eq!(journaled.observed, vec![OperationOutcome::Failure(errno)]);
        let log = log.lock().unwrap();
        // The rewritten syscall executed, so the tracee's own return register
        // already carries the kernel's errno: the exit resumes it and emulates
        // nothing. Contrast the `Deny` path, where no syscall ran.
        assert_eq!(log.order(), vec!["resume"]);
        assert!(log.set_register_threads().is_empty());
        assert_eq!(
            log.resumes(),
            vec![ResumeCommand {
                thread,
                mode: ResumeMode::Syscall,
                signal: None,
            }]
        );
    }

    // Case (a): a metadata mutation the kernel refuses with EPERM, which is what
    // an unprivileged tracee gets routinely. `Chmod` also pins that the fix is
    // keyed on the dispatch class and not on the variants the overlay engine
    // happens to resolve today.
    #[test]
    fn a_kernel_refused_chmod_is_reconciled_and_the_tracee_keeps_its_errno() {
        a_refused_syscall_reconciles_and_resumes(
            FsOp::Chmod {
                dir: DirRef::Cwd,
                path: BytePath::new(b"/file".to_vec()).unwrap(),
                mode: 0o600,
                follow: true,
            },
            Errno(1),
        );
    }

    // Case (c): the data path, to show the reconciliation is class-wide rather
    // than metadata-shaped.
    #[test]
    fn a_kernel_refused_write_is_reconciled_and_the_tracee_keeps_its_errno() {
        a_refused_syscall_reconciles_and_resumes(
            FsOp::Write {
                fd: TracedFd(3),
                length: 4096,
                offset: None,
            },
            Errno(28),
        );
    }

    // The creating `Open` the real overlay reconciles, and the one the
    // resumed-with-its-errno test below drives. Its parent directory exists in
    // neither the shadow nor the base, so `prepare` materialises a directory
    // over nothing and records both it and the file for rollback.
    //
    // No longer argued here: which op the real overlay latches, and why this one
    // does not. `tests/kernel_refusal.rs` demonstrates the reconciliation
    // against a real `Overlay` on this very op, ancestor included. What is left
    // for this helper to say is only what the supervisor sees, which is a
    // verdict it reads and does not compute.
    fn creating_open_under_an_absent_parent() -> FsOp {
        FsOp::Open {
            dir: DirRef::Cwd,
            path: BytePath::new(b"/newdir/fresh".to_vec()).unwrap(),
            flags: OpenFlags {
                write: true,
                create: true,
                ..OpenFlags::default()
            },
            mode: 0o640,
        }
    }

    // An op whose undo the backend can refuse. A logical symlink is the richest
    // instance: `create_symlink` writes a target blob, a placeholder and a
    // backing index keyed on the placeholder's backend object ID, and the
    // reconciled abort removes all three plus any ancestor materialised for the
    // placeholder — four objects, any one of whose removals the storage backend
    // can refuse, at which point the overlay poisons rather than reporting a
    // reconciliation it did not perform. Pinned in `umbra-overlay` by the three
    // `a_symlink_rollback_that_cannot_unlink_…_poisons` siblings.
    //
    // (b) `resolve` answers `Emulate` for `FsOp::Symlink`, so the supervisor's
    //     own `syscall_exit` would not reach this refusal today. The property
    //     under test is "when the namespace refuses, the exit fails closed",
    //     which is the supervisor's behaviour and not the op's reachability.
    //     That caveat still stands; the one that said turning this into
    //     machinery needs an integration harness does not —
    //     `tests/kernel_refusal.rs` is that harness, and
    //     `a_rollback_the_backend_refuses_poisons_the_run_with_the_backends_own_kind`
    //     drives a refused undo through a real `Overlay` on an op that *is*
    //     reachable.
    fn a_symlink_whose_undo_the_backend_can_refuse() -> FsOp {
        FsOp::Symlink {
            target: BytePath::new(b"/target".to_vec()).unwrap(),
            link_dir: DirRef::Cwd,
            link_name: BytePath::new(b"/link".to_vec()).unwrap(),
        }
    }

    // Case (d) at supervisor level. The property is about the supervisor, not
    // about which op triggers it: reconciliation is the namespace's verdict to
    // give, not an error the supervisor may swallow, so when the namespace
    // refuses, the exit must fail closed -- the run poisons, the lifecycle
    // latches, and nothing is resumed. The supervisor still passes
    // `KernelRefused` down; what changes is the answer it gets back. Named for
    // the property rather than the trigger because the trigger keeps moving: a
    // plain creating `open` became reconcilable in #55, a creating `open` under
    // an absent parent in #64, and the op below is what is left.
    #[test]
    fn a_namespace_refusal_on_the_exit_path_poisons_the_run_and_resumes_nothing() {
        let thread = ThreadId(task(1).0);
        let (mut s, log, journaled) = exit_supervisor(
            a_symlink_whose_undo_the_backend_can_refuse(),
            Err(unreconcilable()),
        );
        s.operations.insert(thread, OperationId(Uuid::new_v4()));
        assert_eq!(
            s.handle_event(TraceEvent::SyscallExit {
                task: task(1),
                thread,
                outcome: OperationOutcome::Failure(Errno(1)),
            })
            .unwrap_err()
            .kind,
            // The kind this test *scripted*, not a claim about production: the
            // supervisor propagates whatever the namespace returned and branches
            // on none of it, so what this pins is that the error reached the
            // caller. The kind a real `Overlay` produces for a refused undo is
            // the storage backend's own, and
            // `a_rollback_the_backend_refuses_poisons_the_run_with_the_backends_own_kind`
            // in `tests/kernel_refusal.rs` is the twin that asserts it.
            ErrorKind::InvalidState
        );
        assert!(s.is_poisoned());
        assert_eq!(s.state.lifecycle, RunLifecycle::RecoveryRequired);
        // The reason the supervisor sent is still the observed fact; the refusal
        // is the namespace's, not a different reason having been constructed.
        assert!(matches!(
            journaled.lock().unwrap().aborts.as_slice(),
            [AbortReason::KernelRefused(e)] if *e == Errno(1)
        ));
        assert!(
            log.lock().unwrap().order().is_empty(),
            "a run that could not reconcile must resume nothing"
        );
    }

    // The mirror, and the behaviour this PR exists to produce: the same exit
    // path, the same `KernelRefused` reason, but a namespace that rolled the
    // prepare-time creation back and reconciled. Without this the supervisor
    // suite would pin only the failure half and stay silent about the half #55
    // delivers.
    #[test]
    fn a_refused_creating_open_the_namespace_rolls_back_is_resumed_with_its_errno() {
        let errno = Errno(28);
        let thread = ThreadId(task(1).0);
        // A different op from the poisoning case above, and genuinely different:
        // the real overlay reconciles this one, while that one's four-object undo
        // gives a backend four chances to refuse. The supervisor still only reads
        // the answer -- it does not compute it from the op -- which is what makes
        // a scripted verdict the right knob and the op choice a fidelity claim.
        // `tests/kernel_refusal.rs` is where that fidelity claim is checked
        // rather than asserted in prose.
        let (mut s, log, journaled) =
            exit_supervisor(creating_open_under_an_absent_parent(), Ok(()));
        s.operations.insert(thread, OperationId(Uuid::new_v4()));
        s.handle_event(TraceEvent::SyscallExit {
            task: task(1),
            thread,
            outcome: OperationOutcome::Failure(errno),
        })
        .unwrap();
        assert!(!s.is_poisoned());
        assert_eq!(s.state.lifecycle, RunLifecycle::Running);
        assert!(s.operations.is_empty());
        let journaled = journaled.lock().unwrap();
        assert!(
            matches!(journaled.aborts.as_slice(), [AbortReason::KernelRefused(e)] if *e == errno),
            "the observed errno must reach the namespace as the abort reason"
        );
        assert_eq!(journaled.observed, vec![OperationOutcome::Failure(errno)]);
        let log = log.lock().unwrap();
        // The rewritten syscall already ran and already carries the kernel's
        // errno in the tracee's return register, so the exit resumes it and
        // installs nothing. A `set_registers` here would mean the supervisor had
        // synthesised a verdict of its own.
        assert_eq!(log.order(), vec!["resume"]);
        assert!(log.set_register_threads().is_empty());
        assert_eq!(
            log.resumes(),
            vec![ResumeCommand {
                thread,
                mode: ResumeMode::Syscall,
                signal: None,
            }]
        );
    }

    #[test]
    fn whiteout_hidden_path_is_denied_with_enoent_not_resumed_unrewritten() {
        let (op, event) = stat_entry();
        let (mut s, log) = scripted_supervisor(op, Ok(ResolvedAction::Deny(Errno::ENOENT)));
        assert!(s.handle_event(event).is_ok());
        let log = log.lock().unwrap();
        // Emulate first, then install the errno-bearing registers, then resume:
        // the registers must carry the errno before the thread runs.
        assert_eq!(log.order(), vec!["emulate", "set_registers", "resume"]);
        // Assert the emulated value, not just the call: a bare count would
        // survive mutating the errno the tracee is handed.
        assert_eq!(
            log.emulated(),
            vec![EmulatedResult {
                outcome: OperationOutcome::Failure(Errno::ENOENT),
                memory_writes: vec![],
            }]
        );
        assert_eq!(log.set_register_threads(), vec![ThreadId(task(1).0)]);
        assert_eq!(log.resumes().len(), 1);
        // A denial mints no journaled operation, so nothing awaits an exit slot
        // that would mis-attribute the synthesised SyscallExit.
        assert!(s.operations.is_empty());
        assert!(!s.is_poisoned());
    }

    /// A platform, ABI and namespace with the overlay's one slot: resolving,
    /// binding or preparing while an operation is pending is refused, as the
    /// overlay does. Polls answer from a script, and resuming a call answered
    /// here queues its return, as the macOS backend does. No step reads a clock.
    #[derive(Clone)]
    struct OneSlot(Arc<std::sync::Mutex<OneSlotState>>);
    #[derive(Default)]
    struct OneSlotState {
        polls: std::collections::VecDeque<umbra_platform::EventPoll>,
        log: Vec<String>,
        pending: Option<OperationId>,
        answered: bool,
        /// The next poll uses up its whole wait before it answers.
        late: bool,
    }
    impl OneSlot {
        fn free(&self) -> Result<()> {
            match self.0.lock().unwrap().pending {
                None => Ok(()),
                Some(_) => Err(error(
                    ErrorKind::InvalidState,
                    "overlay",
                    "transaction pending or recovery required",
                )),
            }
        }
        fn note(&self, line: String) {
            self.0.lock().unwrap().log.push(line);
        }
    }
    impl TraceBackend for OneSlot {
        fn prepare_spawn_directories(&mut self, _: umbra_core::SpawnDirectories) -> Result<()> {
            unreachable!()
        }
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, wait: std::time::Duration) -> Result<umbra_platform::EventPoll> {
            let mut state = self.0.lock().unwrap();
            if std::mem::take(&mut state.late) {
                let end = Instant::now() + wait;
                while Instant::now() < end {
                    std::thread::yield_now();
                }
            }
            Ok(state.polls.pop_front().expect("a poll"))
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            Ok(())
        }
        fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            unreachable!()
        }
        fn registers(&mut self, thread: ThreadId) -> Result<RegisterSet> {
            Ok(match thread.0.native_id {
                1 => stat_registers(466, 0x30),
                10 => stat_registers(346, 0),
                _ => close_registers(),
            })
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            Ok(())
        }
        fn resume(&mut self, command: ResumeCommand) -> Result<()> {
            let id = command.thread.0.native_id;
            let mut state = self.0.lock().unwrap();
            state.log.push(format!("resume {id}"));
            if std::mem::take(&mut state.answered) {
                let event = umbra_platform::EventPoll::Event(call_return(id));
                state.polls.push_front(event);
            }
            Ok(())
        }
    }
    impl TraceControl for OneSlot {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn prepare_rewrite(
            &mut self,
            _: ThreadId,
            _: &BytePath,
            operation: FsOp,
        ) -> Result<PreparedRewrite> {
            Ok(PreparedRewrite {
                operation: PhysicalOperation {
                    operation,
                    paths: vec![],
                },
                arguments: vec![],
                memory_writes: vec![],
            })
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            unreachable!()
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    impl SyscallAbi for OneSlot {
        fn decode_entry(
            &self,
            registers: &RegisterSet,
            _: &mut dyn TraceMemory,
        ) -> Result<Option<FsOp>> {
            Ok(Some(match darwin_word(registers, 16) {
                Some(466) => existence(DirRef::Cwd, 0),
                Some(346) => FsOp::FstatFs { fd: TracedFd(4096) },
                _ => FsOp::Close { fd: TracedFd(4096) },
            }))
        }
        fn encode_stat(&self, _: &umbra_core::BlobStat) -> Result<Vec<u8>> {
            unreachable!()
        }
        fn io_buffer(&self, _: &RegisterSet) -> Result<Option<IoBuffer>> {
            Ok(Some(IoBuffer {
                address: 1,
                length: 2168,
            }))
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            Ok(())
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            self.0.lock().unwrap().answered = true;
            Ok(())
        }
    }
    impl NamespaceResolver for OneSlot {
        fn resolve(&mut self, _: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
            self.free()?;
            Ok(match operation {
                FsOp::Access { path, .. } => ResolvedAction::Rewrite(PhysicalOperation {
                    operation: operation.clone(),
                    paths: vec![PathRewrite {
                        operand: PathOperand::Path,
                        path: PhysicalPath(path.clone()),
                    }],
                }),
                _ => ResolvedAction::Emulate(EmulatedResult {
                    outcome: OperationOutcome::Success { return_value: 0 },
                    memory_writes: vec![],
                }),
            })
        }
    }
    impl NamespaceSession for OneSlot {
        fn renew_writer(&mut self) -> Result<WriterLease> {
            self.note("renew".into());
            Ok(WriterLease {
                run_id: RunId(Uuid::nil()),
                writer_id: umbra_core::WriterId("test".into()),
                epoch: umbra_core::LeaseEpoch(1),
                renewal_token: vec![],
                renew_after_millis: 3_600_000,
            })
        }
        fn set_routed_request(&mut self, _: RoutedRequest) -> Result<()> {
            self.free()
        }
        fn filesystem_metadata_capabilities(&self) -> &'static [&'static str] {
            &[umbra_core::capabilities::NAMESPACE_FILESYSTEM_METADATA_V1]
        }
        fn filesystem_metadata(
            &mut self,
            _: &ProcessContext,
            _: &FsOp,
            _: FilesystemQueryToken,
        ) -> Result<std::result::Result<FilesystemReply, Errno>> {
            self.free()?;
            self.note("query".into());
            Ok(Err(Errno(5)))
        }
        fn prepare(&mut self, id: OperationId, action: &ResolvedAction) -> Result<PreparedAction> {
            self.free()?;
            self.0.lock().unwrap().pending = Some(id);
            self.note("prepare".into());
            Ok(PreparedAction {
                operation_id: id,
                action: action.clone(),
                local_open: None,
            })
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            Ok(())
        }
        fn commit(&mut self, operation_id: OperationId) -> Result<CommitReceipt> {
            assert_eq!(self.0.lock().unwrap().pending.take(), Some(operation_id));
            self.note("commit".into());
            Ok(CommitReceipt {
                operation_id,
                sequence: umbra_core::Sequence(1),
            })
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            unreachable!()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            unreachable!()
        }
    }
    fn check_entry(id: u64) -> TraceEvent {
        entry_with(id, stat_registers(466, 0x30))
    }
    fn entry_with(id: u64, registers: RegisterSet) -> TraceEvent {
        TraceEvent::SyscallEntry {
            task: task(id),
            thread: ThreadId(task(id).0),
            registers,
        }
    }
    /// Tasks 2..=9 each own routed descriptor 4096; task 1 is the root.
    fn one_slot() -> (Supervisor, OneSlot) {
        let mut s = supervisor();
        let mut budget = routed_budget(100);
        budget.routed_chdir = true;
        s.budget = Some(budget);
        let slot = OneSlot(Arc::default());
        s.platform.control = Box::new(slot.clone());
        s.platform.abi = Box::new(slot.clone());
        s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(slot.clone()));
        for id in 2..=9 {
            s.track_process(task(id), Some(task(1)));
            open_routed(&mut s, task(id), TracedFd(4096), bound_fd(b"/seed.txt"));
        }
        s.live = 9;
        (s, slot)
    }
    /// Deliver `polls` one step each, plus the returns the answers queue.
    fn drive(s: &mut Supervisor, slot: &OneSlot, polls: Vec<umbra_platform::EventPoll>) {
        slot.0.lock().unwrap().polls.extend(polls);
        while !slot.0.lock().unwrap().polls.is_empty() {
            s.step().unwrap();
        }
        assert!(!s.poisoned);
    }
    fn served(id: u64) -> Vec<String> {
        let answer = format!("resume {id}");
        vec!["prepare".into(), answer.clone(), "commit".into(), answer]
    }

    #[test]
    fn held_stat_entries_are_served_while_the_check_is_pending() {
        use umbra_platform::EventPoll::Event;
        for count in 1..=8 {
            for reverse in [false, true] {
                let (mut s, slot) = one_slot();
                let mut ids: Vec<u64> = (2..2 + count).collect();
                if reverse {
                    ids.reverse();
                }
                let mut polls = vec![Event(check_entry(1))];
                polls.extend(ids.iter().map(|id| Event(close_entry(*id))));
                polls.push(Event(call_return(1)));
                drive(&mut s, &slot, polls);
                let mut expected = vec!["resume 1".to_owned()];
                expected.extend(ids.iter().flat_map(|id| served(*id)));
                expected.push("resume 1".to_owned());
                assert_eq!(slot.0.lock().unwrap().log, expected);
                assert!(s.operations.is_empty());
                for id in 2..=9 {
                    let open = s
                        .process(task(id))
                        .unwrap()
                        .context
                        .fds
                        .contains_key(&TracedFd(4096));
                    assert_eq!(open, !ids.contains(&id), "task {id}");
                }
            }
        }
    }

    /// #600: an idle poll while the check is pending, with a lease renewal
    /// serviced in between.
    #[test]
    fn held_stat_renewal_and_idle_poll_change_nothing() {
        use umbra_platform::EventPoll::{Event, Idle};
        let (mut s, slot) = one_slot();
        drive(&mut s, &slot, vec![Event(check_entry(1))]);
        drive(&mut s, &slot, vec![Event(close_entry(2))]);
        s.renew_at = Some(Instant::now());
        drive(
            &mut s,
            &slot,
            vec![Idle, Event(close_entry(3)), Idle, Event(call_return(1))],
        );
        let mut expected = vec!["resume 1".to_owned()];
        expected.extend(served(2));
        expected.push("renew".into());
        expected.extend(served(3));
        expected.push("resume 1".into());
        assert_eq!(slot.0.lock().unwrap().log, expected);
    }

    /// #600: the renewal is so close that the poll which delivers the other
    /// process's entry has only a short wait, and uses all of it. The check's
    /// return comes later. Only the order of service is asserted, never a time.
    #[test]
    fn held_stat_short_poll_before_a_renewal_changes_nothing() {
        use umbra_platform::EventPoll::Event;
        let (mut s, slot) = one_slot();
        drive(&mut s, &slot, vec![Event(check_entry(1))]);
        s.renew_at = Some(Instant::now() + std::time::Duration::from_millis(1));
        slot.0.lock().unwrap().late = true;
        drive(&mut s, &slot, vec![Event(close_entry(2))]);
        let polls = vec![Event(close_entry(3)), Event(call_return(1))];
        drive(&mut s, &slot, polls);
        let mut log = slot.0.lock().unwrap().log.clone();
        log.retain(|line| line != "renew");
        let mut expected = vec!["resume 1".to_owned()];
        expected.extend(served(2));
        expected.extend(served(3));
        expected.push("resume 1".into());
        assert_eq!(log, expected);
    }

    /// The check's own process ends before the check returns.
    #[test]
    fn held_stat_owner_end_leaves_nothing_pending() {
        use umbra_platform::EventPoll::Event;
        let (mut s, slot) = one_slot();
        let end = TraceEvent::Exit {
            task: task(4),
            status: ExitStatus::Code(0),
        };
        let polls = vec![Event(check_entry(4)), Event(end), Event(close_entry(2))];
        drive(&mut s, &slot, polls);
        let mut expected = vec!["resume 4".to_owned()];
        expected.extend(served(2));
        assert_eq!(slot.0.lock().unwrap().log, expected);
        assert!(s.operations.is_empty() && slot.0.lock().unwrap().pending.is_none());
    }

    /// #604, #605: another process's end and an unrelated kernel return.
    #[test]
    fn held_stat_other_events_while_pending() {
        use umbra_platform::EventPoll::Event;
        let (mut s, slot) = one_slot();
        let end = TraceEvent::Exit {
            task: task(3),
            status: ExitStatus::Code(0),
        };
        let polls = vec![
            Event(check_entry(1)),
            Event(close_entry(2)),
            Event(end),
            Event(call_return(5)),
            Event(check_entry(4)),
            Event(close_entry(6)),
            Event(call_return(4)),
            Event(call_return(1)),
        ];
        drive(&mut s, &slot, polls);
        let mut expected = vec!["resume 1".to_owned()];
        expected.extend(served(2));
        expected.extend(["resume 5".to_owned(), "resume 4".to_owned()]);
        expected.extend(served(6));
        expected.extend(["resume 4".to_owned(), "resume 1".to_owned()]);
        assert_eq!(slot.0.lock().unwrap().log, expected);
    }

    /// A filesystem query on a routed descriptor is made while the check is
    /// pending. The fake answers it with an errno.
    #[test]
    fn held_stat_fstatfs_is_queried_while_pending() {
        use umbra_platform::EventPoll::Event;
        let (mut s, slot) = one_slot();
        let mut state = bound_fd(b"/seed.txt");
        state.filesystem = Some(FilesystemBinding::overlay(RunId(Uuid::from_u128(1))));
        s.track_process(task(10), Some(task(1)));
        open_routed(&mut s, task(10), TracedFd(4096), state);
        let polls = vec![
            Event(check_entry(1)),
            Event(entry_with(10, stat_registers(346, 0))),
            Event(call_return(1)),
        ];
        drive(&mut s, &slot, polls);
        let expected = ["resume 1", "query", "resume 10", "resume 10", "resume 1"];
        assert_eq!(slot.0.lock().unwrap().log, expected);
    }

    /// Without routed NFS persistence the check keeps its transaction.
    #[test]
    fn held_stat_other_modes_keep_the_transaction() {
        use umbra_platform::EventPoll::Event;
        let (mut s, slot) = one_slot();
        s.budget.as_mut().unwrap().routed_chdir = false;
        drive(&mut s, &slot, vec![Event(check_entry(1))]);
        assert_eq!(s.operations.len(), 1);
        assert!(slot.0.lock().unwrap().pending.is_some());
        drive(&mut s, &slot, vec![Event(call_return(1))]);
        assert!(s.operations.is_empty() && slot.0.lock().unwrap().pending.is_none());
    }
}
