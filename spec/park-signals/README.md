# Parked waits and signal calls

Current state: a checked model of what `native/park.rs` does with a `sigwait`
beside an owed `SIGCHLD` handler call (the design is named *settle*), and of its
earlier forms. Scope: this directory.

One routed process has two or three threads and one to three children. Umbra can
lose a `SIGCHLD` when it answers a stop with no signal. It then owes that thread
a handler call and sends the signal again. The question is what the program can
see meanwhile.

## How the two layers are compared

`ParkSignals.tla` has the kernel's rules once. The native layer and the traced
process both use them. The variable `nat` is the set of all native states that
fit what the program has seen: each call that it makes, each answer, where each
handler begins, its saved place and argument and its mask, and each thread's
end. An event that no native state allows makes the set empty. So the model does
not need a list of faults to look for.

| Property | Meaning |
| --- | --- |
| `AsNative` | What the program has seen is one native behaviour, or the run was refused. |
| `NoEndlessWait` | If nothing more can happen, one native run that looks the same rests too, with no handler call still to come. |
| `Settled` | Every run comes to rest. With `NoEndlessWait`, no thread waits without a limit that native has. |
| `OnlyNamed` | A refusal has one of the reasons in `Named`. |
| `OnlyNeeded` | A `sigwait` is refused only if a child that the lost signal can stand for is collected, or no native run could give it the signal. |

These are definitions. Only `settle-ends` and `runs-on-ends` (`KeptEnds`)
check `Settled`.
`NoEndlessWait` alone compares terminal states. The shipped configurations use one
child and one loss at most, except for two-thread cases with two children and up to
two losses. A fixed three-child order was exploratory only. Broader two-child
searches with arbitrary two calls and with three threads stopped at the space and
time limits respectively; neither is a pass.

**One allowance, `LateCalls`. This is a limit of the product, not only of the
model.** After Umbra has lost a `SIGCHLD`, the handler call can come later than it
can natively: the thread can have run on, or its next call can have returned,
before its handler begins. The call then comes exactly once, on the thread that
lost the signal, or the run ends with the reason, except in cases such as
`late-call-rests` below. Nobody else gets the signal, except a `sigwait` that takes it
when the model still allows settlement (#663, #664, #665).
`late-call-is-not-native` shows that the repair needs this allowance.

A late call is still an owed one. In the comparison its thread cannot end before it,
also not by a cancel request, and nothing rests while it is still to come. So a call
that never comes is a fault, unless the run ends with Umbra's reason. In
`settle-forgets-ended`, `-cancelled` and `-asleep` the first two faults clear the
debt on exit; the third sends to a sleeping thread without refusing and leaves the debt
outstanding. Each has to violate a property.

**A thread that maps a lent file.** Umbra lends the file at one stop, the thread makes
the kernel's own `mmap`, and a second stop reports it (`loan`). The report of a private
mapping can ask for a second loan (`again`). From the first loan to the last report no other
thread runs any of the program's code, not even one that is owed a handler call: its signal
is sent after the report. The mapping thread blocks every signal from before the first stop
until after the last one. An `msync` uses the same rules, with one loan.

A held thread that sleeps in the kernel can still take a signal. What happens then depends on
where it sleeps:

- **In a parked wait** it took an ordinary signal. It gets one step beside the loan, up to the
  start of its handler, and stands there. The step is prepared first (`Prepares`), for the next
  resume only, with its thread and its signal. `Steps` is that resume, and nothing else may pass.
  The handler's first instruction, and the question whether the handler was installed with
  `SA_RESTART`, wait for the last report (`HandlerGoesOn`).
- **Anywhere else** the stop is answered with no signal (`Keeps`). A `SIGCHLD` is owed, as after any
  other loss. An ordinary signal is kept. After the last report, also after a second loan, the
  kept signal is sent to the same thread again (`GivesKept`). It comes before any thread runs
  on and before a parked wait is woken.

| Configuration | Result |
| --- | --- |
| `loan-waits*`, `loan-beside`, `loan-children`, `loan-three` | hold: two waits, a blocked signal, two children, three threads |
| `loan-signal`, `loan-signal-restart` | hold: an ordinary signal taken in a parked wait, without and with `SA_RESTART` |
| `loan-kept`, `loan-kept-runs`, `loan-kept-three` | hold: an ordinary signal kept for a thread in `sigsuspend`, for one that runs, and beside a parked wait |
| `loan-suspend` | holds: a child's signal owed to a thread in `sigsuspend` |
| `loan-signal-order`, `loan-signal-order-again` | a thread does stand at its handler during a loan, and during a second one: `NeverStands` and `NeverStandsAgain` are false |
| `loan-kept-order`, `loan-suspend-order`, `loan-kept-given` | a signal is kept, or a call owed, during a second loan, and a kept signal is sent again: `NeverKeepsAgain`, `NeverOwesAgain` and `NeverGivesKept` are false |
| `loan-lets-beside`, `loan-kept-beside`, `loan-suspend-beside` | an owed or kept signal is sent at once: `LoanIsAlone` is violated |
| `loan-takes-signals`, `loan-opens-between` | the mapping thread takes a signal, or the others run between the report and the second loan: `LoanIsAlone` is violated |
| `loan-kept-lost`, `loan-suspend-lost` | the signal is not kept or owed: `AsNative` and `NoEndlessWait` are violated |
| `loan-kept-stays`, `loan-suspend-stays` | it is never sent again: `NoEndlessWait` is violated |
| `loan-kept-run-first`, `loan-kept-wake-first` | a thread runs or a parked wait wakes before the kept signal is sent again: `AsNative` is violated |
| `loan-kept-twice`, `loan-suspend-twice` | its record stays when its handler begins, so it is sent again and the handler gets a second call: `AsNative` is violated |
| `loan-signal-other-thread`, `loan-signal-other-signal`, `loan-signal-twice` | the resume beside the loan runs another thread, gives another signal, or uses the prepared step again: `LoanIsAlone`, `AsNative` and `LoanIsAlone` are violated |
| `loan-signal-runs`, `loan-signal-asks` | the step runs on into the handler, or the question comes at once: `LoanIsAlone` is violated |
| `loan-signal-refused` | the step is refused: the run ends without one of the named reasons |
| `loan-signal-lost`, `loan-signal-stays` | the step gives no signal, or the handler never goes on: `AsNative` and `NoEndlessWait` are violated |

The two `-twice` cases are about a signal that was kept or owed in a loan and carried over the
second one. Only for them `marks` remembers that; in every other configuration it stays empty. In
`loan-suspend-order`, `-stays` and `-beside` a `SIGCHLD` is lost in a loan only (`LosesOutside` is
off). Otherwise a loss before the loan would give the same result.

**When the signal is sent again.** Normally the code sends it before the thread runs any
of its own code, and a signal that a thread can take comes before its next call.
`RunsOn` allows a resume before the resend. A loss can be found during the resume
(`Session::unseen`), or the losing thread's own signal stop can prevent a resend there
(`Session::send_stopped`). A handler query may still intervene. With `RunsOn` the model
lets the thread run on for any time, also past stops at which the code would send.
`runs-on-*` are the nine passing `settle-*` programs other than `settle-rests`, with it.
`settle-forgets-ended`, `settle-forgets-asleep` and `stub-needless` show their fault only with it.

**A call that never comes: `late-call-rests`.** With `RunsOn` the thread learns that the
child is collected, blocks `SIGCHLD`, and then sleeps in a `sigwait` for another signal.
The signal that is sent again stays pending, so the handler call does not come while
the program sleeps, and Umbra gives no warning then. If the program ends, the run ends
with the reason. This violates `NoEndlessWait` and is a stated limit of the product
(#667, related to #658). It is wider than this one program: any endless sleep with
`SIGCHLD` blocked has the same effect, not only a `sigwait` for another signal. No run
has shown it.
Without the exception the same program passes (`settle-rests`).

## Native rules and their grounds

Source is `xnu-12377.121.6`, the newest public one. The measurements were made
on `xnu-13432.41.4`. *Measured* means a program without Umbra, three equal runs.

| Rule | Ground |
| --- | --- |
| N1. `SIGCHLD` goes to the first thread that does not block it or waits for it | `kern_sig.c:1941-1975`; measured for two threads with the first eligible; general selection from source |
| N2. If every thread blocks it, it is pending on the first | `kern_sig.c:1970`; measured |
| N3. A thread that sleeps in `sigwait` for the signal returns with it | `kern_sig.c:2287-2304` |
| N4. With a cancel request 330 gives `EINTR` before it looks at the set, and the library ends the thread. 422 does not ask | `kern_sig.c:914-931`, `:1207-1211`; measured for a null, an unreadable, an empty and a valid set |
| N5. A wait gives an ended child, sleeps while one runs, else gives `ECHILD` | `kern_exit.c:3036` and following |
| N6. A wait that collects the only child left drops a pending `SIGCHLD` that its thread blocks | `kern_exit.c:3145-3163`; measured, also that it stays with another child left |
| N7. `sigwait` copies the set once and takes a pending signal of any thread | `kern_sig.c:1226-1292`; measured for a signal pending on another thread |
| N8. An open signal's handler runs before the code after a call. A sleeping `sigwait` blocks every signal outside its set | `kern_sig.c:1270`, source; native trials with a handler signal saw no handler during the wait, with and without restart |
| N9. An interrupted wait begins again or gives `EINTR`, by `SA_RESTART` | the native half of the routed `eintr` cases |
| N10. `sigsuspend` always gives `EINTR`, and its thread's mask comes back after the handler | `kern_sig.c:889-894` |

## Designs and configurations

| `Check` | What happens to a `sigwait` while a call is owed |
| --- | --- |
| `none` | nothing; the call can take the signal that was sent again |
| `refuse` | the run ends |
| `stub` | an earlier form: the call is made from another stub with a copy of the set, or its thread is held |
| `alone` | the call begins at its own place while every other thread is held |

With `Settles`, `alone` is *settle*, which the code has. A lost signal can stand for the children
that had ended when it was lost and for which no handler call had begun since.
If the set has `SIGCHLD` and none of these children is collected, the signal is
made pending and the call takes it. Then nothing is owed for them any more:
natively they can have ended just then. If one of them is collected, the thread
is held while the owed thread can take its call, and otherwise the run ends with
the reason. Another ended child that is still there is not enough
(`settle-no-own-child`).

`expectations.tsv` has the required result of each configuration. `settle-*` without `no` or `forgets`, and `runs-on-*`, have to pass. `settle-no-*` and `settle-forgets-*` remove one safeguard
each and have to violate a property. `stub-*`, `before-*` and `no-check` are faults of the
earlier forms. The routed cases `lost_taken_ends`, `lost_taken_cancel_sets`,
`lost_taken_cancel_leaves` and `lost_taken_later` show the first four `stub-*`
ones in a run.

## Omitted

- Another handler installed while a call is owed or beside an open call, also one
  with the other `SA_RESTART`. The model has one handler for each signal.
- `fork` and `exec`.
- What `sigpending` shows. A signal that is sent again is pending on its own thread, and
  natively a new one can go to another thread. Two reads around the send could tell the
  two apart (#663).
- Where a lost signal came from. A lost self-sent `SIGCHLD` with no newly recorded child end
  cannot settle. The source of a signal is not tracked separately, so an ended child that has
  nothing to do with the signal can settle it (#664).
- Which thread's signal a `sigwait` took. Here Umbra knows it. The code takes the first thread
  to which it sent one (#665).
- When the code notices that an owed thread has ended. Here the run refuses at the
  owed thread's end. There is no separate process exit action. The code checks overdue
  calls at program exit; a fresh resend with no intervening stop and no run-on need not
  give a warning. In the code the end of the thread is noticed before the signal is sent
  again; after that the run ends with the reason when the program ends.
- During a loan: a signal whose default action ends the process. In a parked wait its step is
  the prepared one and has no handler to begin. Elsewhere it is kept and ends the process after the
  report. Either way no state of the program follows that a property could look at. Also a `SIGCHLD`
  without a handler, and two different kept signals: here only one signal is ordinary.
- A parked wait's `SIGCHLD` stays pending here until after the report. In the code it is owed and
  sent again.
- In the code the thread of a kept signal runs alone until it has taken the signal. Here the others
  can run beside it, which allows more orders.
- A stop is one step, because the whole process is held during it. The debug
  helper's packets and time limits are not modelled. A hold that the source ends
  after a time limit simply lasts here.
- Losses are chosen freely, not from the orders that cause them. On the
  traced side we give an open pending signal priority even over a mask change or a memory
  write on a running thread. We do not check that order.
- Setting a window aside to ask for the handler is one condition on the late
  call (`AsideOwn`, `AsideOther`), not a sequence of calls.
- `SA_SIGINFO` details, `WNOHANG`, a wait for one child, ignored signals and calls
  inside a handler.
- A direct system call that does not use the library's stub, and memory that
  another process changes.
- Which thread the kernel chooses among work queue threads.
- Signals for a thread with a cancel request: it takes none here. The code also
  asks for that request only right before it would end the run or hold the thread
  for an open window. Here the call begins at once.
- That the owed thread normally goes first, until one second from the first waiting stop without
  a window, and that a cancel request can be seen late meanwhile (#659). How the code sees that
  the owed thread blocks the signal.
- A thread that reads another thread's registers.

**Fairness:** weak fairness of the whole next step. The programs are finite, so
some enabled step is always taken in the end. It does not promise a time.

## Sites

`sites.json` names the functions of `native.rs` and `native/park.rs` for which
each action stands. An action that only an earlier form has names what replaced
it. `check.py` first checks that every action has a site and
that each function exists. This does not check what the functions do. No trace
is compared with this model.

Run it as described for [routed requests](../routed-request/README.md). The
hosted job runs the configurations of every model in three parts at the same
time (`TLC_PART=1/3` and so on). Each part checks the whole manifest first. A model
result never replaces the routed tests.
