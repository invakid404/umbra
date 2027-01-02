//! Waits held at an armed entry site. The kernel still supplies every answer.
use super::*;

/// Prints a line of the tests' check points with one write. `eprintln!` writes
/// each part of a line with a value on its own, and a running program's output
/// can then come inside the line.
#[cfg(feature = "test-park-order")]
macro_rules! mark {
    ($($part:tt)*) => {{
        let line = format!("{}\n", format_args!($($part)*));
        std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).unwrap();
    }};
}

pub(super) fn admits(local: bool, number: u64, wanted: i32, options: u64) -> bool {
    local && number == 7 && wanted > 0 && options as u32 == 0
}

// Session indices are permanent, including after child retirement. A positive
// PID selects one unreaped child. Competing callers all go back to the kernel
// after its exit, one at a time, including those that will receive ECHILD.
#[cfg_attr(all(test, feature = "test-park-order"), derive(Default))]
pub(super) struct Wait {
    /// The one child a local wait names.
    pub(super) child: usize,
    /// The children it names, as `wait4` reads its pid.
    pub(super) wanted: i32,
    /// The kernel can answer now: a named child has ended, or none is left.
    pub(super) ready: bool,
    /// Whether its thread blocked `SIGCHLD` when it was asked. The thread is held, so it
    /// makes no call that changes this. Another cause has not been ruled out.
    pub(super) blocked: Option<bool>,
    pub(super) handler_sp: Option<u64>,
    /// Whether a signal handler of its thread made the wait. `None`: its frames do not tell.
    pub(super) inner: Option<bool>,
    /// With `None`: why they did not tell.
    pub(super) why: &'static str,
    /// The wait was ready when its thread went to its `SIGCHLD` handler. It is looked at
    /// again when the handler returns.
    pub(super) again: bool,
    pub(super) exec: u64,
    pub(super) call: [u64; 6],
}

/// The routed rule: one child or any child, any number of waits, both wait4 stubs.
pub(super) fn admits_routed(routed: bool, number: u64, wanted: i32, options: u64) -> bool {
    routed && matches!(number, 7 | 400) && (wanted > 0 || wanted == -1) && options as u32 == 0
}

/// A `SIGCHLD` handler call the program must still get.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Notice {
    #[default]
    None,
    /// A child has ended with no call since. That is a reason to ask a waiting thread, and
    /// none to make a call: the kernel may still hold its own signal for the end.
    Due,
    /// The program's `SIGCHLD` was taken and answered with no signal: the kernel
    /// showed it, or this platform did it.
    Lost,
    /// A lost one was sent again; its stop has not come back.
    Sent,
}

/// What a wait's thread was found to do with `SIGCHLD`, for its next dispatch.
pub(super) struct Asked {
    pub(super) thread: ThreadId,
    /// Whether the signal is pending on it, once asked.
    pub(super) pending: Option<bool>,
}

/// A child's process ID and start time.
type Child = (i32, Option<(u64, u64)>);

/// One process's side of the notices: what it owes its own program, and what
/// its parent's program has been told of its end.
#[derive(Default)]
pub(super) struct News {
    /// Set at the first routed stop. Other modes never look.
    pub(super) routed: bool,
    pub(super) notice: Notice,
    /// The signal of the last stop.
    pub(super) signal: i32,
    /// The last `SIGCHLD` stop was a thread in `sigwait`, which returns with it.
    pub(super) taken: bool,
    /// Whether `SIGCHLD` had a handler at the last resume or stop, before any was taken.
    pub(super) caught: bool,
    /// The last ordinary signal with a handler that this platform gave the program since the
    /// last `SIGCHLD` call. The kernel keeps the details of the last end for the next handler
    /// call, and that one took them.
    wiped: Option<Wiped>,
    /// The same for earlier ones since then that took them because of this platform's hold. The
    /// call that `wiped` tells of came later, and natively it can have taken the details too.
    replaced: Vec<Wiped>,
    /// The ends up to this one need no details any more: a `SIGCHLD` call or `sigwait` came
    /// after them, or there was no handler. Not their collection: the kernel keeps the details
    /// of the last end for the next handler call, also after it (measured).
    heard: u64,
    /// How many ends were known at the first look at an ordinary signal's stop. A later one
    /// came while this platform held the program.
    before: Option<u64>,
    /// A handler call in the parent began after this process's end, or `sigwait`
    /// returned for it.
    pub(super) told: bool,
    /// The kernel's order, status and real user of this process's end.
    pub(super) end: Option<(u64, i32, u32)>,
    /// The look that saw it. An end of a later look came later.
    look: u64,
    /// How many children's ends were seen.
    pub(super) ends: u64,
    /// The children that have not ended as far as is known.
    children: Vec<Child>,
    /// Their ends that this process saw first, until each child's own record has it.
    seen: Vec<End>,
    /// Every end for which a lost signal can still stand, with its child.
    ended: Vec<(u64, Child)>,
    /// The calls that are owed for lost signals, the oldest first for each thread. Only the
    /// start of the call takes one off. Anything else that would end one ends the run.
    pub(super) owed: std::collections::BTreeMap<ThreadId, Vec<Loss>>,
    /// The details of the ends up to this one went to a handler call natively.
    given: u64,
    /// An end whose details a late call took from the kernel. Natively a later call has them.
    kept: Option<u64>,
    /// A wait was parked: before the process runs, the handler is asked for. The answer is
    /// `known`. A loss that is found only at a later stop is compared with it.
    learn: bool,
    known: Option<Installed>,
    /// For the thread that is asked now: `rise` of each child's end that it took.
    at_rise: Vec<Option<Installed>>,
    /// The handler as a question showed it, while the program has not run since.
    now: Option<Installed>,
    /// A late call has begun. Before the program runs, this has to be what is installed.
    expect: Option<Installed>,
    /// Held threads whose time was not known when another thread stopped with a signal. One can
    /// have taken a signal in that stop and wait for its turn, and no rise shows it. So each is
    /// asked before the process runs: its own signal then stops it.
    unsure: std::collections::BTreeSet<ThreadId>,
    /// The same after a stop with `SIGCHLD`. Its handler begins first, and the platform interrupts
    /// the process for the question if no stop comes.
    unsure_later: std::collections::BTreeSet<ThreadId>,
    /// A thread that takes one step to its ordinary signal's handler, because a call is owed or
    /// another thread is asked first.
    pub(super) stepped: Option<ThreadId>,
    /// The handlers of lost signals that began late. An `exec` waits for them.
    late: Vec<(ThreadId, Handler)>,
    /// The thread whose call for a lost signal begins now, until its handler is known.
    begins_late: Option<ThreadId>,
    /// When an `exec` began to wait at its entry for owed calls.
    exec_since: Option<Instant>,
    /// The same for each thread that is about to call `sigwait`.
    sigwait_since: std::collections::BTreeMap<ThreadId, Instant>,
    /// At how many stops in a row a thread that was sent its signal again had run its own code
    /// and not taken it.
    ran_past: std::collections::BTreeMap<ThreadId, u32>,
    /// The threads that lost a signal while the notice is `Lost`. The kernel had chosen them, so
    /// each call is for that thread and no other.
    lost: std::collections::BTreeSet<ThreadId>,
    /// The threads that were sent one again and whose call has not begun.
    sent: std::collections::BTreeSet<ThreadId>,
    /// The CPU time of such a thread when it was at rest after the last send.
    sent_at: std::collections::BTreeMap<ThreadId, Option<u64>>,
    /// Only this thread runs, until it takes the signal that was sent again.
    runs_alone: Option<ThreadId>,
    /// The threads that run their handlers beside another thread's open call, whose entry is
    /// armed again meanwhile. Set: that one came to a call of its own and is held there.
    apart: std::collections::BTreeMap<ThreadId, bool>,
    /// The open call's window while another thread asks about a handler. The call's own thread is
    /// not resumed meanwhile.
    aside: Option<Box<Pending>>,
    /// The time of each thread that stays held while a call is open, when that call went on.
    before_call: std::collections::BTreeMap<ThreadId, u64>,
    /// What waits behind another thread's open call: that thread, since when, and whether the
    /// notice is out.
    behind: std::collections::BTreeMap<(ThreadId, Behind), (ThreadId, Instant, bool)>,
    /// How many losses were recorded. Each one's number tells it from the others of its thread.
    losses: u64,
    /// Since when the process runs with such a signal owed, and how often it was interrupted for
    /// the check since the last send.
    runs_since: Option<Instant>,
    checks: u32,
    /// A resume has given these threads their signal, and the handler was not seen to begin yet.
    on_way: std::collections::BTreeSet<ThreadId>,
    /// A signal that was sent can be pending on a held waiting thread, so one is to be asked.
    ask: bool,
    pub(super) asked: Option<Asked>,
    /// The waiting threads that were asked since the last child's end and do not have its
    /// signal. The kernel holds it for another thread, and gives it by itself.
    clear: std::collections::BTreeSet<ThreadId>,
    /// Set until the signal's own resume.
    pub(super) interrupted: Option<Interrupted>,
    /// The signals to give after the last report of a lent file, in the order of their stops.
    put_off: Vec<Kept>,
    /// The threads whose wait was parked and has no answer yet, also once it is woken.
    /// The mark is for that one call: it ends when the call returns, and when a signal
    /// is delivered before that. A handler can leave the wait for good, and a wait that
    /// starts again after its handler is a new call.
    pub(super) begun: std::collections::BTreeSet<ThreadId>,
    /// The threads whose begun wait a signal ended here. The next wait of such a thread
    /// gives an owed `SIGCHLD` call before its answer. It says nothing about `EINTR`.
    pub(super) resumed: std::collections::BTreeSet<ThreadId>,
    /// Threads that took a signal at a parked wait and stand at the first instruction of
    /// its handler and have not asked about its flags yet. Before program code runs beside an
    /// ordinary call, the backend can set its window aside to ask.
    pub(super) entered: Vec<Interrupted>,
    /// The signal handlers to which this platform sent each thread, the oldest first. Whether
    /// one is still open is read from the thread.
    handlers: std::collections::BTreeMap<ThreadId, Vec<Handler>>,
    /// The waiting thread that runs its `SIGCHLD` handler with every other thread held.
    alone: Option<Alone>,
    /// During a look at a running program: when it has to go on.
    look_ends: std::cell::Cell<Option<Instant>>,
    /// At the last resume a thread ran beside the `SIGCHLD` handler of a waiting one.
    pub(super) beside: bool,
    /// The CPU time of each held parked thread. It uses none until it takes a signal, so
    /// a rise is evidence of one.
    held: std::collections::BTreeMap<ThreadId, Rest>,
    /// The held threads with a rise that nothing explains yet. The kernel also wakes a thread
    /// for a signal that it blocks, and takes nothing then. Only the thread itself can tell,
    /// so it is asked what is pending on it before it leaves its wait. True: another signal
    /// was open at each such rise, so the thread can still wait for its turn to show its own.
    doubt: std::collections::BTreeMap<ThreadId, bool>,
    /// The signal that the kernel showed at the last look at the held threads and that no stop
    /// has reported. The next resume answers it.
    shown: Option<i32>,
    /// The held threads whose rise was explained while the kernel showed such a signal. It can
    /// be theirs, and then the take is not over: the thread uses more time once the signal is
    /// answered. So an explanation counts only when that resume knows whose signal it is.
    matched: std::collections::BTreeMap<ThreadId, Match>,
    /// The ended children that explained a rise which came from another signal. Each can
    /// explain one again.
    unmatched: Vec<usize>,
    /// The signals that were pending on a held thread when it was last asked, first at the
    /// start of its wait. One of them does not explain a later rise.
    pub(super) old: std::collections::BTreeMap<ThreadId, u32>,
    /// The thread to which the kernel gives this platform's last interrupt, and whether a
    /// resume has followed since. The helper can answer that interrupt with no stop.
    pub(super) own: Option<(ThreadId, bool)>,
    /// The earliest limit of an interrupt that another process has still to answer.
    pub(super) due: Option<Instant>,
    /// This process's end has explained a rise in its parent.
    pub(super) explained: bool,
    /// The parent's thread with that rise, which took the signal.
    pub(super) taker: Option<ThreadId>,
    /// The parent's `known` at that rise.
    rise: Option<Installed>,
    /// When this process's own exit report was read. Its parent had its signal before.
    pub(super) closed: Option<Instant>,
    /// An interrupt was sent for a parked wait, and its own stop is still to come.
    pub(super) woken: bool,
}

impl News {
    /// This thread runs its handler beside another thread's open call.
    pub(super) fn beside(&mut self, thread: ThreadId) {
        self.apart.insert(thread, false);
    }

    /// The call of `thread` has begun, or is about to with the last resume: `then` is the notice
    /// if no other thread is owed one.
    pub(super) fn called(&mut self, thread: ThreadId, then: Notice) {
        self.lost.remove(&thread);
        self.sent.remove(&thread);
        self.on_way.remove(&thread);
        self.ran_past.remove(&thread);
        if let Some(owed) = self.owed.get_mut(&thread) {
            owed.remove(0);
            if owed.is_empty() {
                self.owed.remove(&thread);
            } else {
                // The thread lost another signal after it had run on. That is a call of its own.
                self.lost.insert(thread);
                self.notice = Notice::Lost;
            }
        }
        self.settle(then);
    }

    /// `sigwait` returned the signal of this thread. Natively the child can have ended just then,
    /// after the thread blocked its signal, so no handler call is owed to it any more.
    pub(super) fn taken_by_sigwait(&mut self, thread: ThreadId) {
        while self.owed.contains_key(&thread) {
            self.called(thread, Notice::None);
        }
    }

    /// The last resume gave `thread` its signal, but another stop came before its handler. A call
    /// for a lost signal stays owed until it is seen to begin.
    pub(super) fn on_its_way(&mut self, thread: ThreadId) {
        let known = self.ends;
        if let Some(loss) = self.owed.get_mut(&thread).and_then(|l| l.first_mut()) {
            loss.sent.get_or_insert((known, false));
            self.lost.remove(&thread);
            self.sent.insert(thread);
            self.on_way.insert(thread);
            self.settle(Notice::Sent);
        } else if self.notice == Notice::Lost {
            self.called(thread, Notice::Sent);
        }
    }

    /// What is owed now: calls for lost signals, else a question, else `then`.
    fn settle(&mut self, then: Notice) {
        if self.notice == Notice::Lost && !self.lost.is_empty() {
            return;
        }
        self.notice = if std::mem::take(&mut self.ask) {
            Notice::Due
        } else {
            then
        };
    }

    /// No call is owed any more: no handler is installed, or another program runs. Whoever
    /// comes here has checked the books with `owed_at`.
    fn owes_none(&mut self) {
        self.notice = Notice::None;
        self.lost.clear();
        self.sent.clear();
        self.sent_at.clear();
        self.on_way.clear();
        self.runs_alone = None;
        self.runs_since = None;
        self.checks = 0;
        self.owed.clear();
        self.sigwait_since.clear();
        self.ran_past.clear();
        self.ask = false;
    }

    /// No call that is still to come is for an end up to now.
    pub(super) fn details_over(&mut self) {
        self.wiped = None;
        self.replaced.clear();
        self.heard = self.ends;
    }
}

/// What of a thread waits behind another thread's open call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Behind {
    /// The handler call for the loss with this number.
    Owed(u64),
    /// The handler call for a signal that no stop has shown yet.
    Unseen,
    /// A call of its own.
    Own,
}

/// A `SIGCHLD` that a thread took and that a resume answered with nothing. Natively its handler
/// call began then.
///
/// While the thread runs no code of its own, the program cannot tell a signal that is sent again
/// from one that the thread takes late. Then the kernel's own details and merging are right.
/// After that only what was known at the loss counts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Loss {
    number: u64,
    /// The call has the details of the last of these ends: after the first number, up to the
    /// second. None there: the program sent the signal itself.
    ends: (u64, u64),
    /// The signal can stand for every end up to this one that comes after `ends.0`. This is more
    /// than `ends` if it was sent again, joined the signal of a later end and was lost once more.
    covers: u64,
    /// The handler that was installed then, if it is certain.
    handler: Handled,
    /// Some thread has run the program's code since, before the signal was sent again. So another
    /// handler can be installed.
    others: bool,
    /// The thread itself has run code of its own since.
    ran: bool,
    /// Whether the thread has run since it last took the signal. If not, it does not block it.
    loose: bool,
    /// Set when it was sent again: the ends known then, and whether a stop came since.
    sent: Option<(u64, bool)>,
}
impl Loss {
    fn holds(&self, end: u64) -> bool {
        self.ends.0 < end && end <= self.ends.1
    }
    /// Whether the thread had its chance to begin the call. A signal that was just sent to a
    /// thread that has not run on can natively still be on its way.
    fn overdue(&self) -> bool {
        self.ran || self.sent.is_none_or(|(_, stop)| stop)
    }
}

/// What is installed for `SIGCHLD`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Installed {
    handler: u64,
    mask: u32,
    flags: i32,
}

/// What is known of the handler that was installed when a signal was lost.
#[derive(Clone, Copy, Debug)]
enum Handled {
    Unknown,
    Is(Installed),
    /// Another one was installed before the loss was found.
    Changed,
}

/// A child's end as its parent's look saw it. The ends of one look have no known order.
struct End {
    child: Child,
    order: u64,
    look: u64,
    status: i32,
    user: u32,
}

fn handler_changed(pid: u64) -> UmbraError {
    unsupported(format!(
        "park: another handler is installed than when the SIGCHLD was lost, and natively the call \
         went to the earlier one: pid={pid}"
    ))
}
fn handler_unknown(pid: u64) -> UmbraError {
    unsupported(format!(
        "park: a SIGCHLD was lost, and Umbra could not learn which handler was installed then. The \
         program has run since, so the call can go to another one: pid={pid}"
    ))
}

/// The bits of a code address without its signature.
const CODE: u64 = (1 << 47) - 1;

/// A signal handler to which this platform sent a thread, and what the signal interrupted.
#[derive(Clone, PartialEq, Eq)]
struct Handler {
    at: Place,
    /// The last record in the thread's chain of frames, which its first function made, or why
    /// the chain did not show it.
    first: First,
    /// The handler may not have begun yet.
    coming: bool,
    /// It interrupted a begun wait. True: the wait starts again after it, or that is not
    /// known yet. False: the wait ends with `EINTR`. The record goes when the thread makes that
    /// call again or is seen elsewhere, so it says nothing about a wait that has started again.
    wait: Option<bool>,
}
impl Handler {
    /// The handler is over and the thread is back at the wait that it interrupted.
    fn starts_again(&self, at: &Place) -> bool {
        self.wait == Some(true) && (self.at.pc, self.at.sp) == (at.pc, at.sp)
    }
}

/// The last record of a chain of frames, or why it is not known: in the words for now, and in
/// those for the time of a signal.
type First = std::result::Result<Option<u64>, [&'static str; 2]>;
const INVALID: [&str; 2] = [
    "a frame record is not valid",
    "when the signal came, a frame record was not valid",
];
const LONG: [&str; 2] = [
    "its frames are on more than 1024 pages",
    "when the signal came, its frames were on more than 1024 pages",
];

const SLOW: [&str; 2] = [
    "its frames could not be read within 0.1 s",
    "when the signal came, its frames could not be read within 0.1 s",
];

/// Where a thread stands, without the signature bits of its addresses.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
    pc: u64,
    sp: u64,
    fp: u64,
    lr: u64,
}
impl Place {
    fn of(regs: &RegisterSet) -> Result<Self> {
        Ok(Self {
            pc: get(regs, PC)? & ADDRESS,
            sp: get(regs, 31)?,
            fp: get(regs, 29)?,
            lr: get(regs, 30)? & ADDRESS,
        })
    }
}
/// Darwin arm64: where a `ucontext_t`, which `_sigtramp` gets in x4, points to the saved
/// registers, and where those have the SP and the PC.
const MCONTEXT: u64 = 48;
const SAVED_SP: u64 = 264;
const SAVED_PC: u64 = 272;
/// The bits of a code address. The others can carry a pointer signature.
const ADDRESS: u64 = (1 << 47) - 1;
/// The size of a memory page on Darwin arm64.
const PAGE: usize = 16384;
/// How many pages of a stack one walk reads at most.
const PAGES: usize = 1024;

/// What a thread's registers and frames say about a handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Seen {
    Open,
    /// It returned, or a long jump left it.
    Over,
    /// The signal was given, and the thread still stands where it came.
    Coming,
    /// The frames do not tell, for this reason.
    Unknown(&'static str),
}

/// The one waiting thread whose handler runs while the others are held.
struct Alone {
    owner: ThreadId,
    since: Instant,
    /// When a thread came to a traced call and was held there, if that was later. The handler
    /// can create a thread.
    came: std::collections::BTreeMap<ThreadId, Instant>,
    /// The time of the next look at the threads. The first is at the limit.
    next: Instant,
    /// The owner left its handler and its wait by a long jump, and is in no handler. The
    /// process is interrupted, so that the others can run again.
    left: bool,
}

/// How long after a look at the threads the next one comes, at least, and how many times as long
/// as the look took. So the looks cost the program about one percent of its time at most.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
const LOOK_SHARE: u32 = 100;
/// How long one look may read stacks, for all threads together. The program stands still.
const LOOK_LIMIT: Duration = Duration::from_millis(100);

/// What a look at the threads shows while one waiting thread's handler runs alone.
enum Look {
    /// Nothing that ends the wait or the run.
    On,
    /// The waiting thread is outside every handler.
    Left,
    /// The handler may wait for a held thread, for this reason.
    End(String),
}

/// A thread of a running process that is held still.
struct Held {
    id: u64,
    /// Its x16, which holds the number at a call, and its x0.
    number: u64,
    first: u64,
    at: Place,
}

/// What tells whose doing the missing details of a `SIGCHLD` call are.
enum Missing {
    /// The program's own order. Its call stays as the kernel made it.
    Program,
    /// This platform held a thread. The ends up to this one were known then.
    Hold(u64),
    /// This platform's hold too, but a later signal's call can have taken them natively.
    Unknown,
}

/// An ordinary signal's handler call that took the details of a child's end.
#[derive(PartialEq, Eq)]
struct Wiped {
    /// How many ends of children were known when the signal was given.
    known: u64,
    /// The same when the signal's stop began.
    before: u64,
    /// The threads that were held in a wait then and ran no `SIGCHLD` handler.
    waits: std::collections::BTreeSet<ThreadId>,
    /// The signal's own thread was held in a wait and does not block `SIGCHLD`.
    open: bool,
}

/// What explained a held thread's rise.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Match {
    /// This platform's interrupt.
    Own,
    /// The end of the child at this index.
    End(usize),
}

/// A held thread's CPU time.
struct Rest {
    time: u64,
    /// When the thread was last seen with that time.
    at: Instant,
    /// Whether another signal was open at a resume since the time rose. One thread at a time
    /// takes a signal, so this one can wait for its turn.
    behind: bool,
}

/// A `SIGCHLD` handler call on its way. The thread runs one step, which ends at
/// the signal trampoline, before any of the handler's own code.
pub(super) struct Frame {
    pub(super) thread: ThreadId,
    /// Another signal's handler, which can end the wait that it interrupts.
    pub(super) ends: Option<Interrupted>,
}

/// A parked wait that an ordinary signal interrupted.
#[derive(Clone, Copy)]
pub(super) struct Interrupted {
    pub(super) thread: ThreadId,
    /// The wait's armed entry.
    pub(super) entry: u64,
    pub(super) signal: i32,
}

/// An ordinary signal that a thread took while another one mapped a lent file. Its stop was
/// answered with no signal.
pub(super) struct Kept {
    thread: ThreadId,
    signal: i32,
    /// The thread's stack position when the signal was sent again. A handler that began since
    /// has another one.
    sent: Option<u64>,
}

/// What the program does with a signal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Caught,
    Ignored,
    /// The default action of these signals ends the process.
    Ends,
    /// The default action of these stops it.
    Stops,
}

/// The signals a parked thread gets as natively, besides `SIGCHLD`. The others are the
/// faults of an instruction, which a held thread cannot make, traps, and the two that a
/// program cannot catch.
pub(super) fn parked_signal(signal: i32) -> bool {
    deliverable_signal(signal)
        || matches!(
            signal,
            libc::SIGHUP
                | libc::SIGINT
                | libc::SIGQUIT
                | libc::SIGABRT
                | libc::SIGURG
                | libc::SIGTSTP
                | libc::SIGCONT
                | libc::SIGTTIN
                | libc::SIGTTOU
                | libc::SIGIO
                | libc::SIGXCPU
                | libc::SIGXFSZ
                | libc::SIGVTALRM
                | libc::SIGPROF
                | libc::SIGWINCH
                | libc::SIGINFO
        )
}

/// The kernel marks a signal whose default is to do nothing as ignored.
fn action(pid: i32, signal: i32) -> Result<Action> {
    #[cfg(all(test, feature = "test-park-order"))]
    if pid >= i32::MAX - 2 {
        return Ok(Action::Caught);
    }
    let Some(r) = Record::read(pid)? else {
        return Err(unsupported("park: signal for a process that is gone"));
    };
    Ok(if r.catches(signal) {
        Action::Caught
    } else if signal == libc::SIGCONT || r.0[232 / 4] & (1 << (signal - 1)) != 0 {
        // The default action of SIGCONT does nothing to a process that runs.
        Action::Ignored
    } else if matches!(signal, libc::SIGTSTP | libc::SIGTTIN | libc::SIGTTOU) {
        Action::Stops
    } else {
        Action::Ends
    })
}

/// The CPU time a thread has used, in its own code and in the kernel, and whether it is
/// at rest: a thread that still has to act on its last answer is not. `None`: the kernel does
/// not say, which is no answer about a rise.
fn used(pid: i32, thread: ThreadId) -> Option<(u64, bool)> {
    const PROC_PIDTHREADID64INFO: i32 = 15;
    const TH_STATE_RUNNING: i32 = 1;
    #[cfg(all(test, feature = "test-park-order"))]
    if pid >= i32::MAX - 2 {
        return TIMES.with(|t| match t.borrow_mut().as_mut() {
            Some(time) => time(thread.0.native_id),
            None => Some((0, true)),
        });
    }
    // SAFETY: plain data, and a writable record with its exact size.
    let mut info: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: as above.
    let wrote = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDTHREADID64INFO,
            thread.0.native_id,
            (&mut info as *mut libc::proc_threadinfo).cast(),
            size,
        )
    };
    (wrote == size).then(|| {
        let time = info.pth_user_time + info.pth_system_time;
        (time, info.pth_run_state != TH_STATE_RUNNING)
    })
}

/// Whether the thread has ended: its process is gone or no longer lists it.
fn gone(pid: i32, thread: ThreadId) -> Result<bool> {
    #[cfg(all(test, feature = "test-park-order"))]
    if pid >= i32::MAX - 2 {
        return Ok(false);
    }
    if Record::read(pid)?.is_none_or(|r| r.state() == SZOMB) {
        return Ok(true);
    }
    let mut list = vec![0u64; 256];
    loop {
        let bytes = thread_list(pid, &mut list);
        if bytes == std::mem::size_of_val(&list[..]) {
            // The list can be longer.
            list = vec![0; list.len() * 2];
            continue;
        }
        return Ok(bytes > 0 && !list[..bytes / 8].contains(&thread.0.native_id));
    }
}

#[cfg(all(test, feature = "test-park-order"))]
thread_local! {
    /// The signal that a unit test's process took and that has no answer yet.
    pub(super) static TAKEN: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// The CPU time of a unit test's thread, and whether it is at rest. `None`: it cannot be
    /// read.
    pub(super) static TIMES: std::cell::RefCell<Option<Times>> = const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, feature = "test-park-order"))]
pub(super) type Times = Box<dyn FnMut(u64) -> Option<(u64, bool)>>;

/// The thread to which the kernel gives a signal that no thread can block: the first in
/// its list (xnu kern_sig.c, psignal_internal). `None`: the process is gone.
fn first_of(pid: i32) -> Option<u64> {
    let mut first = [0u64; 1];
    (thread_list(pid, &mut first) == 8).then_some(first[0])
}

/// The threads of a process, in the kernel's order. Returns how many bytes it wrote.
fn thread_list(pid: i32, list: &mut [u64]) -> usize {
    const PROC_PIDLISTTHREADIDS: i32 = 28;
    // SAFETY: a writable list with its exact size.
    let wrote = unsafe {
        libc::proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADIDS,
            0,
            list.as_mut_ptr().cast(),
            std::mem::size_of_val(list) as i32,
        )
    };
    usize::try_from(wrote).unwrap_or(0)
}

/// What the kernel records of one process (Darwin arm64 `kinfo_proc`).
struct Record([u32; 162]);
impl Record {
    /// `Ok(None)`: no such process.
    fn read(pid: i32) -> Result<Option<Self>> {
        #[cfg(all(test, feature = "test-park-order"))]
        if pid >= i32::MAX - 2 {
            return Ok(TAKEN.get().map(|signal| {
                let mut record = [0; 162];
                record[36 / 4] = 4;
                record[280 / 4] = signal;
                if pid == i32::MAX - 2 {
                    record[236 / 4] = 1 << (libc::SIGCHLD - 1) | 1 << (libc::SIGUSR1 - 1);
                }
                Self(record)
            }));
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
        if rc == 0 && len == 0 {
            return Ok(None);
        }
        if rc != 0 || len != std::mem::size_of_val(&record) || record[40 / 4] != pid as u32 {
            return Err(unsupported("park: process record unavailable"));
        }
        Ok(Some(Self(record)))
    }
    fn state(&self) -> u32 {
        self.0[36 / 4] & 0xff
    }
    fn status(&self) -> i32 {
        (self.0[280 / 4] & 0xffff) as i32
    }
    fn caught(&self) -> bool {
        self.catches(libc::SIGCHLD)
    }
    fn catches(&self, signal: i32) -> bool {
        self.0[236 / 4] & (1 << (signal - 1)) != 0
    }
    /// The signal a thread took and waits to be answered for.
    fn taken(&self) -> Option<i32> {
        const SSTOP: u32 = 4;
        (self.state() == SSTOP).then(|| self.status())
    }
    fn user(&self) -> u32 {
        self.0[392 / 4]
    }
}

/// The reason of an owed call while the open call's own thread runs a handler.
pub(super) const IN_HANDLER: &str = "the thread of that call runs a signal handler during it";

/// The threads that a resume names. `None`: it runs every thread.
fn named(packet: &str) -> Option<Vec<u64>> {
    let actions = packet.strip_prefix("vCont;")?.split(';');
    let id = |action: &str| u64::from_str_radix(action.split_once(':')?.1, 16).ok();
    actions.map(id).collect()
}

/// How often the task is held. Zero means the last resume is in effect. `None`: the
/// task is gone, because its process execs or exits. The exec stop or the exit report
/// that follows settles what is owed.
pub(super) fn holds(task: u32) -> Result<Option<i32>> {
    let (rc, holds) = hold_count(task);
    hold_answer(rc, holds)
}

/// The kernel's own answer: its status and the count.
pub(super) fn hold_count(task: u32) -> (i32, i32) {
    let mut info = mach2::task_info::task_basic_info_64 {
        suspend_count: 0,
        ..unsafe { std::mem::zeroed() }
    };
    let mut count = (std::mem::size_of_val(&info) / 4) as u32;
    // SAFETY: a writable record with its exact word count.
    let rc = unsafe {
        mach2::task::task_info(
            task,
            mach2::task_info::TASK_BASIC_INFO_64,
            &mut info as *mut _ as *mut _,
            &mut count,
        )
    };
    (rc, info.suspend_count)
}

/// What `task_info` said: the holds of a process, or that it ended.
pub(super) fn hold_answer(rc: i32, holds: i32) -> Result<Option<i32>> {
    // MACH_SEND_INVALID_DEST, KERN_INVALID_ARGUMENT, KERN_TERMINATED.
    const GONE: [i32; 3] = [0x1000_0003, 4, 37];
    match rc {
        0 => Ok(Some(holds)),
        rc if GONE.contains(&rc) => Ok(None),
        rc => Err(unsupported(format!(
            "park: task hold count unavailable ({rc:#x})"
        ))),
    }
}

/// A running process held still for a moment, on top of its debugger's own holds.
/// The kernel ends the hold if this process ends.
struct Hold {
    task: u32,
    token: u32,
}
impl Hold {
    /// `None`: the task is gone, or its debugger holds it too, so a stop is on its way.
    fn take(task: u32) -> Result<Option<Self>> {
        let mut token = 0;
        // SAFETY: a task right this backend owns, and a writable token.
        let rc = unsafe { mach2::task::task_suspend2(task, &mut token) };
        if rc != 0 {
            return match holds(task)? {
                None => Ok(None),
                Some(_) => Err(unsupported(format!("park: task not held ({rc:#x})"))),
            };
        }
        let hold = Self { task, token };
        if holds(task)? == Some(1) {
            return Ok(Some(hold));
        }
        hold.release()?;
        Ok(None)
    }

    /// End the hold. A failure on a task that still exists would leave it held.
    fn release(self) -> Result<()> {
        let (task, token) = (self.task, self.token);
        std::mem::forget(self);
        // SAFETY: exactly the hold taken above, ended once.
        let rc = unsafe { mach2::task::task_resume2(token) };
        if rc != 0 && holds(task)?.is_some() {
            return Err(unsupported(format!(
                "park: task hold not released ({rc:#x})"
            )));
        }
        Ok(())
    }

    /// Where each thread stands. `None`: a thread or the task went away during the look, so
    /// it shows nothing.
    fn threads(&self) -> Option<Vec<Held>> {
        let mut found = Some(Vec::new());
        let listed = each_thread(self.task, |port| match (&mut found, held(port)) {
            (Some(all), Some(at)) => all.push(at),
            _ => found = None,
        });
        found.filter(|_| listed)
    }
}

/// Call `see` with the port of each thread of a held or stopped task. False: no list, because
/// the task went away.
fn each_thread(task: u32, mut see: impl FnMut(u32)) -> bool {
    use mach2::traps::mach_task_self;
    let mut list: *mut u32 = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: a task right this backend owns, and writable places for the list and its length.
    if unsafe { mach2::task::task_threads(task, &mut list, &mut count) } != 0 {
        return false;
    }
    // SAFETY: the kernel mapped `count` thread rights at `list` in this process.
    let ports = unsafe { std::slice::from_raw_parts(list, count as usize) }.to_vec();
    for &port in &ports {
        see(port);
        // SAFETY: a right from the list, released once.
        unsafe { mach2::mach_port::mach_port_deallocate(mach_task_self(), port) };
    }
    // SAFETY: exactly the list the kernel mapped here, used no more.
    unsafe {
        mach2::vm::mach_vm_deallocate(mach_task_self(), list as u64, u64::from(count) * 4);
    }
    true
}

/// Where the thread of this port stands. `None`: it went away.
fn held(port: u32) -> Option<Held> {
    const THREAD_IDENTIFIER_INFO: u32 = 4;
    // x0 to x28, fp, lr, sp, pc, then the flags and a pad.
    let mut state = [0u64; 34];
    let mut words = (std::mem::size_of_val(&state) / 4) as u32;
    // The thread's identifier, its handle and its queue.
    let mut names = [0u64; 3];
    let mut size = (std::mem::size_of_val(&names) / 4) as u32;
    // SAFETY: a thread right and writable places of `words` and `size` words. Each flavor's own
    // size bounds its write.
    let rc = unsafe {
        let rc = mach2::thread_act::thread_get_state(
            port,
            mach2::thread_status::ARM_THREAD_STATE64,
            state.as_mut_ptr().cast(),
            &mut words,
        );
        if rc != 0 {
            return None;
        }
        libc::thread_info(
            port,
            THREAD_IDENTIFIER_INFO,
            names.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (rc == 0).then(|| Held {
        id: names[0],
        number: state[16],
        first: state[0],
        at: Place {
            pc: state[32] & ADDRESS,
            sp: state[31],
            fp: state[29],
            lr: state[30] & ADDRESS,
        },
    })
}
impl Drop for Hold {
    fn drop(&mut self) {
        // Only on a path that already ends the run with its own error.
        // SAFETY: exactly the hold taken above. A task that is gone needs no resume.
        let _ = unsafe { mach2::task::task_resume2(self.token) };
    }
}

/// What a chain of frames shows.
struct Walk {
    /// For each handler, whether it is open.
    open: Vec<bool>,
    /// The thread is inside some handler.
    inside: bool,
    /// The last record, or why the chain has no end.
    first: First,
}

/// The state of a thread from those of its handlers.
fn one(seen: &[Seen]) -> Seen {
    let known = |s: &&Seen| matches!(s, Seen::Open | Seen::Coming);
    let unknown = |s: &&Seen| matches!(s, Seen::Unknown(_));
    let first = seen.iter().find(|s| **s == Seen::Open);
    let first = first.or(seen.iter().find(unknown));
    first
        .or(seen.iter().find(known))
        .copied()
        .unwrap_or(Seen::Over)
}

// What a look at the held threads finds in a scripted test: identifier, x16, PC, SP, x29, x30.
#[cfg(all(test, feature = "test-park-order"))]
thread_local! {
    pub(super) static SHOWN: std::cell::Cell<Option<Vec<[u64; 6]>>> =
        const { std::cell::Cell::new(None) };
    /// The threads that a scripted process was sent a lost `SIGCHLD` for.
    pub(super) static TOLD: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
    /// What the program does as soon as such a look lets it go on.
    pub(super) static RELEASED: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn call(regs: &RegisterSet) -> Result<[u64; 6]> {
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
        wanted: i32,
        children: &[usize],
        regs: &RegisterSet,
    ) -> Result<()> {
        let child = match children {
            [child] => child,
            [child, ..] if self.news.routed => child,
            _ => return Err(unsupported("park: expected one matching child")),
        };
        let (inner, why) = self.handler_open_at(thread, regs)?;
        let wait = Wait {
            child: *child,
            wanted,
            ready: false,
            blocked: None,
            handler_sp: None,
            inner,
            why,
            again: false,
            exec: self.exec_generation,
            call: call(regs)?,
        };
        if self.parked.insert(thread, wait).is_some() {
            return Err(unsupported("park: duplicate waiter"));
        }
        self.news.learn = true;
        self.news.old.remove(&thread);
        self.news.begun.insert(thread);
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
            mark!(
                "routed: resume {} parked {:x}",
                self.rsp.id,
                thread.0.native_id
            );
            self.write(get(regs, 1)? + 4, &1i32.to_le_bytes())?;
        } else {
            fixture::saved(self, get(regs, 1)?, *child)?;
        }
        self.continue_run()
    }

    /// A wait that can go on now. While the `SIGCHLD` handler of a waiting thread is open,
    /// that is one that another handler made, or one whose thread may take an owed call.
    pub(super) fn ready_waiter(&self) -> Option<ThreadId> {
        let open = self.handler_thread().is_some();
        let owed = matches!(self.news.notice, Notice::Due | Notice::Lost);
        self.parked.iter().find_map(|(&thread, w)| {
            let takes = owed && w.blocked != Some(true) && !self.lost_elsewhere(thread);
            let now = !open || w.inner == Some(true) || takes;
            (w.ready && w.handler_sp.is_none() && now).then_some(thread)
        })
    }

    pub(super) fn in_child_handler(&self) -> bool {
        self.parked.values().any(|w| w.handler_sp.is_some())
            || self
                .pending
                .values()
                .any(|p| matches!(p.kind, ReturnKind::WaitAfterSignal { .. }))
    }

    /// A parked thread that runs its `SIGCHLD` handler.
    pub(super) fn handler_thread(&self) -> Option<ThreadId> {
        self.parked
            .iter()
            .find_map(|(&thread, wait)| wait.handler_sp.map(|_| thread))
    }

    /// Whether the thread stands at its wait, or at the first instruction of a handler that
    /// has to wait for a return window. Such a thread does not run.
    pub(super) fn held_at_wait(&self, thread: ThreadId) -> bool {
        let wait = self.parked.get(&thread);
        wait.is_some_and(|w| w.handler_sp.is_none())
            || self.news.entered.iter().any(|at| at.thread == thread)
    }

    /// A handler of this thread begins: the thread stands at the start of the trampoline, or
    /// with `coming` where the signal came, and the next resume gives it. The trampoline gets
    /// x29 and x30 as they were.
    pub(super) fn handler_starts(
        &mut self,
        thread: ThreadId,
        regs: &RegisterSet,
        coming: bool,
    ) -> Result<()> {
        let mut at = Place::of(regs)?;
        if !coming {
            (at.pc, at.sp) = self.interrupted_at(regs).unwrap_or((0, 0));
        }
        self.handlers_over(thread, &at, false);
        let first = self.walk(&at, &[]).first;
        let handler = Handler {
            at,
            first,
            coming,
            // A signal took it out of a wait that had begun.
            wait: (!coming && self.news.resumed.contains(&thread)).then_some(true),
        };
        let known = self.news.handlers.entry(thread).or_default();
        known.retain(|h| *h != handler);
        known.push(handler.clone());
        if self.news.begins_late.take_if(|t| *t == thread).is_some() {
            self.news.late.push((thread, handler));
        }
        Ok(())
    }

    /// The PC and the stack position that the kernel saved for a handler that is about to
    /// begin. Without them neither can show later that the handler is over.
    fn interrupted_at(&self, regs: &RegisterSet) -> Option<(u64, u64)> {
        let read = |address: u64| {
            let mut word = [0; 8];
            let mut memory = &*self.task;
            let memory = &mut memory as &mut dyn TraceMemory;
            memory.read(address, &mut word).ok()?;
            Some(u64::from_ne_bytes(word))
        };
        let saved = read(get(regs, 4).ok()? + MCONTEXT)?;
        Some((read(saved + SAVED_PC)? & ADDRESS, read(saved + SAVED_SP)?))
    }

    /// The thread's last handler lets the wait that it interrupted start again, or ends it.
    pub(super) fn handler_restarts(&mut self, thread: ThreadId, restarts: bool) {
        let last = self
            .news
            .handlers
            .get_mut(&thread)
            .and_then(|h| h.last_mut());
        if let Some(wait) = last.and_then(|h| h.wait.as_mut()) {
            *wait = restarts;
        }
    }

    /// The thread's chain of frames, and which of `handlers` are open in it.
    ///
    /// `_sigtramp` first saves x29 and x30, which are still those of the interrupted code, and
    /// lets x29 point to that record. So an open handler has this record in its chain also if
    /// it makes no record of its own. The kernel leaves 128 bytes below the interrupted stack
    /// position free, so a record there is another one.
    fn walk(&self, at: &Place, handlers: &[Handler]) -> Walk {
        let mut open = vec![false; handlers.len()];
        let mut inside = in_signal_trampoline(at.lr);
        if in_signal_trampoline(at.pc) {
            inside = true;
            for (h, open) in handlers.iter().zip(&mut open) {
                *open |= (h.at.fp, h.at.lr) == (at.fp, at.lr);
            }
        }
        let mut fp = at.fp;
        let mut last = None;
        // Each record is above the one before, or a handler that was not found yet leaves its
        // own stack there. So the chain ends. It is read in pages, and a deep one stays cheap.
        // Many frames can return to the same place, so an answer about one is kept.
        let (mut page, mut start, mut pages) = (vec![0u8; PAGE], None, 0);
        let mut trampoline = std::collections::BTreeMap::new();
        let first = loop {
            if fp == 0 {
                break Ok(last);
            }
            let mut memory = &*self.task;
            let memory = &mut memory as &mut dyn TraceMemory;
            let offset = fp as usize % PAGE;
            let late = |ends| crate::clock::now() >= ends;
            if start != Some(fp - offset as u64) && self.news.look_ends.get().is_some_and(late) {
                break Err(SLOW);
            }
            let mut record = [0u8; 16];
            if !fp.is_multiple_of(8) {
                break Err(INVALID);
            }
            if offset + 16 > PAGE {
                // It lies on two pages.
                if pages + 2 > PAGES {
                    break Err(LONG);
                }
                pages += 2;
                if memory.read(fp, &mut record).is_err() {
                    break Err(INVALID);
                }
            } else {
                if start != Some(fp - offset as u64) {
                    if pages == PAGES {
                        break Err(LONG);
                    }
                    pages += 1;
                    start = Some(fp - offset as u64);
                    if memory.read(fp - offset as u64, &mut page).is_err() {
                        break Err(INVALID);
                    }
                }
                record.copy_from_slice(&page[offset..offset + 16]);
            }
            let next = u64::from_le_bytes(record[..8].try_into().unwrap());
            let ret = u64::from_le_bytes(record[8..].try_into().unwrap()) & ADDRESS;
            inside |= *trampoline
                .entry(ret)
                .or_insert_with(|| in_signal_trampoline(ret));
            let mut leaves = false;
            for (h, open) in handlers.iter().zip(&mut open) {
                let free = fp < h.at.sp && h.at.sp - fp < 128;
                if (h.at.fp, h.at.lr) == (next, ret) && !free {
                    leaves |= !*open;
                    *open = true;
                }
            }
            // Only a handler's own stack can be above the frames that it interrupted.
            if next != 0 && next <= fp && !leaves {
                break Err(INVALID);
            }
            last = Some(fp);
            fp = next;
        };
        if inside && !open.contains(&true) {
            // The thread is in a handler, and nothing tells which one.
            open.fill(true);
        }
        Walk {
            open,
            inside,
            first,
        }
    }

    /// The state of each handler to which this platform sent the thread.
    ///
    /// "Over" needs a sign of its own: the thread stands at the interrupted stack position
    /// again, where no open handler can be, or its chain has no such record and ends at the
    /// thread's first function as before the signal. x29 always points to a valid record on
    /// this system, so an open handler does not link past the trampoline's. A stack position
    /// above the interrupted one is no sign: a handler can go to another stack.
    fn seen(&self, thread: ThreadId, at: &Place) -> Vec<Seen> {
        let Some(handlers) = self.news.handlers.get(&thread) else {
            return Vec::new();
        };
        let walk = self.walk(at, handlers);
        let state = |(h, &open): (&Handler, &bool)| match walk.first {
            _ if open => Seen::Open,
            _ if h.coming && h.at == *at => Seen::Coming,
            _ if h.at.sp != 0 && h.at.sp == at.sp => Seen::Over,
            Ok(first) if first.is_some() && Ok(first) == h.first => Seen::Over,
            Err([why, _]) => Seen::Unknown(why),
            Ok(_) => Seen::Unknown(match h.first {
                Ok(_) => "its frames end before the place where the signal came",
                Err([_, why]) => why,
            }),
        };
        handlers.iter().zip(&walk.open).map(state).collect()
    }

    /// Whether the thread is inside a handler.
    pub(super) fn in_handler(&self, thread: ThreadId, regs: &RegisterSet) -> Result<Seen> {
        Ok(self.anywhere(thread, &Place::of(regs)?))
    }

    /// The same for a wait that begins there. `None`: the frames do not tell, and why.
    fn handler_open_at(
        &self,
        thread: ThreadId,
        regs: &RegisterSet,
    ) -> Result<(Option<bool>, &'static str)> {
        Ok(match self.in_handler(thread, regs)? {
            Seen::Open => (Some(true), ""),
            Seen::Over | Seen::Coming => (Some(false), ""),
            Seen::Unknown(why) => (None, why),
        })
    }

    /// The thread stands at a traced call that is made now, or its wait has returned. What its
    /// finished handlers interrupted is over too: a wait that starts again is a new one.
    pub(super) fn goes_on(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<()> {
        self.handlers_over(thread, &Place::of(regs)?, true);
        Ok(())
    }

    /// Forget the handlers of this thread that are over. If the thread stands at the wait that
    /// one of them interrupted, that wait is still open until the thread makes the call:
    /// `begins`. Without that, this is only a question, and the record stays.
    fn handlers_over(&mut self, thread: ThreadId, at: &Place, begins: bool) {
        let mut seen = self.seen(thread, at).into_iter();
        if let Some(handlers) = self.news.handlers.get_mut(&thread) {
            handlers.retain(|h| seen.next() != Some(Seen::Over) || !begins && h.starts_again(at));
            if handlers.is_empty() {
                self.news.handlers.remove(&thread);
            }
        }
    }

    /// The thread is back at the place of its wait. A handler that it ran there is over.
    ///
    /// Returns whether it has to be asked for a signal that was sent during the handler.
    pub(super) fn handler_ended(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<bool> {
        self.news.old.remove(&thread);
        self.news.alone = None;
        // The handler blocked that signal, or the kernel dropped it when the handler collected the
        // last child. The thread is held at its wait now, so only a question shows it.
        let ask = self.news.sent.remove(&thread);
        if ask {
            self.news.clear.remove(&thread);
            self.news.ask = true;
            self.news.settle(Notice::Due);
        }
        self.handlers_over(thread, &Place::of(regs)?, true);
        Ok(ask)
    }

    /// The thread left its wait for good, from inside its `SIGCHLD` handler.
    pub(super) fn wait_left(&mut self, thread: ThreadId) {
        self.news.alone = None;
        self.parked.remove(&thread);
        self.news.handlers.remove(&thread);
        self.news.begun.remove(&thread);
        self.news.old.remove(&thread);
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: wait left tid={}", thread.0.native_id);
    }

    /// Whether a thread besides `owner` has an unfinished wait: one that is parked, or one that
    /// a handler of its thread interrupted and that is not over. Without one, a `SIGCHLD`
    /// handler of `owner` runs alone (#242). What it needs can then hang the program, but
    /// nothing that another thread takes meanwhile can.
    fn others_wait(&mut self, owner: ThreadId) -> Result<bool> {
        if self.parked.keys().any(|&t| t != owner) {
            return Ok(true);
        }
        let interrupted = |s: &Self| -> Vec<_> {
            let handlers = s.news.handlers.iter();
            handlers
                .filter(|(&t, all)| t != owner && all.iter().any(|h| h.wait.is_some()))
                .map(|(&t, _)| t)
                .collect()
        };
        if interrupted(self).is_empty() {
            return Ok(false);
        }
        // A thread that has ended has no wait and no registers.
        let ids = self.park_threads(false)?;
        self.news.handlers.retain(|t, _| ids.contains(t));
        for thread in interrupted(self) {
            let regs = self.regs(thread)?;
            let at = Place::of(&regs)?;
            let seen = self.seen(thread, &at);
            let unfinished = |(h, seen): (&Handler, &Seen)| match (h.wait, seen) {
                (None, _) => false,
                (_, Seen::Open) => true,
                // It is about to start again. Anywhere else the thread has gone on.
                (Some(true), Seen::Over) => h.starts_again(&at),
                (Some(restarts), _) => restarts,
            };
            if self.news.handlers[&thread]
                .iter()
                .zip(&seen)
                .any(unfinished)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether this thread's call has to wait for the `SIGCHLD` handler of the one waiting
    /// thread. The call's return window would hold that handler, and the call can need it to
    /// go on. With several waits the handler can need the call as well, so it is made.
    pub(super) fn call_waits(&mut self, thread: ThreadId) -> Result<bool> {
        let owner = self.handler_thread().filter(|&owner| owner != thread);
        let Some(owner) = owner.filter(|_| self.pending.is_empty()) else {
            return Ok(false);
        };
        let waits = !self.others_wait(owner)?;
        if let Some(alone) = self.news.alone.as_mut().filter(|_| waits) {
            alone.came.entry(thread).or_insert_with(crate::clock::now);
        }
        Ok(waits)
    }

    /// The threads with an open handler of their own that run beside the `SIGCHLD` handler of
    /// `owner`. `given` gets a signal with this resume, so its handler begins now.
    fn handlers_open(
        &mut self,
        owner: ThreadId,
        given: Option<ThreadId>,
    ) -> Result<std::collections::BTreeSet<ThreadId>> {
        let unknown = |thread: ThreadId, why: &str| {
            Err(unsupported(format!(
                "park: cannot tell whether thread {:x} is in a signal handler, beside a SIGCHLD \
                 handler: {why}",
                thread.0.native_id
            )))
        };
        let mut open: std::collections::BTreeSet<_> = given.into_iter().collect();
        if !self.others_wait(owner)? {
            return Ok(open);
        }
        let mut waits = self.parked.iter();
        let hidden = waits.find(|(_, w)| w.handler_sp.is_none() && w.inner.is_none());
        if let Some((&thread, wait)) = hidden {
            let why = format!(
                "its frames did not tell when it began to wait: {}",
                wait.why
            );
            return unknown(thread, &why);
        }
        for thread in self.news.handlers.keys().copied().collect::<Vec<_>>() {
            if Some(thread) == given
                || self.parked.contains_key(&thread)
                || self.held_at_wait(thread)
            {
                continue;
            }
            let regs = self.regs(thread)?;
            match self.in_handler(thread, &regs)? {
                Seen::Open => {
                    open.insert(thread);
                }
                Seen::Over => self.handlers_over(thread, &Place::of(&regs)?, false),
                Seen::Unknown(why) => return unknown(thread, why),
                // It stays held during the handler, as every thread outside one.
                Seen::Coming => {}
            }
        }
        Ok(open)
    }

    /// The end of a program in which a thread that is held beside a `SIGCHLD` handler may be the
    /// one that the handler waits for (#242). Such a thread has been held for the limit at a
    /// call that the platform has to make, or inside a handler of its own.
    ///
    /// The waiting thread is looked at first. If a long jump took it out of its handler, no
    /// handler runs alone any more: the process is interrupted, and every thread runs again.
    /// The jump gives no stop, so the look comes again while the handler runs alone.
    pub(super) fn check_alone(&mut self) -> Result<()> {
        let Some(alone) = self.news.alone.as_ref() else {
            return Ok(());
        };
        let waits = self.stopped || self.wake_deadline.is_some();
        let start = crate::clock::now();
        if alone.left || waits || start < alone.next {
            return Ok(());
        }
        let Some(look) = self.look()? else {
            // A stop is on its way, or the process is about to end.
            return Ok(());
        };
        let end = crate::clock::now();
        #[cfg(feature = "test-park-order")]
        mark!(
            "routed: look at the threads took {} us",
            (end - start).as_micros()
        );
        let alone = self.news.alone.as_mut().unwrap();
        alone.next = end + LOOK_AGAIN.max(LOOK_SHARE * (end - start));
        match look {
            Look::On => {
                #[cfg(feature = "test-park-order")]
                waits::looked_alone(self);
                Ok(())
            }
            Look::Left => {
                alone.left = true;
                Ok(())
            }
            Look::End(why) => Err(unsupported(why)),
        }
    }
    /// Hold the program still, and decide from the registers and the stacks that it has then.
    /// While it runs, a thread can use the place of an old frame for something else. The hold
    /// ends before the result is used. `None`: the program could not be held.
    fn look(&self) -> Result<Option<Look>> {
        #[cfg(all(test, feature = "test-park-order"))]
        if let Some(shown) = SHOWN.take() {
            let held = |[id, number, pc, sp, fp, lr]: [u64; 6]| Held {
                id,
                number,
                first: 0,
                at: Place { pc, sp, fp, lr },
            };
            let look = self.judge(&shown.into_iter().map(held).collect::<Vec<_>>());
            if let Some(released) = RELEASED.take() {
                released();
            }
            return Ok(Some(look));
        }
        let Some(hold) = Hold::take(self.task.0)? else {
            return Ok(None);
        };
        let look = Ok(hold.threads().map(|t| self.judge(&t)));
        hold.release().and(look)
    }
    /// What follows from where the threads of a held program stand.
    fn judge(&self, threads: &[Held]) -> Look {
        let ends = crate::clock::now() + LOOK_LIMIT;
        self.news.look_ends.set(Some(ends));
        let look = self.judged(threads);
        self.news.look_ends.set(None);
        look
    }
    fn judged(&self, threads: &[Held]) -> Look {
        let Some(alone) = self.news.alone.as_ref() else {
            return Look::On;
        };
        let (owner, now) = (alone.owner, crate::clock::now());
        let runs = threads.iter().find(|t| t.id == owner.0.native_id);
        let state = match runs {
            // It stands at its wait again, or at a call, and its own stop is on the way.
            Some(t) if self.breaks.contains_key(&t.at.pc) => return Look::On,
            Some(t) => self.child_handler(owner, &t.at),
            None => Seen::Unknown("the thread was not found"),
        };
        let state = match state {
            Seen::Over => match runs.map_or(Seen::Over, |t| self.anywhere(owner, &t.at)) {
                Seen::Over => return Look::Left,
                // A handler is about to begin.
                Seen::Coming => return Look::On,
                Seen::Open => "was left for another handler, and none of them returned".into(),
                // The stop of an interrupt would not tell more.
                Seen::Unknown(why) => format!(
                    "was left, perhaps for another handler (its frames do not tell: {why}), and \
                     none of them returned"
                ),
            },
            Seen::Unknown(why) => format!("may not have returned (its frames do not tell: {why})"),
            Seen::Open | Seen::Coming => "did not return".to_string(),
        };
        let mut found: Vec<_> = threads
            .iter()
            .map(|t| (t, tid(t.id, owner.0.generation)))
            .filter(|&(_, thread)| {
                let since = alone.came.get(&thread).unwrap_or(&alone.since);
                thread != owner && now >= *since + STOP_BUDGET
            })
            .filter_map(|(t, thread)| {
                if self.breaks.contains_key(&t.at.pc) {
                    return Some((0, t.id, format!("at its traced call {}", t.number)));
                }
                match one(&self.seen(thread, &t.at)) {
                    Seen::Open => Some((1, t.id, "inside its own signal handler".into())),
                    Seen::Unknown(why) => {
                        let why = format!("perhaps inside its own signal handler ({why})");
                        Some((2, t.id, why))
                    }
                    Seen::Over | Seen::Coming => None,
                }
            })
            .collect();
        found.sort();
        let Some((_, thread, place)) = found.into_iter().next() else {
            return Look::On;
        };
        Look::End(format!(
            "park: the SIGCHLD handler of waiting thread {:x} {state} within the limit of {:.1} s, \
             while thread {thread:x} is held {place}; the handler may wait for that thread \
             (#242): pid={}",
            owner.0.native_id,
            STOP_BUDGET.as_secs_f64(),
            self.id.0.native_id
        ))
    }
    /// The state of the `SIGCHLD` handler that interrupted this thread's wait.
    fn child_handler(&self, thread: ThreadId, at: &Place) -> Seen {
        let sp = self.parked.get(&thread).and_then(|w| w.handler_sp);
        let handlers = self.news.handlers.get(&thread).into_iter().flatten();
        let its = handlers.zip(self.seen(thread, at));
        its.filter(|(h, _)| Some(h.at.sp) == sp)
            .last()
            .map_or(Seen::Unknown("its start was not seen"), |(_, seen)| seen)
    }
    /// Whether the thread is inside any handler.
    fn anywhere(&self, thread: ThreadId, at: &Place) -> Seen {
        if self.walk(at, &[]).inside {
            return Seen::Open;
        }
        one(&self.seen(thread, at))
    }
    /// The process is stopped after its waiting thread was seen outside its `SIGCHLD` handler.
    /// If that still holds, the wait is over and no thread stays held for the handler.
    pub(super) fn leave_wait(&mut self) -> Result<()> {
        let Some(alone) = self.news.alone.as_mut() else {
            return Ok(());
        };
        if !std::mem::take(&mut alone.left) {
            return Ok(());
        }
        let owner = alone.owner;
        let at = Place::of(&self.regs(owner)?)?;
        // At a breakpoint the thread's own stop decides.
        if !self.breaks.contains_key(&at.pc)
            && self.child_handler(owner, &at) == Seen::Over
            && self.anywhere(owner, &at) == Seen::Over
        {
            self.wait_left(owner);
        }
        Ok(())
    }

    /// The resume for every thread that can run now, with no return window open. `signal`
    /// goes to its thread with it. `None`: no thread can.
    pub(super) fn run_packet(&mut self, signal: Option<(ThreadId, i32)>) -> Result<Option<String>> {
        self.news.beside = false;
        let owner = match self.handler_thread() {
            Some(owner) if !self.others_wait(owner)? => Some(owner),
            _ => None,
        };
        // Another thread's own signal goes with this resume, so that one runs too.
        let owner = owner.filter(|&owner| signal.is_none_or(|(t, _)| t == owner));
        match owner {
            Some(owner) if self.news.alone.as_ref().is_some_and(|a| a.owner == owner) => {}
            owner => {
                let since = crate::clock::now();
                self.news.alone = owner.map(|owner| Alone {
                    owner,
                    since,
                    came: Default::default(),
                    next: since + STOP_BUDGET,
                    left: false,
                })
            }
        }
        match (owner, signal) {
            (Some(owner), None) => Ok(Some(format!("vCont;c:{:x}", owner.0.native_id))),
            (Some(owner), Some((_, number))) => {
                Ok(Some(format!("vCont;C{number:02x}:{:x}", owner.0.native_id)))
            }
            _ => self.sibling_actions(signal),
        }
    }

    /// Another program runs in this process now. Nothing of the old one is left to settle.
    pub(super) fn forget(&mut self) {
        self.news.owes_none();
        let news = &mut self.news;
        news.begun.clear();
        news.resumed.clear();
        news.interrupted = None;
        news.put_off.clear();
        news.entered.clear();
        news.handlers.clear();
        news.alone = None;
        news.apart.clear();
        news.before_call.clear();
        news.behind.clear();
        news.beside = false;
        news.held.clear();
        news.doubt.clear();
        news.shown = None;
        news.matched.clear();
        news.old.clear();
        news.own = None;
        news.clear.clear();
        news.unmatched.clear();
        news.learn = false;
        news.known = None;
        news.at_rise.clear();
        news.now = None;
        news.expect = None;
        news.stepped = None;
        news.unsure.clear();
        news.unsure_later.clear();
        news.late.clear();
        news.begins_late = None;
        news.exec_since = None;
        news.before = None;
        // The kernel keeps a blocked signal, and the details of an end, for the new program. What
        // was known about the threads is over.
        for wiped in news.replaced.iter_mut().chain(&mut news.wiped) {
            wiped.waits.clear();
            wiped.open = false;
        }
        news.replaced.retain(|w| w.before < w.known);
        if news.replaced.is_empty() {
            news.wiped = news.wiped.take().filter(|w| w.before < w.known);
        }
    }

    /// A child of this process, for a test of its own looks.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn knows_child(&mut self, pid: i32) {
        let Lookup::Found { start, .. } = lookup(pid) else {
            panic!("no child {pid}");
        };
        self.news.children.push((pid, Some(start)));
    }
    /// The next handler of `thread` is that of a lost signal.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn begins_late_on(&mut self, thread: ThreadId) {
        self.news.begins_late = Some(thread);
    }

    /// The handler as the question after a parked wait showed it, or the one about a loss.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn handler_shown(&mut self, handler: u64) {
        let installed = Installed {
            handler,
            mask: 0,
            flags: libc::SA_RESTART,
        };
        (self.news.known, self.news.now) = (Some(installed), Some(installed));
    }

    /// Whether the owed call of `thread` may begin at the handler `at`.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn late_call_at(&self, thread: ThreadId, at: u64) -> Result<()> {
        self.same_handler(&self.news.owed[&thread][0], at).map(drop)
    }

    /// The signal of `thread` was sent again, and the thread ran on.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn sent_and_ran(&mut self, thread: ThreadId) {
        self.mark_sent(thread);
        let owed = self.news.owed.get_mut(&thread).unwrap();
        owed.iter_mut().for_each(|loss| loss.ran = true);
    }

    /// A `SIGCHLD` is gone that the kernel had given to this thread.
    pub(super) fn lose(&mut self, thread: ThreadId) -> Result<()> {
        self.look_at_ends()?;
        let news = &mut self.news;
        news.notice = Notice::Lost;
        news.sent.remove(&thread);
        news.on_way.remove(&thread);
        news.lost.insert(thread);
        let (known, given) = (news.ends, news.given);
        let owed = news.owed.entry(thread).or_default();
        if let Some(last) = owed.last_mut() {
            last.loose = false;
            last.covers = known;
            // The one that was sent again, or one more before the thread ran on: natively a
            // thread that takes its signal late has one call for both.
            if last.sent.take().is_some() || !last.ran {
                if !last.ran {
                    last.ends.1 = known;
                    news.given = known;
                }
                return Ok(());
            }
        }
        news.losses += 1;
        let number = news.losses;
        // Its notice can be out already, from before a stop showed the signal.
        if let Some(told) = news.behind.remove(&(thread, Behind::Unseen)) {
            news.behind.insert((thread, Behind::Owed(number)), told);
        }
        owed.push(Loss {
            number,
            ends: (given.min(known), known),
            covers: known,
            handler: Handled::Unknown,
            others: false,
            ran: false,
            loose: false,
            sent: None,
        });
        news.given = known;
        Ok(())
    }

    /// Record every child's end that the kernel shows now, until a look shows no new one. So an
    /// end of a later look came later. Those of one look have no known order.
    pub(super) fn look_at_ends(&mut self) -> Result<()> {
        let parent = self.id.0.native_id;
        let look = self.news.ends;
        let owed = self.news.owed.values().flatten().map(|l| l.ends.0);
        let oldest = owed.fold(self.news.given, u64::min);
        self.news.ended.retain(|(order, _)| *order > oldest);
        loop {
            let before = self.news.ends;
            for child in self.news.children.clone() {
                let Lookup::Found {
                    status: SZOMB,
                    start,
                    ppid,
                } = lookup(child.0)
                else {
                    continue;
                };
                if Some(start) != child.1 || ppid as u64 != parent {
                    continue;
                }
                let Some(r) = Record::read(child.0)? else {
                    continue;
                };
                self.news.children.retain(|c| *c != child);
                self.news.ends += 1;
                self.news.ended.push((self.news.ends, child));
                self.news.seen.push(End {
                    child,
                    order: self.news.ends,
                    look,
                    status: r.status(),
                    user: r.user(),
                });
            }
            if self.news.ends == before {
                return Ok(());
            }
        }
    }

    /// The program has no `SIGCHLD` handler any more. Natively the call for a lost signal came
    /// before that, and it cannot be given now.
    pub(super) fn handler_gone(&mut self) -> Result<()> {
        self.owed_at("the program removed its handler")?;
        self.news.owes_none();
        Ok(())
    }

    /// This resume runs these threads. Whoever has lost a signal that was not sent again yet runs
    /// on without its call.
    fn run_on(&mut self, packet: &str) -> Result<()> {
        let runs = |thread: &ThreadId| {
            let id = format!("{:x}", thread.0.native_id);
            !packet.starts_with("vCont")
                || packet
                    .split(';')
                    .skip(1)
                    .any(|a| a.split_once(':').is_none_or(|(_, n)| n == id))
        };
        // In a window the thread makes this platform's call or its own, and then stops.
        let window = |thread: &ThreadId| {
            self.loan == Some(*thread)
                || self.pending.get(thread).is_some_and(|p| {
                    p.forwarded.is_none() && !matches!(p.kind, ReturnKind::WaitAfterSignal { .. })
                })
        };
        // One step of a delivery ends at the start of the handler.
        let code = |action: &str| match action.split_once(':') {
            None => true,
            Some((kind, id)) => {
                let is = |t: &ThreadId| format!("{:x}", t.0.native_id) == id;
                let held = self.pending.keys().chain(&self.loan).find(|t| is(t));
                !kind.starts_with('S') && !held.is_some_and(window)
            }
        };
        let own = !packet.starts_with("vCont") || packet.split(';').skip(1).any(code);
        let mut on: Vec<_> = self.news.lost.iter().copied().collect();
        on.retain(|t| runs(t) && !window(t));
        if own {
            for loss in self.news.owed.values_mut().flatten() {
                loss.others |= loss.sent.is_none();
            }
            self.news.now = None;
            if self.news.expect.take().is_some() {
                return Err(handler_unknown(self.id.0.native_id));
            }
        }
        for thread in on {
            for loss in self.news.owed.get_mut(&thread).into_iter().flatten() {
                loss.ran = true;
                loss.loose = true;
            }
        }
        Ok(())
    }

    /// A late call has begun, and this is what was installed when its signal was lost.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn begins_late_with(&mut self, handler: u64, mask: u32, flags: i32) {
        self.news.expect = Some(Installed {
            handler,
            mask,
            flags,
        });
    }

    /// Right before the program's code runs again, while a call is owed. Natively that call began
    /// at the loss. First the stopped thread asks which handler is installed: that also answers
    /// the lost signal, so it can be sent again at the end of this window. Then its thread runs
    /// alone until it takes the signal. So the call comes before any code of the program, and it
    /// goes to the handler of that moment.
    ///
    /// Returns the resume to send in place of `then`.
    pub(super) fn before_own_code(&mut self, then: &str) -> Result<Option<String>> {
        let first = |l: &Loss| !l.others;
        let mut owed = self.news.owed.values().flatten();
        let unknown = |l: &Loss| matches!(l.handler, Handled::Unknown);
        let learn =
            self.news.expect.is_some() || owed.any(|l| first(l) && l.sent.is_none() && unknown(l));
        let alone = self.news.owed.iter().find_map(|(&t, l)| {
            let sent = l.first().is_some_and(|l| first(l) && l.sent.is_some());
            (sent && !self.held_at_wait(t)).then_some(t)
        });
        // The late call began beside another thread's call, or inside this thread's own.
        let inside = self.pending.values().any(|p| p.forwarded.is_some());
        let beside = inside || !self.news.apart.is_empty();
        if self.news.expect.is_some() && beside && self.news.aside.is_none() {
            // The question needs a window, and one is open at a time.
            if let Some((_, open)) = self.pending.pop_first() {
                self.news.aside = Some(Box::new(open));
                let packet = self.before_own_code(then);
                if !matches!(packet, Ok(Some(_))) {
                    self.back_from_aside();
                }
                return packet;
            }
        }
        if !learn && alone.is_none()
            || !self.can_ask()
            || self.frame.is_some()
            || self.torn_down
            || self.signals.closed()
            || then.contains(";C")
            || then.contains(";S")
            || !child_caught(self.id.0.native_id as i32)?
        {
            return Ok(None);
        }
        #[cfg(feature = "test-park-order")]
        if waits::unknown() {
            return Ok(None);
        }
        if learn {
            // The caller may have marked the program as running. It is still stopped.
            let marked = std::mem::replace(&mut self.stopped, true);
            let asked = self.ask_handler(Some(then));
            self.stopped = marked;
            return asked;
        }
        self.news.runs_alone = alone;
        Ok(alone.map(|t| format!("vCont;c:{:x}", t.0.native_id)))
    }

    /// The question is answered: the open call has its window again before anything runs with it.
    pub(super) fn back_from_aside(&mut self) {
        if self.pending.is_empty() {
            if let Some(open) = self.news.aside.take() {
                self.pending.insert(open.thread, *open);
            }
        }
    }

    /// Open a window in which the stopped thread asks for the handler of `SIGCHLD`. `None`: there
    /// is no armed call to do it at.
    fn ask_handler(&mut self, then: Option<&str>) -> Result<Option<String>> {
        const CALL: [u8; 4] = 0xd400_1001u32.to_le_bytes(); // svc 0x80
        let thread = self.thread;
        let original = self.regs(thread)?;
        let here = get(&original, PC)?;
        let call = |b: &Breakpoint| b.original == CALL && !b.interposer;
        // Not at the entry of a call that is open: its return gate is there already.
        let free = |at: u64| !self.breaks.contains_key(&(at + 4));
        let entry = match self.breaks.get(&here).is_some_and(call) {
            true => Some(here),
            false => self
                .breaks
                .iter()
                .find(|(&at, b)| call(b) && free(at))
                .map(|(&at, _)| at),
        };
        let Some(entry) = entry else {
            return Ok(None);
        };
        let address = self.allocate(&[0; std::mem::size_of::<libc::sigaction>()])?;
        let mut query = original.clone();
        for (register, value) in [
            (PC, entry),
            (16, 46),
            (0, libc::SIGCHLD as u64),
            (1, 0),
            (2, address),
        ] {
            set(&mut query, register, value)?;
        }
        self.set_regs(thread, &query)?;
        let then = then.map(str::to_owned);
        self.open_window(
            thread,
            ReturnKind::LostHandler {
                original,
                address,
                then,
            },
        )?;
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: handler asked tid={}", thread.0.native_id);
        Ok(Some(format!("vCont;c:{:x}", thread.0.native_id)))
    }

    /// A wait was parked since the last question, and a handler is installed: ask for it before
    /// the process runs. Returns whether the question goes out now.
    pub(super) fn ask_at_park(&mut self) -> Result<bool> {
        if !self.news.learn
            || !self.news.routed
            || !self.can_ask()
            || self.frame.is_some()
            || self.torn_down
            || self.signals.closed()
            || !child_caught(self.id.0.native_id as i32)?
        {
            return Ok(false);
        }
        let Some(packet) = self.ask_handler(None)? else {
            return Ok(false);
        };
        self.returned_syscall = None;
        self.stopped = false;
        self.go(&packet)?;
        Ok(true)
    }

    fn installed(&self, address: u64) -> Result<Installed> {
        let mut raw = [0; std::mem::size_of::<libc::sigaction>()];
        self.task.read(address, &mut raw)?;
        let word = |at: usize| raw[at..at + 4].try_into().unwrap();
        Ok(Installed {
            handler: u64::from_ne_bytes(raw[..8].try_into().unwrap()) & CODE,
            mask: u32::from_ne_bytes(word(std::mem::offset_of!(libc::sigaction, sa_mask))),
            flags: i32::from_ne_bytes(word(std::mem::offset_of!(libc::sigaction, sa_flags))),
        })
    }

    /// The answer. Then the resume that waited for it goes on.
    pub(super) fn finish_lost_handler(
        &mut self,
        thread: ThreadId,
        original: &RegisterSet,
        address: u64,
        then: Option<&str>,
        regs: &RegisterSet,
    ) -> Result<()> {
        if !answered(regs)? {
            return Err(unsupported("park: SIGCHLD action unavailable"));
        }
        let installed = self.installed(address)?;
        self.set_regs(thread, original)?;
        for loss in self.news.owed.values_mut().flatten() {
            if !loss.others && loss.sent.is_none() {
                loss.handler = Handled::Is(installed);
            }
        }
        self.news.learn = false;
        self.news.known = Some(installed);
        self.news.now = Some(installed);
        if self.news.expect.take().is_some_and(|e| e != installed) {
            return Err(handler_changed(self.id.0.native_id));
        }
        let Some(then) = then else {
            return self.continue_run();
        };
        self.returned_syscall = None;
        self.stopped = false;
        self.go(then)
    }

    /// This resume gives `thread` its ordinary signal while a call is owed. Return the resume for
    /// one step alone, up to the start of its handler. The call that is owed comes then, before
    /// the program's code runs.
    pub(super) fn steps_first(&mut self, thread: ThreadId, signal: i32) -> Option<String> {
        let owed = self.news.owed.values().flatten().any(|l| !l.others);
        let first = owed || !self.news.unsure.is_empty();
        if !first || signal == libc::SIGCHLD || !self.can_ask() || self.frame.is_some() {
            return None;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!(
            "routed: signal {signal} steps first tid={}",
            thread.0.native_id
        );
        self.news.stepped = Some(thread);
        Some(format!("vCont;S{signal:02x}:{:x}", thread.0.native_id))
    }

    /// The call for a lost signal begins at the handler `at`, and the program has run since the
    /// loss. Natively the call went to the handler of that moment.
    /// Returns what has to be installed at the start of the handler, if that is still to be asked.
    fn same_handler(&self, loss: &Loss, at: u64) -> Result<Option<Installed>> {
        let pid = self.id.0.native_id;
        match loss.handler {
            Handled::Is(before) if before.handler == at => {
                // Its flags and mask are compared at the start of the handler. With
                // SA_RESETHAND the kernel has just removed it.
                let known = self.news.now == Some(before);
                let ask = !known && before.flags & libc::SA_RESETHAND == 0;
                Ok(ask.then_some(before))
            }
            Handled::Is(_) | Handled::Changed => Err(handler_changed(pid)),
            Handled::Unknown => Err(handler_unknown(pid)),
        }
    }

    /// Whether the `exec` that this thread is about to make waits. Natively the call for a lost
    /// signal came before it, so that call begins first and its handler ends. The thread stays
    /// at the armed entry and stops there again.
    pub(super) fn exec_waits(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<bool> {
        let number = get(regs, 16)?;
        if !matches!(number, 59 | 380) || !self.can_ask() || self.torn_down {
            return Ok(false);
        }
        let hidden = self.late_handlers(thread)?;
        let owed = !self.news.owed.is_empty();
        if !owed && self.news.late.is_empty() {
            self.news.exec_since = None;
            return Ok(false);
        }
        let now = crate::clock::now();
        let since = *self.news.exec_since.get_or_insert(now);
        if now < since + STOP_BUDGET {
            return Ok(true);
        }
        self.news.exec_since = None;
        self.owed_at("an exec came")?;
        // A handler that is seen to be open is cut off by the `exec`, as natively.
        if let Some((thread, why)) = hidden {
            return Err(unsupported(format!(
                "park: an exec waited {:.1} s, and thread {:x} may still run its handler for a \
                 lost SIGCHLD, which began late. Umbra cannot tell whether the exec would cut it \
                 off ({why}): pid={}",
                STOP_BUDGET.as_secs_f64(),
                thread.0.native_id,
                self.id.0.native_id
            )));
        }
        Ok(false)
    }

    /// Keep in `late` the other threads' handlers of lost signals that are not known to be over.
    /// Returns one whose frames do not tell, and why.
    fn late_handlers(&mut self, caller: ThreadId) -> Result<Option<(ThreadId, &'static str)>> {
        if self.news.late.is_empty() {
            return Ok(None);
        }
        let mut hidden = None;
        let ids = self.park_threads(false)?;
        let mut open = Vec::new();
        for (thread, handler) in std::mem::take(&mut self.news.late) {
            if !ids.contains(&thread) || thread == caller {
                continue;
            }
            let at = Place::of(&self.regs(thread)?)?;
            let known = self.news.handlers.get(&thread);
            let place = known.and_then(|all| all.iter().position(|h| *h == handler));
            let seen = place.and_then(|i| self.seen(thread, &at).into_iter().nth(i));
            match seen {
                None | Some(Seen::Over) => continue,
                Some(Seen::Unknown(why)) => hidden = Some((thread, why)),
                Some(Seen::Open | Seen::Coming) => {}
            }
            open.push((thread, handler));
        }
        self.news.late = open;
        Ok(hidden)
    }

    /// A thread took a `SIGCHLD` just before the resume that runs an `exec`. Put the call back to
    /// its entry, so that the handler comes first. The thread stops there again.
    fn take_back_exec(&mut self) -> Result<()> {
        let exec = |p: &&Pending| matches!(p.kind, ReturnKind::Exec { .. });
        let Some(thread) = self.pending.values().find(exec).map(|p| p.thread) else {
            return Ok(());
        };
        let window = self.pending.remove(&thread).unwrap();
        let ReturnKind::Exec {
            scratch, original, ..
        } = window.kind
        else {
            unreachable!("found by its kind");
        };
        if window.hardware {
            self.rsp.ok(&format!("z1,{:x},4", window.gate))?;
        } else {
            self.remove_breakpoint(window.gate)?;
        }
        self.install_breakpoint(window.entry, window.entry_breakpoint)?;
        self.set_regs(thread, &original)?;
        for address in scratch {
            self.rsp.ok(&format!("_m{address:x}"))?;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: exec taken back tid={}", thread.0.native_id);
        Ok(())
    }

    /// Whether calls are owed for a lost `SIGCHLD`, and none of them is for this thread.
    fn lost_elsewhere(&self, thread: ThreadId) -> bool {
        let lost = &self.news.lost;
        self.news.notice == Notice::Lost && !lost.is_empty() && !lost.contains(&thread)
    }

    /// A `SIGCHLD` stop of `thread` was answered with no signal. `sigwait` returns all the
    /// same, and a program without a handler gets no call.
    pub(super) fn owe(&mut self, thread: ThreadId) -> Result<()> {
        self.news.interrupted = None;
        if !self.news.taken && child_caught(self.id.0.native_id as i32)? {
            #[cfg(feature = "test-park-order")]
            waits::lost();
            self.lose(thread)?;
        }
        Ok(())
    }

    /// A stop of the program. If no `SIGCHLD` has been taken yet, a later one is for
    /// the handler that is installed now.
    ///
    /// `thread` took `signal`, which this stop shows: that explains its rise. Returns whether
    /// this is the stop for this platform's own interrupt.
    pub(super) fn stopped_by(&mut self, thread: ThreadId, signal: i32) -> Result<bool> {
        self.news.routed = true;
        self.news.signal = signal;
        self.news.runs_alone = None;
        self.news.runs_since = None;
        for loss in self.news.owed.values_mut().flatten() {
            if let Some((_, stop)) = &mut loss.sent {
                *stop = true;
            }
        }
        let own = signal == libc::SIGSTOP && self.news.own.is_some_and(|(t, _)| t == thread);
        if signal != libc::SIGTRAP {
            self.news.held.remove(&thread);
            // It explains an earlier rise only if it can have waited for its turn since.
            if !own && self.news.doubt.get(&thread) == Some(&true) {
                self.news.doubt.remove(&thread);
            }
        }
        // A thread takes this platform's interrupt before it runs any of its own code.
        let ran = self.news.own.is_some_and(|(t, after)| t == thread && after);
        if signal == libc::SIGSTOP || ran {
            self.news.own = None;
        }
        self.news.taken = false;
        self.news.woken &= signal != libc::SIGSTOP;
        if let Some(r) = Record::read(self.id.0.native_id as i32)? {
            if r.taken() != Some(libc::SIGCHLD) {
                self.news.caught = r.caught();
            }
        }
        Ok(own)
    }

    /// The limit of a search or a look at a stop: the stop budget, the run's own limit, or an
    /// interrupt that another process has to answer earlier.
    fn limit(&self, start: Instant) -> Instant {
        let limit = (start + STOP_BUDGET).min(self.rsp.deadline());
        self.news.due.map_or(limit, |due| limit.min(due))
    }

    /// The CPU time of a held thread that is at rest. One that is not acts on its last answer
    /// or on a signal, and its time says nothing yet. The kernel has no event for that moment,
    /// so look again until the limit, which is one for all threads of a look. A reading that
    /// ends after it does not count. `None`: the thread has ended.
    fn time(&self, thread: ThreadId, start: Instant, limit: Instant) -> Result<Option<u64>> {
        let pid = self.id.0.native_id as i32;
        let mut why = "was not read";
        loop {
            let found = match used(pid, thread) {
                Some((time, true)) => Some(Some(time)),
                None if gone(pid, thread)? => Some(None),
                Some(_) => {
                    why = "does not rest";
                    None
                }
                None => {
                    why = "has a CPU time that cannot be read";
                    None
                }
            };
            if crate::clock::now() >= limit {
                return Err(unsupported(format!(
                    "park: parked thread {:x} {why} within the limit of {:.1} s: pid={pid}",
                    thread.0.native_id,
                    (limit - start).as_secs_f64()
                )));
            }
            if let Some(time) = found {
                return Ok(time);
            }
            std::thread::yield_now();
        }
    }

    /// This platform interrupts the running process.
    pub(super) fn interrupts(&mut self) {
        let first = first_of(self.id.0.native_id as i32);
        self.news.own = first.map(|t| (tid(t, self.id.0.generation), false));
    }

    /// Right before a resume. A thread that waits in the kernel can take a signal
    /// while another thread's stop is handled. The helper does not report it; the
    /// resume answers it with no signal. Until then the kernel shows it, and one such
    /// signal at a time: another thread waits for its turn.
    ///
    /// Returns the resume to send in place of `then`, when a parked thread took an ordinary
    /// signal: that thread goes first, up to its handler.
    pub(super) fn before_resume(&mut self, then: &str) -> Result<Option<String>> {
        if !self.news.routed {
            return Ok(None);
        }
        let pid = self.id.0.native_id as i32;
        if let Some((_, after)) = &mut self.news.own {
            *after = true;
        }
        // One limit for all that follows.
        let start = crate::clock::now();
        let limit = self.limit(start);
        // A signal that was sent again and is still pending: its thread can be about to take it. A
        // take after the record would be answered with nothing, and lost a second time.
        for thread in self.news.sent.clone() {
            self.time(thread, start, limit)?;
        }
        self.send_once_more(start, limit)?;
        // Before the record, so a take after the record shows in the time.
        let (fresh, rose) = self.rest(then, start, limit)?;
        self.times_before_call(then);
        let matched = std::mem::take(&mut self.news.matched);
        let Some(r) = Record::read(pid)? else {
            return Ok(None);
        };
        let before = std::mem::replace(&mut self.news.caught, r.caught());
        if !r.caught() && !self.news.owed.is_empty() {
            self.handler_gone()?;
        }
        // The last stop's own signal is that thread's, which this resume answers.
        let own = [self.news.signal, libc::SIGTRAP, 0];
        let taken = r.taken().filter(|n| !own.contains(n));
        #[cfg(feature = "test-park-order")]
        let taken = taken.filter(|&n| {
            n != libc::SIGCHLD || !waits::unseen() && !waits::again(!self.news.sent.is_empty())
        });
        let mut first = None;
        let interrupt = self.news.own.filter(|_| taken == Some(libc::SIGSTOP));
        if let Some((thread, _)) = interrupt {
            // This platform's own. The helper answers it.
            self.news.held.remove(&thread);
            self.news.own = None;
        } else if let Some(signal) = taken {
            let may: Vec<_> = rose.iter().chain(matched.keys()).copied().collect();
            let owner = self.taker(signal, &fresh, &may, start, limit)?;
            self.settle_matches(&matched, owner, signal);
            if signal == libc::SIGCHLD {
                // Otherwise the handler may be later than the signal.
                if before && r.caught() {
                    first = self.unseen(owner, limit, then)?;
                }
            } else if let Some(thread) = owner {
                first = self.signal_held(thread, signal, then)?;
            }
        }
        if r.taken().is_some_and(|n| n != 0) {
            for thread in &rose {
                if let Some(rest) = self.news.held.get_mut(thread) {
                    rest.behind = true;
                }
            }
        }
        #[cfg(feature = "test-park-order")]
        waits::gap(self)?;
        Ok(first)
    }

    /// This resume answers a `SIGCHLD` that no stop reported. Return the resume that gives it to
    /// the thread that took it, up to its handler, as for a stop of its own. Beside an open
    /// window, another delivery or an interrupt that is not possible, and a waiting thread is
    /// asked first: then the call stays owed. A thread in `sigwait` returns with the signal all
    /// the same.
    pub(super) fn unseen(
        &mut self,
        owner: Option<ThreadId>,
        limit: Instant,
        then: &str,
    ) -> Result<Option<String>> {
        // The caller may have marked the program as running. It is still stopped.
        let marked = std::mem::replace(&mut self.stopped, true);
        let found = self.lost_by(owner, limit);
        let exec = matches!(found, Ok(Some(_)))
            && self
                .pending
                .values()
                .any(|p| matches!(p.kind, ReturnKind::Exec { .. }));
        let back = if exec { self.take_back_exec() } else { Ok(()) };
        self.stopped = marked;
        let Some(thread) = found? else {
            return Ok(None);
        };
        back?;
        let now = self.pending.is_empty()
            && self.loan.is_none()
            && self.frame.is_none()
            && self.handler_call.is_none()
            && self.spawn.is_none()
            && !self.news.woken
            && !self.held_at_wait(thread)
            && !then.contains(";C")
            && !then.contains(";S");
        #[cfg(feature = "test-park-order")]
        let now = now && !waits::loses(self.news.sent.contains(&thread));
        if now {
            #[cfg(feature = "test-park-order")]
            eprintln!("routed: unseen SIGCHLD given tid={}", thread.0.native_id);
            return self.child_packet(thread).map(Some);
        }
        #[cfg(feature = "test-park-order")]
        {
            waits::lost();
            eprintln!("routed: notice lost");
        }
        self.lose(thread)?;
        if exec {
            // The resume was for the call that is taken back.
            let packet = match self.parked.is_empty() {
                true => Some("c".into()),
                false => self.run_packet(None)?,
            };
            return packet
                .map(Some)
                .ok_or_else(|| unsupported("park: no thread to run before an exec"));
        }
        Ok(None)
    }
    fn lost_by(&mut self, owner: Option<ThreadId>, limit: Instant) -> Result<Option<ThreadId>> {
        let owner = match owner {
            Some(thread) => Some(thread),
            None => {
                // The same limit as for the search before this one, with every request in it. An
                // answer after it does not count.
                self.rsp.cutoff = Some(limit);
                let found = self.shown_later(libc::SIGCHLD, limit);
                self.rsp.cutoff = None;
                match crate::clock::now() < limit {
                    true => found?,
                    false => None,
                }
            }
        };
        let Some(thread) = owner else {
            let pid = self.id.0.native_id as i32;
            if Record::read(pid)?.is_none() {
                return Ok(None);
            }
            return Err(unsupported(format!(
                "park: the helper named no thread for a SIGCHLD that a resume answers, so its \
                 handler call cannot be given to the right thread: pid={pid}"
            )));
        };
        let regs = self.regs(thread)?;
        Ok((!self.in_sigwait(&regs)?).then_some(thread))
    }

    /// `owner` took `signal`, which this resume answers. If that is not what explained the
    /// thread's rise, then what did is still to come. Every other explanation holds.
    fn settle_matches(
        &mut self,
        matched: &std::collections::BTreeMap<ThreadId, Match>,
        owner: Option<ThreadId>,
        signal: i32,
    ) {
        for (&thread, &why) in matched {
            match why {
                Match::Own if owner != Some(thread) => self.news.own = None,
                Match::End(child) if owner == Some(thread) && signal != libc::SIGCHLD => {
                    self.news.unmatched.push(child);
                }
                _ => {}
            }
        }
    }

    /// This resume is about to give the program these signals.
    pub(super) fn gives(&mut self, packet: &str) -> Result<()> {
        self.run_on(packet)?;
        let before = self.news.before.take();
        for action in packet.split(';').skip(1) {
            let number = action.strip_prefix(['S', 'C']).and_then(|a| a.get(..2));
            let Some(number) = number else { continue };
            let signal = rsp::number(number)? as i32;
            if self.news.routed
                && parked_signal(signal)
                && self::action(self.id.0.native_id as i32, signal)? == Action::Caught
            {
                // No stop reported this signal, so nothing has looked at the ends for it yet. One
                // that is there now came before the handler call.
                if before.is_none() {
                    self.look_at_ends()?;
                }
                let before = before.unwrap_or(self.news.ends);
                let open = |t: &&ThreadId| {
                    let wait = self.parked.get(t);
                    wait.is_none_or(|w| w.handler_sp.is_none())
                };
                let waits = self.news.begun.union(&self.news.resumed);
                let waits = waits.filter(open).copied().collect();
                if let Some(mut last) = self.news.wiped.take() {
                    last.waits.clear();
                    let held = last.open || last.before < last.known;
                    let new = self.news.replaced.last() != Some(&last);
                    if last.known > self.news.heard && held && new {
                        self.news.replaced.push(last);
                    }
                }
                self.news.given = self.news.given.max(before);
                self.news.kept = self.news.kept.filter(|&end| end > before);
                self.news.wiped = Some(Wiped {
                    known: self.news.ends,
                    before,
                    waits,
                    open: false,
                });
            }
        }
        Ok(())
    }

    /// The handler call of an ordinary signal begins on a thread that was held in a wait. The
    /// kernel saved the thread's mask for it.
    pub(super) fn wipes(&mut self, regs: &RegisterSet) -> Result<()> {
        const MASK: u64 = 4; // ucontext_t, uc_sigmask
        let mut mask = [0; 4];
        self.task.read(get(regs, 4)? + MASK, &mut mask)?;
        if let Some(wiped) = &mut self.news.wiped {
            wiped.open = u32::from_ne_bytes(mask) & (1 << (libc::SIGCHLD - 1)) == 0;
        }
        Ok(())
    }

    /// Whether the thread's `SIGCHLD` call comes after an ordinary signal's call only because
    /// this platform held a thread. Then the details that are missing are this platform's
    /// doing. When every thread blocked `SIGCHLD`, the program itself chose this order, and
    /// natively its call has no details either. But a child that ended during the ordinary
    /// signal's own stop ends natively after that signal's call, whatever the masks are.
    ///
    /// A later ordinary signal's call can have taken the details natively, before or after the
    /// end. If only the earlier one shows this platform's hold, nothing tells the two apart.
    fn missing(&self, thread: ThreadId, regs: &RegisterSet, last: u64) -> Missing {
        let Some(wiped) = &self.news.wiped else {
            return Missing::Program;
        };
        let news = &self.news;
        let waits = news.begun.contains(&thread) || news.resumed.contains(&thread);
        let at = self.interrupted_at(regs).map(|(pc, _)| pc);
        let during = |w: &Wiped| w.before < last && last <= w.known;
        if during(wiped)
            || wiped.open
            || wiped.waits.contains(&thread) && waits
            || at.is_some_and(in_signal_trampoline)
        {
            return Missing::Hold(wiped.known);
        }
        let earlier = |w: &Wiped| during(w) || w.open && last <= w.known;
        if news.replaced.iter().any(earlier) {
            return Missing::Unknown;
        }
        Missing::Program
    }

    /// Whether this resume runs the thread itself: it names it, or answers its stop.
    fn runs(&self, thread: ThreadId, then: &str) -> bool {
        let id = format!("{:x}", thread.0.native_id);
        thread == self.thread
            || self
                .parked
                .get(&thread)
                .is_none_or(|w| w.handler_sp.is_some())
            || then
                .split(';')
                .any(|a| a.split_once(':').is_some_and(|(_, n)| n == id))
    }

    /// A unit test's thread took a `SIGCHLD` that a resume answered with nothing.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn lost_before(&mut self, thread: ThreadId) {
        self.news.notice = Notice::Lost;
        self.news.lost.insert(thread);
    }

    /// A unit test's parked thread was held before, so its time is known.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn time_known(&mut self, thread: ThreadId) {
        let at = crate::clock::now();
        let (time, behind) = (0, false);
        self.news.held.insert(thread, Rest { time, at, behind });
    }

    /// Take the time of each parked thread that stays held. A time that rose stays as it was,
    /// for the look at the next stop. Returns the threads with no earlier time, of which a
    /// signal shows no rise, and those with a rise.
    ///
    /// A rise of a thread that is about to run came while the process was stopped: the look at
    /// that stop found every earlier one. No resume has answered its signal yet. So the kernel
    /// shows it now, or the thread's own stop follows.
    fn rest(
        &mut self,
        then: &str,
        start: Instant,
        limit: Instant,
    ) -> Result<(Vec<ThreadId>, Vec<ThreadId>)> {
        let (mut fresh, mut rose) = (Vec::new(), Vec::new());
        let known: Vec<_> = self.news.held.keys().copied().collect();
        let run: Vec<_> = known.into_iter().filter(|&t| self.runs(t, then)).collect();
        for thread in run {
            let time = self.time(thread, start, limit)?;
            let rest = self.news.held.remove(&thread);
            if time > rest.map(|r| r.time) {
                rose.push(thread);
            }
        }
        let parked = self.parked.keys().copied();
        let stay: Vec<_> = parked.filter(|&t| !self.runs(t, then)).collect();
        for thread in stay {
            let Some(time) = self.time(thread, start, limit)? else {
                self.news.held.remove(&thread);
                continue;
            };
            let at = crate::clock::now();
            match self.news.held.get_mut(&thread) {
                Some(rest) if rest.time == time => rest.at = at,
                Some(_) => rose.push(thread),
                None => {
                    fresh.push(thread);
                    let behind = false;
                    self.news.held.insert(thread, Rest { time, at, behind });
                }
            }
        }
        Ok((fresh, rose))
    }

    /// The held threads whose time rose since the last resume, and when each was last seen
    /// before that. Their times are taken as known from here on. `None`: the process is gone,
    /// or it runs and shows a signal, whose own stop comes next.
    fn risen(&mut self) -> Result<Option<Vec<(ThreadId, Instant, bool)>>> {
        let start = crate::clock::now();
        let limit = self.limit(start);
        let held: Vec<_> = self.news.held.keys().copied().collect();
        let mut times = Vec::new();
        for thread in held {
            match self.time(thread, start, limit)? {
                Some(time) => times.push((thread, time)),
                None => drop(self.news.held.remove(&thread)),
            }
        }
        // Read after the times: a take that still waits for its answer shows here.
        let Some(record) = Record::read(self.id.0.native_id as i32)? else {
            return Ok(None);
        };
        #[cfg(feature = "test-park-order")]
        if record.taken() == Some(libc::SIGCHLD) && self.stopped && waits::unseen() {
            return Ok(None);
        }
        let shown = record.taken().is_some_and(|n| n != 0);
        if shown && !self.stopped {
            return Ok(None);
        }
        let own = [self.news.signal, libc::SIGTRAP, 0];
        self.news.shown = record.taken().filter(|n| !own.contains(n));
        let at = crate::clock::now();
        let mut risen = Vec::new();
        for (thread, time) in times {
            let rest = self.news.held.get_mut(&thread).unwrap();
            // It is asked anyway before it leaves its wait. The signal that the kernel still
            // shows can be this rise, so the time stays: the next resume looks for its thread.
            if rest.time != time && shown && self.news.doubt.contains_key(&thread) {
                continue;
            }
            if rest.time != time {
                risen.push((thread, rest.at, rest.behind || shown));
                (rest.time, rest.behind) = (time, false);
            }
            rest.at = at;
        }
        Ok(Some(risen))
    }

    /// Whether these are the registers of a thread inside a `sigwait` call. Darwin
    /// SYS___sigwait is 330 and SYS___sigwait_nocancel 422.
    ///
    /// The kernel copied the set when the call began and shows it nowhere. The program's
    /// memory can have changed since, so it is not read: a thread inside the call may
    /// wait for `SIGCHLD`. If that thread itself stops with `SIGCHLD`, then the set names
    /// it: during the call the kernel blocks every signal that the set does not name
    /// (xnu kern_sig.c, __sigwait_nocancel).
    pub(super) fn in_sigwait(&self, regs: &RegisterSet) -> Result<bool> {
        Ok(self.sigwait_call(get(regs, 16)?, get(regs, PC)?, get(regs, 0)?))
    }
    fn sigwait_call(&self, number: u64, pc: u64, first: u64) -> bool {
        const SVC: u32 = 0xd400_1001;
        // The first argument stays in its register until the call returns. The answer that
        // replaces it is zero or an error number, which is no address.
        const LAST_ERROR: u64 = 4095;
        if !matches!(number, 330 | 422) || first <= LAST_ERROR {
            return false;
        }
        // The register keeps the number after the call; the PC does not. An armed check point
        // hides its `svc`.
        if self.at_sigwait(pc.wrapping_sub(4)) {
            return true;
        }
        let mut word = [0; 4];
        self.task.read(pc.wrapping_sub(4), &mut word).is_err() || u32::from_ne_bytes(word) == SVC
    }

    /// Send a running process its replacement. The process is held for the look and the send,
    /// so the thread cannot change in between.
    fn send_running(&mut self) -> Result<()> {
        let Some(hold) = Hold::take(self.task.0)? else {
            return Ok(());
        };
        let sent = self.send_held();
        hold.release().and(sent)
    }
    fn send_held(&mut self) -> Result<()> {
        // A thread that took a signal meanwhile has its own stop on the way.
        let record = Record::read(self.id.0.native_id as i32)?;
        if !record.is_some_and(|r| r.taken().is_none()) {
            return Ok(());
        }
        self.send_notice()
    }

    /// Right before a stopped process goes on: send the call that is owed for a lost
    /// `SIGCHLD`, so that its thread runs none of its own code before it. If this stop is that
    /// thread's own `SIGCHLD`, then the resume clears the signal's number there, also a new
    /// one: the look at the running process sends it.
    pub(super) fn send_stopped(&mut self) -> Result<()> {
        let own = self.news.signal == libc::SIGCHLD && self.news.lost.contains(&self.thread);
        if self.news.notice != Notice::Lost
            || self.news.lost.is_empty()
            || own
            || self.frame.is_some()
            || !self.pending.is_empty()
            || self.loan.is_some()
            || !self.news.put_off.is_empty()
            || self.handler_call.is_some()
            || self.torn_down
        {
            return Ok(());
        }
        #[cfg(feature = "test-park-order")]
        if waits::late(self)? {
            return Ok(());
        }
        self.send_notice()
    }

    /// The resume that delivers `SIGCHLD` to `thread`. With a handler it runs one step alone,
    /// up to the start of the handler. Who runs after that is decided then.
    pub(super) fn child_packet(&mut self, thread: ThreadId) -> Result<String> {
        #[cfg(feature = "test-park-order")]
        waits::held_child(self);
        let id = thread.0.native_id;
        let ends = self
            .news
            .interrupted
            .take()
            .filter(|at| at.thread == thread);
        if !self.news.taken && child_caught(self.id.0.native_id as i32)? {
            self.frame = Some(Frame { thread, ends });
            return Ok(format!("vCont;S14:{id:x}"));
        }
        // Without a handler the kernel drops the signal, so no handler call can begin.
        let window = self.pending.values().next().map(|p| p.thread);
        Ok(match window {
            Some(owner) if owner == thread => format!("vCont;C14:{id:x}"),
            Some(owner) => format!("vCont;c:{:x}", owner.0.native_id),
            None if self.parked.is_empty() => format!("vCont;C14:{id:x};c"),
            None => self
                .run_packet(Some((thread, libc::SIGCHLD)))?
                .ok_or_else(|| unsupported("park: no signal action"))?,
        })
    }

    /// The resume that gives a parked wait's thread its ordinary signal. With a handler it
    /// runs one step alone, up to the start of the handler. `None`: the program ignores it,
    /// so the signal ends no wait.
    pub(super) fn interrupt_packet(&mut self, at: Interrupted) -> Result<Option<String>> {
        match action(self.id.0.native_id as i32, at.signal)? {
            Action::Ignored => return Ok(None),
            Action::Ends => {}
            Action::Stops => {
                return Err(unsupported(format!(
                    "park: signal {} would stop a program with a parked wait",
                    at.signal
                )))
            }
            Action::Caught => {
                self.frame = Some(Frame {
                    thread: at.thread,
                    ends: Some(at),
                })
            }
        }
        let step = format!("vCont;S{:02x}:{:x}", at.signal, at.thread.0.native_id);
        self.prepared = Some(step.clone());
        Ok(Some(step))
    }

    /// A kept signal was sent again, and its handler has not begun yet. Until then a signal of
    /// any thread is put off as during the loan: the next resume must run that thread alone.
    pub(super) fn gives_kept(&self) -> bool {
        self.news.put_off.first().is_some_and(|k| k.sent.is_some())
    }

    /// A thread took an ordinary signal that its stop cannot be answered with now. It is sent
    /// to the same thread again after the last report. One that is kept already stays one, as
    /// a pending signal does. A thread in `sigwait` returns with the signal all the same.
    pub(super) fn keep_signal(
        &mut self,
        thread: ThreadId,
        signal: i32,
        regs: &RegisterSet,
    ) -> Result<()> {
        let known = |k: &Kept| (k.thread, k.signal) == (thread, signal);
        if !self.news.put_off.iter().any(known)
            && !self.in_sigwait(regs)?
            && action(self.id.0.native_id as i32, signal)? != Action::Ignored
        {
            #[cfg(feature = "test-park-order")]
            eprintln!("routed: kept signal={signal}");
            self.news.put_off.push(Kept {
                thread,
                signal,
                sent: None,
            });
        }
        self.continue_absorbed()
    }

    /// The resume that gives the first kept signal: its thread runs alone for one step, to the
    /// start of its handler, or the process ends. It is right also if the helper does not have
    /// the signal yet: then the thread's own stop follows, and the same step again.
    pub(super) fn give_kept(&mut self) -> Result<Option<String>> {
        if !self.can_ask() || self.frame.is_some() || self.torn_down || self.signals.closed() {
            return Ok(None);
        }
        while let Some(&Kept {
            thread,
            signal,
            sent,
        }) = self.news.put_off.first()
        {
            if sent.is_none() {
                if matches!(self.send_now(thread, signal)?, Sent::Gone) {
                    // Also so if the thread is there and could not be read.
                    let (pid, id) = (self.id.0.native_id, thread.0.native_id);
                    if !gone(pid as i32, thread)? {
                        return Err(unsupported(format!(
                            "park: thread {id:x} could not be read, so signal {signal} that was \
                             kept for it could not be sent again: pid={pid}"
                        )));
                    }
                    self.news.put_off.remove(0);
                    continue;
                }
                let start = crate::clock::now();
                self.time(thread, start, self.limit(start))?;
                if self.parked.contains_key(&thread) {
                    // Its wait has to be taken back first.
                    self.news.put_off.remove(0);
                    return self.signal_first(thread, signal).map(Some);
                }
                self.news.put_off[0].sent = Some(get(&self.regs(thread)?, 31)?);
            }
            return Ok(Some(format!(
                "vCont;S{signal:02x}:{:x}",
                thread.0.native_id
            )));
        }
        Ok(None)
    }

    /// A stop while a kept signal is given. Returns whether it only belongs to that.
    pub(super) fn kept_given(
        &mut self,
        stopped: ThreadId,
        signal: i32,
        regs: &RegisterSet,
    ) -> Result<bool> {
        let Some(&Kept {
            thread,
            signal: given,
            sent: Some(sp),
        }) = self.news.put_off.first()
        else {
            return Ok(false);
        };
        let own = stopped == thread;
        let at = if own {
            regs.clone()
        } else if gone(self.id.0.native_id as i32, thread)? {
            self.news.put_off.remove(0);
            return Ok(false);
        } else {
            self.regs(thread)?
        };
        let step = own && signal == libc::SIGTRAP;
        // In a handler that has begun it is a new one.
        let mut first = own && signal == given;
        if in_signal_trampoline(get(&at, PC)?) && get(&at, 31)? != sp {
            first = false;
            self.news.put_off.remove(0);
            self.wipes(&at)?;
            self.handler_starts(thread, &at, false)?;
        } else if step {
            // The handler of another kept signal blocks it: the kernel holds it now.
            self.news.put_off.remove(0);
        }
        // With its own stop the helper has the signal now, and the step comes again.
        Ok(step || first)
    }

    /// A parked thread stopped with an ordinary signal. Its handler comes before its wait
    /// goes on, but not into a window that another thread has open. While a file is lent, the
    /// thread gets its step, and the handler goes on after the report.
    pub(super) fn signal_parked(
        &mut self,
        thread: ThreadId,
        signal: i32,
        regs: &RegisterSet,
    ) -> Result<()> {
        self.validate_park(thread, regs)?;
        if action(self.id.0.native_id as i32, signal)? == Action::Ignored {
            return self.continue_absorbed();
        }
        if self.pending.is_empty() && self.loan.is_none() && !self.can_ask() {
            return Err(unsupported(format!(
                "park: signal {signal} for a parked thread during internal work"
            )));
        }
        let packet = self.signal_first(thread, signal)?;
        self.returned_syscall = None;
        self.stopped = false;
        self.go(&packet)
    }

    /// Take the wait out of the parked ones and give its thread the signal first.
    fn signal_first(&mut self, thread: ThreadId, signal: i32) -> Result<String> {
        let wait = self
            .parked
            .remove(&thread)
            .ok_or_else(|| unsupported("park: missing owner"))?;
        if self.news.begun.remove(&thread) {
            self.news.resumed.insert(thread);
        }
        let at = Interrupted {
            thread,
            entry: wait.call[0],
            signal,
        };
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: parked signal={signal}");
        self.interrupt_packet(at)?
            .ok_or_else(|| unsupported("park: signal action changed"))
    }

    /// The held parked thread that took `signal` while the process was stopped for another
    /// thread. The helper sends no stop reply for it, and the next resume would answer it
    /// with no signal. The kernel shows the signal and the helper its thread, a little
    /// later than it can answer it. Until then the thread is the one whose time rose, if
    /// no other can have taken it. A resume that names the thread with its signal is right
    /// in both cases, and also when the helper has nothing to answer yet: the thread's own
    /// stop then follows. `None`: another thread took it.
    ///
    /// Its rise is explained: the signal is the match.
    ///
    /// One limit holds for the whole search, with every request in it. An answer after it
    /// does not count, and the run ends: the next resume would lose the signal.
    fn taker(
        &mut self,
        signal: i32,
        fresh: &[ThreadId],
        rose: &[ThreadId],
        start: Instant,
        limit: Instant,
    ) -> Result<Option<ThreadId>> {
        self.rsp.cutoff = Some(limit);
        let found = self.taker_until(signal, fresh, rose, limit);
        self.rsp.cutoff = None;
        let now = crate::clock::now();
        if now < limit {
            if let Ok(Some(thread)) = found {
                self.news.held.remove(&thread);
                // It explains an earlier rise only if it can have waited for its turn since.
                if self.news.doubt.get(&thread) == Some(&true) {
                    self.news.doubt.remove(&thread);
                }
            }
            return found;
        }
        Err(unsupported(format!(
            "park: the helper named no thread for signal {signal} within {:.1} s, so \
             the signal cannot be delivered: pid={}",
            (now - start).as_secs_f64(),
            self.id.0.native_id
        )))
    }
    fn taker_until(
        &mut self,
        signal: i32,
        fresh: &[ThreadId],
        rose: &[ThreadId],
        limit: Instant,
    ) -> Result<Option<ThreadId>> {
        #[cfg(feature = "test-park-order")]
        let every: Vec<_> = self.news.held.keys().copied().collect();
        #[cfg(feature = "test-park-order")]
        let (fresh, rose) = match waits::shown_late() {
            true => (&every[..], &[][..]),
            false => (fresh, rose),
        };
        let mut rose = rose.to_vec();
        rose.extend(self.news.doubt.keys().filter(|t| !fresh.contains(t)));
        rose.sort();
        rose.dedup();
        // A thread that this platform is about to run for its wait has no time.
        let asked = self.pending.keys().copied().filter(|t| self.waits_open(*t));
        let mut may: Vec<_> = rose.iter().chain(fresh).copied().collect();
        may.extend(asked);
        may.sort();
        may.dedup();
        if may.is_empty() {
            return Ok(None);
        }
        let mut owner = None;
        for &thread in &may {
            if self.shows(thread, signal)? {
                owner = Some(thread);
                break;
            }
        }
        if owner.is_none() {
            owner = match may[..] {
                [only] if rose == [only] && self.others_held(only)? => Some(only),
                _ => self.shown_later(signal, limit)?,
            };
        }
        Ok(owner.filter(|t| may.contains(t)))
    }

    /// Whether every thread but `thread` and the stopped one is parked, with its time known.
    fn others_held(&mut self, thread: ThreadId) -> Result<bool> {
        let threads = self.park_threads(false)?;
        let mut others = threads.iter().filter(|&&t| t != thread && t != self.thread);
        Ok(others.all(|t| self.news.held.contains_key(t)))
    }

    /// Whether the thread of a parked wait is run for a question or for its answer.
    fn waits_open(&self, thread: ThreadId) -> bool {
        self.news.begun.contains(&thread)
            && self.pending.get(&thread).is_some_and(|p| {
                matches!(
                    p.kind,
                    ReturnKind::ChildAction { .. }
                        | ReturnKind::LostHandler { .. }
                        | ReturnKind::WaiterMask { .. }
                        | ReturnKind::WaiterPort { .. }
                        | ReturnKind::WaiterPending { .. }
                        | ReturnKind::WaiterUsed { .. }
                        | ReturnKind::Wait
                )
            })
    }

    /// Give a held thread the signal it took, or end the run with its number.
    fn signal_held(&mut self, thread: ThreadId, signal: i32, then: &str) -> Result<Option<String>> {
        let pid = self.id.0.native_id as i32;
        let refused = |why: &str| {
            Err(unsupported(format!(
                "park: signal {signal} for a parked thread {why}: pid={pid}"
            )))
        };
        if !parked_signal(signal) {
            return refused("cannot be delivered");
        }
        if action(pid, signal)? == Action::Ignored {
            return Ok(None);
        }
        if self.gives_kept() {
            // `then` is that signal's step. This one comes after it.
            self.news.put_off.push(Kept {
                thread,
                signal,
                sent: None,
            });
            return Ok(None);
        }
        if self.frame.is_some() || then.contains(";C") {
            return refused("beside another signal");
        }
        if self.waits_open(thread) {
            // The signal comes before the question and before the wait's answer. The process
            // is still stopped, although the caller has marked it as running.
            let marked = std::mem::replace(&mut self.stopped, true);
            let taken_back = self.take_back(thread, signal);
            self.stopped = marked;
            let Some(at) = taken_back? else {
                return refused("after its wait's answer");
            };
            return self.interrupt_packet(at);
        }
        if !self.parked.contains_key(&thread) {
            return refused("as its handler began");
        }
        self.signal_first(thread, signal).map(Some)
    }

    /// Close the window of a wait whose thread is about to run for a question or for its
    /// answer. `None`: the wait's own call was made already.
    fn take_back(&mut self, thread: ThreadId, signal: i32) -> Result<Option<Interrupted>> {
        let window = &self.pending[&thread];
        let (entry, open) = (window.entry, matches!(window.kind, ReturnKind::Wait));
        if open && get(&self.regs(thread)?, PC)? != entry {
            return Ok(None);
        }
        self.drop_question(thread, signal, true)?;
        Ok(self.news.interrupted.take())
    }

    /// Whether the helper shows that `thread` took `signal` and has no answer yet.
    fn shows(&mut self, thread: ThreadId, signal: i32) -> Result<bool> {
        let id = thread.0.native_id;
        let reply = self.rsp.request(&format!("qThreadStopInfo{id:x}"))?;
        #[cfg(feature = "test-park-order")]
        let reply = waits::early(reply, signal);
        let number = reply.strip_prefix('T').and_then(|r| r.get(..2));
        Ok(number.map(rsp::number).transpose()? == Some(signal as u64))
    }

    /// The process stays stopped, so the helper names the thread that took `signal` soon. It
    /// sends nothing by itself then and has no mode that would, and the kernel's event for a
    /// signal names no thread. So ask about every thread until one is named, or the limit is
    /// reached. `None`: that, or the process is gone.
    fn shown_later(&mut self, signal: i32, limit: Instant) -> Result<Option<ThreadId>> {
        let pid = self.id.0.native_id as i32;
        while crate::clock::now() < limit {
            let Some(r) = Record::read(pid)? else {
                return Ok(None);
            };
            if r.taken() != Some(signal) {
                return Err(unsupported(format!(
                    "park: signal {signal} for a parked thread went away: pid={pid}"
                )));
            }
            for thread in self.park_threads(false)? {
                if crate::clock::now() >= limit {
                    return Ok(None);
                }
                if self.shows(thread, signal)? {
                    return Ok(Some(thread));
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(None)
    }

    /// No window or internal work is open, so a thread can be asked a question. The
    /// `SIGCHLD` handler of a parked wait is no window: every entry is armed while it runs,
    /// and it is held during the question.
    pub(super) fn can_ask(&self) -> bool {
        self.pending.is_empty()
            && self.loan.is_none()
            && self.handler_call.is_none()
            && self.spawn.is_none()
            && self.script.is_none()
    }

    /// The thread of a wait that the kernel can answer runs its `SIGCHLD` handler first. The
    /// wait is parked again, so that it keeps no return window during the handler.
    pub(super) fn park_again(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<()> {
        let call = call(regs)?;
        let (inner, why) = self.handler_open_at(thread, regs)?;
        let wait = Wait {
            child: 0,
            wanted: call[2] as i32,
            ready: true,
            blocked: Some(false),
            handler_sp: None,
            inner,
            why,
            again: true,
            exec: self.exec_generation,
            call,
        };
        self.parked.insert(thread, wait);
        self.news.old.remove(&thread);
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: wait parked again tid={}", thread.0.native_id);
        Ok(())
    }

    /// The step of `at.thread` ended at its handler's first instruction. Ask about the
    /// handler now, or keep the thread there and go on with the thread that has a window. That
    /// one's resume asks first if code of the program can run with it (`asks_first`).
    pub(super) fn handler_entered(&mut self, at: Interrupted, regs: RegisterSet) -> Result<()> {
        #[cfg(feature = "test-park-order")]
        waits::stepped();
        if self.can_ask() {
            return self.query_restart(at, regs);
        }
        if self.pending.is_empty() && self.loan.is_none() {
            return Err(unsupported("park: signal handler without its next resume"));
        }
        self.news.entered.push(at);
        self.continue_absorbed()
    }

    /// The thread `runs` is about to go on in its window, and a waiting thread stands at the
    /// start of the handler that interrupted its wait. Natively that handler's `SA_RESTART`
    /// decided about the wait at the interruption. Code that runs now, beside an ordinary call or
    /// in a handler during it, can install another handler. So the question comes first, and
    /// the window is set aside for it. In any other window only the kernel works, and the
    /// question follows its return. Returns whether the question went out.
    pub(super) fn asks_first(&mut self, runs: ThreadId) -> Result<bool> {
        let Some(window) = self.pending.get(&runs) else {
            return Ok(false);
        };
        let (Some(at), None) = (self.news.entered.first(), &self.news.aside) else {
            return Ok(false);
        };
        let inside = window.forwarded.is_some();
        let plain = matches!(window.kind, ReturnKind::Syscall) && self.device.is_none();
        if !(inside || plain)
            || self.handler_call.is_some()
            || self.torn_down
            || self.signals.closed()
        {
            return Ok(false);
        }
        let entry = at.entry;
        let free = self.breaks.contains_key(&entry) && !self.breaks.contains_key(&(entry + 4));
        if !free || self.spawn.is_some() || self.script.is_some() {
            if !inside && self.beside_call(runs).is_empty() {
                return Ok(false);
            }
            return Err(unsupported(format!(
                "park: a signal handler interrupted the wait of thread {:x} during another \
                 thread's call, and Umbra cannot learn whether it was installed with SA_RESTART \
                 before the program can replace it: pid={}",
                at.thread.0.native_id, self.id.0.native_id
            )));
        }
        let at = self.news.entered.remove(0);
        let regs = self.regs(at.thread)?;
        self.news.aside = self.pending.remove(&runs).map(Box::new);
        self.query_restart(at, regs)?;
        Ok(true)
    }

    /// Every question that set a call's window aside is answered. The call goes on.
    pub(super) fn call_goes_on(&mut self) -> bool {
        let over = self.pending.is_empty() && self.news.entered.is_empty();
        let back = over && self.news.aside.is_some();
        if back {
            self.back_from_aside();
        }
        back
    }

    /// Every thread is parked and nothing is owed. Resume the process with no thread named,
    /// so none runs: thread 1 is never in a user process. This answers the last stop. A
    /// thread whose stop is answered takes a signal by itself, whenever it comes, and that
    /// gives its own stop.
    fn hold_all(&mut self) -> Result<()> {
        self.returned_syscall = None;
        self.stopped = false;
        self.go("vCont;c:1")
    }

    /// The handler is about to begin. Ask in the wait's place, as the other questions
    /// do, whether it was installed with `SA_RESTART`.
    pub(super) fn query_restart(&mut self, at: Interrupted, original: RegisterSet) -> Result<()> {
        let thread = at.thread;
        if self.news.doubt.contains_key(&thread) {
            // The handler can end the wait and take what is pending. So that is asked first.
            let entry = at.entry;
            self.news.entered.insert(0, at);
            return self.query_pending(thread, entry, original);
        }
        let address = self.allocate(&[0; std::mem::size_of::<libc::sigaction>()])?;
        let mut query = original.clone();
        set(&mut query, PC, at.entry)?;
        set(&mut query, 16, 46)?;
        set(&mut query, 0, at.signal as u64)?;
        set(&mut query, 1, 0)?;
        set(&mut query, 2, address)?;
        self.set_regs(thread, &query)?;
        self.return_stop(thread, ReturnKind::SignalAction { original, address })
    }

    /// Without `SA_RESTART` the wait ends with `EINTR`, as natively: the handler returns
    /// to the registers the kernel saved for it, so the answer goes there. With it the
    /// wait starts again. (Darwin arm64: `_sigtramp` gets the `ucontext_t` in x4.)
    ///
    /// Returns whether another call of this thread follows first, for a lost `SIGCHLD`.
    pub(super) fn finish_signal_action(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: &RegisterSet,
        address: u64,
        regs: &RegisterSet,
    ) -> Result<()> {
        const X0: u64 = 16;
        const SAVED_CPSR: u64 = 280;
        if !answered(regs)? {
            return Err(unsupported("park: signal action unavailable"));
        }
        let mut word = [0; 4];
        let flags = address + std::mem::offset_of!(libc::sigaction, sa_flags) as u64;
        self.task.read(flags, &mut word)?;
        let restarts = i32::from_ne_bytes(word) & libc::SA_RESTART != 0;
        self.set_regs(thread, original)?;
        self.handler_restarts(thread, restarts);
        if !restarts {
            self.news.resumed.remove(&thread);
            let mut long = [0; 8];
            self.task.read(get(original, 4)? + MCONTEXT, &mut long)?;
            let saved = u64::from_ne_bytes(long);
            self.task.read(saved + SAVED_PC, &mut long)?;
            if u64::from_ne_bytes(long) != entry {
                return Err(unsupported(
                    "park: interrupted wait without its saved entry",
                ));
            }
            self.task.read(saved + SAVED_CPSR, &mut word)?;
            let failed = u32::from_ne_bytes(word) | 1 << 29;
            self.write(saved + X0, &(libc::EINTR as u64).to_ne_bytes())?;
            self.write(saved + SAVED_CPSR, &failed.to_ne_bytes())?;
            self.write(saved + SAVED_PC, &(entry + 4).to_ne_bytes())?;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: interrupted wait restarts={restarts}");
        Ok(())
    }

    /// Nothing is open, so a waiting thread can be run for a question or for its answer. The
    /// `SIGCHLD` handler of another one can be open: that thread is held meanwhile.
    pub(super) fn can_wake(&self) -> bool {
        self.pending.is_empty()
            && self.waiting.is_empty()
            && self.frame.is_none()
            && self.news.entered.is_empty()
            && self.returned_syscall.is_none()
            && self.entry.is_empty()
            && !self.signals.pending()
            && !self.signals.closed()
            && self.spawn.is_none()
            && self.script.is_none()
    }

    pub(super) fn routed_siblings(&mut self, thread: ThreadId) -> Result<bool> {
        // With a wait already parked, a one-ID list cannot be complete.
        let ids = self.park_threads(self.parked.is_empty())?;
        if !ids.contains(&thread) || !self.parked.keys().all(|t| ids.contains(t)) {
            return Err(unsupported("park: waiter missing"));
        }
        if ids.len() == 1 {
            return Ok(false);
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
        let mut ids = self.park_threads(false)?;
        #[cfg(feature = "test-park-order")]
        if case("park-resume") {
            let list = ids
                .iter()
                .map(|t| format!("{:x}", t.0.native_id))
                .collect::<Vec<_>>();
            mark!("routed: resume {} list {}", self.rsp.id, list.join(","));
        }
        if !self.parked.keys().all(|waiter| ids.contains(waiter)) {
            return Err(unsupported("park: waiter missing"));
        }
        let listed = signal.is_none_or(|(t, _)| ids.contains(&t) && !self.held_at_wait(t));
        if !listed {
            return Err(unsupported("park: missing signal owner"));
        }
        // A thread that ended has no handler. A held one can wait inside its own.
        self.news.handlers.retain(|t, _| ids.contains(t));
        ids.retain(|t| !self.held_at_wait(*t));
        if let Some(owner) = self.handler_thread() {
            // During a waiting thread's SIGCHLD handler the siblings stay held (#242). With
            // another unfinished wait those in a handler of their own run: the two handlers can
            // wait for each other.
            let open = self.handlers_open(owner, signal.map(|(t, _)| t))?;
            ids.retain(|t| self.parked.contains_key(t) || open.contains(t));
            self.news.beside = !open.is_empty();
        }
        let mut cmd = String::from("vCont");
        if let Some((thread, sig)) = signal {
            ids.remove(&thread);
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
            || !(self.breaks.contains_key(&wait.call[0])
                // Another wait's return window holds this entry until its gate.
                || self.news.routed && self.pending.values().any(|p| p.entry == wait.call[0]))
            || wait.call != call(regs)?
        {
            return Err(unsupported("park: stale owner or changed saved entry"));
        }
        Ok(())
    }

    /// Returns whether the wait's own kernel call is still to be opened.
    pub(super) fn wake_waiter(&mut self, thread: ThreadId, routed: Option<bool>) -> Result<bool> {
        #[cfg(feature = "test-park-order")]
        if case("park-resume") {
            mark!("routed: resume {} wake", self.rsp.id);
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
            if !first || !self.complete_child(selected)? {
                #[cfg(feature = "test-park-order")]
                eprintln!("fork: resume waiter tid={}", thread.0.native_id);
                return Ok(true);
            }
        } else {
            self.return_stop(selected, ReturnKind::Wait)?;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("fork: resume waiter tid={}", thread.0.native_id);
        Ok(false)
    }

    // A sibling may reach the kernel before a saved owner. Handle the
    // completion once, independently of which wait (if any) reaps the child.
    // Returns false when no call is owed: the wait itself is next.
    pub(super) fn complete_child(&mut self, thread: ThreadId) -> Result<bool> {
        let caught = child_action(self.id.0.native_id as i32)?;
        if !caught {
            self.handler_gone()?;
        }
        // A thread already found to block the signal answers its wait first.
        let asked = self.news.asked.as_ref().is_some_and(|a| a.thread == thread);
        if asked
            || matches!(self.news.notice, Notice::None | Notice::Sent)
            || self.lost_elsewhere(thread)
        {
            return Ok(false);
        }
        self.query_child_action(thread)?;
        Ok(true)
    }

    // A different child exited. Use the same disposition checks and targeted
    // delivery, but keep the wait parked when its handler returns.
    pub(super) fn notify_parked(&mut self, thread: ThreadId) -> Result<()> {
        if self.news.doubt.contains_key(&thread) {
            return self.ask_doubt(thread);
        }
        let regs = self.regs(thread)?;
        self.validate_park(thread, &regs)?;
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
        #[cfg(feature = "test-park-order")]
        waits::question(self, thread, "action")?;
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
        self.news.now = Some(self.installed(address)?);
        if flags & libc::SA_RESTART == 0 {
            return Err(unsupported("park: caught SIGCHLD without SA_RESTART"));
        }
        self.query_mask(thread, entry, original, address)
    }

    /// Read the thread's mask: __pthread_sigmask(SIG_BLOCK, NULL, &old). Darwin
    /// SYS___pthread_sigmask is 329.
    pub(super) fn query_mask(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        address: u64,
    ) -> Result<()> {
        let mut query = original.clone();
        set(&mut query, PC, entry)?;
        set(&mut query, 16, 329)?;
        set(&mut query, 0, 1)?;
        set(&mut query, 1, 0)?;
        set(&mut query, 2, address)?;
        self.set_regs(thread, &query)?;
        #[cfg(feature = "test-park-order")]
        waits::question(self, thread, "mask")?;
        self.return_stop(thread, ReturnKind::WaiterMask { original, address })
    }

    /// The thread's answer to the question for its mask.
    pub(super) fn waiter_mask(&self, address: u64, regs: &RegisterSet) -> Result<u32> {
        if !answered(regs)? {
            return Err(unsupported("park: SIGCHLD mask unavailable"));
        }
        let mut mask = [0; 4];
        self.task.read(address, &mut mask)?;
        Ok(u32::from_ne_bytes(mask))
    }

    /// Returns the wait's own registers when no handler call follows. `used`: see `used_up`.
    pub(super) fn finish_waiter_mask(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        mask: u32,
        used: bool,
    ) -> Result<Option<RegisterSet>> {
        let blocked = mask & CHILD != 0;
        let parked = match self.parked.get_mut(&thread) {
            Some(wait) => {
                wait.blocked = Some(blocked);
                true
            }
            None => false,
        };
        if blocked {
            self.set_regs(thread, &original)?;
            if !parked {
                self.news.asked = Some(Asked {
                    thread,
                    pending: None,
                });
            }
            if self.news.notice == Notice::Due && !self.may_take() {
                // No discard was seen, and no waiting thread can take it: the kernel
                // holds it for one that can. Otherwise the next waiting thread is asked.
                self.news.notice = Notice::None;
            }
            return Ok(Some(original));
        }
        if (self.news.notice == Notice::Due || self.lost_elsewhere(thread)) && used {
            if mask != 0 {
                // A signal that the thread blocks can have woken it too.
                let address = self.set_pending_query(thread, entry, &original)?;
                self.return_stop(thread, ReturnKind::WaiterUsed { original, address })?;
                return Ok(None);
            }
            self.signal_used(thread)?;
        }
        if self.news.owed.contains_key(&thread) && !self.news.lost.contains(&thread) {
            // It was sent again and is not pending any more: the kernel dropped it when a wait
            // collected the last child. The call is still owed.
            self.lose(thread)?;
        }
        if self.news.notice != Notice::Lost || self.lost_elsewhere(thread) {
            // The one rule for every call that this platform makes: only for a signal that is
            // used up. The kernel posts its signal before the child's report is read. The
            // questions ran this thread alone, and it does not block the signal: one that is
            // pending on it came out as a stop, and the call is `Lost` now. One that it took
            // and that a resume answered shows in its CPU time: see `used_up`. So the signal
            // is on another thread, and a call here would be one too many.
            #[cfg(feature = "test-park-order")]
            eprintln!("routed: no signal on tid={}", thread.0.native_id);
            self.news.clear.insert(thread);
            self.set_regs(thread, &original)?;
            if !parked {
                self.news.asked = Some(Asked {
                    thread,
                    pending: None,
                });
            }
            if self.news.notice == Notice::Due && !self.may_take() {
                self.news.notice = Notice::None;
            }
            return Ok(Some(original));
        }
        self.ask_port(thread, entry, original)?;
        Ok(None)
    }

    /// A process signal can land on a held sibling. Obtain the waiter's own port name in the
    /// parent (Darwin thread_self_trap).
    fn ask_port(&mut self, thread: ThreadId, entry: u64, original: RegisterSet) -> Result<()> {
        self.query_port(thread, entry, &original)?;
        #[cfg(feature = "test-park-order")]
        waits::question(self, thread, "port")?;
        self.return_stop(thread, ReturnKind::WaiterPort { original })
    }

    /// The thread took the signal of a child's end, and a resume answered it unseen.
    fn signal_used(&mut self, thread: ThreadId) -> Result<()> {
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: used up on tid={}", thread.0.native_id);
        self.lose(thread)?;
        // The thread took it at an earlier resume. The program has run since.
        // It can have taken one for several ends, and each has the handler of its own rise.
        let rises = &self.news.at_rise;
        let handler = match self.news.now {
            Some(now) if rises.iter().flatten().any(|r| *r != now) => Handled::Changed,
            Some(now) if !rises.is_empty() && !rises.contains(&None) => Handled::Is(now),
            _ => Handled::Unknown,
        };
        let last = self.news.owed.get_mut(&thread).and_then(|l| l.last_mut());
        if let Some(loss) = last.filter(|l| !l.others && matches!(l.handler, Handled::Unknown)) {
            loss.others = true;
            loss.handler = handler;
        }
        Ok(())
    }

    /// The thread's CPU time rose when a child ended, and the thread does not block `SIGCHLD`.
    /// Which signals are pending on it now? One that was not pending at the last question is
    /// another cause for the rise. Then the child's signal can be on another thread, and a call
    /// for a lost one would be one too many.
    pub(super) fn finish_waiter_used(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        address: u64,
        regs: &RegisterSet,
    ) -> Result<()> {
        if !answered(regs)? {
            return Err(unsupported("park: pending signals unavailable"));
        }
        let mut set = [0; 4];
        self.task.read(address, &mut set)?;
        let old = self.news.old.get(&thread).copied().unwrap_or(0);
        let new = u32::from_ne_bytes(set) & !old & !CHILD;
        // `Lost`: the signal came out as this question's own stop.
        if self.news.notice != Notice::Lost || self.lost_elsewhere(thread) {
            if new != 0 {
                let numbers: Vec<_> = (1..32).filter(|n| new & (1 << (n - 1)) != 0).collect();
                return Err(unsupported(format!(
                    "park: thread {:x} was woken in its wait, and signals that it blocks came \
                     to it: {numbers:?}. Umbra cannot tell whether it took the SIGCHLD of a \
                     child's end: pid={}",
                    thread.0.native_id, self.id.0.native_id
                )));
            }
            self.signal_used(thread)?;
        }
        self.ask_port(thread, entry, original)
    }

    /// A parked thread with a rise that only a question can explain.
    pub(super) fn doubted(&self) -> Option<ThreadId> {
        let parked = |t: &&ThreadId| {
            let wait = self.parked.get(t);
            wait.is_some_and(|w| w.handler_sp.is_none())
        };
        self.news.doubt.keys().find(parked).copied()
    }

    /// Whether the kernel shows a signal that this stop did not report. The next resume finds
    /// its thread, which can explain a rise with no question.
    pub(super) fn shows_unreported(&self) -> Result<bool> {
        let own = [self.news.signal, libc::SIGTRAP, 0];
        let record = Record::read(self.id.0.native_id as i32)?;
        Ok(record.is_some_and(|r| r.taken().is_some_and(|n| !own.contains(&n))))
    }

    /// Ask the thread which signals are pending on it, in its parked wait's place.
    pub(super) fn ask_doubt(&mut self, thread: ThreadId) -> Result<()> {
        let regs = self.regs(thread)?;
        self.validate_park(thread, &regs)?;
        self.query_pending(thread, get(&regs, PC)?, regs)
    }

    /// A thread that is held at a wait and was not asked yet which signals are pending on it.
    /// Each one is asked before the process runs. The kernel wakes the first thread for a
    /// signal that every thread blocks, and any thread for one that is sent to it alone
    /// (both measured, also when the signal is pending already). It shows nobody which
    /// signals are pending on a thread, so the thread has to say it.
    pub(super) fn unasked(&self) -> Option<ThreadId> {
        if !self.news.routed || !self.can_ask() {
            return None;
        }
        let news = &self.news;
        let asked = |t: &ThreadId| news.old.contains_key(t) && !news.unsure.contains(t);
        let mut parked = self.parked.iter();
        parked.find_map(|(&t, w)| (w.handler_sp.is_none() && !asked(&t)).then_some(t))
    }

    /// A signal that became pending since the thread was last asked, and that the thread
    /// blocks, woke it. With none pending it took a signal that is lost. With only old ones
    /// nothing tells the two apart.
    fn finish_doubt(&mut self, thread: ThreadId, pending: u32) -> Result<()> {
        #[cfg(feature = "test-park-order")]
        waits::explained(self, pending);
        let pid = self.id.0.native_id;
        if pending == 0 {
            return Err(lost(pid));
        }
        if pending & !self.news.old.get(&thread).copied().unwrap_or(0) != 0 {
            return Ok(());
        }
        let numbers: Vec<_> = (1..32).filter(|n| pending & (1 << (n - 1)) != 0).collect();
        Err(unsupported(format!(
            "park: thread {:x} used CPU time in its wait, and only signals that were already \
             pending on it are pending: {numbers:?}. Umbra cannot tell a repeated send of a \
             still-pending signal from a lost one: pid={pid}",
            thread.0.native_id
        )))
    }

    /// Ask whether `SIGCHLD` is pending on the thread, which means that it blocks
    /// it. Darwin SYS_sigpending is 52 and answers for the calling thread.
    pub(super) fn query_pending(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
    ) -> Result<()> {
        let address = self.set_pending_query(thread, entry, &original)?;
        self.return_stop(thread, ReturnKind::WaiterPending { original, address })
    }
    fn set_pending_query(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: &RegisterSet,
    ) -> Result<u64> {
        let address = self.allocate(&[0; 4])?;
        let mut query = original.clone();
        set(&mut query, PC, entry)?;
        set(&mut query, 16, 52)?;
        set(&mut query, 0, address)?;
        self.set_regs(thread, &query)?;
        Ok(address)
    }

    /// Returns whether the thread's wait comes next. It does not when the thread was asked
    /// in a parked wait's place or at the start of a handler.
    pub(super) fn finish_waiter_pending(
        &mut self,
        thread: ThreadId,
        original: &RegisterSet,
        address: u64,
        regs: &RegisterSet,
    ) -> Result<bool> {
        if !answered(regs)? {
            return Err(unsupported("park: pending signals unavailable"));
        }
        let mut set = [0; 4];
        self.task.read(address, &mut set)?;
        let set = u32::from_ne_bytes(set);
        let pending = set & CHILD != 0;
        self.set_regs(thread, original)?;
        self.news.unsure.remove(&thread);
        self.news.unsure_later.remove(&thread);
        if self.news.doubt.remove(&thread).is_some() {
            self.finish_doubt(thread, set)?;
        }
        if self.parked.contains_key(&thread)
            || self.news.entered.iter().any(|at| at.thread == thread)
        {
            self.news.old.insert(thread, set);
            return Ok(false);
        }
        self.news.asked = Some(Asked {
            thread,
            pending: Some(pending),
        });
        Ok(true)
    }

    /// The thread took a signal while it was asked a question for its wait. Give it
    /// its own registers back at the wait's armed entry: the signal comes before the
    /// wait, which then starts again and is asked again. A wait that was parked has begun,
    /// also when it was woken for its answer: a handler without `SA_RESTART` ends it, as
    /// the kernel looks for signals before it answers a wait that wakes.
    pub(super) fn drop_question(
        &mut self,
        thread: ThreadId,
        signal: i32,
        at_entry: bool,
    ) -> Result<Option<RegisterSet>> {
        let asked = self.pending.get(&thread).is_some_and(|p| match p.kind {
            ReturnKind::WaiterPending { .. } => true,
            ReturnKind::WaiterUsed { .. } => signal != libc::SIGCHLD,
            // Only before the wait's own call: `signal_held` looks at its place.
            ReturnKind::Wait => at_entry,
            ReturnKind::ChildAction { .. }
            | ReturnKind::LostHandler { .. }
            | ReturnKind::WaiterMask { .. }
            | ReturnKind::WaiterPort { .. } => signal != libc::SIGCHLD,
            _ => false,
        });
        // At the start of a handler the wait is not next. A signal there ends the run, as
        // for the question about the handler's flags.
        let entered = self.news.entered.iter().any(|at| at.thread == thread);
        if !self.news.routed || !asked || entered {
            return Ok(None);
        }
        let asked = self.pending.remove(&thread).unwrap();
        if matches!(asked.kind, ReturnKind::WaiterPort { .. }) {
            let regs = self.regs(thread)?;
            if get(&regs, PC)? == asked.gate {
                // The question was answered already, with a right that nothing will use.
                self.release_port(get(&regs, 0)? as u32)?;
            }
        }
        self.parked.remove(&thread);
        if self.news.begun.remove(&thread) {
            self.news.resumed.insert(thread);
            self.news.interrupted = Some(Interrupted {
                thread,
                entry: asked.entry,
                signal,
            });
        }
        if asked.hardware {
            self.rsp.ok(&format!("z1,{:x},4", asked.gate))?;
        } else {
            self.remove_breakpoint(asked.gate)?;
        }
        self.install_breakpoint(asked.entry, asked.entry_breakpoint)?;
        let original = match asked.kind {
            ReturnKind::ChildAction { original, .. }
            | ReturnKind::LostHandler { original, .. }
            | ReturnKind::WaiterMask { original, .. }
            | ReturnKind::WaiterUsed { original, .. }
            | ReturnKind::WaiterPort { original }
            | ReturnKind::WaiterPending { original, .. } => original,
            _ => self.regs(thread)?,
        };
        self.set_regs(thread, &original)?;
        self.news.asked = None;
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: question dropped signal={signal}");
        Ok(Some(original))
    }

    fn query_port(&mut self, thread: ThreadId, entry: u64, regs: &RegisterSet) -> Result<()> {
        let mut query = regs.clone();
        set(&mut query, PC, entry)?;
        set(&mut query, 16, (-27i64) as u64)?;
        self.set_regs(thread, &query)
    }

    /// The wait's answer made the kernel drop the thread's pending `SIGCHLD`. Set it again
    /// while the process is stopped, so no further call window is needed.
    pub(super) fn keep_pending(&mut self, thread: ThreadId) -> Result<()> {
        if !matches!(self.send_to(thread)?, Sent::Yes) {
            return Err(unsupported(format!(
                "park: pending SIGCHLD not restored: pid={}",
                self.id.0.native_id
            )));
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: pending SIGCHLD restored");
        Ok(())
    }

    /// A parked thread that can run the handler, as far as is known.
    pub(super) fn open_waiter(&self) -> Option<ThreadId> {
        let mut waits = self.parked.iter();
        let open = |w: &Wait| w.blocked != Some(true) && w.handler_sp.is_none();
        let may = |t| !self.is_clear(t) && !self.lost_elsewhere(t);
        waits.find_map(|(&t, w)| (open(w) && may(t)).then_some(t))
    }

    /// The thread was asked and does not have the kernel's signal.
    fn is_clear(&self, thread: ThreadId) -> bool {
        self.news.notice != Notice::Lost && self.news.clear.contains(&thread)
    }

    /// The same, or a waiting thread can once its own `SIGCHLD` handler returns.
    pub(super) fn may_take(&self) -> bool {
        let mut waits = self.parked.iter();
        waits.any(|(&t, w)| w.blocked != Some(true) && !self.is_clear(t))
    }

    pub(super) fn signal_waiter(
        &mut self,
        thread: ThreadId,
        entry: u64,
        original: RegisterSet,
        regs: &RegisterSet,
    ) -> Result<()> {
        let port = self.send_self(thread, entry, &original, regs)?;
        self.return_stop(thread, ReturnKind::AwaitChildSignal { original, port })
    }

    /// Set up Darwin SYS___pthread_kill on the thread's own port, just obtained.
    fn send_self(
        &mut self,
        thread: ThreadId,
        entry: u64,
        base: &RegisterSet,
        regs: &RegisterSet,
    ) -> Result<u32> {
        let port = get(regs, 0)?;
        if port == 0 || port >= u32::MAX as u64 {
            return Err(unsupported("park: invalid waiter port"));
        }
        let mut send = base.clone();
        set(&mut send, PC, entry)?;
        set(&mut send, 16, 328)?;
        set(&mut send, 0, port)?;
        set(&mut send, 1, libc::SIGCHLD as u64)?;
        self.set_regs(thread, &send)?;
        Ok(port as u32)
    }

    pub(super) fn release_port(&self, port: u32) -> Result<()> {
        // SAFETY: release exactly the send right acquired in this stopped task by
        // the waiter's thread_self_trap.
        if unsafe { mach2::mach_port::mach_port_deallocate(self.task.0, port) } != 0 {
            return Err(unsupported("park: could not release waiter port"));
        }
        Ok(())
    }

    /// Send each thread that lost a `SIGCHLD` a real one in its place. A signal for the process
    /// would go to the first thread when every thread blocks it, and stay there. A parked thread
    /// that can run the handler is asked instead, and sends it to itself. If a thread cannot get
    /// the signal any more as it did natively, then the run ends.
    pub(super) fn send_notice(&mut self) -> Result<()> {
        let pid = self.id.0.native_id as i32;
        if !self.runs_still()? {
            // Its exit report checks what is still owed.
            return Ok(());
        }
        if !child_caught(pid)? {
            return self.handler_gone();
        }
        if self.news.lost.is_empty() {
            return Err(unsupported(format!(
                "park: a SIGCHLD was lost and its thread is not known: pid={pid}"
            )));
        }
        for thread in self.news.lost.clone() {
            if self.asked_itself(thread) {
                continue;
            }
            let id = thread.0.native_id;
            match self.send_to(thread)? {
                Sent::Yes => {}
                Sent::Gone if !self.runs_still()? => return Ok(()),
                Sent::Gone => {
                    return Err(unsupported(format!(
                        "park: thread {id:x} ended before its lost SIGCHLD could be sent again: \
                         pid={pid}"
                    )))
                }
                Sent::Waits => {
                    return Err(unsupported(format!(
                        "park: thread {id:x} began a sigwait before its lost SIGCHLD could be \
                         sent again, and sigwait would take the signal in place of the handler: \
                         pid={pid}"
                    )))
                }
            }
            self.mark_sent(thread);
            #[cfg(feature = "test-park-order")]
            {
                waits::sent();
                eprintln!("routed: notice sent tid={id}");
            }
        }
        self.news.settle(Notice::Sent);
        #[cfg(feature = "test-park-order")]
        waits::looked(self);
        Ok(())
    }

    /// A parked thread that can run the handler, as far as is known.
    fn asked_itself(&self, thread: ThreadId) -> bool {
        let wait = self.parked.get(&thread);
        wait.is_some_and(|w| w.blocked != Some(true) && w.handler_sp.is_none())
    }

    /// The program ends, or runs another one, while a call for a lost `SIGCHLD` is owed.
    /// Natively that handler call came before.
    pub(super) fn owed_at(&self, what: &str) -> Result<()> {
        let mut owed = self.news.owed.values().flatten().filter(|l| l.overdue());
        let Some(first) = owed
            .next()
            .filter(|_| !self.torn_down && !self.signals.closed())
        else {
            return Ok(());
        };
        let pid = self.id.0.native_id;
        Err(unsupported(match first.sent {
            None => format!(
                "park: {what} before a lost SIGCHLD could be sent again, so its handler call is \
                 missing: pid={pid}"
            ),
            Some(_) => format!(
                "park: {what} before the handler call for a lost SIGCHLD, which was sent again \
                 but whose handler was not seen to begin: pid={pid}"
            ),
        }))
    }

    /// Before each resume of the stopped process, and before a signal is sent again: the check
    /// points on `sigwait` are armed while a call for a lost `SIGCHLD` is owed. Every loss is
    /// found at a stop, so they are there before any send. They are off while a thread that came
    /// there begins its call alone. A new process copies this one's memory, so they are off
    /// during a `fork` too.
    pub(super) fn watch_sigwait(&mut self) -> Result<()> {
        if self.news.owed.is_empty() {
            self.news.sigwait_since.clear();
        }
        let forks = |p: &Pending| matches!(p.kind, ReturnKind::Fork { .. });
        let begins = self.sigwait.as_ref().is_some_and(|s| s.begins.is_some());
        let owed = !self.news.owed.is_empty();
        #[cfg(feature = "test-park-order")]
        let owed = owed || waits::watches();
        let wanted = self.news.routed
            && owed
            && !begins
            && !self.torn_down
            && !self.pending.values().any(forks);
        let Some(stubs) = self.sigwait.as_ref().filter(|s| s.armed != wanted) else {
            return Ok(());
        };
        let sites = match &stubs.sites {
            Ok(sites) => sites.clone(),
            Err(why) => {
                return Err(unsupported(format!(
                    "park: a SIGCHLD was lost, and Umbra cannot see whether a sigwait would take \
                     the one that is sent again: {why}: pid={}",
                    self.id.0.native_id
                )))
            }
        };
        let kind = if wanted { 'Z' } else { 'z' };
        for site in &sites {
            self.rsp.ok(&format!("{kind}0,{site:x},4"))?;
        }
        if let Some(stubs) = self.sigwait.as_mut() {
            stubs.armed = wanted;
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: sigwait watched={wanted}");
        Ok(())
    }

    /// The check point of a `sigwait` stub is here.
    pub(super) fn at_sigwait(&self, pc: u64) -> bool {
        let stubs = self.sigwait.as_ref();
        stubs.is_some_and(|s| s.armed && s.sites.iter().flatten().any(|site| *site == pc))
    }

    /// `thread` is at the `svc` of `sigwait` while a call for a lost `SIGCHLD` is owed. If its set
    /// has `SIGCHLD`, the kernel would give it the signal that is sent again, also one that is
    /// pending on another thread alone.
    ///
    /// Without `SIGCHLD` in the set, or with one that the kernel refuses, the call begins at once.
    /// With it, `can_settle` decides:
    ///
    /// - The program cannot know yet that the child had ended. So natively it can have ended just
    ///   now, and `sigwait` gets the signal. The thread that is owed the call goes first for a
    ///   moment, because that is what happened. It costs nothing if that is wrong.
    /// - The program can know it. Then `sigwait` may not have the signal, and the thread stays here
    ///   until no call is owed. With no window open the run ends if the owed thread is seen to
    ///   block the signal, or if the thread has waited here for as long as an `exec` waits. Beside
    ///   another thread's window that is not checked, and in the thread's own window or on the owed
    ///   thread itself the run ends at once (#650). The reason can name another owed thread
    ///   (#651). With an open cancel request the kernel answers before it looks at the set, so that
    ///   is asked before the run ends, and before the thread waits for a window.
    pub(super) fn sigwait_comes(&mut self, thread: ThreadId, regs: RegisterSet) -> Result<()> {
        let owed = !self.news.owed.is_empty();
        #[cfg(feature = "test-park-order")]
        let owed = owed || waits::watches();
        if !owed {
            // The next resume takes the check point away. If a loss is found before that, the
            // thread comes here again.
            return self.continue_absorbed();
        }
        let number = get(&regs, 16)?;
        let waits = matches!(number, 330 | 422);
        let set = match waits {
            true => self.sigwait_set(get(&regs, 0)?),
            false => None,
        };
        let Some(set) = set.filter(|set| set & CHILD != 0) else {
            return self.begins_alone(thread, regs, How::Plain);
        };
        let settles = self.can_settle();
        if settles && self.sigwait_may_take(thread)? {
            return self.begins_alone(thread, regs, How::Takes(set == CHILD));
        }
        if self.news.owed.is_empty() {
            return self.continue_absorbed();
        }
        let (id, pid) = (thread.0.native_id, self.id.0.native_id);
        let own = self.news.owed.get(&thread).and_then(|l| l.first());
        let owed = *self.news.owed.keys().next().unwrap();
        let ends = |why: &str| {
            Some(format!(
                "park: thread {id:x} began a sigwait, which would take the lost SIGCHLD that is \
                 sent again to thread {:x}, and {why}: pid={pid}",
                owed.0.native_id
            ))
        };
        let window = self.pending.values().next().map(|p| p.thread);
        let mut why = match own.filter(|_| !settles).map(|loss| loss.sent) {
            Some(None) => Some(format!(
                "park: thread {id:x} began a sigwait before its lost SIGCHLD could be sent again, \
                 and sigwait would take the signal in place of the handler: pid={pid}"
            )),
            Some(Some(_)) => Some(format!(
                "park: thread {id:x} began a sigwait before the handler call for a lost SIGCHLD, \
                 and sigwait would take the signal that was sent again: pid={pid}"
            )),
            None if window == Some(thread) => {
                ends("the handler call there cannot come during this thread's own call")
            }
            None => None,
        };
        if why.is_none() && window.is_none() {
            if !settles && self.blocks_owed()?.is_some() {
                why = ends("that thread blocks the signal");
            }
            let now = crate::clock::now();
            let since = *self.news.sigwait_since.entry(thread).or_insert(now);
            if why.is_none() && now >= since + STOP_BUDGET {
                why = ends(&format!(
                    "the handler call there did not begin within {:.1} s",
                    STOP_BUDGET.as_secs_f64()
                ));
            }
            #[cfg(feature = "test-park-order")]
            if since == now {
                waits::at_sigwait(self);
                waits::interrupts(self, thread);
            }
        }
        if number == 330 && (why.is_some() || window.is_some()) {
            return self.begins_alone(thread, regs, How::Asks(why));
        }
        self.sigwait_stays(thread, why)
    }

    /// `thread` stays at the check point, or the run ends and says `why`.
    pub(super) fn sigwait_stays(&mut self, thread: ThreadId, why: Option<String>) -> Result<()> {
        if let Some(why) = why {
            return Err(unsupported(why));
        }
        let beside = !self.pending.is_empty() && self.handler_call.is_none();
        if beside && self.news.apart.contains_key(&thread) {
            // As for a traced call: it is held until the open call has returned.
            self.news.apart.insert(thread, true);
        }
        // It traps here again.
        self.continue_absorbed()
    }

    /// Whether the program cannot know yet that a lost `SIGCHLD` had come: no child for whose end
    /// one of them can stand is collected. For the program each of these children can still have
    /// ended a moment ago. A signal that the program sent itself stands for no child.
    ///
    /// These have to be the children of the lost signal itself. Another child that has ended and is
    /// still there says nothing about it.
    pub(super) fn can_settle(&self) -> bool {
        let parent = self.id.0.native_id;
        let there = |end: u64| {
            let mut ended = self.news.ended.iter();
            ended
                .find(|(order, _)| *order == end)
                .is_some_and(|(_, c)| {
                    matches!(lookup(c.0), Lookup::Found { status: SZOMB, start, ppid }
                    if Some(start) == c.1 && ppid as u64 == parent)
                })
        };
        let mut owed = self.news.owed.values().flatten();
        !self.news.owed.is_empty()
            && owed.all(|l| l.ends.0 < l.ends.1 && (l.ends.0 + 1..=l.covers).all(there))
    }

    /// The `sigwait` of `thread` may have a signal that is owed. Whether its call begins now: the
    /// signal is pending, and the threads that are owed it had their chance to take it before.
    fn sigwait_may_take(&mut self, thread: ThreadId) -> Result<bool> {
        const CHANCE: Duration = Duration::from_secs(1);
        if !self.news.lost.is_empty() {
            self.send_notice()?;
        }
        if !self.news.lost.is_empty() || !self.news.on_way.is_empty() || self.news.owed.is_empty() {
            return Ok(false);
        }
        // One of them has taken it, and its stop is on the way.
        let taken = Record::read(self.id.0.native_id as i32)?.and_then(|r| r.taken());
        if taken.is_some_and(|n| ![0, libc::SIGTRAP].contains(&n)) {
            return Ok(false);
        }
        if self.news.owed.contains_key(&thread)
            || !self.pending.is_empty()
            || self.blocks_owed()?.is_some()
        {
            return Ok(true);
        }
        let now = crate::clock::now();
        let since = self.news.sigwait_since.get(&thread);
        Ok(since.is_some_and(|since| now >= *since + CHANCE))
    }

    /// The set of a `sigwait` that is about to begin, if it can be read.
    pub(super) fn sigwait_set(&self, given: u64) -> Option<u32> {
        let mut set = [0; 4];
        let read = given != 0 && self.task.read(given, &mut set).is_ok();
        read.then(|| u32::from_ne_bytes(set))
    }

    /// `thread` makes its call from its own place, with every other thread held until the call has
    /// begun. It ends at the next stop: that of this one step, or of this platform's interrupt if
    /// the call sleeps, or any other one that comes first.
    fn begins_alone(&mut self, thread: ThreadId, own: RegisterSet, how: How) -> Result<()> {
        if matches!(how, How::Asks(_)) {
            let mut regs = own.clone();
            set(&mut regs, 0, 0)?;
            self.set_regs(thread, &regs)?;
        } else {
            self.news.sigwait_since.remove(&thread);
            #[cfg(feature = "test-park-order")]
            waits::interrupts(self, thread);
        }
        let begins = Begins { thread, own, how };
        self.sigwait.as_mut().unwrap().begins = Some(begins);
        self.returned_syscall = None;
        self.stopped = false;
        self.go(&format!("vCont;s:{:x}", thread.0.native_id))
    }

    pub(super) fn begins_sigwait(&self) -> bool {
        self.sigwait.as_ref().is_some_and(|s| s.begins.is_some())
    }

    /// Whether what was decided for that call still holds. The resume itself can find one more loss.
    pub(super) fn begins_now(&self) -> bool {
        let begins = self.sigwait.as_ref().and_then(|s| s.begins.as_ref());
        let takes = begins.is_some_and(|b| matches!(b.how, How::Takes(_)));
        !takes || self.news.lost.is_empty() && self.can_settle()
    }

    /// Something else comes first. The thread is still at the check point, and comes there again.
    pub(super) fn begins_later(&mut self) -> Result<()> {
        let begins = self.sigwait.as_mut().and_then(|s| s.begins.take());
        if let Some(b) = begins.filter(|b| matches!(b.how, How::Asks(_))) {
            let marked = std::mem::replace(&mut self.stopped, true);
            let back = self.set_regs(b.thread, &b.own);
            self.stopped = marked;
            back?;
        }
        Ok(())
    }

    /// Each stop of the running image comes here first, before its registers are used. If a call
    /// began alone, this says how far it is, and the other threads go on from here.
    pub(super) fn sigwait_began(
        &mut self,
        stopped: ThreadId,
        signal: i32,
    ) -> Result<Option<Began>> {
        let Some(b) = self.sigwait.as_mut().and_then(|s| s.begins.take()) else {
            return Ok(None);
        };
        let mut began = Began {
            over: false,
            back: false,
            asked: None,
            took: false,
        };
        // A thread that has ended has no registers.
        if b.thread != stopped && gone(self.id.0.native_id as i32, b.thread)? {
            return Ok(Some(began));
        }
        let now = self.regs(b.thread)?;
        let (site, given, answer) = (get(&b.own, PC)?, get(&b.own, 0)?, get(&b.own, 1)?);
        let (after, first) = (get(&now, PC)? == site + 4, get(&now, 0)?);
        began.over = after && b.thread == stopped && signal == libc::SIGTRAP;
        #[cfg(feature = "test-park-order")]
        if after && !matches!(b.how, How::Asks(_)) {
            eprintln!("routed: sigwait began alone tid={}", b.thread.0.native_id);
            waits::set_changes(self, given);
        }
        match b.how {
            How::Plain => {}
            How::Asks(_) if after && first == libc::EINTR as u64 => {
                self.news.sigwait_since.remove(&b.thread);
            }
            How::Asks(why) => {
                self.set_regs(b.thread, &b.own)?;
                (began.asked, began.back) = (Some(why), b.thread == stopped);
            }
            // It has returned if its answer is in place of its first argument. With `EFAULT` the
            // kernel took a signal that it could not store: the set could be read.
            How::Takes(only) if after && first != given => {
                let mut number = [0; 4];
                let stored =
                    first == 0 && answer != 0 && self.task.read(answer, &mut number).is_ok();
                began.took = match first {
                    0 if stored => i32::from_ne_bytes(number) == libc::SIGCHLD,
                    0 | FAULT if only => true,
                    0 | FAULT => {
                        return Err(unsupported(format!(
                            "park: thread {:x} began a sigwait for more signals than SIGCHLD, \
                             and it did not store which one it took. Umbra cannot tell whether \
                             that was a lost SIGCHLD: pid={}",
                            b.thread.0.native_id, self.id.0.native_id
                        )))
                    }
                    _ => false,
                };
            }
            How::Takes(_) => {}
        }
        Ok(Some(began))
    }

    /// The call that began alone took a `SIGCHLD`. The kernel gives the one of the first thread
    /// that has it pending.
    pub(super) fn sigwait_took(&mut self) {
        let mut ids = vec![0; 8192];
        let bytes = thread_list(self.id.0.native_id as i32, &mut ids);
        let order = |t: &&ThreadId| {
            let known = &ids[..bytes / 8];
            let at = known.iter().position(|id| *id == t.0.native_id);
            at.unwrap_or(usize::MAX)
        };
        if let Some(thread) = self.news.sent.iter().min_by_key(order).copied() {
            self.news.taken_by_sigwait(thread);
        }
        self.news.details_over();
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: sigwait took the lost signal");
    }

    /// The call that began alone sleeps, or its thread has ended. Then no stop comes by itself.
    fn sigwait_began_asleep(&self) -> Result<bool> {
        let Some(b) = self.sigwait.as_ref().and_then(|s| s.begins.as_ref()) else {
            return Ok(false);
        };
        if self.stopped
            || self.torn_down
            || self.news.woken
            || self.wake_deadline.is_some()
            || self.signals.pending()
            || self.signals.closed()
        {
            return Ok(false);
        }
        let pid = self.id.0.native_id as i32;
        if gone(pid, b.thread)? {
            return Ok(true);
        }
        let inside = (get(&b.own, PC)? + 4, get(&b.own, 16)?);
        let Some(hold) = Hold::take(self.task.0)? else {
            return Ok(false);
        };
        let threads = hold.threads();
        let rests = used(pid, b.thread).is_some_and(|(_, rests)| rests);
        hold.release()?;
        let at = threads.into_iter().flatten();
        let mut at = at.filter(|at| at.id == b.thread.0.native_id);
        Ok(rests && at.any(|at| (at.at.pc, at.number) == inside))
    }

    /// At a stop, a thread that is owed a call and is seen to block `SIGCHLD`. A parked one was
    /// asked. Any other one shows it if it ran its own code since the signal was sent: a signal
    /// that it does not block comes first. A signal can be lost at the stop itself, so that has to
    /// show twice in a row.
    fn blocks_owed(&mut self) -> Result<Option<ThreadId>> {
        const TWICE: u32 = 2;
        const SVC: u32 = 0xd400_1001;
        let blocks = |t: &&ThreadId| self.parked.get(t).is_some_and(|w| w.blocked == Some(true));
        if let Some(&thread) = self.news.owed.keys().find(blocks) {
            return Ok(Some(thread));
        }
        let pid = self.id.0.native_id as i32;
        let open = |n: i32| ![0, libc::SIGTRAP].contains(&n);
        if Record::read(pid)?.is_none_or(|r| r.taken().is_some_and(open)) {
            self.news.ran_past.clear();
            return Ok(None);
        }
        let mut found = None;
        for thread in self.news.sent.clone() {
            if self.news.on_way.contains(&thread) || self.parked.contains_key(&thread) {
                continue;
            }
            let time = used(pid, thread).map(|(time, _)| time);
            let rose = matches!(
                (self.news.sent_at.get(&thread), time),
                (Some(Some(before)), Some(now)) if now > *before
            );
            if !rose {
                continue;
            }
            let pc = get(&self.regs(thread)?, PC)?;
            let mut word = [0; 4];
            // An armed check point hides the instruction.
            let own = !self.at_sigwait(pc.wrapping_sub(4))
                && self.task.read(pc.wrapping_sub(4), &mut word).is_ok()
                && u32::from_ne_bytes(word) != SVC;
            let seen = self.news.ran_past.entry(thread).or_insert(0);
            *seen = if own { *seen + 1 } else { 0 };
            if *seen >= TWICE {
                found = Some(thread);
            }
        }
        Ok(found)
    }

    /// `thread` stopped with a `SIGCHLD` that its `sigwait` returns. True: it stands for a lost
    /// one, and natively `sigwait` can have got that. If the program knows that the child had
    /// ended before, then its handler had the call, and the run ends.
    pub(super) fn sigwait_takes(&self, thread: ThreadId) -> Result<bool> {
        if !self.news.owed.contains_key(&thread) || self.can_settle() {
            return Ok(self.news.owed.contains_key(&thread));
        }
        Err(unsupported(format!(
            "park: thread {:x} began a sigwait before the handler call for a lost SIGCHLD, and \
             sigwait took the signal that was sent again: pid={}",
            thread.0.native_id, self.id.0.native_id
        )))
    }

    /// The call for a lost signal begins after its thread has run on.
    fn late_call(&self, thread: ThreadId, loss: &Loss) -> Result<()> {
        let pid = self.id.0.native_id as i32;
        // The kernel gives a signal that every thread blocks to the first one, and merges it with
        // the one that was sent again if that is still pending there.
        let last = self.news.owed[&thread].iter().map(|l| l.ends.1).max();
        let known = loss.sent.map(|(ends, _)| ends).max(last);
        if Some(self.news.ends) > known && first_of(pid) == Some(thread.0.native_id) {
            return Err(unsupported(format!(
                "park: a child ended after a lost SIGCHLD was sent again and before its handler \
                 call. Umbra cannot tell whether that end has a call of its own: pid={pid}"
            )));
        }
        Ok(())
    }

    /// Whether a signal that was sent again for this thread can be pending on it.
    pub(super) fn sent_again(&self, thread: ThreadId) -> bool {
        let owed = self.news.owed.get(&thread);
        owed.is_some_and(|l| l.iter().any(|l| l.sent.is_some()))
    }

    /// Whether the process has not ended. It is this backend's own child or an uncollected
    /// tracee, so its ID cannot be another's. The start time shows it.
    fn runs_still(&self) -> Result<bool> {
        #[cfg(all(test, feature = "test-park-order"))]
        if self.id.0.native_id as i32 >= i32::MAX - 2 {
            return Ok(!self.done);
        }
        match lookup(self.id.0.native_id as i32) {
            Lookup::Found { status, start, .. } => {
                Ok(!self.done && status != SZOMB && Some(start) == self.birth)
            }
            Lookup::Absent => Ok(false),
            Lookup::Error(e) => Err(error("park: SIGCHLD notice", e)),
        }
    }

    /// Send a signal once more that was sent again before.
    fn send_again(&mut self, thread: ThreadId) -> Result<()> {
        let id = thread.0.native_id;
        match self.send_to(thread)? {
            Sent::Yes => {}
            // The end of the thread or of the process is found where it is reported.
            Sent::Gone => return Ok(()),
            Sent::Waits => {
                return Err(unsupported(format!(
                    "park: thread {id:x} began a sigwait before the handler call for a lost \
                     SIGCHLD that was sent again: pid={}",
                    self.id.0.native_id
                )))
            }
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: notice sent once more tid={id}");
        Ok(())
    }

    /// Another thread's call is in the kernel, and only that thread runs, for as long as the call
    /// takes. Natively the owed handler call comes beside it. So after a short time the signal is
    /// sent to its thread, and the hold on that thread alone is ended: it takes the signal before
    /// any code of its own, which is a stop. The call is not touched. An abort is no way: it can
    /// end a call with success that natively goes on waiting (measured).
    ///
    /// Only for a thread that has not run since it took the lost signal. Another one can block
    /// the signal by now, and would run on past the entry that is not armed meanwhile.
    fn wake_owed(&mut self) -> Result<()> {
        const SOON: Duration = Duration::from_millis(20);
        let mut windows = self.pending.values();
        let (Some(window), None) = (windows.next(), windows.next()) else {
            return Ok(());
        };
        let (caller, plain) = (
            window.thread,
            window.waits_for(self.device.is_some()).is_none(),
        );
        if self.stopped
            || !plain
            || self.torn_down
            || self.initial
            || self.frame.is_some()
            || self.handler_call.is_some()
            || self.spawn.is_some()
            || self.script.is_some()
            || self.news.woken
            || self.signals.pending()
            || self.signals.closed()
            || self.wake_deadline.is_some()
        {
            return Ok(());
        }
        let pid = self.id.0.native_id as i32;
        if holds(self.task.0)? != Some(0) || !child_caught(pid)? {
            return Ok(());
        }
        // A signal that another held thread has taken comes first: `tell_behind` says so.
        if Record::read(pid)?.map(|r| r.taken().unwrap_or(0)) != Some(0) {
            return Ok(());
        }
        let owed = |t: &ThreadId| {
            let loss = self.news.owed.get(t).and_then(|l| l.last());
            loss.is_some_and(|l| !l.loose) && *t != caller && !self.parked.contains_key(t)
        };
        let Some(thread) = self.news.lost.iter().copied().find(owed) else {
            return Ok(());
        };
        let now = crate::clock::now();
        if now < *self.news.runs_since.get_or_insert(now) + SOON {
            return Ok(());
        }
        let Some(hold) = Hold::take(self.task.0)? else {
            return Ok(());
        };
        let woken = self.wake_one(thread);
        hold.release().and(woken)
    }

    /// The held threads that can have taken a signal since the open call went on: they used time.
    fn took_beside(&self, caller: ThreadId) -> Vec<ThreadId> {
        let pid = self.id.0.native_id as i32;
        let rose = |(&t, &before): (&ThreadId, &u64)| {
            (t != caller && used(pid, t).is_some_and(|(time, _)| time > before)).then_some(t)
        };
        self.news.before_call.iter().filter_map(rose).collect()
    }

    /// Right before a resume that lets only the thread of an open call run.
    fn times_before_call(&mut self, then: &str) {
        self.news.before_call.clear();
        if self.pending.len() != 1 || then.contains(";S") || !self.news.caught {
            return;
        }
        let Some(runs) = named(then) else {
            return;
        };
        let pid = self.id.0.native_id as i32;
        let mut ids = Vec::new();
        // `sigwait` returns with the signal, so no handler call is owed there.
        let waits = |at: &Held| self.sigwait_call(at.number, at.at.pc, at.first);
        each_thread(self.task.0, |port| {
            ids.extend(held(port).filter(|at| !waits(at)).map(|at| at.id))
        });
        let caller = *self.pending.keys().next().unwrap();
        for native_id in ids {
            let thread = ThreadId(TaskIdentity {
                native_id,
                ..caller.0
            });
            if let Some((time, _)) = used(pid, thread).filter(|_| !runs.contains(&native_id)) {
                self.news.before_call.insert(thread, time);
            }
        }
    }

    /// What waits behind the open call of `caller`, and why: each owed handler call, and each
    /// thread that runs beside that call and came to one of its own. `whole`: why no
    /// thread can run beside it. `took`: the held threads that can have taken a `SIGCHLD` that no
    /// stop shows. `signal`: a held thread has taken some signal.
    pub(super) fn waits_behind(
        &self,
        caller: ThreadId,
        whole: Option<&'static str>,
        took: &[ThreadId],
        signal: bool,
    ) -> Vec<(ThreadId, Behind, &'static str)> {
        let several = took.len() > 1;
        // `earlier`: another call that this thread is owed comes first.
        let why = |t: ThreadId, loss: Option<&Loss>, earlier: bool| match self.parked.get(&t) {
            Some(w) if w.blocked == Some(true) || w.handler_sp.is_some() => None,
            Some(_) => Some("the thread is in a wait for a child"),
            None if whole.is_some() => whole,
            None => Some(match loss {
                None if several => {
                    "it or another held thread took the signal, and Umbra cannot tell which"
                }
                None => "it took the signal, and no stop showed that",
                Some(l) if l.loose => {
                    "the thread has run since it lost the signal and can block it now"
                }
                Some(l) if l.sent.is_some() => {
                    "the signal was sent again, and the thread was held before it took it"
                }
                Some(_) if several && took.contains(&t) => {
                    "it or another held thread took one more signal, and Umbra cannot tell which"
                }
                Some(_) if took.contains(&t) => "it took one more signal, and no stop showed that",
                Some(_) if earlier => "an earlier one of that thread comes first",
                Some(_) if signal => "another held thread has taken a signal that comes first",
                Some(_) => "it could not be woken during that call",
            }),
        };
        let mut waits = Vec::new();
        for (&t, owed) in self.news.owed.iter().filter(|(&t, _)| t != caller) {
            // One whose call is about to begin beside the open call does not wait.
            let begins = self.news.on_way.contains(&t) && self.news.apart.get(&t) == Some(&false);
            for (i, loss) in owed.iter().enumerate().skip(begins as usize) {
                let why = why(t, Some(loss), i > 0);
                waits.extend(why.map(|why| (t, Behind::Owed(loss.number), why)));
            }
        }
        for &t in took.iter().filter(|&&t| t != caller) {
            // Until the thread has run on, one call covers a further signal too.
            let owed = self.news.owed.get(&t).and_then(|l| l.last());
            if owed.is_none_or(|l| l.ran) {
                let why = why(t, None, owed.is_some());
                waits.extend(why.map(|why| (t, Behind::Unseen, why)));
            }
        }
        let own = self.news.apart.iter().filter(|a| *a.1);
        waits.extend(own.map(|a| (*a.0, Behind::Own, "")));
        waits
    }

    /// Whether this still waits: the owed call has not begun.
    fn still_owed(&self, thread: ThreadId, what: Behind) -> bool {
        let owed = self.news.owed.get(&thread);
        match what {
            Behind::Owed(n) => owed.is_some_and(|l| l.iter().any(|l| l.number == n)),
            Behind::Unseen | Behind::Own => false,
        }
    }

    /// Those of `waits` that have waited behind the open call of `caller` for longer than a moment
    /// and were not told yet. Each is told once.
    pub(super) fn due_notices(
        &mut self,
        caller: ThreadId,
        waits: Vec<(ThreadId, Behind, &'static str)>,
    ) -> Vec<(ThreadId, Behind, &'static str)> {
        const TOLD_AFTER: Duration = Duration::from_secs(1);
        let now = crate::clock::now();
        let mut behind = std::mem::take(&mut self.news.behind);
        behind.retain(|&(t, what), (at, _, told)| {
            let known = waits.iter().any(|w| (w.0, w.1) == (t, what));
            // A told one stays until that owed call has begun.
            known && *at == caller || *told && self.still_owed(t, what)
        });
        let mut due = Vec::new();
        for wait in waits {
            let entry = behind.entry((wait.0, wait.1));
            let (_, since, told) = entry.or_insert((caller, now, false));
            if !*told && now >= *since + TOLD_AFTER {
                *told = true;
                due.push(wait);
            }
        }
        self.news.behind = behind;
        due
    }

    /// An owed call that waits behind another thread's open call for longer than a moment is
    /// told once, so that a program that waits for ever this way says why.
    fn tell_behind(&mut self) {
        if self.stopped || self.torn_down {
            return;
        }
        let Some(window) = self.pending.values().next() else {
            let mut behind = std::mem::take(&mut self.news.behind);
            behind.retain(|&(t, what), (_, _, told)| *told && self.still_owed(t, what));
            self.news.behind = behind;
            return;
        };
        let caller = window.thread;
        let whole = match self.handler_call {
            Some(_) => Some(IN_HANDLER),
            None => window.waits_for(self.device.is_some()),
        };
        let pid = self.id.0.native_id as i32;
        let taken = Record::read(pid).ok().flatten().and_then(|r| r.taken());
        let took = match taken {
            Some(libc::SIGCHLD) => self.took_beside(caller),
            _ => Vec::new(),
        };
        let signal = taken.is_some_and(|n| n != 0);
        let waits = self.waits_behind(caller, whole, &took, signal);
        let several = took.len() > 1;
        for (thread, what, why) in self.due_notices(caller, waits) {
            let mut number = None;
            each_thread(self.task.0, |port| {
                let at = held(port).filter(|at| at.id == caller.0.native_id);
                number = number.or(at.map(|at| at.number));
            });
            let name = crate::abi::TRACED_STUBS
                .iter()
                .find(|(_, n, _)| Some(*n) == number)
                .map_or("file", |(name, _, _)| name.trim_start_matches('_'));
            let (id, other) = (thread.0.native_id, caller.0.native_id);
            if what == Behind::Own {
                eprintln!(
                    "umbra-platform-macos: thread {id:x} runs beside the {name} call of thread \
                     {other:x} for its SIGCHLD handler, and a call of its own waits until that \
                     one returns (#646): pid={pid}"
                );
            } else {
                let is = match several && what == Behind::Unseen {
                    true => "may be",
                    false => "is",
                };
                let owed = self.news.owed.get(&thread).and_then(|l| l.first());
                let first = owed.is_none_or(|l| what == Behind::Owed(l.number));
                let a = if first { "a" } else { "one more" };
                eprintln!(
                    "umbra-platform-macos: thread {id:x} {is} owed {a} SIGCHLD handler call, which \
                     waits until the {name} call of thread {other:x} returns: {why} (#646): pid={pid}"
                );
            }
            #[cfg(feature = "test-park-order")]
            waits::told_behind(self);
        }
    }

    fn wake_one(&mut self, thread: ThreadId) -> Result<()> {
        let id = thread.0.native_id;
        match self.send_now(thread, libc::SIGCHLD)? {
            Sent::Yes => {}
            // Its end is found where it is reported.
            Sent::Gone => return Ok(()),
            Sent::Waits => {
                return Err(unsupported(format!(
                "park: thread {id:x} began a sigwait before its lost SIGCHLD could be sent again, \
                 and sigwait would take the signal in place of the handler: pid={}",
                self.id.0.native_id
            )))
            }
        }
        self.mark_sent(thread);
        self.news.sent_at.insert(thread, None);
        self.news.settle(Notice::Sent);
        self.lift(thread)?;
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: notice sent beside a call tid={id}");
        Ok(())
    }

    /// End the hold on one thread that has a signal to take, while the process is held. It takes
    /// the signal before any code of its own, and the helper reports that stop.
    fn lift(&mut self, thread: ThreadId) -> Result<()> {
        let id = thread.0.native_id;
        let mut lifted = None;
        each_thread(self.task.0, |port| {
            if held(port).is_some_and(|at| at.id == id) {
                // SAFETY: a right to a thread of this backend's own tracee, which the helper
                // holds once. At its next stop the helper finds it running, as after its own.
                #[allow(deprecated)]
                let rc = unsafe { mach2::thread_act::thread_resume(port) };
                lifted = Some(rc);
            }
        });
        if lifted != Some(0) && self.runs_still()? {
            return Err(unsupported(format!(
                "park: thread {id:x} could not be woken for its lost SIGCHLD beside another \
                 thread's call: pid={} result={lifted:?}",
                self.id.0.native_id
            )));
        }
        #[cfg(feature = "test-park-order")]
        eprintln!("routed: thread woken beside a call tid={id}");
        Ok(())
    }

    /// This thread took `SIGCHLD` while another thread's call is in the kernel. Arm the entry of
    /// that call again, so that this thread can run the handler. The return gate stays.
    pub(super) fn runs_beside(&mut self, thread: ThreadId) -> Result<bool> {
        let mut windows = self.pending.values();
        let (Some(window), None) = (windows.next(), windows.next()) else {
            return Ok(false);
        };
        if window.thread == thread
            || window.waits_for(self.device.is_some()).is_some()
            || self.parked.contains_key(&thread)
            || self.torn_down
            || self.signals.closed()
            || self.handler_call.is_some()
            || self.spawn.is_some()
            || self.news.woken
            || !child_caught(self.id.0.native_id as i32)?
        {
            return Ok(false);
        }
        // The call has not begun yet, or begins again: it would stop at its own armed entry.
        let (caller, entry) = (window.thread, window.entry);
        if get(&self.regs(caller)?, PC)? == entry {
            return Ok(false);
        }
        let window = &self.pending[&caller];
        if self.news.apart.is_empty() {
            let (entry, breakpoint) = (window.entry, window.entry_breakpoint.clone());
            self.install_breakpoint(entry, breakpoint)?;
        }
        self.news.beside(thread);
        Ok(true)
    }

    /// A thread that runs beside another one's call came to a call of its own. One window is
    /// open at a time, so it is held there, and stops there again when it runs next.
    pub(super) fn waits_beside(&mut self, thread: ThreadId, pc: u64) -> bool {
        let waits = self.news.apart.contains_key(&thread)
            && !self.pending.is_empty()
            && !self.pending.contains_key(&thread)
            && self.breaks.contains_key(&pc);
        if waits {
            self.news.apart.insert(thread, true);
        }
        waits
    }

    /// The open call was interrupted and begins again, at an entry that is armed for the threads
    /// beside it. Dispatched, it would be a second call.
    pub(super) fn begins_again(&self, thread: ThreadId, pc: u64) -> Result<()> {
        let window = self.pending.get(&thread);
        if self.news.apart.is_empty()
            || !window.is_some_and(|p| {
                p.entry == pc && p.forwarded.is_none() && matches!(p.kind, ReturnKind::Syscall)
            })
        {
            return Ok(());
        }
        Err(unsupported(format!(
            "park: the call of thread {:x} was interrupted and begins again while another thread \
             runs its SIGCHLD handler beside it (#646): pid={}",
            thread.0.native_id, self.id.0.native_id
        )))
    }

    /// The threads that run with the open call.
    pub(super) fn beside_call(&self, caller: ThreadId) -> Vec<ThreadId> {
        // While one of them asks for the handler, the others wait for the answer.
        if !self.pending.contains_key(&caller) || self.news.aside.is_some() {
            return Vec::new();
        }
        let apart = self.news.apart.iter();
        let runs = apart.filter(|(&t, &waits)| !waits && t != caller);
        runs.map(|(&t, _)| t).collect()
    }

    /// The call returned. Whether its entry is armed already.
    pub(super) fn ends_apart(&mut self) -> bool {
        self.news.aside.is_none() && !std::mem::take(&mut self.news.apart).is_empty()
    }

    fn mark_sent(&mut self, thread: ThreadId) {
        self.news.lost.remove(&thread);
        self.news.sent.insert(thread);
        self.news.checks = 0;
        // One at a time: the kernel would merge two.
        let known = self.news.ends;
        if let Some(loss) = self.news.owed.get_mut(&thread).and_then(|l| l.first_mut()) {
            loss.sent = Some((known, false));
        }
    }

    /// The process runs, and a signal that was sent again is still owed. Its thread used CPU time
    /// since the send, so that signal can be lost again, and only a stop finds that. If none comes
    /// for a short time, the process is held for a moment and the signal is sent once more. The
    /// hold is no signal: with an open one, as this platform's interrupt is, the thread wakes for
    /// the send and sleeps again with the signal pending (measured). If only that thread runs, it
    /// had to take the signal first: when it rests and the kernel shows none, there is nothing to
    /// wait for. A thread that runs on with the signal blocked is checked less often each time.
    fn check_sent(&mut self) -> Result<()> {
        const SOON: Duration = Duration::from_millis(20);
        const SELDOM: Duration = Duration::from_secs(1);
        if self.stopped
            || self.news.sent.is_empty()
            || self.torn_down
            || self.initial
            || self.frame.is_some()
            || !self.can_ask()
            || self.signals.pending()
            || self.signals.closed()
            || self.wake_deadline.is_some()
            || holds(self.task.0)? != Some(0)
        {
            return Ok(());
        }
        let pid = self.id.0.native_id as i32;
        // A signal that was taken has its own stop on the way.
        let shown = |r: Record| r.taken().is_some_and(|n| n != 0);
        if !Record::read(pid)?.is_some_and(|r| !shown(r)) {
            return Ok(());
        }
        let now = crate::clock::now();
        let since = *self.news.runs_since.get_or_insert(now);
        let wait = (SOON * (1 << self.news.checks.min(6))).min(SELDOM);
        let is_due = |&thread: &ThreadId| {
            if self.news.on_way.contains(&thread) || self.parked.contains_key(&thread) {
                return false;
            }
            let Some((time, rests)) = used(pid, thread) else {
                return false;
            };
            let rose = self
                .news
                .sent_at
                .get(&thread)
                .is_some_and(|at| *at != Some(time));
            rose && (now >= since + wait || rests && self.news.runs_alone == Some(thread))
        };
        let due: Vec<_> = self.news.sent.iter().copied().filter(is_due).collect();
        if due.is_empty() {
            return Ok(());
        }
        let Some(hold) = Hold::take(self.task.0)? else {
            return Ok(());
        };
        #[cfg(feature = "test-park-order")]
        waits::checked(self.news.runs_alone.is_some());
        self.news.checks += 1;
        self.news.runs_since = None;
        self.news.runs_alone = None;
        let sent = self.check_held(due);
        hold.release().and(sent)
    }
    fn check_held(&mut self, due: Vec<ThreadId>) -> Result<()> {
        let start = crate::clock::now();
        let limit = self.limit(start);
        for thread in due {
            // At rest first: then a signal that it took shows in the record.
            self.time(thread, start, limit)?;
            let record = Record::read(self.id.0.native_id as i32)?;
            if !record.is_some_and(|r| r.taken().is_none_or(|n| n == 0)) {
                return Ok(());
            }
            self.send_again(thread)?;
        }
        Ok(())
    }

    /// A stop came after a lost signal was sent again, and its handler has not begun. If a resume
    /// answered that one with nothing too, it is not pending any more. The kernel shows nobody
    /// what is pending on a thread, but it merges a signal with one that is still pending. So
    /// send it again: that changes nothing, or it pays the second loss as the first. A thread
    /// that used no time since the last send took nothing, and the send would wake it.
    fn send_once_more(&mut self, start: Instant, limit: Instant) -> Result<()> {
        if self.frame.is_some() || self.torn_down || self.signals.closed() {
            return Ok(());
        }
        // A signal that was taken and has no answer yet comes first: it can be this one.
        let record = Record::read(self.id.0.native_id as i32)?;
        let open = |n| ![0, libc::SIGTRAP].contains(&n);
        if !record.is_some_and(|r| r.caught() && !r.taken().is_some_and(open)) {
            return Ok(());
        }
        for thread in self.news.sent.clone() {
            let owed = self.news.owed.get(&thread).and_then(|l| l.first());
            let stopped = owed.is_some_and(|l| l.sent.is_some_and(|(_, stop)| stop));
            // A parked thread is sent one only if it blocks it, so it cannot take it.
            if !stopped || self.news.on_way.contains(&thread) || self.parked.contains_key(&thread) {
                continue;
            }
            let time = self.time(thread, start, limit)?;
            if self.news.sent_at.get(&thread) == Some(&time) {
                continue;
            }
            self.send_again(thread)?;
        }
        Ok(())
    }

    /// Send `SIGCHLD` to one thread of the process, which is stopped or held. If the thread
    /// blocks it, it stays pending there, as the kernel's own does. A thread that waits in the
    /// kernel takes it now, so this returns when the thread is at rest: the kernel's record then
    /// shows a taken signal to the look before the resume, which gives it. Everything that sends
    /// a lost signal again comes through here.
    fn send_to(&mut self, thread: ThreadId) -> Result<Sent> {
        let sent = self.send_now(thread, libc::SIGCHLD)?;
        if matches!(sent, Sent::Yes) {
            let start = crate::clock::now();
            let time = self.time(thread, start, self.limit(start))?;
            // Beside an open signal the thread can sleep again with this one pending. Its time
            // says nothing then, so the running process is checked.
            let record = Record::read(self.id.0.native_id as i32)?;
            // A `SIGCHLD` is this thread's own, unless the stop itself is one.
            let child = self.news.signal != libc::SIGCHLD;
            let open = record.and_then(|r| r.taken()).is_some_and(|n| {
                ![0, libc::SIGTRAP].contains(&n) && !(child && n == libc::SIGCHLD)
            });
            self.news.sent_at.insert(thread, time.filter(|_| !open));
        }
        Ok(sent)
    }
    fn send_now(&self, thread: ThreadId, signal: i32) -> Result<Sent> {
        const PTHREAD_KILL: i32 = 328; // SYS___pthread_kill, which takes a thread's port
        #[cfg(all(test, feature = "test-park-order"))]
        if self.id.0.native_id as i32 >= i32::MAX - 2 {
            TOLD.with(|told| told.borrow_mut().push(thread.0.native_id));
            return Ok(Sent::Yes);
        }
        let mut sent = Ok(Sent::Gone);
        let listed = each_thread(self.task.0, |port| {
            let Some(at) = held(port) else { return };
            if at.id != thread.0.native_id {
                return;
            }
            let waits = signal == libc::SIGCHLD && self.sigwait_call(at.number, at.at.pc, at.first);
            if waits && !self.can_settle() {
                sent = Ok(Sent::Waits);
                return;
            }
            // SAFETY: the port of a live thread of this backend's own tracee.
            #[allow(deprecated)]
            let rc = unsafe { libc::syscall(PTHREAD_KILL, port, signal) };
            sent = if rc == 0 {
                Ok(Sent::Yes)
            } else {
                match std::io::Error::last_os_error() {
                    e if e.raw_os_error() == Some(libc::ESRCH) => Ok(Sent::Gone),
                    e => Err(error("park: signal that is sent again", e)),
                }
            };
        });
        if !listed && self.runs_still()? {
            return Err(unsupported(format!(
                "park: thread list unavailable for signal {signal}: pid={}",
                self.id.0.native_id
            )));
        }
        sent
    }
}

/// The check points on the library's `sigwait` stubs. They are armed only while a call for a lost
/// `SIGCHLD` is owed: `sigwait` would take the signal that is sent again, without a stop.
///
/// Each is on the `svc` itself, so every way there meets it, also the return of a signal handler
/// that interrupted the stub. A thread that may go on makes its call there too: the check points
/// are taken away, and every other thread is held until that call has begun. So nobody else can
/// pass them or change its set, and nothing of the thread is changed.
pub(super) struct SigwaitStubs {
    /// Each `svc`, or why it was not found.
    sites: std::result::Result<Vec<u64>, String>,
    armed: bool,
    begins: Option<Begins>,
}
/// The thread that runs alone from a check point until its call has begun.
struct Begins {
    thread: ThreadId,
    /// Its registers at the `svc`.
    own: RegisterSet,
    how: How,
}
enum How {
    /// Its set does not have `SIGCHLD`, or the kernel refuses it.
    Plain,
    /// It may take the signal that is owed. True: its set has no other signal.
    Takes(bool),
    /// The call is made with no set. The kernel looks for a cancel request first, and only then
    /// at the set. So `EINTR` is the thread's own answer, and any other one says that there is no
    /// request. Then the run ends for this reason, or the thread stays.
    Asks(Option<String>),
}
/// What a stop shows of the call that began alone.
pub(super) struct Began {
    /// The stop is the end of that one step.
    pub(super) over: bool,
    /// The registers of the thread that stopped were put back.
    pub(super) back: bool,
    /// It asked for a cancel request, and there is none: what comes now.
    pub(super) asked: Option<Option<String>>,
    /// It took a `SIGCHLD`.
    pub(super) took: bool,
}
impl SigwaitStubs {
    pub(super) fn find() -> Self {
        Self {
            sites: Self::sites().map_err(|e| e.context),
            armed: false,
            begins: None,
        }
    }
    fn sites() -> Result<Vec<u64>> {
        let mut sites = vec![super::traced_stub_site("__sigwait", 330)?];
        // This one has another name on some systems. What has no name, no code can call.
        for name in ["____sigwait_nocancel", "__sigwait_nocancel"] {
            match super::traced_stub_site(name, 422) {
                Ok(site) => sites.push(site),
                Err(e) if e.context.starts_with("missing ") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(sites)
    }
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn found(&self) -> std::result::Result<usize, String> {
        self.sites.as_ref().map(Vec::len).map_err(Clone::clone)
    }
    /// The places that are armed now.
    pub(super) fn armed(&self) -> Vec<u64> {
        let sites = self.sites.iter().flatten().filter(|_| self.armed);
        sites.copied().collect()
    }
}

/// What became of a signal for one thread.
enum Sent {
    Yes,
    /// The thread has ended.
    Gone,
    /// It is in `sigwait`, which would take a signal that the handler had natively. Nothing was
    /// sent.
    Waits,
}

/// `SIGCHLD` in a signal mask.
const CHILD: u32 = 1 << (libc::SIGCHLD - 1);
/// `EFAULT` as a register shows it.
const FAULT: u64 = libc::EFAULT as u64;

/// The answer also cleared the signal's number in the kernel, so it cannot be sent again.
fn lost(pid: u64) -> UmbraError {
    unsupported(format!(
        "park: a parked thread took a signal just as another thread's stop was answered, so \
         the signal is lost: pid={pid}"
    ))
}

fn answered(regs: &RegisterSet) -> Result<bool> {
    Ok(matches!(
        abi::outcome(regs)?,
        OperationOutcome::Success { return_value: 0 }
    ))
}

impl MacosTraceBackend {
    /// The unreaped children a `wait4` pid names. A group is refused later: a child
    /// can change its group unseen.
    pub(super) fn waitable(&self, parent: usize, wanted: i32) -> Vec<usize> {
        let named = |s: &Session| wanted <= 0 || s.id.0.native_id == wanted as u64;
        (0..self.sessions.len())
            .filter(|&i| {
                let s = &self.sessions[i];
                s.parent == Some(parent) && !s.reaped && named(s)
            })
            .collect()
    }

    /// Whether a named child has ended in the kernel, with its report still to come.
    pub(super) fn report_due(&mut self, children: &[usize]) -> Result<bool> {
        for &i in children {
            let child = &mut self.sessions[i];
            if child.stopped || child.done || child.wake_deadline.is_some() {
                continue;
            }
            #[cfg(feature = "test-park-order")]
            let deferred = (i == 1).then(|| fixture::EXIT.take()).flatten();
            #[cfg(not(feature = "test-park-order"))]
            let deferred = None;
            #[cfg(feature = "test-park-order")]
            rsp::HOLD_EXIT.set(waits::hides(i));
            let report = match deferred {
                Some(reply) => Some(reply),
                None => child.rsp.poll_exit()?,
            };
            #[cfg(feature = "test-park-order")]
            rsp::HOLD_EXIT.set(false);
            if let Some(reply) = report {
                self.stop(i, reply, false)?;
            }
        }
        if children.iter().any(|&i| self.sessions[i].done) {
            return Ok(false);
        }
        let mut due = false;
        for &i in children {
            due |= self.see_end(i)?;
        }
        Ok(due)
    }

    /// After a child ended or was collected: which waits can the kernel answer?
    pub(super) fn refresh_waits(&mut self, parent: usize) -> Result<()> {
        let waits = self.sessions[parent].parked.iter();
        for (thread, wanted) in waits.map(|(&t, w)| (t, w.wanted)).collect::<Vec<_>>() {
            let named = self.waitable(parent, wanted);
            let ready = named.is_empty() || named.iter().any(|&i| self.sessions[i].done);
            self.sessions[parent].parked.get_mut(&thread).unwrap().ready = ready;
        }
        Ok(())
    }

    /// A child's exit report. A parked wait it completes delivers its notice.
    pub(super) fn child_ended(&mut self, child: usize) -> Result<()> {
        let index = self.sessions[child].parent.unwrap();
        if !self.routed_group {
            let waits = self.sessions[index].parked.values_mut();
            waits
                .filter(|w| w.child == child)
                .for_each(|w| w.ready = true);
            return Ok(());
        }
        #[cfg(feature = "test-park-order")]
        waits::REPORTED_END.store(true, std::sync::atomic::Ordering::SeqCst);
        self.refresh_waits(index)?;
        self.see_end(child)?;
        let told = self.sessions[child].news.told;
        let parent = &mut self.sessions[index];
        // This end has a signal of its own, which can be on any thread.
        parent.news.clear.clear();
        let ready = parent.parked.values().any(|w| w.ready);
        // With every thread parked there is no resume packet to produce a
        // signal stop. Use the recorded exit instead.
        let alone = !told
            && !ready
            && parent.stopped
            && !parent.parked.is_empty()
            && parent.can_wake()
            && {
                #[cfg(feature = "test-park-order")]
                if case("park-resume") {
                    mark!("routed: resume {} probe", parent.rsp.id);
                }
                parent.sibling_actions(None)?.is_none()
            };
        let pid = parent.id.0.native_id as i32;
        let caught = if alone {
            child_action(pid)?
        } else {
            child_caught(pid)?
        };
        if !caught {
            // A handler installed later gets no call for this end.
            self.sessions[child].news.told = true;
            self.sessions[index].news.details_over();
        } else if !told && (ready || alone) {
            if parent.news.notice == Notice::None {
                parent.news.notice = Notice::Due;
            }
            if alone {
                parent.continue_run()?;
            }
        }
        Ok(())
    }

    /// The check point of `one_wait_sigwait`: child 1's exit report is read now.
    #[cfg(feature = "test-park-order")]
    pub(super) fn report_at_entry(&mut self, parent: usize) -> Result<()> {
        if parent != 0 || !waits::reports(&self.sessions) {
            return Ok(());
        }
        self.read_report()
    }

    /// Read child 1's exit report now.
    #[cfg(feature = "test-park-order")]
    pub(super) fn read_report(&mut self) -> Result<()> {
        let failed = |why: String| unsupported(format!("check point report: child 1 {why}"));
        let report = self.sessions[1].rsp.poll(waits::LIMIT);
        let report = report
            .map_err(|e| failed(format!("cannot be read: {e}")))?
            .ok_or_else(|| failed("does not end".into()))?;
        // The child makes no traced call and gets no signal before it ends.
        if !report.starts_with(['W', 'X']) {
            return Err(failed(format!("sent another packet first: {report}")));
        }
        self.stop(1, report, false)
            .map_err(|e| failed(format!("has a report that is refused: {e}")))
    }

    /// Whether `child` has ended and waits for its parent, as the kernel shows it.
    /// The first sight records its details, while they are there to read.
    pub(super) fn see_end(&mut self, child: usize) -> Result<bool> {
        let c = &self.sessions[child];
        let (Some(parent), None) = (c.parent, c.news.end) else {
            return Ok(c.news.end.is_some());
        };
        let pid = c.id.0.native_id as i32;
        match lookup(pid) {
            Lookup::Found {
                status: SZOMB,
                start,
                ppid,
            } if Some(start) == c.birth && ppid as u64 == self.sessions[parent].id.0.native_id => {
                self.know_children(parent);
                self.sessions[parent].look_at_ends()?;
                self.know_ends(parent);
                Ok(self.sessions[child].news.end.is_some())
            }
            // Still running, not handed back yet, or collected already.
            Lookup::Found { .. } | Lookup::Absent => Ok(false),
            Lookup::Error(e) => Err(error("child record", e)),
        }
    }

    /// Tell a process which of its children can still end, for its own look at them.
    pub(super) fn know_children(&mut self, parent: usize) {
        let open = |c: &&Session| c.parent == Some(parent) && !c.reaped && c.news.end.is_none();
        let children = self.sessions.iter().filter(open);
        let children = children
            .map(|c| (c.id.0.native_id as i32, c.birth))
            .collect();
        let news = &mut self.sessions[parent].news;
        news.children = children;
        let seen = &news.seen;
        news.children
            .retain(|c| !seen.iter().any(|e| e.child == *c));
    }

    /// Give each child the end that its parent's own look saw.
    fn know_ends(&mut self, parent: usize) {
        for end in std::mem::take(&mut self.sessions[parent].news.seen) {
            let is = |c: &&mut Session| {
                c.parent == Some(parent)
                    && c.news.end.is_none()
                    && (c.id.0.native_id as i32, c.birth) == end.child
            };
            if let Some(c) = self.sessions.iter_mut().find(is) {
                c.news.end = Some((end.order, end.status, end.user));
                c.news.look = end.look;
            }
        }
    }

    /// Record every end the kernel shows now. A wait can collect one whose report
    /// is not in yet.
    pub(super) fn see_ends(&mut self, parent: usize) -> Result<()> {
        for i in 0..self.sessions.len() {
            if self.sessions[i].parent == Some(parent) && !self.sessions[i].reaped {
                self.see_end(i)?;
            }
        }
        Ok(())
    }

    /// The program was told of every end up to now, by `sigwait` or an exec.
    pub(super) fn told_all(&mut self, parent: usize) -> Result<()> {
        self.see_ends(parent)?;
        for s in self
            .sessions
            .iter_mut()
            .filter(|s| s.parent == Some(parent))
        {
            s.news.told |= s.done || s.news.end.is_some();
        }
        // A call that another thread lost before is still to come.
        let news = &mut self.sessions[parent].news;
        if news.notice != Notice::Lost {
            news.notice = Notice::None;
        }
        Ok(())
    }

    /// The kernel drops a blocked, pending `SIGCHLD` when a wait collects the last
    /// child it counts (xnu kern_exit.c, wait4_nocancel). It does not count a child
    /// that still runs under its helper, so it can drop one the program must keep.
    /// The end collected here is the only one.
    pub(super) fn drops_pending(&self, parent: usize) -> Result<bool> {
        let (mut ended, mut running) = (0, false);
        for s in &self.sessions {
            if s.parent == Some(parent) && !s.reaped {
                if s.done {
                    ended += 1;
                } else {
                    running = true;
                }
            }
        }
        let p = &self.sessions[parent];
        Ok(running && ended == 1 && child_caught(p.id.0.native_id as i32)?)
    }

    /// The thread is at the signal trampoline: this handler call has begun, after
    /// the end of every child that has ended by now. Give it the details the kernel
    /// gives when a child ends under its own parent. Here the helper handed the
    /// child back, which the kernel records as CLD_CONTINUED (xnu kern_exit.c).
    pub(super) fn handler_begins(
        &mut self,
        parent: usize,
        thread: ThreadId,
        regs: &RegisterSet,
    ) -> Result<()> {
        const UC_FLAVOR: u64 = 30; // SA_SIGINFO
        const CONTINUED: i32 = 6;
        if get(regs, 2)? != libc::SIGCHLD as u64 {
            return Err(unsupported("park: another signal's handler call"));
        }
        self.see_ends(parent)?;
        let shown = get(regs, 1)? == UC_FLAVOR;
        let info = get(regs, 3)?;
        let mut raw = [0u8; 24];
        (&mut &*self.sessions[parent].task as &mut dyn TraceMemory).read(info, &mut raw)?;
        let word = |at: usize| i32::from_ne_bytes(raw[at..at + 4].try_into().unwrap());
        let order = |i: usize| self.sessions[i].news.end.map(|e| e.0);
        let ended = (0..self.sessions.len())
            .filter(|&i| self.sessions[i].parent == Some(parent) && order(i).is_some());
        let mut ended = ended.collect::<Vec<_>>();
        ended.sort_by_key(|&i| order(i));
        // An exec owes no call for an end before it. But the kernel keeps a blocked signal and
        // the details of the end for the new program.
        let heard = self.sessions[parent].news.heard;
        let mut before = ended.clone();
        before.retain(|&i| order(i) > Some(heard));
        // The child whose end the kernel stored last. A process ID can be used
        // again, so the latest end counts.
        let stored =
            ended.iter().rev().copied().find(|&i| {
                word(8) == CONTINUED && self.sessions[i].id.0.native_id == word(12) as u64
            });
        let ended_all = ended.clone();
        ended.retain(|&i| !self.sessions[i].news.told);
        // One call can cover several ends, as the kernel merges its signals, and names the last.
        // How many there are shows no loss, so nothing is owed after it.
        //
        // The kernel's own details are those of the last end that no call has had. A late call
        // for a lost signal can take ones that natively belong to another call: these are kept.
        let news = &self.sessions[parent].news;
        let loss = news.owed.get(&thread).and_then(|l| l.first()).copied();
        let late = loss.filter(|l| l.ran);
        let expect = match loss.filter(|l| l.others) {
            Some(loss) => self.sessions[parent].same_handler(&loss, get(regs, 0)? & CODE)?,
            None => None,
        };
        let held = stored.and_then(order).or(news.kept);
        let is = |n: u64| ended_all.iter().copied().find(|&i| order(i) == Some(n));
        // Natively another thread's call has these details: it began at its loss.
        let others = |n: u64| {
            let mut others = news.owed.iter().filter(|(&t, _)| t != thread);
            others.any(|(_, l)| l.iter().any(|l| (l.ran || late.is_some()) && l.holds(n)))
        };
        let (mut named, kept) = match late {
            Some(late) => {
                self.sessions[parent].late_call(thread, &late)?;
                let own = |&i: &usize| order(i).is_some_and(|n| late.holds(n));
                let own: Vec<_> = ended_all.iter().copied().filter(own).collect();
                match (held, own.last()) {
                    (Some(n), _) if late.holds(n) => (is(n), None),
                    (_, Some(&last)) => {
                        let look = |&i: &usize| self.sessions[i].news.look;
                        if own.iter().filter(|i| look(i) == look(&last)).count() > 1 {
                            let ids = own.iter().map(|&i| self.sessions[i].id.0.native_id);
                            return Err(unsupported(format!(
                                "park: several children ended before a SIGCHLD was lost. Umbra \
                                 cannot tell which end its handler call is for: children {:?}: \
                                 pid={}",
                                ids.collect::<Vec<_>>(),
                                self.sessions[parent].id.0.native_id
                            )));
                        }
                        (Some(last), held)
                    }
                    (Some(n), None) if n <= late.ends.1 && !others(n) => (is(n), None),
                    (_, None) => (None, held),
                }
            }
            None => match held {
                Some(n) if others(n) => (None, held),
                Some(n) => (is(n), None),
                None => (None, None),
            },
        };
        // The kernel gave this call and has no details for it. Either the program sent the
        // signal itself, or an ordinary signal's handler call took them. The two look the
        // same, so only what this platform did and saw can tell.
        let s = &self.sessions[parent];
        let none = (word(8), word(12)) == (0, 0) && late.is_none() && held.is_none();
        let open = if ended.is_empty() { &before } else { &ended };
        let last = open.last().and_then(|&i| order(i));
        let missing = match last.filter(|_| shown && none) {
            Some(last) => s.missing(thread, regs, last),
            None => Missing::Program,
        };
        let why = match missing {
            Missing::Program => None,
            Missing::Hold(known) => match open[..] {
                [only] if order(only).is_some_and(|n| n <= known) => {
                    named = Some(only);
                    None
                }
                _ => Some("Umbra cannot tell which end this SIGCHLD call is for"),
            },
            Missing::Unknown => Some(
                "another one's came later. Umbra cannot tell whether this SIGCHLD call has the \
                 details of that end",
            ),
        };
        if let Some(why) = why {
            let ids = open.iter().map(|&i| self.sessions[i].id.0.native_id);
            let pids: Vec<_> = ids.collect();
            return Err(unsupported(format!(
                "park: another signal's handler call took the details of a child's end, and \
                 {why}: children {pids:?}: pid={}",
                self.sessions[parent].id.0.native_id
            )));
        }
        // An end after the loss has a signal of its own.
        ended.retain(|&i| late.is_none_or(|l| order(i).is_some_and(|n| n <= l.ends.1)));
        for i in ended {
            self.sessions[i].news.told = true;
        }
        let news = &mut self.sessions[parent].news;
        news.called(thread, Notice::None);
        news.kept = kept;
        news.begins_late = loss.map(|_| thread);
        news.expect = expect;
        match late {
            Some(late) => news.heard = news.heard.max(late.ends.1),
            None => {
                news.details_over();
                news.given = news.ends;
            }
        }
        if shown && named.is_none() && kept.is_some() && stored.is_some() {
            // The kernel gave this call the details that belong to another one.
            self.sessions[parent].write(info + 8, &[0; 16])?;
        }
        if let (true, Some(i)) = (shown, named) {
            let c = &self.sessions[i];
            let (_, status, user) = c.news.end.unwrap();
            let (code, value) = if libc::WIFEXITED(status) {
                (libc::CLD_EXITED, libc::WEXITSTATUS(status))
            } else if libc::WCOREDUMP(status) {
                (libc::CLD_DUMPED, libc::WTERMSIG(status))
            } else {
                (libc::CLD_KILLED, libc::WTERMSIG(status))
            };
            let mut fields = [0u8; 16];
            for (at, v) in [code, c.id.0.native_id as i32, user as i32, value]
                .into_iter()
                .enumerate()
            {
                fields[at * 4..at * 4 + 4].copy_from_slice(&v.to_ne_bytes());
            }
            self.sessions[parent].write(info + 8, &fields)?;
        }
        #[cfg(feature = "test-park-order")]
        {
            waits::begun();
            eprintln!("routed: handler call begins named={named:?}");
        }
        Ok(())
    }

    /// Whether the thread's CPU time rose when a child ended, and no call followed. The thread
    /// was asked now for its mask, so a signal that it does not block would have come out: it
    /// took the child's, unless another one woke it. If it blocks `SIGCHLD`, then the rise was
    /// only a wake. The signal can still be pending on it, and nothing is used up, also later.
    pub(super) fn used_up(&mut self, parent: usize, thread: ThreadId, mask: u32) -> bool {
        let mut rises = Vec::new();
        for c in self.sessions.iter_mut() {
            if c.parent != Some(parent) || c.news.taker != Some(thread) {
                continue;
            }
            if mask & CHILD != 0 {
                c.news.taker = None;
            } else if c.news.explained && !c.news.told {
                rises.push(c.news.rise);
            }
        }
        let used = !rises.is_empty();
        self.sessions[parent].news.at_rise = rises;
        used
    }

    /// Whether a child has ended and no call or `sigwait` told the program since.
    fn untold(&self, parent: usize) -> bool {
        let mut children = self.sessions.iter().filter(|c| c.parent == Some(parent));
        children.any(|c| c.done && !c.news.told)
    }

    /// Give a running process the call it is still owed. Until the resume is in
    /// effect it could answer the signal too, so one look per turn decides.
    pub(super) fn serve_notice(&mut self, index: usize) -> Result<()> {
        let s = &self.sessions[index];
        if s.live.is_none() {
            return Ok(());
        }
        #[cfg(feature = "test-park-order")]
        if waits::late(s)? {
            return Ok(());
        }
        let Some(live) = s.live.as_ref() else {
            return Ok(());
        };
        if s.sigwait_began_asleep()? {
            return self.interrupt(index);
        }
        if s.begins_sigwait() {
            return Ok(());
        }
        // The waiting thread left its handler by a long jump. The others are still held for it.
        if s.news.alone.as_ref().is_some_and(|a| a.left)
            && !s.stopped
            && !s.torn_down
            && s.wake_deadline.is_none()
            && s.frame.is_none()
            && s.pending.is_empty()
            && holds(live.task.0)? == Some(0)
        {
            return self.interrupt(index);
        }
        self.sessions[index].wake_owed()?;
        self.sessions[index].tell_behind();
        self.sessions[index].check_sent()?;
        let s = &self.sessions[index];
        let Some(live) = s.live.as_ref() else {
            return Ok(());
        };
        // A parked thread that may run the handler, and an end with no call since:
        // the signal is held on a held thread, or a resume lost it unseen.
        let quiet =
            s.news.notice == Notice::None && s.open_waiter().is_some() && self.untold(index);
        #[cfg(feature = "test-park-order")]
        if !quiet {
            waits::decided(&self.sessions, index);
        }
        if !quiet && !matches!(s.news.notice, Notice::Due | Notice::Lost)
            || s.frame.is_some()
            || !s.pending.is_empty()
            || s.loan.is_some()
            || s.handler_call.is_some()
            || s.torn_down
            || s.initial
            || s.spawn.is_some()
            || s.signals.pending()
            || s.signals.closed()
            || s.wake_deadline.is_some()
            || holds(live.task.0)? != Some(0)
        {
            return Ok(());
        }
        // A thread that took a signal since then has its own stop on the way.
        let pid = s.id.0.native_id as i32;
        match Record::read(pid)? {
            Some(r) if r.taken().is_none() && r.caught() => {}
            Some(r) if r.taken().is_none() => return self.sessions[index].handler_gone(),
            _ => return Ok(()),
        }
        // The kernel may pick a held thread, which would keep the signal. Stop the
        // process instead: the resume then calls the handler on a parked thread.
        if self.sessions[index].open_waiter().is_some() {
            let s = &mut self.sessions[index];
            if s.stopped {
                return Ok(());
            }
            // A call can only be owed to a handler that is installed.
            if quiet {
                s.news.notice = Notice::Due;
            }
            return self.interrupt(index);
        }
        let s = &mut self.sessions[index];
        if s.news.notice == Notice::Due {
            // A waiting thread that runs its handler now takes the call when it returns.
            if !s.may_take() {
                s.news.notice = Notice::None;
            }
            return Ok(());
        }
        s.send_running()
    }

    /// Interrupt a running process. Its stop has a limit of its own.
    fn interrupt(&mut self, index: usize) -> Result<()> {
        let until = crate::clock::clamp_deadline(
            operation_deadline(self.deadline, STOP_BUDGET),
            self.ledger.admission_cutoff()?,
        )?;
        let s = &mut self.sessions[index];
        s.interrupts();
        s.rsp.wake_interrupt_until(until)?;
        s.wake_deadline = Some(until);
        s.news.woken = true;
        Ok(())
    }

    /// Look for a parked thread's signal that a resume answered unseen. A resume alone can do
    /// that, so this looks at each stop, before anything runs again, and at each turn of the
    /// poll loop. The thread is asked before it leaves its wait.
    pub(super) fn check_unseen(&mut self, index: usize) -> Result<()> {
        #[cfg(feature = "test-park-order")]
        {
            waits::shown_at_look(&self.sessions, index)?;
            match waits::rises(&self.sessions, index)? {
                None => return Ok(()),
                Some(true) => self.read_report()?,
                Some(false) => {}
            }
        }
        self.sessions[index].news.due = self.others_due(index);
        self.know_ends(index);
        self.know_children(index);
        let s = &mut self.sessions[index];
        if s.live.is_none() {
            return Ok(());
        }
        if s.stopped && parked_signal(s.news.signal) {
            // Its handler call takes the details of an end that came before: see `wiped`.
            self.see_ends(index)?;
            let news = &mut self.sessions[index].news;
            news.before.get_or_insert(news.ends);
        }
        let s = &mut self.sessions[index];
        if s.news.woken && !s.stopped && s.wake_deadline.is_none() {
            // Another stop came before this platform's interrupt. The helper answers the
            // interrupt itself then, as soon as the process runs.
            let taken = Record::read(s.id.0.native_id as i32)?.is_some_and(|r| r.taken().is_some());
            if !taken && holds(s.task.0)? == Some(0) {
                s.news.woken = false;
            }
        }
        if s.stopped {
            let child = s.news.signal == libc::SIGCHLD;
            if !child && s.frame.is_none() {
                let later = std::mem::take(&mut s.news.unsure_later);
                s.news.unsure.extend(later);
            }
            if ![0, libc::SIGTRAP].contains(&s.news.signal) {
                let pid = s.id.0.native_id as i32;
                let known = |t: &ThreadId| s.news.held.contains_key(t) || *t == s.thread;
                let parked = s.parked.iter().filter(|(_, w)| w.handler_sp.is_none());
                let unsure = parked.map(|(&t, _)| t).filter(|t| !known(t));
                let unsure: Vec<_> = unsure.filter(|&t| used(pid, t).is_some()).collect();
                match child {
                    true => s.news.unsure_later.extend(unsure),
                    false => s.news.unsure.extend(unsure),
                }
            }
        }
        let waits: Vec<_> = s.parked.keys().copied().collect();
        s.news.unsure.retain(|t| waits.contains(t));
        s.news.unsure_later.retain(|t| waits.contains(t));
        if s.news.held.is_empty() {
            return Ok(());
        }
        let Some(risen) = s.risen()? else {
            return Ok(());
        };
        let ordinary = s.news.shown.is_some_and(parked_signal);
        for child in std::mem::take(&mut s.news.unmatched) {
            self.sessions[child].news.explained = false;
        }
        if ordinary {
            self.see_ends(index)?;
        }
        for (thread, since, behind) in risen {
            if self.explains(index, thread, since)? {
                continue;
            }
            let s = &mut self.sessions[index];
            // A rise that came with no other signal open stays open when a later one can wait.
            *s.news.doubt.entry(thread).or_insert(true) &= behind;
            #[cfg(feature = "test-park-order")]
            waits::doubted(s)?;
        }
        Ok(())
    }

    /// The time of `thread` rose now, for a child's end.
    #[cfg(all(test, feature = "test-park-order"))]
    pub(super) fn rises_for_end(&mut self, thread: ThreadId) {
        assert!(self.explains(0, thread, crate::clock::now()).unwrap());
    }

    /// Match a rise to a signal that has its own treatment: this platform's interrupt,
    /// which the kernel gives to one known thread, or the `SIGCHLD` for one child's end
    /// since the thread's time was read. Each explains one rise, which lasts until the thread
    /// has taken its signal: see `matched`.
    fn explains(&mut self, index: usize, thread: ThreadId, since: Instant) -> Result<bool> {
        let s = &mut self.sessions[index];
        let open = s.news.shown.is_some();
        if s.news.own.is_some_and(|(t, _)| t == thread) {
            if open {
                s.news.matched.insert(thread, Match::Own);
            } else {
                s.news.own = None;
            }
            return Ok(true);
        }
        if !child_caught(s.id.0.native_id as i32)? {
            // Without a handler nothing is owed for this end. Its signal is matched when a
            // stop shows it, as any other, and never supposed.
            return Ok(false);
        }
        // When every thread blocks the signal, the kernel still wakes the first one.
        let blocks = s.parked.get(&thread).and_then(|w| w.blocked) == Some(true)
            && first_of(s.id.0.native_id as i32) != Some(thread.0.native_id);
        let ended = |c: &&mut Session| {
            let zombie = match lookup(c.id.0.native_id as i32) {
                Lookup::Found { status, start, .. } => status == SZOMB && Some(start) == c.birth,
                _ => false,
            };
            let before = c.news.closed.is_some_and(|closed| closed <= since);
            !c.news.explained && !before && (c.done || zombie)
        };
        let mut children = self.sessions.iter_mut();
        let child = children.position(|mut c| c.parent == Some(index) && ended(&mut c));
        let Some(child) = child.filter(|_| !blocks) else {
            return Ok(false);
        };
        let known = self.sessions[index].news.known;
        let news = &mut self.sessions[child].news;
        news.explained = true;
        news.taker = Some(thread);
        news.rise = known;
        if open {
            let matched = &mut self.sessions[index].news.matched;
            matched.insert(thread, Match::End(child));
        }
        Ok(true)
    }

    /// The earliest limit of an interrupt that another process has still to answer.
    pub(super) fn others_due(&self, index: usize) -> Option<Instant> {
        let mut others = Vec::new();
        for (i, s) in self.sessions.iter().enumerate() {
            if i != index {
                others.extend(s.live.as_ref().and_then(|l| l.wake_deadline));
            }
        }
        others.into_iter().min()
    }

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
        if !self.sessions[index].waiting.is_empty() {
            // A poll is held for a report. It is answered first.
            return Ok(false);
        }
        let untold = self.routed_group && self.untold(index);
        self.sessions[index].news.due = self.others_due(index);
        let s = &mut self.sessions[index];
        let open = |t: &&ThreadId| s.parked.get(t).is_some_and(|w| w.handler_sp.is_none());
        let later = s.news.unsure_later.iter().find(open).copied();
        let doubt = s.doubted().or(later);
        let Some(thread) = doubt.or(s.ready_waiter()) else {
            if !self.routed_group || !s.stopped || s.torn_down || s.initial || !s.can_wake() {
                return Ok(false);
            }
            if untold && s.open_waiter().is_some() && child_caught(s.id.0.native_id as i32)? {
                // The last running thread began its wait before a look at the running
                // process: only this one can still find a call that an end needs.
                if matches!(s.news.notice, Notice::None | Notice::Sent) {
                    s.news.notice = Notice::Due;
                }
            }
            if matches!(s.news.notice, Notice::Due | Notice::Lost) {
                s.continue_run()?;
                return Ok(true);
            }
            #[cfg(feature = "test-park-order")]
            {
                waits::decided(&self.sessions, index);
                if waits::stays(&self.sessions, index)? {
                    return Ok(false);
                }
            }
            let s = &mut self.sessions[index];
            if s.sibling_actions(None)?.is_some() {
                return Ok(false);
            }
            s.hold_all()?;
            return Ok(true);
        };
        if !s.can_wake() || s.wake_deadline.is_some() {
            return Ok(false);
        }
        if s.stopped {
            if doubt.is_some() {
                s.ask_doubt(thread)?;
                return Ok(true);
            }
            #[cfg(feature = "test-park-order")]
            waits::leaving(s, thread)?;
            // With no named child left the kernel answers ECHILD.
            let wanted = s.parked[&thread].wanted;
            let named = !self.waitable(index, wanted).is_empty();
            let routed = self.routed_group.then_some(named);
            if self.sessions[index].wake_waiter(thread, routed)? {
                self.sessions[index].return_stop(thread, ReturnKind::Wait)?;
            }
            return Ok(true);
        }
        // A thread took a signal: its stop is on the way and does as well.
        if self.routed_group {
            #[cfg(feature = "test-park-order")]
            waits::signal_taken(s)?;
            let r = Record::read(s.id.0.native_id as i32)?;
            let own = |n| n == libc::SIGCHLD || parked_signal(n);
            if r.is_some_and(|r| r.taken().is_some_and(own)) {
                return Ok(false);
            }
            // The interrupt is one more signal, so a rise from before it comes first.
            self.check_unseen(index)?;
        }
        let s = &mut self.sessions[index];
        #[cfg(feature = "test-park-order")]
        if test("mt_park_wire_order") {
            s.rsp.wait_readable()?;
            rsp::wire::arm();
        }
        let until = crate::clock::clamp_deadline(
            operation_deadline(self.deadline, STOP_BUDGET),
            self.ledger.admission_cutoff()?,
        )?;
        if self.routed_group {
            s.interrupts();
        }
        s.rsp.wake_interrupt_until(until)?;
        s.wake_deadline = Some(until);
        s.news.woken = true;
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
        assert!(!w.ready);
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
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::SeqCst};

    /// The fixture's shared page. Its first word lets the held children end.
    const PAGE: u64 = 0x71_0000_0000;
    const SETTLED: u64 = PAGE + 4;
    const IDLE: u64 = PAGE + 16;
    const REPORT: u64 = PAGE + 20;
    const LOOKED: u64 = PAGE + 24;
    const ASLEEP: u64 = PAGE + 28;
    /// `slot[3].saved`
    const AT_SIGWAIT: u64 = PAGE + 48 + 3 * 28 + 4;
    const COUNTED: u64 = PAGE + 44;
    /// Descriptors whose close marks a check point.
    const MARK: u64 = 199;
    const SETTLE: u64 = 197;
    const READ: u64 = 196;
    const QUEUES: u64 = 195;
    /// For the two looks at a process's kernel record. No event reports that a stopped
    /// process took a signal, or that a child still held by its helper is a zombie. A
    /// look that ends here fails the test and names its check point.
    pub(crate) const LIMIT: Duration = Duration::from_secs(10);
    static HELD: AtomicBool = AtomicBool::new(false);
    static SENT: AtomicBool = AtomicBool::new(false);
    /// Handler calls that began, sends, and sends with no loss shown since the last
    /// send or call.
    static BEGUN: AtomicI32 = AtomicI32::new(0);
    static SENDS: AtomicI32 = AtomicI32::new(0);
    static UNSHOWN: AtomicI32 = AtomicI32::new(0);
    static SHOWN: AtomicBool = AtomicBool::new(false);

    pub(crate) fn lost() {
        SHOWN.store(true, SeqCst);
    }
    pub(crate) fn begun() {
        SHOWN.store(false, SeqCst);
        let named = test("near_child_first") || test("near_exec");
        if BEGUN.fetch_add(1, SeqCst) == 0 && selected() && named {
            eprintln!("routed: check point call before the report");
        }
    }
    pub(crate) fn sent() {
        SENDS.fetch_add(1, SeqCst);
        if !SHOWN.swap(false, SeqCst) {
            UNSHOWN.fetch_add(1, SeqCst);
        }
    }

    /// The `sigwait` check points are armed with no call owed, so that a handler beside another
    /// thread's open call meets one.
    pub(crate) fn watches() -> bool {
        selected() && (test("open_call_returns") || test("open_call_again"))
    }
    /// The call of a thread has begun with a set at `given` in which no `SIGCHLD` was seen. In place
    /// of another thread of the program, which can do the same as soon as it is no longer held,
    /// this puts a set with `SIGCHLD` there (`lost_taken_set`), or lets a page with such a set be
    /// read (`lost_taken_unreadable`).
    pub(crate) fn set_changes(s: &Session, given: u64) {
        use mach2::vm_prot::{VM_PROT_READ, VM_PROT_WRITE};
        if !selected() || !(test("lost_taken_set") || test("lost_taken_unreadable")) {
            return;
        }
        if test("lost_taken_unreadable") {
            // SAFETY: the live task of this backend's own tracee; Mach checks the range.
            let rc = unsafe {
                mach2::vm::mach_vm_protect(s.task.0, given, 4, 0, VM_PROT_READ | VM_PROT_WRITE)
            };
            assert_eq!(rc, 0);
        } else {
            put(s, given, CHILD as i32);
        }
        let mut now = [0; 4];
        s.task.read(given, &mut now).unwrap();
        assert_eq!(u32::from_ne_bytes(now), CHILD);
        eprintln!("routed: check point sigwait set changed");
    }
    /// A thread goes on from its check point. In place of another sender this sends it a real signal,
    /// once. The process is stopped, so the kernel gives the signal before the thread's next
    /// instruction: it interrupts the call right before it begins.
    pub(crate) fn interrupts(s: &Session, thread: ThreadId) {
        const PTHREAD_KILL: i32 = 328; // SYS___pthread_kill, which takes a thread's port
        static SENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !selected()
            || !(test("lost_taken_kept")
                || test("lost_taken_early")
                || test("lost_taken_waits_seen"))
        {
            return;
        }
        if SENT.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut sent = None;
        super::each_thread(s.task.0, |port| {
            if super::held(port).is_some_and(|at| at.id == thread.0.native_id) {
                // SAFETY: the port of a live thread of this backend's own tracee.
                #[allow(deprecated)]
                let rc = unsafe { libc::syscall(PTHREAD_KILL, port, libc::SIGALRM) };
                sent = Some(rc);
            }
        });
        assert_eq!(sent, Some(0));
        eprintln!("routed: check point sigwait interrupted");
    }
    /// A thread is held at its `sigwait`. The `sigwait_late` cases go on only then.
    pub(crate) fn at_sigwait(s: &Session) {
        eprintln!("routed: check point sigwait waits");
        if selected() && (test("sigwait_late") || test("sigwait_late_changed")) {
            put(s, AT_SIGWAIT, 1);
        }
    }
    fn put(s: &Session, address: u64, value: i32) {
        assert_eq!(s.task.copy_pages(address, &value.to_le_bytes()), (4, 0));
    }

    /// An ended child of which the program was not told, whose report was read.
    fn untold(sessions: &[Session], parent: usize) -> bool {
        let mut children = sessions.iter().filter(|c| c.parent == Some(parent));
        children.any(|c| c.done && !c.news.told)
    }

    /// The closes of `SETTLE` and `READ`: what this platform owes and has sent.
    pub(crate) fn settle(sessions: &[Session], index: usize, regs: &RegisterSet) -> Result<()> {
        if !selected() || index != 0 || get(regs, 16)? != 6 {
            return Ok(());
        }
        let s = &sessions[index];
        match get(regs, 0)? {
            READ if untold(sessions, index) => put(s, REPORT, 1),
            // Once every child that has ended is retired.
            QUEUES if sessions.iter().all(|c| !c.done || c.live.is_none()) => {
                put(s, COUNTED, 1 + queues()?);
            }
            SETTLE => {
                put(s, SETTLED + 4, UNSHOWN.load(SeqCst));
                put(s, SETTLED + 8, SENDS.load(SeqCst));
                if s.news.notice == Notice::None && s.frame.is_none() && !untold(sessions, index) {
                    put(s, SETTLED, 1 + BEGUN.load(SeqCst));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// This process's kernel event queues (Darwin `proc_fdinfo`, `PROX_FDTYPE_KQUEUE`).
    fn queues() -> Result<i32> {
        const LIST: i32 = 1;
        const QUEUE: u32 = 5;
        let mut list = vec![[0u32; 2]; 4096];
        let size = std::mem::size_of_val(&list[..]) as i32;
        // SAFETY: a writable list of `size` bytes, for this process.
        let got =
            unsafe { libc::proc_pidinfo(libc::getpid(), LIST, 0, list.as_mut_ptr().cast(), size) };
        if got <= 0 || got == size {
            return Err(unsupported("check point queues: no complete list"));
        }
        let used = got as usize / 8;
        Ok(list[..used].iter().filter(|fd| fd[1] == QUEUE).count() as i32)
    }

    fn send(s: &Session, number: i32, at: &str) {
        // SAFETY: signals only the fixture.
        assert_eq!(unsafe { libc::kill(s.id.0.native_id as i32, number) }, 0);
        mark!("routed: check point signal {number} {at}");
    }
    /// The `beside_*` cases: both waits are held, and a third thread sleeps or makes calls.
    /// The `single_*` cases: one wait is held.
    fn beside(s: &Session) -> Option<(String, i32)> {
        let name = std::env::var("UMBRA_PARK_TEST").ok()?;
        let number = match name.rsplit('_').next() {
            Some("hup") => libc::SIGHUP,
            Some("vtalrm") => libc::SIGVTALRM,
            Some("prof") => libc::SIGPROF,
            _ => libc::SIGUSR1,
        };
        let ready = if name.starts_with("single_") {
            // The first thread does not wait. It says when it blocks the signal.
            let mut word = [0; 4];
            s.parked.len() == 1 && s.task.read(IDLE, &mut word).is_ok() && word != [0; 4]
        } else {
            name.starts_with("beside_") && s.parked.len() == 2
        };
        (selected() && ready).then_some((name, number))
    }
    /// The process runs: the signal comes now. In the `cross` cases that is when the
    /// first waiting thread's handler waits for the other one's.
    pub(crate) fn running(s: &Session) {
        let mut word = [0; 4];
        if selected()
            && std::env::var("UMBRA_PARK_TEST")
                .is_ok_and(|t| t.starts_with("open_call") || t.starts_with("open_flag"))
            && !s.stopped
            && s.task.read(ASLEEP, &mut word).is_ok()
            && word != [0; 4]
            && holds(s.task.0).is_ok_and(|h| h == Some(0))
            && s.pending
                .keys()
                .any(|&t| used(s.id.0.native_id as i32, t).is_some_and(|u| u.1))
            && !SENT.swap(true, SeqCst)
        {
            mark!("routed: check point call open");
            put(s, PAGE, 1);
            if std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.ends_with("_woken")) {
                send(s, libc::SIGUSR1, "during a call");
            }
        }
        if selected()
            && std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("cross"))
            && !s.stopped
            && s.task.read(IDLE, &mut word).is_ok()
            && word != [0; 4]
            && !SENT.swap(true, SeqCst)
        {
            send(s, libc::SIGUSR1, "cross");
        }
        if let Some((name, number)) = beside(s) {
            // The kernel wakes the first thread for a signal that every thread blocks. That
            // needs the time of each held thread, and no stop before the platform looks.
            let blocked = name.contains("_blocked_");
            let ready = !blocked || s.news.held.len() == 2 && s.pending.is_empty();
            if (blocked || !name.contains("_busy_"))
                && ready
                && !s.stopped
                && !SENT.swap(true, SeqCst)
            {
                send(s, number, "beside");
            }
        }
    }
    /// The third thread's call has stopped the process: a held thread takes the signal now,
    /// before that stop is answered.
    pub(crate) fn during(s: &Session, thread: ThreadId) -> Result<()> {
        let Some((name, number)) = beside(s) else {
            return Ok(());
        };
        let here =
            name.contains("_busy_") && !name.contains("_gap_") && !name.contains("_blocked_");
        if !here || s.parked.contains_key(&thread) || SENT.swap(true, SeqCst) {
            return Ok(());
        }
        // The helper is slow in the `_early_` cases, but the time of each held thread is known.
        if name.contains("_early_") && s.news.held.len() < 2 {
            SENT.store(false, SeqCst);
            return Ok(());
        }
        send(s, number, "beside");
        held(s, number, "beside")
    }
    /// The `_blocked_` cases: every thread blocks the signal, so the kernel wakes the first
    /// one for it and keeps it pending. The children end when the platform has found that.
    pub(crate) fn explained(s: &Session, pending: u32) {
        let name = std::env::var("UMBRA_PARK_TEST").unwrap_or_default();
        if selected() && name.starts_with("beside_") && name.contains("_blocked_") {
            mark!("routed: check point blocked pending={pending:x}");
            put(s, PAGE, 1);
        }
    }
    /// The `_blocked_left_` case: another signal ends the first thread's wait before this
    /// platform has asked the thread what is pending on it.
    pub(crate) fn doubted(s: &Session) -> Result<()> {
        if beside(s).is_some_and(|(name, _)| name.contains("_blocked_left_")) {
            send(s, libc::SIGUSR2, "left");
            held(s, libc::SIGUSR2, "left")?;
        }
        Ok(())
    }
    fn held(s: &Session, number: i32, at: &str) -> Result<()> {
        let limit = Instant::now() + LIMIT;
        while taken(s.id.0.native_id as i32) != Some(number) {
            if Instant::now() > limit {
                return Err(unsupported(format!(
                    "check point {at}: no held thread took it"
                )));
            }
            std::thread::yield_now();
        }
        Ok(())
    }

    /// The `blocked_two_alrm` case: children 3 and 4 end while the process is stopped, and
    /// child 4 only after both threads were found to block `SIGCHLD`.
    pub(crate) fn blocked_two(sessions: &[Session], index: usize) -> bool {
        let s = &sessions[index];
        if !selected() || !test("blocked_two_alrm") || index != 0 || s.parked.len() != 2 {
            return false;
        }
        if s.parked.values().all(|w| w.blocked == Some(true)) && s.news.notice == Notice::None {
            put(s, IDLE, 1);
        }
        sessions.len() < 5 || !sessions[3].done || !sessions[4].done
    }

    /// Whether the process stays stopped for a case that needs an end to come then.
    pub(crate) fn stays(sessions: &[Session], index: usize) -> Result<bool> {
        Ok(blocked_two(sessions, index))
    }

    /// The `_late_` cases: the signal comes at the first stop after the waits, when no time
    /// of a held thread is known yet, and the helper shows it only when it is asked again.
    /// The `_never_` case: the helper never shows it.
    pub(crate) fn shown_late() -> bool {
        let name = std::env::var("UMBRA_PARK_TEST").unwrap_or_default();
        selected() && (name.contains("_busy_late_") || name.contains("_busy_never_"))
    }

    /// The `_early_` cases: the helper does not show the taken signal yet.
    pub(crate) fn early(reply: String, signal: i32) -> String {
        static ASKED: AtomicU32 = AtomicU32::new(0);
        let name = std::env::var("UMBRA_PARK_TEST").unwrap_or_default();
        if shown_late() && (ASKED.fetch_add(1, SeqCst) < 8 || name.contains("_never_")) {
            if ASKED.load(SeqCst) == 1 {
                eprintln!("routed: check point late");
            }
            return String::new();
        }
        if selected() && name.contains("_early_") && signal != libc::SIGCHLD {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, SeqCst) {
                eprintln!("routed: check point early");
            }
            return String::new();
        }
        reply
    }

    /// The `_gap_` cases: a held thread takes the signal after the look before a
    /// resume.
    pub(crate) fn gap(s: &mut Session) -> Result<()> {
        let now = |name: String| {
            name.contains("_gap_")
                && (!name.contains("_wake_") || s.ready_waiter().is_some())
                && (!name.contains("_then_") || s.pending.is_empty())
        };
        if beside(s).is_some_and(|(name, _)| now(name))
            && s.thread.0.native_id != 0
            && !s.parked.contains_key(&s.thread)
            && !SENT.swap(true, SeqCst)
        {
            send(s, libc::SIGUSR1, "gap");
            held(s, libc::SIGUSR1, "gap")?;
            // Until the helper has it too, the resume would not answer the signal: the
            // thread's own stop would follow.
            let threads: Vec<_> = s.parked.keys().copied().collect();
            let limit = Instant::now() + LIMIT;
            loop {
                for &thread in &threads {
                    let shown = s.shows(thread, libc::SIGUSR1).map_err(|e| {
                        unsupported(format!(
                            "check point gap: the helper gives no answer for signal {}: {e}",
                            libc::SIGUSR1
                        ))
                    })?;
                    if shown {
                        return Ok(());
                    }
                }
                if Instant::now() > limit {
                    return Err(unsupported("check point gap: the helper names no thread"));
                }
                std::thread::yield_now();
            }
        }
        Ok(())
    }

    /// The `_then_` cases: the resume has answered the held thread with nothing. Another
    /// thread takes a signal of its own before this platform looks again.
    pub(crate) fn then(s: &Session) -> Result<()> {
        call_goes_on(s);
        static THEN: AtomicBool = AtomicBool::new(false);
        if !beside(s).is_some_and(|(name, _)| name.contains("_then_"))
            || !SENT.load(SeqCst)
            || THEN.swap(true, SeqCst)
        {
            return Ok(());
        }
        let limit = Instant::now() + LIMIT;
        while taken(s.id.0.native_id as i32) == Some(libc::SIGUSR1) {
            if Instant::now() > limit {
                return Err(unsupported("check point then: the signal has no answer"));
            }
            std::thread::yield_now();
        }
        send(s, libc::SIGUSR2, "then");
        held(s, libc::SIGUSR2, "then")
    }

    /// The `_wake_` case: child 2's report is read when a stop of the third thread is
    /// already there to read. So the wake's interrupt comes after that stop, and is still
    /// open at the next resume. No other report of child 2 is read before.
    pub(crate) fn report_first(sessions: &mut [Session]) -> Result<bool> {
        if ordered("child_first") {
            *CHILD_ENDS.lock().unwrap() = sessions.get(1).map(named_child).transpose()?;
            rsp::HOLD_STOP.set(Some(stop_waits));
        }
        let first = report_now(sessions);
        if first {
            sessions[0].rsp.wait_readable()?;
        }
        READABLE.store(first, SeqCst);
        Ok(first)
    }
    /// Whether child 2's report stays unread for now.
    pub(crate) fn hides_wake(sessions: &[Session], i: usize) -> bool {
        i == 2 && wake_case() && !(READABLE.load(SeqCst) && report_now(sessions))
    }
    static READABLE: AtomicBool = AtomicBool::new(false);
    fn report_now(sessions: &[Session]) -> bool {
        let s = &sessions[0];
        let mut word = [0; 4];
        beside(s).is_some_and(|(name, _)| name.contains("_wake_"))
            && s.task.read(ASLEEP, &mut word).is_ok()
            && word != [0; 4]
            && !s.stopped
            && s.pending.is_empty()
            && !sessions[2].done
    }
    fn wake_case() -> bool {
        selected() && std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.contains("_wake_"))
    }

    /// `one_wait_sigwait`: child 1 ends while another thread's call is about to begin. Its
    /// report is read only at a later call of that thread. The resumes in between settle what
    /// the end itself did to the waiting thread's time, so a rise after the report is new.
    pub(crate) fn reports(sessions: &[Session]) -> bool {
        const CALLS: u32 = 4;
        let s = &sessions[0];
        let known = |t: &ThreadId| s.news.held.contains_key(t);
        if !selected() || !test("one_wait_sigwait") || s.parked.len() != 1 {
            return false;
        }
        // Without a known time the platform would not see the rise that follows.
        if REPORTED.load(SeqCst) > CALLS || !s.parked.keys().all(known) {
            return false;
        }
        if REPORTED.load(SeqCst) == 0 {
            put(s, PAGE, 1);
        } else if !over(&sessions[1]) || other_signal(s) {
            return false;
        }
        REPORTED.fetch_add(1, SeqCst) == CALLS
    }
    static REPORTED: AtomicU32 = AtomicU32::new(0);
    /// The `woken` cases: the waiting thread is asked only once its child's report is in. The
    /// child's signal can stop that thread first, and then no question would be left.
    pub(crate) fn report_before(sessions: &[Session], stop: &str) -> bool {
        let named = std::env::var("UMBRA_PARK_TEST")
            .is_ok_and(|t| t.contains("_woken_") || t.starts_with("inner_"));
        selected()
            && named
            && stop.starts_with("T14")
            && !SENT.load(SeqCst)
            && !sessions[0].parked.is_empty()
            && !sessions[1].done
            && over(&sessions[1])
    }
    /// Whether the kernel shows a signal besides the call's own trap.
    fn other_signal(s: &Session) -> bool {
        !matches!(
            taken(s.id.0.native_id as i32),
            None | Some(0 | libc::SIGTRAP)
        )
    }
    /// Whether the kernel shows the end of this child to its parent.
    fn over(child: &Session) -> bool {
        matches!(lookup(child.id.0.native_id as i32),
            Lookup::Found { status: SZOMB, start, .. } if Some(start) == child.birth)
    }
    /// The same case: a signal that every thread blocks wakes the first thread, just before
    /// this platform runs it for its wait's answer.
    pub(crate) fn leaving(s: &Session, thread: ThreadId) -> Result<()> {
        if !selected() || !test("one_wait_sigwait") || SENT.swap(true, SeqCst) {
            return Ok(());
        }
        let pid = s.id.0.native_id as i32;
        let limit = Instant::now() + LIMIT;
        // Read here, and not taken from what the platform keeps: whether it still has a time
        // for this thread is what the case is about.
        let rests = |after: Option<u64>, why: &str| loop {
            match used(pid, thread) {
                Some((time, true)) if Some(time) > after => return Ok(time),
                _ if Instant::now() > limit => {
                    return Err(unsupported(format!("check point leaving: {why}")))
                }
                _ => std::thread::yield_now(),
            }
        };
        let before = rests(None, "the thread does not rest")?;
        send(s, libc::SIGUSR1, "leaving");
        rests(Some(before), "the thread was not woken").map(drop)
    }

    /// The `_helper_` case checks what the platform needs of the helper: a resume that
    /// names no thread of the process starts it, and no held thread runs. Returns whether
    /// the signal may come.
    fn helper(s: &Session) -> Result<bool> {
        type Times = Vec<(ThreadId, u64)>;
        static SEEN: std::sync::Mutex<(Times, u32)> = std::sync::Mutex::new((Vec::new(), 0));
        if SENT.load(SeqCst) {
            return Ok(true);
        }
        let mut seen = SEEN.lock().unwrap();
        if s.stopped {
            return match seen.1 {
                0 => Ok(false),
                _ => Err(unsupported("check point helper: a stop without a signal")),
            };
        }
        let limit = Instant::now() + LIMIT;
        while holds(s.task.0)? != Some(0) {
            if Instant::now() > limit {
                return Err(unsupported("check point helper: the process does not run"));
            }
            std::thread::yield_now();
        }
        let pid = s.id.0.native_id as i32;
        let times = s.parked.keys().map(|&t| (t, used(pid, t).unwrap().0));
        let times: Times = times.collect();
        // The first looks can still see the end of the last answer.
        if seen.1 < 5 {
            *seen = (times, seen.1 + 1);
            return Ok(false);
        }
        if seen.0 != times {
            return Err(unsupported("check point helper: a held thread ran"));
        }
        if seen.1 < 20 {
            seen.1 += 1;
            return Ok(false);
        }
        mark!("routed: check point helper held={}", times.len());
        Ok(true)
    }

    /// The poll loop holds the fixture: every thread waits, no answer is
    /// there, and no call is on its way for an end of which it was not told.
    ///
    /// The `idle_*` cases: the signal comes now, or was sent by the last thread before
    /// its wait. If the loop gets here again before the handler ran, no thread will run.
    pub(crate) fn idle(sessions: &[Session], index: usize) -> Result<()> {
        if index == 1 {
            reports_due(&sessions[1])?;
        }
        let s = &sessions[index];
        let name = std::env::var("UMBRA_PARK_TEST").unwrap_or_default();
        let both = s.parked.len() == 2 && s.ready_waiter().is_none();
        if blocked_two(sessions, index) {
            return Ok(());
        }
        let quiet = name.starts_with("idle_") || name == "blocked_two_alrm";
        if selected() && index == 0 && quiet && both && s.can_wake() {
            let mut word = [0; 4];
            s.task.read(PAGE, &mut word)?;
            if word != [0; 4] {
                return Ok(());
            }
            if name.contains("_helper_") && !helper(s)? {
                return Ok(());
            }
            // While the process is held but not stopped, the signal gives its own stop.
            let sent = name.contains("_sent_") || SENT.swap(true, SeqCst);
            if sent && !s.stopped {
                return Ok(());
            }
            if sent {
                return Err(unsupported(
                    "check point idle: every thread waits and none takes the signal",
                ));
            }
            let alarm = name.ends_with("_alrm");
            let number = if alarm { libc::SIGALRM } else { libc::SIGUSR1 };
            // SAFETY: signals only the stopped fixture.
            assert_eq!(unsafe { libc::kill(s.id.0.native_id as i32, number) }, 0);
            mark!("routed: check point signal {number} idle");
            return Ok(());
        }
        if selected()
            && index == 0
            && s.stopped
            && name.starts_with("mixed_")
            && !s.parked.is_empty()
            && s.ready_waiter().is_none()
            && s.can_wake()
            && !matches!(s.news.notice, Notice::Due | Notice::Lost)
            && untold(sessions, index)
        {
            put(s, IDLE, 1);
        }
        Ok(())
    }

    /// The `gone_alrm` case: the only thread that ran has ended, so the process counts as
    /// running and none of its threads can. The alarm comes now.
    pub(crate) fn gone(s: &Session) {
        if !selected() || !test("gone_alrm") || s.parked.len() != 1 || s.stopped {
            return;
        }
        let pid = s.id.0.native_id as i32;
        // SAFETY: plain data, and a writable record with its exact size.
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let wrote = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        if wrote == size && info.pti_threadnum == 1 && !SENT.swap(true, SeqCst) {
            // SAFETY: signals only the fixture.
            assert_eq!(unsafe { libc::kill(pid, libc::SIGALRM) }, 0);
            mark!("routed: check point signal {} gone", libc::SIGALRM);
        }
    }

    /// Set once an exit report of a child has been read.
    pub(crate) static REPORTED_END: AtomicBool = AtomicBool::new(false);
    /// The `mixed_*` cases: up to the first handler call, a thread takes the signal
    /// just after the look before a resume, so no look sees it before that resume answers
    /// it. After the resume only the thread's CPU time shows the take. The kernel gives the
    /// signal before the exit report can be read. So once the report is in, the look came
    /// after the take, and it sees the signal.
    pub(crate) fn unseen() -> bool {
        static SAID: AtomicBool = AtomicBool::new(false);
        let hidden = selected()
            && BEGUN.load(SeqCst) == 0
            && (!REPORTED_END.load(SeqCst) || test("mixed_changed"))
            && std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("mixed_"));
        if hidden && !SAID.swap(true, SeqCst) {
            eprintln!("routed: check point take after the look");
        }
        hidden
    }

    /// Set at the first stop at an `exec` entry after a signal was lost. The program's own start is
    /// an exec too.
    static AT_EXEC: AtomicBool = AtomicBool::new(false);
    pub(crate) fn at_call(s: &mut Session, regs: &RegisterSet) -> Result<()> {
        // The `lost_inside_wait` cases: a look at the running process sends the lost signal just
        // as its thread comes to a wait. So the thread takes it at the entry of that call. The
        // looks stay out until then, and this is the same send.
        let inside = std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("lost_inside"));
        let owed = s.news.notice == Notice::Lost && s.news.lost.contains(&s.thread);
        if selected() && inside && owed && matches!(get(regs, 16)?, 7 | 400) {
            mark!("routed: check point sent at the wait's entry");
            return s.send_notice();
        }
        let lost = selected() && s.news.notice == Notice::Lost;
        if lost && matches!(get(regs, 16)?, 59 | 380) && !AT_EXEC.swap(true, SeqCst) {
            eprintln!("routed: check point exec entry notice={:?}", s.news.notice);
        }
        Ok(())
    }

    /// Whether the look at a running process stays out for now: until both threads of
    /// `mixed_late` wait, and until the thread of `sigwait_late` is held at its `sigwait`.
    pub(crate) fn late(s: &Session) -> Result<bool> {
        if !selected() {
            return Ok(false);
        }
        if test("sigwait_late") || test("sigwait_late_changed") {
            let mut word = [0; 4];
            // The program maps the page itself, so it can be missing at first.
            return Ok(s.task.read(ASLEEP, &mut word).is_err() || word == [0; 4]);
        }
        if test("lost_all_parked") {
            return Ok(s.parked.len() < 2);
        }
        if test("lost_exit") {
            return Ok(true);
        }
        if test("lost_exec") || test("lost_exec_fails") || test("lost_exec_blocked") {
            return Ok(!AT_EXEC.load(SeqCst));
        }
        if lost_case()
            && !test("lost_beside_wait")
            && !test("lost_then_replaced")
            && !test("lost_again_alone")
        {
            if test("lost_twice_behind") && !s.pending.is_empty() {
                return Ok(false);
            }
            let mut word = [0; 4];
            return Ok(s.task.read(ASLEEP, &mut word).is_err() || word == [0; 4]);
        }
        Ok(test("mixed_late") && s.parked.len() < 2)
    }
    /// The handler is not asked for, as if no call were armed.
    pub(crate) fn unknown() -> bool {
        selected() && test("lost_unknown")
    }
    /// The notice for a call that waits behind another thread's call is out.
    #[allow(dead_code)]
    pub(crate) fn told_behind(s: &Session) {
        static TOLD: AtomicU32 = AtomicU32::new(0);
        let twice = test("lost_twice_behind");
        if selected() && (twice || test("open_call_parked") || test("open_call_calls")) {
            if twice && TOLD.fetch_add(1, SeqCst) == 0 {
                return;
            }
            mark!("routed: check point behind told");
            put(s, LOOKED, 1);
        }
    }
    /// The `open_flag` cases: a waiting thread's step to its handler has ended while another
    /// thread's call is open. The program goes on only when that call does.
    pub(crate) fn stepped() {
        STEPPED.store(true, SeqCst);
    }
    static STEPPED: AtomicBool = AtomicBool::new(false);
    fn call_goes_on(s: &Session) {
        let named = std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("open_flag"));
        let open = |p: &Pending| matches!(p.kind, ReturnKind::Syscall);
        if selected() && named && s.pending.values().any(open) && STEPPED.swap(false, SeqCst) {
            mark!("routed: check point handler beside a call");
            put(s, LOOKED, 1);
        }
    }
    /// The process is held to check a signal that was sent again.
    #[allow(dead_code)]
    pub(crate) fn checked(alone: bool) {
        mark!("routed: check point held for a check alone={alone}");
    }
    /// The `lost_again*` cases: the first signal that was `sent` again is taken after the look, too, so the
    /// resume answers it with nothing.
    pub(crate) fn again(sent: bool) -> bool {
        static DONE: AtomicBool = AtomicBool::new(false);
        let again = std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("lost_again"));
        let hidden = selected() && again && sent && !DONE.swap(true, SeqCst);
        if hidden {
            mark!("routed: check point lost again");
        }
        hidden
    }
    /// Whether a signal that no stop reported is lost as beside an interrupt, although the
    /// resume could give it.
    /// Only the program's own signal is lost, not one that was sent `again`.
    pub(crate) fn loses(again: bool) -> bool {
        let late = test("sigwait_late") || test("sigwait_late_changed");
        selected() && !again && (late || lost_case())
    }
    /// The `lost_*` cases: a call drops the signal of a thread that is not the first one.
    fn lost_case() -> bool {
        std::env::var("UMBRA_PARK_TEST").is_ok_and(|t| t.starts_with("lost_"))
    }
    /// A look decided whether to send.
    pub(crate) fn looked(s: &Session) {
        if selected() && (test("sigwait_late") || test("sigwait_late_changed") || lost_case()) {
            put(s, LOOKED, 1);
        }
    }

    /// The handler that runs alone was seen open at the limit. Now it may jump out.
    pub(crate) fn looked_alone(s: &Session) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if selected() && test("one_jumps_late") && !SAID.swap(true, SeqCst) {
            put(s, LOOKED, 1);
            eprintln!("routed: check point alone look");
        }
    }

    /// The `near_*` cases: child 2 has ended during the first call, its report is in, and the
    /// platform has decided what it does about that end.
    pub(crate) fn decided(sessions: &[Session], index: usize) {
        static SAID: AtomicBool = AtomicBool::new(false);
        let named = test("near_other") || test("near_all") || test("near_left");
        if !selected() || !named || index != 0 || sessions.len() < 3 {
            return;
        }
        let s = &sessions[0];
        let still = s.news.notice == Notice::None
            && s.frame.is_none()
            && s.pending.is_empty()
            && s.handler_thread().is_none();
        if still && sessions[2].done && BEGUN.load(SeqCst) > 0 && !SAID.swap(true, SeqCst) {
            put(s, LOOKED, 1);
            eprintln!("routed: check point end decided");
        }
    }

    /// A held thread takes a signal, and children end, when a stop of another thread is there
    /// and the platform has not looked at it yet.
    ///
    /// The `ended_*` cases: that stop is a call, and the program has no `SIGCHLD` handler. The
    /// signal is `SIGUSR1`, or in `ended_one_child` the one of the child's end.
    ///
    /// The `near_two_*` cases: that stop is the step to the first call's handler, or in the
    /// `return` case the handler's return. The signal is the one of child 2's end. In the
    /// `usr1` cases `SIGUSR1` comes first, and the other one is pending behind it.
    ///
    /// The second thread was asked for its handler right before the `return` cases' stop, so the
    /// platform does not know its CPU time there. In the others it knows both.
    pub(crate) fn shown_at_look(sessions: &[Session], index: usize) -> Result<()> {
        static DONE: AtomicBool = AtomicBool::new(false);
        let child = test("near_two_shown");
        let quiet = test("ended_one_child");
        let ended = quiet || test("ended_one_usr1") || test("ended_two_usr1");
        let two = test("near_two_return_two_usr1");
        let (step, back) = (
            test("near_two_step_usr1"),
            two || test("near_two_return_usr1"),
        );
        if !selected() || !(child || ended || step || back) || index != 0 {
            return Ok(());
        }
        let s = &sessions[0];
        let known = |t: &ThreadId| *t == s.thread || s.news.held.contains_key(t);
        let ready = s.stopped
            && s.live.is_some()
            && s.news.signal == libc::SIGTRAP
            && s.parked.len() == 2
            && (back || s.parked.keys().all(known))
            && (child || step) == s.frame.is_some()
            && ended != s.parked.contains_key(&s.thread)
            && (!back || BEGUN.load(SeqCst) == 1 && s.handler_thread() == Some(s.thread));
        if !ready || DONE.swap(true, SeqCst) {
            return Ok(());
        }
        if step || back {
            send(s, libc::SIGUSR1, "look");
            held(s, libc::SIGUSR1, "look")?;
        }
        put(s, PAGE, 1);
        // Child 2, and the last one in the `two` case.
        let ends = |i: usize| if ended { i > 2 } else { i == 2 || i == 5 };
        // Handed back to the program, which is when the kernel sends the signal.
        let back = |c: &Session| {
            matches!(lookup(c.id.0.native_id as i32), Lookup::Found { status: SZOMB, ppid, .. }
                if ppid as u64 == s.id.0.native_id)
        };
        let children = sessions.iter().enumerate().filter(|(i, _)| ends(*i));
        let limit = Instant::now() + LIMIT;
        while !children.clone().all(|(_, c)| back(c)) {
            if Instant::now() > limit {
                return Err(unsupported("check point look: a child has not ended"));
            }
            std::thread::yield_now();
        }
        if ended && !quiet {
            send(s, libc::SIGUSR1, "look");
            held(s, libc::SIGUSR1, "look")?;
        }
        if child || quiet {
            held(s, libc::SIGCHLD, "look")?;
            mark!("routed: check point signal {} look", libc::SIGCHLD);
        }
        Ok(())
    }
    /// `two_signals_held_child`: a parked thread's signal comes while a `SIGCHLD` has no answer.
    pub(crate) fn held_child(s: &Session) {
        static DONE: AtomicBool = AtomicBool::new(false);
        if !selected() || !test("two_signals_held_child") || DONE.swap(true, SeqCst) {
            return;
        }
        send(s, libc::SIGUSR2, "beside");
        let limit = Instant::now() + Duration::from_secs(1);
        while taken(s.id.0.native_id as i32) != Some(libc::SIGUSR2) && Instant::now() < limit {
            std::thread::yield_now();
        }
        mark!("routed: check point signal 20 held");
    }

    /// The `held_*` cases: the program runs, and children end while it is stopped with `SIGUSR1`.
    /// The platform has looked at that stop, and the resume that gives the signal comes next.
    pub(crate) fn held_stop(sessions: &[Session], index: usize, signal: i32) -> Result<()> {
        static DONE: AtomicBool = AtomicBool::new(false);
        let named = std::env::var("UMBRA_PARK_TEST")
            .is_ok_and(|t| t.starts_with("held_") && !t.contains("early"))
            || test("two_signals_usr1")
            || test("two_signals_held_usr1");
        if !selected() || !named || index != 0 || signal != libc::SIGUSR1 {
            return Ok(());
        }
        if DONE.swap(true, SeqCst) {
            return Ok(());
        }
        let s = &sessions[0];
        put(s, PAGE, 1);
        // Handed back to the program, which is when the kernel sends the signal.
        let back = |c: &Session| {
            matches!(lookup(c.id.0.native_id as i32), Lookup::Found { status: SZOMB, ppid, .. }
                if ppid as u64 == s.id.0.native_id)
        };
        let limit = Instant::now() + LIMIT;
        if test("two_signals_held_usr1") {
            let pid = s.id.0.native_id as i32;
            send(s, libc::SIGUSR2, "beside");
            let limit = Instant::now() + Duration::from_secs(1);
            while taken(pid) != Some(libc::SIGUSR2) && Instant::now() < limit {
                std::thread::yield_now();
            }
            mark!("routed: check point signal {signal} held");
            eprintln!("routed: check point second signal shown={:?}", taken(pid));
            return Ok(());
        }
        // In `two_signals_usr1` only child 1 ends.
        let ends = if test("two_signals_usr1") {
            2
        } else {
            sessions.len()
        };
        while !sessions[1..ends].iter().all(back) {
            if Instant::now() > limit {
                return Err(unsupported("check point held: a child has not ended"));
            }
            std::thread::yield_now();
        }
        mark!("routed: check point signal {signal} held");
        if test("two_signals_usr1") {
            // Whether another thread can take a second signal while this one has no answer.
            let limit = Instant::now() + Duration::from_secs(1);
            while taken(s.id.0.native_id as i32) != Some(libc::SIGCHLD) && Instant::now() < limit {
                std::thread::yield_now();
            }
            let shown = taken(s.id.0.native_id as i32);
            eprintln!("routed: check point second signal shown={shown:?}");
        }
        Ok(())
    }

    /// The `used_*` cases: one thread waits, and a stop of the other one is there. Child 1 ends
    /// now, and the waiting thread has used CPU time since the last look: the kernel woke it for
    /// that end's signal, or in the `other` case for a `SIGUSR1` that it blocks. Returns whether
    /// child 1's report is to be read before that stop.
    ///
    /// In the `other` case no look comes between that `SIGUSR1` and this stop: `None`.
    pub(crate) fn rises(sessions: &[Session], index: usize) -> Result<Option<bool>> {
        static DONE: AtomicBool = AtomicBool::new(false);
        let other = test("used_other_usr1");
        if !selected() || !(other || test("used_blocked")) || index != 0 || DONE.load(SeqCst) {
            return Ok(Some(false));
        }
        let s = &sessions[0];
        let mut word = [0; 4];
        let sent = s.task.read(IDLE, &mut word).is_ok() && word != [0; 4];
        let at_call = s.stopped
            && s.live.is_some()
            && s.news.signal == libc::SIGTRAP
            && s.pending.is_empty()
            && s.parked.len() == 1
            && !s.parked.contains_key(&s.thread);
        if !at_call || other && !sent {
            return Ok((!sent).then_some(false));
        }
        let thread = *s.parked.keys().next().unwrap();
        let Some(known) = s.news.held.get(&thread).map(|rest| rest.time) else {
            return Ok(Some(false));
        };
        DONE.store(true, SeqCst);
        put(s, PAGE, 1);
        let pid = s.id.0.native_id as i32;
        // Handed back to the program, which is when the kernel sends the signal.
        let back = || {
            matches!(lookup(sessions[1].id.0.native_id as i32),
                Lookup::Found { status: SZOMB, ppid, .. } if ppid == pid)
        };
        let rose = || used(pid, thread).is_some_and(|(time, rests)| rests && time > known);
        let limit = Instant::now() + LIMIT;
        while !(back() && rose()) {
            if Instant::now() > limit {
                return Err(unsupported(format!(
                    "check point rise: ended={} known={known} now={:?}",
                    back(),
                    used(pid, thread)
                )));
            }
            std::thread::yield_now();
        }
        mark!("routed: check point rise");
        Ok(Some(other))
    }
    /// `used_blocked`: the platform has looked at the running program since the wait's answer.
    /// The second look with the same state comes after a complete first one.
    pub(crate) fn served(sessions: &[Session]) -> Result<()> {
        static LOOKS: AtomicU32 = AtomicU32::new(0);
        if selected() && (test("inner_open") || test("inner_open_eintr")) {
            return open_served(&sessions[0]);
        }
        if !selected() || !test("used_blocked") || !sessions.get(1).is_some_and(|c| c.reaped) {
            return Ok(());
        }
        let s = &sessions[0];
        let runs = s.live.is_some() && !s.stopped && s.pending.is_empty();
        if runs && holds(s.task.0)? == Some(0) && LOOKS.fetch_add(1, SeqCst) == 1 {
            put(s, LOOKED, 1);
        }
        Ok(())
    }

    /// The `inner_open` cases: child 1's call was put off, and the thread that it is for runs a
    /// handler that blocks `SIGCHLD`. The handler ends once the call is no longer put off, or
    /// after the second look with the same state.
    fn open_served(s: &Session) -> Result<()> {
        static LOOKS: AtomicU32 = AtomicU32::new(0);
        let runs = s.live.is_some() && !s.stopped && s.pending.is_empty();
        if !runs || LOOKS.load(SeqCst) > 1 || holds(s.task.0)? != Some(0) {
            return Ok(());
        }
        let mut word = [0; 4];
        if s.task.read(IDLE, &mut word).is_err() || word == [0; 4] {
            return Ok(());
        }
        if LOOKS.fetch_add(1, SeqCst) == 1 {
            mark!(
                "routed: check point handler open notice={:?}",
                s.news.notice
            );
            put(s, LOOKED, 1);
        }
        Ok(())
    }

    pub(crate) fn selected() -> bool {
        case("routed-waits")
    }

    /// Whether child `i`'s exit report stays unread until a poll has met it.
    pub(crate) fn hides(i: usize) -> bool {
        let polls = (test("early_poll") || test("early_poll_any")) && !fixture::POLLED.get();
        let first = (test("near_child_first") || test("near_exec")) && BEGUN.load(SeqCst) == 0;
        // `report_at_entry` reads the one of `one_wait_sigwait`.
        i == 1
            && (selected() && (polls || first || test("one_wait_sigwait"))
                || ordered("signal_first") && !STOPPED.load(SeqCst)
                || ordered("child_first") && !WAITS.load(SeqCst)
                || withheld("_no_end"))
    }
    /// The order that the test wants for the two reports of one end: the child's end and the
    /// parent's stop for `SIGCHLD`. Without a name here either can be read first.
    fn ordered(first: &str) -> bool {
        order().is_some_and(|order| {
            let name = WITHHELD.iter().find_map(|w| order.strip_suffix(w));
            name.unwrap_or(&order) == first
        })
    }
    /// What an order can also keep back, to show that the test then ends and says so: the
    /// child's end is never read, or the look at the child fails when the stop has come.
    const WITHHELD: [&str; 2] = ["_no_end", "_no_record"];
    fn withheld(what: &str) -> bool {
        order().is_some_and(|order| order.ends_with(what))
    }
    fn order() -> Option<String> {
        ((selected() || fixture::selected()) && !RELEASED.load(SeqCst))
            .then(|| std::env::var("UMBRA_PARK_ORDER").ok())
            .flatten()
    }
    /// The order failed. Nothing is held from here on, so the end of the run reads each report.
    static RELEASED: AtomicBool = AtomicBool::new(false);
    fn order_failed(why: &str) -> UmbraError {
        RELEASED.store(true, SeqCst);
        unsupported(format!("check point order: {why}"))
    }
    /// Asked at each poll of the child. Both reports are due once the kernel shows its end, and
    /// a held one waits for the other. This names the one that is missing after `LIMIT`.
    fn reports_due(child: &Session) -> Result<()> {
        static ENDS: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
        let held = ordered("child_first") || ordered("signal_first");
        if !held || REPORTED_END.load(SeqCst) {
            return Ok(());
        }
        let (pid, birth) = named_child(child)?;
        if !has_ended(lookup(pid), birth)? {
            return Ok(());
        }
        let now = Instant::now();
        if now <= *ENDS.lock().unwrap().get_or_insert(now + LIMIT) {
            return Ok(());
        }
        Err(order_failed(
            if WAITS.load(SeqCst) || STOPPED.load(SeqCst) {
                "the child's end was not reported"
            } else {
                "the stop for SIGCHLD did not come"
            },
        ))
    }
    fn named_child(child: &Session) -> Result<(i32, (u64, u64))> {
        let birth = child.birth;
        let birth = birth.ok_or_else(|| order_failed("the child's start is not known"))?;
        Ok((child.id.0.native_id as i32, birth))
    }
    /// Whether the kernel shows the end of the child with this start. A look that fails does
    /// not say that the child still runs.
    fn has_ended(found: Lookup, birth: (u64, u64)) -> Result<bool> {
        let why = match found {
            Lookup::Found { status, start, .. } if start == birth => return Ok(status == SZOMB),
            Lookup::Found { .. } => "another process has its number".into(),
            Lookup::Absent => "it is gone".into(),
            Lookup::Error(e) => e,
        };
        Err(order_failed(&format!("cannot look up the child: {why}")))
    }
    #[cfg(test)]
    #[test]
    fn order_child_lookup() {
        let found = |status, start| Lookup::Found {
            status,
            start,
            ppid: 1,
        };
        assert!(has_ended(found(SZOMB, (1, 2)), (1, 2)).unwrap());
        // A stop that comes while the child still runs is an earlier one.
        assert!(!has_ended(found(SZOMB - 1, (1, 2)), (1, 2)).unwrap());
        for (found, why) in [
            (found(SZOMB, (1, 3)), "another process has its number"),
            (Lookup::Absent, "it is gone"),
            (Lookup::Error("no answer".into()), "no answer"),
        ] {
            let end = has_ended(found, (1, 2)).unwrap_err().context;
            let named = format!("check point order: cannot look up the child: {why}");
            assert_eq!(end, named);
        }
        eprintln!("\nrouted: order_child_lookup verified");
    }
    /// `child_first`: a stop of the parent for `SIGCHLD` has arrived. It stays unread until the
    /// child's end is handled, and that end is not read before. A stop from before the child
    /// ended is for another signal, so it is read at once.
    fn stop_waits() -> Result<bool> {
        if !ordered("child_first") || REPORTED_END.load(SeqCst) {
            return Ok(false);
        }
        let Some((pid, birth)) = *CHILD_ENDS.lock().unwrap() else {
            return Ok(false);
        };
        let found = if withheld("_no_record") {
            Lookup::Error("withheld by the test".into())
        } else {
            lookup(pid)
        };
        if !has_ended(found, birth)? {
            return Ok(false);
        }
        if !WAITS.swap(true, SeqCst) {
            eprintln!("routed: check point signal waits for the child's end");
        }
        Ok(true)
    }
    static CHILD_ENDS: std::sync::Mutex<Option<(i32, (u64, u64))>> = std::sync::Mutex::new(None);
    static WAITS: AtomicBool = AtomicBool::new(false);
    /// The platform has read a stop of the program for `SIGCHLD`.
    static STOPPED: AtomicBool = AtomicBool::new(false);
    /// At a question about the program's `SIGCHLD` action. The kernel's record shows whether
    /// the program is stopped because a thread took that signal.
    pub(crate) fn stop_read(pid: i32) {
        if !(selected() || fixture::selected())
            || taken(pid) != Some(libc::SIGCHLD)
            || STOPPED.swap(true, SeqCst)
        {
            return;
        }
        if ordered("child_first") || ordered("signal_first") || test("sent_while_ready") {
            let first = if REPORTED_END.load(SeqCst) {
                "child's end"
            } else {
                "signal"
            };
            eprintln!("routed: check point {first} read first");
        }
    }
    pub(crate) fn polled(how: &str) {
        if selected() && !fixture::POLLED.replace(true) {
            mark!("routed: check point poll {how}");
        }
    }

    /// The kernel's record of a process (Darwin arm64 `kinfo_proc`).
    fn record(pid: i32) -> Option<[u32; 162]> {
        Record::read(pid).ok()?.map(|r| r.0)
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
        static AGAIN: AtomicBool = AtomicBool::new(false);
        let second = HELD.load(SeqCst);
        let twice = test("lost_twice") || test("lost_twice_behind") || test("lost_two");
        if !selected() || index != 0 || second && (!twice || AGAIN.load(SeqCst)) {
            return Ok(());
        }
        let name = std::env::var("UMBRA_PARK_TEST");
        // These lose the signal of the thread that makes the call. It can take that one only
        // once it runs, so the kernel has to have sent it before: the child is handed back.
        let itself = matches!(
            name.as_deref(),
            Ok("lost_beside_wait" | "lost_beside_blocked" | "lost_all_parked" | "kept_in_handler")
        );
        let ends = match (at, name.as_deref()) {
            ("call_entry", Ok(name)) if name.starts_with("lost_") => 1,
            ("call_entry", Ok("kept_in_handler" | "mixed_changed"))
            | ("exec", Ok("exec_loses")) => 1,
            ("call_return", Ok("unseen_call" | "unseen_sigwait")) => 1,
            ("call_entry", Ok("notice_call_entry"))
            | ("call_return", Ok("notice_call_return" | "sigwait_late" | "sigwait_late_changed"))
            | ("wait_return", Ok("late_child" | "return_waiting")) => 1,
            ("wait_return", Ok("return_ready")) | ("call_return", Ok("notice_merged")) => 2,
            _ => return Ok(()),
        };
        let regs = sessions[index].regs(thread)?;
        let descriptor = if at == "call_entry" {
            MARK
        } else {
            libc::EBADF as u64
        };
        let call = !matches!(at, "wait_return" | "exec");
        if call && (get(&regs, 16)? != 6 || get(&regs, 0)? != descriptor) {
            return Ok(());
        }
        // The program is itself started by an exec, and maps the page later.
        if at == "exec" && sessions[index].task.read(PAGE, &mut [0; 4]).is_err() {
            return Ok(());
        }
        HELD.store(true, SeqCst);
        AGAIN.store(second, SeqCst);
        if test("lost_own_sent") || second && test("lost_two") {
            // As the program's own signal: the kernel stores no details for it.
            send(&sessions[index], libc::SIGCHLD, "own");
            return held(&sessions[index], libc::SIGCHLD, "own");
        }
        let before = ended(sessions, index);
        assert!(second || before == 0, "a held child ended early");
        let ends = ends + before;
        sessions[index].write(PAGE, &(1 + second as i32).to_le_bytes())?;
        // A call loses the signal only if a thread takes it before the resume.
        let parent = sessions[index].id.0.native_id as i32;
        let child = sessions[1].id.0.native_id as i32;
        let back = || matches!(lookup(child), Lookup::Found { ppid, .. } if ppid == parent);
        let took = |at: &str| {
            at == "wait_return"
                || if itself {
                    back()
                } else {
                    taken(parent) == Some(libc::SIGCHLD)
                }
        };
        let limit = Instant::now() + LIMIT;
        while ended(sessions, index) < ends || !took(at) {
            if Instant::now() > limit {
                return Err(unsupported(format!(
                    "check point {at}: no end or no signal taken"
                )));
            }
            std::thread::yield_now();
        }
        mark!("routed: check point {at} ended={ends}");
        Ok(())
    }

    /// Before a look at a ready wait: a thread of the fixture has taken the child's
    /// signal or, for `sent_while_ready`, the one its handler sends once the wait is ready.
    /// The platform can have read the stop for the child's signal before the child's end
    /// (#702). Then that signal was taken, and no other one comes.
    pub(crate) fn signal_taken(s: &mut Session) -> Result<()> {
        let pid = s.id.0.native_id as i32;
        let test = std::env::var("UMBRA_PARK_TEST");
        let nested = test.as_deref() == Ok("sent_while_ready");
        if !nested
            && !matches!(
                test.as_deref(),
                Ok("last_call" | "worker_close" | "worker_close_blocked")
            )
            || nested && taken(pid) == Some(libc::SIGCHLD)
            || HELD.load(SeqCst)
        {
            return Ok(());
        }
        // The handler sends the second signal only once the word below is set. Until the stop
        // for the first one is read, a signal that is taken is that first one.
        let second = nested && STOPPED.load(SeqCst);
        if second || !nested {
            HELD.store(true, SeqCst);
        }
        if !nested && STOPPED.load(SeqCst) {
            eprintln!("routed: check point signal taken before the look, and its stop was read");
            return Ok(());
        }
        if second {
            assert_eq!(s.task.copy_pages(PAGE, &1i32.to_le_bytes()), (4, 0));
        }
        let limit = Instant::now() + LIMIT;
        while taken(pid) != Some(libc::SIGCHLD) {
            if Instant::now() > limit {
                return Err(unsupported("check point signal taken: none was taken"));
            }
            std::thread::yield_now();
        }
        if second || !nested {
            eprintln!("routed: check point signal taken before the look");
        }
        Ok(())
    }

    /// The `signal_*` cases: before a ready wait, at its return, or in one of the
    /// questions to a thread whose wait stays parked.
    pub(crate) fn question(s: &Session, thread: ThreadId, at: &str) -> Result<()> {
        // "woken": the wait's own child has ended, and the thread is asked before the answer.
        let parked = s.parked.contains_key(&thread);
        signal(if parked { at } else { "woken" }, s.id.0.native_id)
    }
    /// Before a wait that the kernel can answer. In `left_wait` it is the one that follows
    /// the wait its handler left, for which the fixture sets `ASLEEP`.
    pub(crate) fn before(s: &Session) -> Result<()> {
        static AFTER: AtomicBool = AtomicBool::new(false);
        let pid = s.id.0.native_id;
        if !selected() || !test("left_wait") {
            return signal("before", pid);
        }
        let mut word = [0; 4];
        s.task.read(ASLEEP, &mut word)?;
        if word != [0; 4] && !AFTER.swap(true, SeqCst) {
            // SAFETY: signals only the stopped fixture.
            assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGALRM) }, 0);
            mark!("routed: check point signal {} before", libc::SIGALRM);
        }
        Ok(())
    }
    pub(crate) fn signal(at: &str, pid: u64) -> Result<()> {
        let Some(name) = std::env::var("UMBRA_PARK_TEST").ok().filter(|_| selected()) else {
            return Ok(());
        };
        let case = match name.as_str() {
            "left_wait" => Some("mask_usr1"),
            "inner_wait" | "inner_open" | "inner_open_eintr" => Some("woken_usr1"),
            name => name.strip_prefix("signal_").or(name.strip_prefix("eintr_")),
        };
        let number = match case.and_then(|n| n.strip_prefix(at)) {
            Some("_usr1" | "_two_usr1") => libc::SIGUSR1,
            Some("_alrm") => libc::SIGALRM,
            _ => return Ok(()),
        };
        if !SENT.swap(true, SeqCst) {
            // SAFETY: signals only the stopped fixture.
            assert_eq!(unsafe { libc::kill(pid as i32, number) }, 0);
            mark!("routed: check point signal {number} {at}");
        }
        Ok(())
    }
}

// Darwin arm64 SDK kinfo_proc (libc has no Apple definition). The kernel
// sets p_sigignore for default SIGCHLD too. Explicit ignore and SA_NOCLDWAIT
// set P_NOCLDWAIT, which removes the status needed for a native answer.
/// Whether a child's end calls a handler now. An ignored one is no failure here.
pub(super) fn child_caught(pid: i32) -> Result<bool> {
    #[cfg(all(test, feature = "test-park-order"))]
    if pid >= i32::MAX - 2 {
        // The peers' processes: default, unavailable and caught.
        return match i32::MAX - pid {
            1 => Err(unsupported("park: SIGCHLD action unavailable")),
            n => Ok(n == 2),
        };
    }
    Ok(Record::read(pid)?.is_some_and(|r| r.caught()))
}

pub(super) fn child_action(pid: i32) -> Result<bool> {
    #[cfg(all(test, feature = "test-park-order"))]
    if pid == i32::MAX || pid == i32::MAX - 2 {
        // The peer uses synthetic PIDs for default and caught actions.
        return Ok(pid == i32::MAX - 2);
    }
    #[cfg(feature = "test-park-order")]
    waits::stop_read(pid);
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

    pub(super) fn case() -> Option<String> {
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
                mark!("routed: check point parent entry call={call}");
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
    /// The thread whose call Umbra answered itself, while that answer is queued.
    /// In production it is the queue's only event, except behind a root exit put
    /// off while a child's cleanup runs (#622). Here it is always delivered next,
    /// ahead of the next entry or fault of either order.
    static REPLY: std::sync::Mutex<Option<ThreadId>> = std::sync::Mutex::new(None);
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
        if case().is_none() && super::stat_order::case().is_none() {
            return;
        }
        *REPLY.lock().unwrap() = backend.events.iter().find_map(|event| match event {
            TraceEvent::SyscallExit { thread, .. } => {
                let live = backend.sessions.iter().filter_map(|s| s.live.as_ref());
                let mut kernel = live.map(|live| live.returned_syscall);
                (!kernel.any(|returned| returned == Some(*thread))).then_some(*thread)
            }
            _ => None,
        });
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
        if let Some(owner) = *REPLY.lock().unwrap() {
            return !matches!(event, TraceEvent::SyscallExit { thread, .. } if *thread == owner);
        }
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
        mark!("routed: check point deliver {name}");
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
                    mark!("routed: check point {name} {what}");
                }
            }
        }
    }
}
