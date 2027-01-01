---------------------------- MODULE ParkSignals ----------------------------
\* Parked waits and signal calls of one routed process: README.md has the
\* rules' grounds, the omitted behaviour and the fairness assumption.
EXTENDS Naturals, Sequences, FiniteSets
CONSTANTS
  Threads,      \* 1..n, in the order in which the kernel looks at them
  Kids,         \* children, all running at the start
  Prog,         \* for each thread a sequence of sets: one call of each is made
  Restart,      \* SA_RESTART of both handlers
  FirstBlocked, \* the threads that block SIGCHLD at the start
  LateCalls,    \* the one allowance: a handler call for a child can come late
  MaxLoss,      \* how many SIGCHLD stops can be answered with no signal
  RunsOn,       \* the exception: the resume that loses it lets its thread run on
  \* The design of the check on sigwait: "none", "refuse", "stub" or "alone".
  \* The code has "alone" with every safeguard.
  Check,
  \* Safeguards. All are TRUE in a complete design.
  SeveralWaits, AsideOther, AsideOwn,
  FreshCopy, RestoresAtStop, KernelRefuses, ByNumber, DropsDead, KeepsCancel,
  SeesSet, HoldsOthers, Settles, AsksCollected,
  \* Where a call that cannot come any more ends the run: "ended", "cancelled"
  \* and "asleep". Without one of them Umbra forgets the call there.
  Refuses
VARIABLES
  k,     \* the kernel's state of the traced process: the type of a native state
  mem,   \* the set in the program's memory, for calls that use it
  nat,   \* every native state that fits what the program has seen
  u      \* Umbra's own state
vars == <<k, mem, nat, u>>

Min(S) == CHOOSE x \in S: \A y \in S: x <= y

----------------------------------------------------------------------------
\* THE KERNEL AND THE LIBRARY. A state x has the children and the threads.
\* Signals: C is SIGCHLD with a handler, A another one with a handler, W one
\* that every thread blocks and that only sigwait takes.

Alive(x) == {t \in Threads: x.th[t].st # "ended"}
Set(x, t, m) == IF x.th[t].op[3] = {"mem"} THEN m ELSE x.th[t].op[3]
IsWait(x, t, name) == x.th[t].st = "in" /\ x.th[t].op[1] = name
Waits(x, t, sig) == IsWait(x, t, "sigwait") /\ sig \in x.th[t].cs
Blocks(x, t, sig) == sig = "W" \/ (sig = "C" /\ x.th[t].blocks)

\* N1, N2. kern_sig.c:1941-1975, 2166-2178: the first thread that does not
\* block the signal or waits for it, else the first one.
Taker(x, sig) ==
  LET can == {t \in Alive(x): x.th[t].cancel = "no" /\ (~Blocks(x, t, sig) \/ Waits(x, t, sig))}
  IN Min(IF can # {} THEN can ELSE Alive(x))
\* N3. kern_sig.c:2248, 2287-2304.
Post(x, t, sig) ==
  IF Waits(x, t, sig)
  THEN [x EXCEPT !.th[t].st = "back", !.th[t].val = sig]
  ELSE [x EXCEPT !.th[t].pend = @ \cup {sig}]
KidEnds(x) ==
  IF Alive(x) = {} THEN {}
  ELSE {LET y == [x EXCEPT !.kid[c] = "ended"] IN Post(y, Taker(y, "C"), "C"):
        c \in {c \in Kids: x.kid[c] = "runs"}}

Back(x, t, val) == [x EXCEPT !.th[t].st = "back", !.th[t].val = val]
Cancels(x, t) ==
  /\ x.th[t].cancel = "asked"
  /\ \/ x.th[t].op[1] \in {"wait", "sigsuspend"}
     \/ (x.th[t].op[1] = "sigwait" /\ x.th[t].op[2] = 330)
\* N4. A cancel request ends the call first, and the library ends the thread.
Cancelled(x, t) == [Back(x, t, "cancelled") EXCEPT !.th[t].cancel = "done"]
\* N5, N6. kern_exit.c:3145-3163: a wait that collects the only child left
\* drops a pending SIGCHLD that its thread blocks.
Reap(x, t) ==
  {LET y == [Back(x, t, c) EXCEPT !.kid[c] = "collected"]
   IN IF x.th[t].blocks /\ \A d \in Kids: y.kid[d] = "collected"
      THEN [y EXCEPT !.th[t].pend = @ \ {"C"}] ELSE y:
   c \in {c \in Kids: x.kid[c] = "ended"}}
\* N7. kern_sig.c:1226-1292: the set is copied once, then the first thread with
\* a wanted pending signal gives it, the lowest number first.
SigwaitBegins(x, t, set) ==
  IF set = {} THEN Back(x, t, "refused")
  ELSE LET has == {v \in Threads: x.th[v].pend \cap set # {}}
       IN IF has = {} THEN [x EXCEPT !.th[t].st = "in", !.th[t].cs = set]
          ELSE LET v == Min(has)
                   sig == IF "C" \in x.th[v].pend \cap set THEN "C" ELSE "W"
               IN Back([x EXCEPT !.th[v].pend = @ \ {sig}], t, sig)
\* A call reaches the kernel. `set` is what a sigwait's pointer shows now.
Enter(x, t, set) ==
  LET op == x.th[t].op IN
  IF Cancels(x, t) THEN {Cancelled(x, t)}
  ELSE CASE op[1] = "sigwait" -> {SigwaitBegins(x, t, set)}
    [] op[1] = "wait" ->
         IF \E c \in Kids: x.kid[c] = "ended" THEN Reap(x, t)
         ELSE IF \E c \in Kids: x.kid[c] = "runs"
              THEN {[x EXCEPT !.th[t].st = "in"]} ELSE {Back(x, t, "ECHILD")}
    [] op[1] = "sigsuspend" ->
         {[x EXCEPT !.th[t].st = "in", !.th[t].was = x.th[t].blocks, !.th[t].blocks = FALSE]}
    [] op[1] \in {"file", "map"} -> {Back(x, t, "ok")}
    [] op[1] = "block" -> {Back([x EXCEPT !.th[t].blocks = TRUE], t, "ok")}
    [] op[1] = "unblock" -> {Back([x EXCEPT !.th[t].blocks = FALSE], t, "ok")}
    [] op[1] = "send" ->
         {Back(IF x.th[op[2]].st = "ended" THEN x ELSE Post(x, op[2], op[3]), t, "ok")}
    [] op[1] = "cancel" ->
         {Back(IF x.th[op[2]].cancel = "no" /\ x.th[op[2]].st # "ended"
               THEN [x EXCEPT !.th[op[2]].cancel = "asked"] ELSE x, t, "ok")}
    [] op[1] = "join" -> IF x.th[op[2]].st = "ended" THEN {Back(x, t, "ok")} ELSE {}
\* A sleeping call ends: a child for a wait, a request for a cancelled one.
Wakes(x, t) ==
  IF x.th[t].st # "in" THEN {}
  ELSE IF Cancels(x, t) THEN {Cancelled(x, t)}
  ELSE IF x.th[t].op[1] = "wait"
       THEN IF \E c \in Kids: x.kid[c] = "ended" THEN Reap(x, t)
            ELSE IF \A c \in Kids: x.kid[c] = "collected" THEN {Back(x, t, "ECHILD")} ELSE {}
  ELSE {}

\* N8. A thread takes an open signal in its own code, at a call that has not
\* begun, on the way back from one, and in wait4 and sigsuspend. A sleeping
\* sigwait blocks every signal outside its set (kern_sig.c:1270; measured).
Takes(x, t) ==
  IF x.th[t].cancel # "no" \/ x.th[t].st \in {"ended"} \/ IsWait(x, t, "sigwait") THEN {}
  ELSE {sig \in x.th[t].pend \cup (IF x.th[t].due > 0 THEN {"C"} ELSE {}): ~Blocks(x, t, sig)}
Name(op) == op[1]
\* The place that a handler finds in its saved registers.
PlaceOf(x, t) ==
  LET s == x.th[t].st IN
  CASE s = "user" -> <<"user">>
    [] s = "handler" -> <<"handler">>
    [] s = "at" -> <<"at", Name(x.th[t].op)>>
    [] s = "back" -> <<"after", Name(x.th[t].op)>>
    [] s = "in" -> IF x.th[t].op[1] = "wait" /\ Restart
                   THEN <<"at", "wait">> ELSE <<"after", Name(x.th[t].op)>>
\* N9, N10. The handler runs with SIGCHLD blocked. A wait begins again or ends
\* with EINTR, by the flag. sigsuspend ends, and its thread's mask comes back.
Begins(x, t, sig) ==
  LET r == x.th[t]
      asleep == r.st = "in"
      then == IF ~asleep THEN r.st
              ELSE IF r.op[1] = "wait" /\ Restart THEN "at" ELSE "back"
      val == IF asleep THEN "EINTR" ELSE r.val
      mask == IF asleep /\ r.op[1] = "sigsuspend" THEN r.was ELSE r.blocks
      due == sig = "C" /\ r.due > 0
  IN [x EXCEPT !.th[t].pend = IF due THEN @ ELSE @ \ {sig}, !.th[t].due = IF due THEN @ - 1 ELSE @,
        !.th[t].st = "handler", !.th[t].blocks = TRUE,
        !.th[t].val = val, !.th[t].stack = <<[st |-> then, blocks |-> mask]>> \o @]
Ends(x, t) ==
  LET f == Head(x.th[t].stack) IN
  [x EXCEPT !.th[t].st = f.st, !.th[t].blocks = f.blocks, !.th[t].stack = Tail(@)]
\* The thread's code goes on with the call's answer. N8: an open signal is first.
Answers(x, t) ==
  IF x.th[t].val = "cancelled" THEN [x EXCEPT !.th[t].st = "ended", !.th[t].op = <<"none">>]
  ELSE [x EXCEPT !.th[t].st = "user", !.th[t].op = <<"none">>, !.th[t].val = "none",
                 !.th[t].cs = {}]
Calls(x, t, op) ==
  [x EXCEPT !.th[t].st = "at", !.th[t].op = op, !.th[t].pc = @ + 1]
Over(x, t) == [x EXCEPT !.th[t].st = "ended", !.th[t].op = <<"none">>]

----------------------------------------------------------------------------
\* THE NATIVE LAYER. Steps that the program cannot see, and what each event
\* that it can see leaves of a state.
\* The allowance: the thread took SIGCHLD, and its handler begins later. The
\* call still has to come, once and on this thread, and nothing else can get
\* the signal. So the thread cannot end before it (After), and nothing rests
\* while it is still to come (Rests).
Postponed(x, t) ==
  IF LateCalls /\ x.th[t].st \in {"user", "at", "back"}
     /\ "C" \in x.th[t].pend /\ x.th[t].due < MaxLoss /\ "C" \in Takes(x, t)
  THEN {[x EXCEPT !.th[t].pend = @ \ {"C"}, !.th[t].due = @ + 1]} ELSE {}
Hidden(x, m) == KidEnds(x) \cup
  UNION {Postponed(x, t) \cup (IF x.th[t].st = "at" THEN Enter(x, t, IF x.th[t].op[1] = "sigwait" THEN Set(x, t, m) ELSE {})
          ELSE {}) \cup Wakes(x, t): t \in Threads}
RECURSIVE Closing(_, _, _)
Closing(all, new, m) ==
  LET more == UNION {Hidden(x, m): x \in new} \ all
  IN IF more = {} THEN all ELSE Closing(all \cup more, more, m)
\* With every state that hidden steps lead to. `nat` is always closed so.
Closed(S, m) == Closing(S, S, m)
After(e) ==
  LET t == e.t IN
  CASE e.is = "call" -> {Calls(x, t, e.op): x \in {x \in nat: x.th[t].st = "user"}}
    [] e.is = "answer" ->
         {Answers(x, t): x \in {x \in nat: x.th[t].st = "back" /\ x.th[t].val = e.val
                                           /\ (e.val = "cancelled" => x.th[t].due = 0)
                                           /\ Takes(x, t) \subseteq (IF x.th[t].due > 0 /\ "C" \notin x.th[t].pend THEN {"C"} ELSE {})}}
    [] e.is = "handler" ->
         {Begins(x, t, e.sig): x \in {x \in nat: e.sig \in Takes(x, t)
                                /\ <<PlaceOf(x, t), "own">> = e.place /\ x.th[t].blocks = e.blocks}}
    [] e.is = "returns" -> {Ends(x, t): x \in {x \in nat: x.th[t].st = "handler"}}
    [] e.is = "ends" -> {Over(x, t): x \in {x \in nat: x.th[t].st = "user" /\ x.th[t].due = 0}}
\* Whether nothing more happens natively: every thread has ended or sleeps, and
\* no call is still to come.
Rests(x) == /\ Hidden(x, mem) = {}
            /\ \A t \in Threads: Takes(x, t) = {} /\ x.th[t].due = 0 /\ x.th[t].st \in {"ended", "in", "at"}

----------------------------------------------------------------------------
\* UMBRA. A stop is one step here: the whole process is held during it.
Init ==
  LET thread(t) == [st |-> "user", op |-> <<"none">>, val |-> "none", pc |-> 1, blocks |-> t \in FirstBlocked,
                    was |-> FALSE, pend |-> {}, due |-> 0, cs |-> {}, stack |-> <<>>, cancel |-> "no"]
      x == [kid |-> [c \in Kids |-> "runs"], th |-> [t \in Threads |-> thread(t)]]
  IN /\ k = x /\ nat = Closed({x}, {"W"}) /\ mem = {"W"}
     /\ u = [window |-> 0, loan |-> FALSE, maps |-> 0, again |-> FALSE,
             stands |-> [t \in Threads |-> FALSE], prepared |-> <<>>,
             later |-> [t \in Threads |-> {}], marks |-> {}, beside |-> {}, owed |-> [t \in Threads |-> 0],
             sent |-> [t \in Threads |-> FALSE], ran |-> [t \in Threads |-> FALSE],
             losses |-> 0, unclear |-> FALSE, told |-> {},
             from |-> [t \in Threads |-> {}],
             kept |-> [t \in Threads |-> <<>>], passing |-> [t \in Threads |-> <<>>],
             copy |-> [t \in Threads |-> {}], wrong |-> [t \in Threads |-> FALSE],
             refused |-> "no"]

Goes == u.refused = "no"
Owes == \E t \in Threads: u.owed[t] > 0
KeepsNone == \A v \in Threads: u.later[v] = {}
\* Safeguards; a configuration can replace one of them.
LoanKeptBeforeRuns == TRUE   \* no thread runs on before a kept signal is sent again
LoanKeptBeforeWakes == TRUE  \* and no parked wait is woken before that
\* A thread runs if no window is open, or in its own, or beside another's. A step that
\* is prepared is the next resume. A signal that was kept during a loan comes first.
Runs(t) == /\ Goes /\ ~u.stands[t] /\ u.prepared = <<>> /\ (u.window \in {0, t} \/ t \in u.beside)
           /\ u.window = 0 /\ LoanKeptBeforeRuns => KeepsNone
Sees(e) == nat' = Closed(After(e), mem)
Refuse(why) == /\ u' = [u EXCEPT !.refused = why] /\ UNCHANGED <<k, mem, nat>>
Traced(op) == op[1] \in {"wait", "file", "map"}
\* A map of a lent file: Umbra lends at one stop, the thread makes the kernel's
\* own call, and a second stop reports it. `loan` is the time between the stops.
\* Safeguards; a configuration can replace one of them.
LoanHoldsBeside == TRUE   \* nobody runs beside it: an owed or kept signal is sent after the report
LoanHoldsSignals == TRUE  \* its thread blocks every signal from before the first stop
\* `maps` is the thread of that `mmap`, from the first loan to the last report. The
\* report of a private mapping can ask for a second loan (`again`). A held thread that
\* sleeps in the kernel can take a signal meanwhile. In a parked wait it makes one step, to
\* the start of its handler, and `stands` there: none of the program's code has run. Anywhere
\* else its stop is answered with no signal. An ordinary one is in `later`, a SIGCHLD is owed.
LoanKeeps == TRUE     \* the process stays held between the report and the second loan
LoanSteps == TRUE     \* the step is made; else the run is refused
LoanGives == TRUE     \* the step gives the signal to its thread
LoanStops == TRUE     \* the step ends before the handler's first instruction
LoanPutsOff == TRUE   \* the question about the handler waits for the last report
LoanReleases == TRUE  \* after it the handler goes on
\* `prepared` is the step for the next resume: its thread and its signal.
LoanChecksThread == TRUE  \* the resume beside the loan runs that thread
LoanChecksSignal == TRUE  \* and gives it that signal
LoanStepsOnce == TRUE     \* one resume uses it up
LoanKeepsSignal == TRUE   \* a signal whose stop was answered with none is kept or owed
LoanGivesLater == TRUE    \* it is sent again after the last report
\* The record of it is gone once its handler begins, so the handler has one call. Without that
\* the record stays. To show this for a signal of a loan, and not for an older loss, `marks`
\* then has the threads of such records, and whether the record went through a second loan.
LoanClearsKept == TRUE    \* the record of an ordinary signal
LoanClearsOwed == TRUE    \* the record of an owed SIGCHLD call
Marked(sig) == IF sig = "A" THEN ~LoanClearsKept ELSE ~LoanClearsOwed
\* Off: a SIGCHLD is lost in a loan only. It selects orders and is no safeguard.
LosesOutside == TRUE
\* `from` has the children for whose end the lost signal can stand: they had
\* ended when it was lost, and no handler call had begun since. While none of
\* them is collected, the program cannot know yet that the signal has come.
\* AsksCollected off: any ended child will do.
Ended == {c \in Kids: k.kid[c] # "runs"}
CanSettle ==
  IF AsksCollected
  THEN \A t \in Threads: u.owed[t] > 0 => u.from[t] # {} /\ \A c \in u.from[t]: k.kid[c] = "ended"
  ELSE \E c \in Kids: k.kid[c] = "ended"
\* Session::send_stopped: a lost signal is sent again before the process goes on
\* from a stop, if no window is open. A thread takes a signal that it can take
\* before its next call. RunsOn permits the thread to run before a resend, even
\* across stops. See Session::unseen and the own-stop exception in
\* Session::send_stopped.
Sent(t) == u.owed[t] > 0 /\ u.window = 0 => "C" \in k.th[t].pend
GoesOn(t) == Runs(t) /\ Takes(k, t) = {} /\ (RunsOn \/ Sent(t))
HasRun(v, t) == [v EXCEPT !.ran[t] = v.owed[t] > 0]

\* SigwaitStubs::sites are armed while a call is owed. The earlier design "stub"
\* kept them while it had a set for a held thread.
Armed == Check # "none" /\ (Owes \/ (Check = "stub" /\ \E t \in Threads: u.kept[t] # <<>>))

\* The earlier design "stub": at each stop the threads that went on through the
\* other stub get their own place and pointer again. x is the state, v is u.
ThroughStub(t) == u.passing[t] # <<>> /\ u.passing[t][1] = k.th[t].pc
Restored(x) ==
  IF ~RestoresAtStop THEN x ELSE
  [x EXCEPT !.th = [t \in Threads |->
     IF ThroughStub(t) /\ x.th[t].st = "back" /\ x.th[t].val = "cancelled" /\ ~KeepsCancel
     THEN [x.th[t] EXCEPT !.val = "EINTR"] ELSE x.th[t]]]
Forgets(x, v) ==
  IF ~RestoresAtStop THEN v ELSE
  LET mine(t) == x.th[t].op[1] = "sigwait" /\ x.th[t].pc = v.passing[t][1]
      begun(t) == ~(mine(t) /\ x.th[t].st = "at")
  IN [v EXCEPT
       !.passing = [t \in Threads |-> <<>>],
       !.wrong = [t \in Threads |-> v.wrong[t] \/ (v.passing[t] # <<>> /\ ~ByNumber
                    /\ x.th[t].op[1] = "sigsuspend" /\ x.th[t].st \in {"at", "in"})],
       !.kept = [t \in Threads |->
         IF v.passing[t] # <<>> /\ begun(t) /\ (DropsDead \/ x.th[t].st # "ended")
         THEN <<>> ELSE v.kept[t]]]
Shown(t) == IF Check = "stub" /\ ThroughStub(t) /\ k.th[t].op[1] = "sigwait" THEN "umbra's" ELSE "own"

\* --- the program's own code
\* The traced program runs: MacosTraceBackend resumes it in Session::go.
UserCall(t) ==
  /\ GoesOn(t) /\ k.th[t].st = "user" /\ k.th[t].pc <= Len(Prog[t])
  /\ \E op \in Prog[t][k.th[t].pc]:
       IF op[1] = "write"
       THEN \* No call: the thread changes the set that others can use.
            /\ mem' = op[2] /\ k' = [k EXCEPT !.th[t].pc = @ + 1]
            \* A call that has begun has read the old set, in one part of `nat`.
            /\ nat' = Closed({[x EXCEPT !.th[t].pc = @ + 1]: x \in nat}, op[2])
            /\ u' = HasRun(u, t)
       ELSE /\ k' = Calls(k, t, op) /\ Sees([is |-> "call", t |-> t, op |-> op])
            /\ u' = HasRun(u, t) /\ UNCHANGED mem
HandlerReturns(t) ==
  /\ GoesOn(t) /\ k.th[t].st = "handler"
  /\ k' = Ends(k, t) /\ Sees([is |-> "returns", t |-> t]) /\ u' = HasRun(u, t) /\ UNCHANGED mem
\* Nothing is owed to this thread any more.
Forgotten(v, t) == [v EXCEPT !.owed[t] = 0, !.sent[t] = FALSE, !.from[t] = {}]
\* Session::send_notice, Session::owed_at: a thread or the program ends while a
\* call is owed. The code can say so later than here: README.md.
ThreadEnds(t) ==
  /\ GoesOn(t) /\ k.th[t].st = "user" /\ k.th[t].pc > Len(Prog[t])
  /\ IF u.owed[t] > 0 /\ "ended" \in Refuses THEN Refuse("the owed thread ended")
     ELSE /\ k' = Over(k, t) /\ Sees([is |-> "ends", t |-> t]) /\ u' = Forgotten(u, t) /\ UNCHANGED mem

\* --- calls that nothing stops
KernelCall(t) ==
  /\ GoesOn(t) /\ k.th[t].st = "at" /\ ~Traced(k.th[t].op) /\ k.th[t].op[1] # "sigwait"
  /\ k' \in Enter(k, t, {}) /\ UNCHANGED <<mem, nat, u>>
KernelWakes(t) ==
  /\ Goes /\ k.th[t].op[1] # "wait" /\ k' \in Wakes(k, t) /\ UNCHANGED <<mem, nat, u>>
\* A child ends. If its signal joins one that was sent again, Session::late_call
\* cannot tell whether the end has a call of its own.
ChildEnds ==
  /\ Goes /\ k' \in KidEnds(k)
  /\ u' = [u EXCEPT !.unclear = @ \/ LET t == Taker(k, "C") IN u.owed[t] > 0 /\ "C" \in k.th[t].pend]
  /\ UNCHANGED <<mem, nat>>
Answer(t) ==
  /\ (IF u.loan /\ LoanHoldsSignals THEN Runs(t) ELSE GoesOn(t)) /\ k.th[t].st = "back"
  \* An interrupted wait has no window: the platform writes its EINTR.
  /\ Traced(k.th[t].op) => (u.window = t \/ k.th[t].val = "EINTR")
  \* The library ends a cancelled thread.
  /\ IF k.th[t].val = "cancelled" /\ u.owed[t] > 0 /\ "cancelled" \in Refuses
     THEN Refuse("the owed thread ended") ELSE
     LET v == IF Traced(k.th[t].op) THEN [Forgets(k, u) EXCEPT !.window = IF @ = t THEN 0 ELSE @, !.loan = FALSE,
                                                      !.maps = IF @ = t THEN 0 ELSE @, !.again = FALSE,
                                                      !.beside = IF u.window = t THEN {} ELSE @] ELSE u
         y == IF Traced(k.th[t].op) THEN Restored(k) ELSE k
         w == IF RestoresAtStop THEN v ELSE [v EXCEPT !.passing[t] = <<>>, !.kept[t] = <<>>]
     IN \* MacosTraceBackend::finish_return for a traced call: a stop.
        /\ k' = Answers(y, t)
        /\ u' = IF k.th[t].val = "cancelled" THEN Forgotten(w, t) ELSE HasRun(w, t)
        /\ Sees([is |-> "answer", t |-> t, val |-> k.th[t].val]) /\ UNCHANGED mem

\* --- traced calls
\* MacosTraceBackend::intercept: a window opens, and only this thread runs.
Forward(t) ==
  /\ Runs(t) /\ u.window = 0 /\ k.th[t].st = "at" /\ Traced(k.th[t].op)
  /\ k.th[t].op[1] = "map" => Takes(k, t) = {}
  /\ k.th[t].op[1] = "wait" => (\E c \in Kids: k.kid[c] = "ended") \/ (\A c \in Kids: k.kid[c] = "collected")
  /\ k' = Restored(k) /\ u' = [Forgets(k, u) EXCEPT !.window = t, !.loan = k.th[t].op[1] = "map",
                                                   !.maps = IF k.th[t].op[1] = "map" THEN t ELSE @]
  /\ UNCHANGED <<mem, nat>>
\* Session::park_wait: no child has ended, so the thread is held at its entry.
Park(t) ==
  /\ Runs(t) /\ u.window = 0 /\ k.th[t].st = "at" /\ k.th[t].op[1] = "wait"
  /\ \A c \in Kids: k.kid[c] # "ended"
  /\ \E c \in Kids: k.kid[c] = "runs"
  /\ IF ~SeveralWaits /\ \E v \in Threads \ {t}: IsWait(k, v, "wait")
     THEN Refuse("second parked owner")
     ELSE /\ k' = [Restored(k) EXCEPT !.th[t].st = "in"] /\ u' = Forgets(k, u) /\ UNCHANGED <<mem, nat>>
InWindow(t) ==
  /\ Goes /\ u.prepared = <<>> /\ u.window = t /\ k.th[t].st = "at" /\ Traced(k.th[t].op)
  /\ k' \in Enter(k, t, {}) /\ UNCHANGED <<mem, nat, u>>
\* The report asks for the mapping once more. The program does not see the first one.
MapsAgain(t) ==
  /\ Goes /\ u.prepared = <<>> /\ u.loan /\ u.window = t /\ k.th[t].st = "back" /\ ~u.again
  /\ k' = [k EXCEPT !.th[t].st = "at", !.th[t].val = "none"]
  /\ u' = [u EXCEPT !.again = TRUE, !.marks = {<<m[1], m[2], "again">>: m \in @}, !.loan = LoanKeeps, !.window = IF LoanKeeps THEN t ELSE 0]
  /\ UNCHANGED <<mem, nat>>
\* Session::wake_waiter: a parked wait has its answer.
WakeWaiter(t) ==
  /\ Goes /\ u.window = 0 /\ (LoanKeptBeforeWakes => KeepsNone) /\ IsWait(k, t, "wait") /\ k' \in Wakes(Restored(k), t)
  /\ u' = [Forgets(k, u) EXCEPT !.window = t] /\ UNCHANGED <<mem, nat>>

\* --- signals
\* A parked thread is stepped alone (Session::signal_parked), so no other
\* window is open. A thread that was sent its signal beside a call runs.
CanTake(t) == Goes /\ ~(u.loan /\ LoanHoldsSignals /\ u.window = t) /\ (IF IsWait(k, t, "wait") THEN u.window = 0 ELSE Runs(t))
Seen(t, sig) ==
  LET place == IF Forgets(k, u).wrong[t] THEN <<"after", "sigwait">> ELSE PlaceOf(k, t)
      ptr == IF RestoresAtStop THEN "own" ELSE Shown(t)
  IN [is |-> "handler", t |-> t, sig |-> sig, place |-> <<place, ptr>>, blocks |-> k.th[t].blocks]
\* A handler call at the signal's own stop, or for a lost one: Session::child_packet,
\* Session::before_own_code (it asks for the handler in a window of its own).
Deliver(t, sig) ==
  /\ CanTake(t) /\ sig \in Takes(k, t)
  /\ LET late == sig = "C" /\ u.owed[t] > 0
         v == Forgets(k, u)
     IN IF late /\ u.unclear THEN Refuse("one signal for two ends")
        ELSE IF late /\ ((u.window = t /\ ~AsideOwn) \/ (u.window \notin {0, t} /\ ~AsideOther))
        THEN Refuse("the handler could not be learned")
        ELSE /\ k' = Begins(Restored(k), t, sig)
             /\ Sees(Seen(t, sig))
             /\ u' = [v EXCEPT !.kept[t] = <<>>, !.wrong[t] = FALSE,
                        !.later[t] = IF <<t, sig, "again">> \in u.marks /\ sig = "A" THEN {sig} ELSE @,
                        !.owed[t] = IF late /\ <<t, sig, "again">> \notin u.marks THEN @ - 1 ELSE @,
                        !.sent[t] = IF late THEN FALSE ELSE @,
                        !.from[t] = IF late /\ u.owed[t] = 1 THEN {} ELSE @,
                        !.told = IF sig = "C" THEN Ended ELSE @]
             /\ UNCHANGED mem
\* Session::interrupt_packet while a file is lent: a parked wait took an ordinary signal. Its
\* SIGCHLD is owed until after the report; here it stays pending.
Prepares(t) ==
  /\ Goes /\ u.loan /\ u.prepared = <<>> /\ t # u.maps /\ IsWait(k, t, "wait") /\ "A" \in Takes(k, t)
  /\ IF ~LoanSteps THEN Refuse("another thread would run beside the loan")
     ELSE u' = [u EXCEPT !.prepared = <<t, "A">>] /\ UNCHANGED <<k, mem, nat>>
\* LiveSession::go: the next resume runs a thread beside the one that maps. The guard lets only
\* the prepared step pass. Without a part of it any other thread, signal or repeat can come.
Steps(t, sig) ==
  /\ Goes /\ u.loan /\ u.prepared # <<>> /\ t # u.maps
  /\ LoanChecksThread => t = u.prepared[1]
  /\ LoanChecksSignal => sig = u.prepared[2]
  /\ LET used == [Forgets(k, u) EXCEPT !.prepared = IF LoanStepsOnce THEN <<>> ELSE @]
         \* The stop is answered, so the signal that the thread took is gone.
         x == [Restored(k) EXCEPT !.th[t].pend = @ \ {u.prepared[2]}]
     IN IF t # u.prepared[1] \/ u.stands[t]
        THEN \* It runs its own code, or its handler's.
             u' = [used EXCEPT !.beside = @ \cup {t}] /\ UNCHANGED <<k, mem, nat>>
        ELSE IF ~LoanGives
        THEN k' = x /\ u' = used /\ UNCHANGED <<mem, nat>>
        ELSE /\ k' = Begins(x, t, sig) /\ Sees(Seen(t, sig))
             /\ u' = [used EXCEPT !.stands[t] = LoanStops,
                        !.beside = IF LoanStops THEN @ ELSE @ \cup {t}]
             /\ UNCHANGED mem
\* A thread that is not in a parked wait stops with a signal while a file is lent. The stop is
\* answered with none: Session::owe for a SIGCHLD, and an ordinary signal is kept.
Keeps(t, sig) ==
  /\ Goes /\ u.loan /\ u.prepared = <<>> /\ t # u.maps /\ ~IsWait(k, t, "wait") /\ sig \in Takes(k, t)
  /\ sig = "C" => u.losses < MaxLoss
  /\ k' = [Restored(k) EXCEPT !.th[t].pend = @ \ {sig}]
  /\ LET v == [Forgets(k, u) EXCEPT !.marks = IF Marked(sig) THEN @ \cup {<<t, sig, "once">>} ELSE @] IN
     u' = IF ~LoanKeepsSignal THEN v
          ELSE IF sig = "A" THEN [v EXCEPT !.later[t] = @ \cup {sig}]
          ELSE [v EXCEPT !.losses = @ + 1, !.sent[t] = FALSE, !.ran[t] = FALSE, !.from[t] = @ \cup (Ended \ u.told),
                  !.told = Ended,
                  !.owed[t] = IF u.sent[t] \/ (u.owed[t] > 0 /\ ~u.ran[t]) THEN @ ELSE @ + 1]
  /\ UNCHANGED <<mem, nat>>
\* After the last report the kept signal is sent to its own thread again, before the program
\* goes on. Deliver then gives it as at any other stop.
GivesKept(t) ==
  /\ Goes /\ u.later[t] # {} /\ LoanGivesLater
  /\ (u.maps = 0 /\ u.window = 0) \/ ~LoanHoldsBeside
  /\ k' = [Restored(k) EXCEPT !.th[t].pend = @ \cup u.later[t]]
  /\ u' = [Forgets(k, u) EXCEPT !.later[t] = {}, !.beside = IF u.window \in {0, t} THEN @ ELSE @ \cup {t}]
  /\ UNCHANGED <<mem, nat>>
\* Session::handler_entered and continue_run: the question about SA_RESTART is a call in
\* the place of the wait, so it opens a window. Nothing else runs until it is answered.
HandlerGoesOn(t) ==
  /\ Goes /\ u.prepared = <<>> /\ u.stands[t] /\ LoanReleases
  /\ (u.window = 0 /\ u.maps = 0) \/ (~LoanPutsOff /\ u.maps # 0)
  /\ u' = [u EXCEPT !.stands[t] = FALSE, !.window = IF u.maps = 0 THEN 0 ELSE t]
  /\ UNCHANGED <<k, mem, nat>>
\* Session::lose: the stop is answered with no signal.
Lose(t) ==
  /\ LosesOutside /\ CanTake(t) /\ "C" \in Takes(k, t) /\ u.losses < MaxLoss
  /\ k.th[t].st \in {"user", "at", "back"}
  /\ k' = [Restored(k) EXCEPT !.th[t].pend = @ \ {"C"}]
  /\ u' = [Forgets(k, u) EXCEPT !.losses = @ + 1, !.sent[t] = FALSE,
             !.owed[t] = IF u.sent[t] \/ (u.owed[t] > 0 /\ ~u.ran[t]) THEN @ ELSE @ + 1,
             !.ran[t] = FALSE, !.from[t] = @ \cup (Ended \ u.told), !.told = Ended]
  /\ UNCHANGED <<mem, nat>>
\* Session::send_stopped, send_notice, send_once_more; beside another thread's
\* open call Session::wake_owed. Session::send_now sees a sleeping sigwait,
\* whatever its set is: it blocks every other signal.
SendAgain(t) ==
  /\ Goes /\ u.owed[t] > 0 /\ "C" \notin k.th[t].pend /\ k.th[t].st # "ended"
  /\ LoanGivesLater /\ (u.loan => ~LoanHoldsBeside)
  /\ u.window = 0 \/ u.window = t \/ (~u.ran[t] /\ ~IsWait(k, t, "wait"))
  /\ IF IsWait(k, t, "sigwait") /\ ~(Settles /\ CanSettle) /\ ("C" \in k.th[t].cs \/ "asleep" \in Refuses)
     THEN Refuse("the owed thread waits in sigwait")
     ELSE IF IsWait(k, t, "sigwait") /\ "C" \in k.th[t].cs
     THEN \* The call takes the signal, and nothing is owed for it any more.
          /\ k' = Post(k, t, "C") /\ u' = Forgotten(u, t) /\ UNCHANGED <<mem, nat>>
     ELSE /\ k' = [Restored(k) EXCEPT !.th[t].pend = @ \cup {"C"}]
          /\ u' = [Forgets(k, u) EXCEPT !.sent[t] = TRUE,
                     !.beside = IF u.window \in {0, t} THEN @ ELSE @ \cup {t}]
          /\ UNCHANGED <<mem, nat>>
\* Any other stop: this platform's own interrupt, or a signal without a handler.
OtherStop ==
  /\ Goes /\ \E t \in Threads: u.passing[t] # <<>>
  /\ k' = Restored(k) /\ u' = Forgets(k, u) /\ UNCHANGED <<mem, nat>>

\* --- sigwait
AtSigwait(t) == Runs(t) /\ k.th[t].st = "at" /\ k.th[t].op[1] = "sigwait"
\* The call begins: at its own place, or with Umbra's copy at the other one.
SigwaitEnters(t) ==
  /\ AtSigwait(t) /\ (~Armed \/ ThroughStub(t))
  /\ k' \in Enter(k, t, IF Check = "stub" /\ ThroughStub(t) /\ FreshCopy THEN u.copy[t] ELSE Set(k, t, mem))
  /\ UNCHANGED <<mem, nat, u>>
OwedBlocks == \E t \in Threads: u.owed[t] > 0 /\ k.th[t].st # "handler"
                                   /\ (k.th[t].blocks \/ IsWait(k, t, "sigwait"))
\* What a check does with a set that has SIGCHLD while a call is owed. The
\* earlier design "stub" kept the set of a held thread.
HeldOrRefused(t, keeps) ==
  IF u.owed[t] > 0 THEN Refuse("sigwait on the owed thread")
  ELSE IF OwedBlocks THEN Refuse("sigwait beside an owed thread that cannot take its call")
  ELSE /\ keeps /\ u.kept[t] = <<>> /\ u' = [Forgets(k, u) EXCEPT !.kept[t] = <<Set(k, t, mem)>>]
       /\ k' = Restored(k) /\ UNCHANGED <<mem, nat>>
SigwaitStub(t) ==
  /\ Check = "stub" /\ Armed /\ AtSigwait(t) /\ ~ThroughStub(t)
  /\ LET set == IF u.kept[t] # <<>> THEN u.kept[t][1] ELSE Set(k, t, mem)
         goes == /\ u' = [Forgets(k, u) EXCEPT !.passing[t] = <<k.th[t].pc>>, !.copy[t] = set]
                 /\ k' = Restored(k) /\ UNCHANGED <<mem, nat>>
     IN IF ~Owes /\ u.kept[t] = <<>>
        THEN \* It traps here again. With DropsDead it goes on like any other.
             DropsDead /\ goes
        ELSE IF set = {} /\ ~KernelRefuses
        THEN \* Umbra gives the answer itself.
             /\ k' = Back(Restored(k), t, "refused") /\ u' = Forgets(k, u) /\ UNCHANGED <<mem, nat>>
        ELSE IF ~Owes \/ "C" \notin set THEN goes
        ELSE HeldOrRefused(t, TRUE)
SigwaitRefused(t) ==
  /\ Check = "refuse" /\ Armed /\ AtSigwait(t) /\ Refuse("sigwait beside an owed call")
\* Session::sigwait_comes, begins_alone and sigwait_began, the design "alone":
\* every other thread is held until the call has begun at
\* its own place with its own pointer. A signal that its thread can take comes
\* first, and the call has not begun then. HoldsOthers off: the check and the begin
\* are two steps, and `passing` marks the time between.
Begun(t, set, settles) ==
  LET owers == {v \in Threads: u.owed[v] > 0}
      wants == settles /\ "C" \in set
      \* What the call can take stands for the lost one: it is pending on its thread.
      x == IF wants THEN [k EXCEPT !.th = [v \in Threads |->
             IF v \in owers THEN [k.th[v] EXCEPT !.pend = @ \cup {"C"}] ELSE k.th[v]]] ELSE k
  IN \E y \in Enter(x, t, set):
       LET took == {v \in owers: wants /\ "C" \in x.th[v].pend /\ "C" \notin y.th[v].pend} IN
       /\ k' = y
       /\ u' = [u EXCEPT !.passing[t] = <<>>,
                  !.owed = [v \in Threads |-> IF v \in took THEN 0 ELSE u.owed[v]],
                  !.from = [v \in Threads |-> IF v \in took THEN {} ELSE u.from[v]],
                  !.sent = [v \in Threads |-> IF v \in took THEN FALSE
                                              ELSE u.sent[v] \/ (wants /\ v \in owers)]]
       /\ UNCHANGED <<mem, nat>>
SigwaitAlone(t) ==
  /\ Check = "alone" /\ Armed /\ AtSigwait(t) /\ ~ThroughStub(t) /\ Takes(k, t) = {}
  /\ LET set == Set(k, t, mem) IN
     IF "C" \notin set \/ ~SeesSet \/ Cancels(k, t)
     THEN IF HoldsOthers THEN Begun(t, set, FALSE)
          ELSE /\ u' = [u EXCEPT !.passing[t] = <<k.th[t].pc>>] /\ UNCHANGED <<k, mem, nat>>
     ELSE IF Settles
     THEN IF CanSettle THEN Begun(t, set, TRUE) ELSE HeldOrRefused(t, FALSE)
     ELSE HeldOrRefused(t, FALSE)

Next ==
  \/ ChildEnds \/ OtherStop
  \/ \E t \in Threads:
       \/ KernelCall(t) \/ KernelWakes(t) \/ Forward(t) \/ Park(t) \/ InWindow(t) \/ WakeWaiter(t)
       \/ MapsAgain(t) \/ Prepares(t) \/ Steps(t, "C") \/ Steps(t, "A") \/ HandlerGoesOn(t)
       \/ Keeps(t, "C") \/ Keeps(t, "A") \/ GivesKept(t)
       \/ Lose(t) \/ SendAgain(t)
       \/ SigwaitEnters(t) \/ SigwaitStub(t) \/ SigwaitRefused(t) \/ SigwaitAlone(t)
       \/ Answer(t) \/ HandlerReturns(t) \/ ThreadEnds(t) \/ UserCall(t)
       \/ Deliver(t, "C") \/ Deliver(t, "A")
Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

----------------------------------------------------------------------------
\* (a) What the program has seen is one native behaviour.
AsNative == Goes => nat # {}
\* (b) If nothing more happens, nothing more happens in one native run that
\* looks the same. With Settled below, no thread waits without a limit.
NoEndlessWait ==
  (Goes /\ ~ENABLED <<Next>>_vars) => \E x \in nat: Rests(x)
\* Between the first loan and the last report only the thread that maps can do anything.
LoanIsAlone == u.maps # 0 => /\ u.loan /\ u.window = u.maps /\ u.beside = {}
                             /\ k.th[u.maps].st # "handler"
\* Both are false: a thread stands at its handler during a loan, and during a second one.
NeverStands == u.maps # 0 => \A t \in Threads: ~u.stands[t]
NeverStandsAgain == u.again => NeverStands
\* The same: a signal is kept, or a call owed, during a second loan, and a kept one is sent again.
\* With LosesOutside off the call is owed since a loan.
NeverKeepsAgain == u.again => \A t \in Threads: u.later[t] = {}
NeverOwesAgain == u.again => \A t \in Threads: u.owed[t] = 0
NeverGivesKept == [][\A t \in Threads: u'.later[t] = {} => u.later[t] = {}]_u
Settled == <>[](~ENABLED <<Next>>_vars)
\* (c) A refusal has one of the named reasons, in a state where Umbra cannot
\* know a native answer.
Named == {"the owed thread ended", "one signal for two ends",
          "sigwait on the owed thread", "sigwait beside an owed thread that cannot take its call",
          "the owed thread waits in sigwait"}
OnlyNamed == u.refused \in Named \cup {"no"}
\* A sigwait can still have the signal natively as long as one native run that
\* looks the same has it pending or still to come.
CanStillCome == \E x \in nat: (\E c \in Kids: x.kid[c] = "runs") \/ (\E t \in Threads: "C" \in x.th[t].pend)
SigwaitReasons == {"sigwait on the owed thread", "sigwait beside an owed call", "the owed thread waits in sigwait",
                   "sigwait beside an owed thread that cannot take its call"}
OnlyNeeded == u.refused \in SigwaitReasons => (~CanSettle \/ ~CanStillCome)
=============================================================================
