//! Forced order for the `routed-entries` fixture (#608): calls of several
//! processes arrive while one process's path check is pending in the kernel.
//!
//! The fixture names each caller and its next call with an absent `entries-*`
//! name, and acknowledges each printed answer the same way. This control reads
//! those names and chooses which queued event is delivered next:
//! 1. the pending call, once every process waits at its announced call;
//! 2. after the kernel has run it, the other calls in the asked order;
//! 3. the pending call's return, once every other answer is acknowledged.
//!
//! An answer Umbra gives itself is delivered first, wherever it is in the queue.
//! In production it is the only event queued, except behind a root exit put off
//! while a child's cleanup runs (#622); this control does not show that order. A
//! call other than the announced one ends the control with "precondition not met", so a
//! wrong setup is never read as a wrong answer. No step reads a clock.
#![cfg(feature = "test-park-order")]
use super::*;

/// One process other than the pending caller.
struct Other {
    index: usize,
    task: TaskId,
    thread: ThreadId,
    label: String,
    state: Step,
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Announced,
    Entered,
    Answered,
    Acknowledged,
}

/// The pending call as announced: its caller, the call, and every argument.
struct Pending {
    thread: ThreadId,
    /// Call number, folder, flags, access mask and name.
    call: (u64, i32, u64, u64, String),
    entered: bool,
}

struct Order {
    count: usize,
    backward: bool,
    pending: Option<Pending>,
    others: Vec<Other>,
    complete: bool,
}

static ORDER: std::sync::Mutex<Option<Order>> = std::sync::Mutex::new(None);

fn text(backend: &MacosTraceBackend, task: TaskId, at: u64) -> Option<String> {
    let live = |s: &&Session| s.id == task && s.live.is_some();
    let session = backend.sessions.iter().find(live)?;
    let mut raw = [0; 96];
    session.task.read(at, &mut raw).ok()?;
    let name = raw.split(|byte| *byte == 0).next()?;
    Some(String::from_utf8_lossy(name).into_owned())
}

/// The announcement in `event`: its caller and the words after `entries-`.
fn announcement(
    backend: &MacosTraceBackend,
    event: &TraceEvent,
) -> Option<(TaskId, ThreadId, String)> {
    let TraceEvent::SyscallEntry {
        task,
        thread,
        registers,
    } = event
    else {
        return None;
    };
    if get(registers, 16).ok()? != 466 {
        return None;
    }
    let name = text(backend, *task, get(registers, 1).ok()?)?;
    let words = name.strip_prefix("entries-")?.to_owned();
    Some((*task, *thread, words))
}

/// The process and thread `event` belongs to, and its name in an announcement.
fn subject(event: &TraceEvent) -> Option<(TaskId, Option<ThreadId>, String)> {
    let named = |task: &TaskId, name: &str| Some((*task, None, name.to_owned()));
    match event {
        TraceEvent::SyscallEntry {
            task,
            thread,
            registers,
        } => {
            let number = get(registers, 16).ok()?;
            let name = match number {
                0x554d_4252 => format!("i{}", get(registers, 0).ok()?),
                _ => format!("c{number}"),
            };
            Some((*task, Some(*thread), name))
        }
        TraceEvent::SyscallExit { task, thread, .. } => {
            Some((*task, Some(*thread), "return".to_owned()))
        }
        TraceEvent::Child { parent, .. } => named(parent, "fork"),
        TraceEvent::ScriptLookup { task, .. } => named(task, "spawn"),
        TraceEvent::SpawnPrepare { token, .. } => named(&token.parent, "spawn"),
        TraceEvent::Exit { task, .. } => named(task, "end"),
        TraceEvent::Signal { task, .. } => named(task, "signal"),
        TraceEvent::ThreadStarted { task, .. }
        | TraceEvent::ThreadExited { task, .. }
        | TraceEvent::Exec { task, .. } => named(task, "other"),
        _ => None,
    }
}

/// Print one line in one write: the traced processes write to the same stderr,
/// and a line in pieces could take one of theirs in its middle.
fn say(line: std::fmt::Arguments<'_>) {
    let line = format!("{line}\n");
    eprint!("{line}");
}

/// Whether the kernel, and not Umbra, answered `thread`'s returned call.
fn by_kernel(backend: &MacosTraceBackend, thread: ThreadId) -> bool {
    let ran = |s: &Session| {
        s.live
            .as_ref()
            .is_some_and(|live| live.returned_syscall == Some(thread))
    };
    backend.sessions.iter().any(ran)
}

fn announce(order: &mut Option<Order>, task: TaskId, thread: ThreadId, words: &str) -> Option<()> {
    let mut word = words.splitn(6, '-');
    let kind = word.next()?;
    if kind == "arm" {
        let count = word.next()?.parse().ok()?;
        let backward = word.next()? == "b";
        say(format_args!(
            "routed: entry order arm others={count} backward={backward}"
        ));
        *order = Some(Order {
            count,
            backward,
            pending: None,
            others: Vec::new(),
            complete: false,
        });
        return Some(());
    }
    let order = order.as_mut()?;
    match kind {
        "gate" => {
            let number = word.next()?.strip_prefix('c')?.parse().ok()?;
            let folder = match word.next()? {
                "cwd0" => libc::AT_FDCWD,
                number => number.parse().ok()?,
            };
            let flags = u64::from_str_radix(word.next()?, 16).ok()?;
            let mask = u64::from_str_radix(word.next()?, 16).ok()?;
            order.pending = Some(Pending {
                thread,
                call: (number, folder, flags, mask, word.next()?.to_owned()),
                entered: false,
            });
        }
        "mark" => {
            order.others.push(Other {
                index: word.next()?.parse().ok()?,
                task,
                thread,
                label: word.next()?.to_owned(),
                state: Step::Announced,
            });
            order.others.sort_by_key(|other| other.index);
        }
        "ack" => {
            let index: usize = word.next()?.parse().ok()?;
            let of = |o: &&mut Other| o.index == index && o.thread == thread;
            let other = order.others.iter_mut().find(of)?;
            if other.state != Step::Answered {
                return None;
            }
            other.state = Step::Acknowledged;
            say(format_args!("routed: entry order acknowledged {index}"));
        }
        _ => return None,
    }
    Some(())
}

/// The event to deliver next. `None`: this control has no say, so the ordinary
/// choice stands. `Some(None)`: nothing may be delivered yet.
pub(super) fn pick(backend: &MacosTraceBackend) -> Option<Option<usize>> {
    if !park::case("routed-entries") {
        return None;
    }
    let mut state = ORDER.lock().unwrap();
    // An answer Umbra gave itself is next, as when the queue holds nothing else.
    let immediate = backend.events.iter().position(|event| {
        matches!(event, TraceEvent::SyscallExit { thread, .. } if !by_kernel(backend, *thread))
    });
    if let Some(at) = immediate {
        let Some((_, thread, _)) = subject(&backend.events[at]) else {
            return Some(Some(at));
        };
        if let Some(order) = state.as_mut() {
            if let Some(pending) = &order.pending {
                if pending.entered && Some(pending.thread) == thread {
                    say(format_args!(
                        "routed: entry order precondition not met: Umbra answered the pending call"
                    ));
                }
            }
            for other in &mut order.others {
                if Some(other.thread) == thread && other.state == Step::Entered {
                    other.state = Step::Answered;
                    say(format_args!(
                        "routed: entry order answer {} by Umbra",
                        other.index
                    ));
                }
            }
        }
        return Some(Some(at));
    }
    // An announcement is an ordinary call of an absent name, answered as one.
    for (at, event) in backend.events.iter().enumerate() {
        if let Some((task, thread, words)) = announcement(backend, event) {
            if announce(&mut state, task, thread, &words).is_none() {
                say(format_args!(
                    "routed: entry order precondition not met: announcement {words}"
                ));
                *state = None;
            }
            return Some(Some(at));
        }
    }
    let order = state.as_mut()?;
    match order.choose(backend) {
        Ok(choice) => {
            if order.complete {
                *state = None;
            }
            Some(choice)
        }
        Err(reason) => {
            say(format_args!(
                "routed: entry order precondition not met: {reason}"
            ));
            *state = None;
            None
        }
    }
}

impl Order {
    fn choose(
        &mut self,
        backend: &MacosTraceBackend,
    ) -> std::result::Result<Option<usize>, String> {
        let events = &backend.events;
        let (mut entry, mut returned) = (None, None);
        let mut waiting = vec![None; self.others.len()];
        let mut answered = vec![None; self.others.len()];
        for (at, event) in events.iter().enumerate() {
            let Some((task, thread, name)) = subject(event) else {
                return Ok(Some(at));
            };
            let pending = self.pending.as_ref().filter(|p| Some(p.thread) == thread);
            if let Some(pending) = pending {
                if !pending.entered {
                    pending.check(backend, event, task, &name)?;
                    entry = Some(at);
                    continue;
                }
                if name == "return" && returned.is_none() {
                    returned = Some(at);
                    continue;
                }
            }
            // A new process's own events wait for the event that announces it.
            let started = |e: &TraceEvent| match e {
                TraceEvent::Child { child, .. } | TraceEvent::SpawnChild { child, .. } => {
                    child.0 == task
                }
                _ => false,
            };
            if events.iter().any(started) {
                continue;
            }
            let owner = |o: &Other| o.task == task && thread.is_none_or(|t| t == o.thread);
            let Some(slot) = self.others.iter().position(owner) else {
                return Ok(Some(at));
            };
            let other = &self.others[slot];
            match other.state {
                Step::Announced
                    if other.label == name || (other.label == "spawn" && name == "c244") =>
                {
                    waiting[slot] = Some(at);
                }
                // The call whose return is the announced event.
                Step::Announced if other.label == "return" && name == "c339" => {
                    return Ok(Some(at));
                }
                Step::Announced if name == "other" => return Ok(Some(at)),
                Step::Announced => {
                    let Other { index, label, .. } = other;
                    return Err(format!("process {index} came with {name}, not {label}"));
                }
                Step::Entered if name == "return" => answered[slot] = Some(at),
                _ => return Ok(Some(at)),
            }
        }
        let Some(pending) = self.pending.as_mut() else {
            return Ok(None);
        };
        if !pending.entered {
            let all = self.others.len() == self.count && waiting.iter().all(Option::is_some);
            if !all || entry.is_none() {
                return Ok(None);
            }
            pending.entered = true;
            let (number, folder, flags, mask, name) = &pending.call;
            let folder = if *folder == libc::AT_FDCWD {
                "current"
            } else {
                "descriptor"
            };
            say(format_args!(
                "routed: entry order enter pending c{number} folder={folder} name={name} flags={flags:#x} mask={mask:#x}"
            ));
            return Ok(entry);
        }
        // The other calls enter only after the kernel has run the pending one.
        let Some(returned) = returned else {
            return Ok(None);
        };
        let mut turn: Vec<usize> = (0..self.others.len()).collect();
        if self.backward {
            turn.reverse();
        }
        if let Some(&slot) = turn
            .iter()
            .find(|slot| self.others[**slot].state == Step::Announced)
        {
            let other = &mut self.others[slot];
            say(format_args!(
                "routed: entry order enter {} {}",
                other.index, other.label
            ));
            other.state = match other.label.as_str() {
                "end" => Step::Acknowledged,
                "return" | "fork" | "spawn" | "signal" => Step::Answered,
                _ => Step::Entered,
            };
            return Ok(waiting[slot]);
        }
        // Then the kernel's answers to the others, all of them back and still
        // undelivered, the last caller's first.
        let back =
            |(other, at): (&Other, &Option<usize>)| other.state != Step::Entered || at.is_some();
        if !self.others.iter().zip(&answered).all(back) {
            return Ok(None);
        }
        if let Some(&slot) = turn.iter().rev().find(|slot| answered[**slot].is_some()) {
            let other = &mut self.others[slot];
            other.state = Step::Answered;
            say(format_args!(
                "routed: entry order answer {} by the kernel",
                other.index
            ));
            return Ok(answered[slot]);
        }
        if self
            .others
            .iter()
            .any(|other| other.state != Step::Acknowledged)
        {
            return Ok(None);
        }
        say(format_args!(
            "routed: entry order answer pending by the kernel"
        ));
        self.complete = true;
        Ok(Some(returned))
    }
}

impl Pending {
    /// The entry must be the announced call, with the announced arguments.
    fn check(
        &self,
        backend: &MacosTraceBackend,
        event: &TraceEvent,
        task: TaskId,
        name: &str,
    ) -> std::result::Result<(), String> {
        let TraceEvent::SyscallEntry { registers, .. } = event else {
            return Err(format!("the pending caller came with {name}"));
        };
        let word = |slot| get(registers, slot).unwrap_or(u64::MAX);
        let (number, folder, flags, mask, path) = &self.call;
        let seen = (
            word(16),
            word(0) as i32,
            word(3) & 0xffff_ffff,
            if word(16) == 466 {
                word(2) & 0xffff_ffff
            } else {
                0
            },
            text(backend, task, word(1)).unwrap_or_default(),
        );
        if seen == (*number, *folder, *flags, *mask, path.clone()) {
            return Ok(());
        }
        Err(format!("the pending call is {seen:?}, not {:?}", self.call))
    }
}
