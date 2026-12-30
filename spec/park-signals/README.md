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
| `NoEndlessWait` | If nothing more can happen, one native run that looks the same rests too. |
| `Settled` | Every run comes to rest. With `NoEndlessWait`, no thread waits without a limit that native has. |
| `OnlyNamed` | A refusal has one of the reasons in `Named`. |
| `OnlyNeeded` | A `sigwait` is refused only if a child that the lost signal can stand for is collected, or no native run could give it the signal. |

**One allowance, `LateCalls`. This is a limit of the product, not only of the
model.** After Umbra has lost a `SIGCHLD`, the handler call can come later than it
can natively: the thread can have run on, or its next call can have returned,
before its handler begins. The call then comes exactly once, on the thread that
lost the signal, and nobody else gets the signal. The one other end is that a
`sigwait` takes it while no program can tell this from a child that has just
ended. `late-call-is-not-native` shows that the repair needs this allowance.

## Native rules and their grounds

Source is `xnu-12377.121.6`, the newest public one. The measurements were made
on `xnu-13432.41.4`. *Measured* means a program without Umbra, three equal runs.

| Rule | Ground |
| --- | --- |
| N1. `SIGCHLD` goes to the first thread that does not block it or waits for it | `kern_sig.c:1941-1975`; measured for two threads |
| N2. If every thread blocks it, it is pending on the first | `kern_sig.c:1970`; measured |
| N3. A thread that sleeps in `sigwait` for the signal returns with it | `kern_sig.c:2287-2304` |
| N4. With a cancel request 330 gives `EINTR` before it looks at the set, and the library ends the thread. 422 does not ask | `kern_sig.c:914-931`, `:1207-1211`; measured for a null, an unreadable, an empty and a valid set |
| N5. A wait gives an ended child, sleeps while one runs, else gives `ECHILD` | `kern_exit.c:3036` and following |
| N6. A wait that collects the only child left drops a pending `SIGCHLD` that its thread blocks | `kern_exit.c:3145-3163`; measured, also that it stays with another child left |
| N7. `sigwait` copies the set once and takes a pending signal of any thread | `kern_sig.c:1226-1292`; measured for a signal pending on another thread |
| N8. An open signal's handler runs before the code after a call. A sleeping `sigwait` blocks every signal outside its set | `kern_sig.c:1270`; the second part measured |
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

`expectations.tsv` has the required result of each configuration. `settle-*`
without a further word has to pass. `settle-no-*` removes one safeguard each and
has to violate a property. `stub-*`, `before-*` and `no-check` are faults of the
earlier forms. The routed cases `lost_taken_ends`, `lost_taken_cancel_sets`,
`lost_taken_cancel_leaves` and `lost_taken_later` show the first four `stub-*`
ones in a run.

## Omitted

- Another handler installed while a call is owed or beside an open call, also one
  with the other `SA_RESTART`. The model has one handler for each signal.
- `fork` and `exec`.
- A `SIGCHLD` that the program sent itself and that was lost. It stands for no
  child. The code never settles it: the `sigwait` waits, or the run ends.
- A stop is one step, because the whole process is held during it. The debug
  helper's packets and time limits are not modelled. A hold that the source ends
  after a time limit simply lasts here.
- Losses are chosen freely, not from the orders that cause them.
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
- How long the owed thread may go first (one second in the code), and how the code
  sees that it blocks the signal.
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
