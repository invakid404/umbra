---------------------------- MODULE RoutedMmap ----------------------------
(* Routed file mappings: what a mapping shows, what reaches the run's store,
   and what an interrupted run says. One file of three cells: 1 and 2 share a
   page, 3 is on the next. A cell holds the number of the change that wrote it,
   so a larger number is a later byte. See README.md for the sources. *)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS Procs, Prog,
  Serves,       \* FALSE: as built
  SharedFrom,   \* "view": one local file for all; "copy": memory per mapping
  PrivateBy,    \* "kernel": one moment; "calls": a call a page; "shared": no copy
  StageFrom,    \* "snapshot": one moment of the host file; "live": page by page, as a clone
                \* under mapped stores
  ReadsView, WritesView, DueByRights, KeepsDuty,
  SyncSends, EndSends, Flushes, NoteSent, NoteBytes, Compares,
  Records,      \* a log entry is pending from the first possible writer
  SettlesLast,  \* until the last send is stable
  Moves, MovesFirst, Holds,
  FreesFirst,   \* programs run again before the store copy is written
  Blocks,       \* every range is made unreadable before the first is replaced
  Seals,        \* a blocked range also loses its maximum rights: mprotect cannot open it
  Fits,         \* the move fits its bound; if not, it is refused before any hold
  EndsFirst,    \* a failed move ends the programs, then releases them
  ChecksChild,
  Confirms,     \* "move": the report of a loan moves a range that is still the host's;
                \* "no": nobody looks
  Rechecks,     \* the report of a private loan of the host file asks whether the run has
                \* changed the file since; if so, the mapping is made again
  Window,       \* from loan to report, and through msync, only the caller runs program code
  Second,       \* the caller has a second thread that interferes once
  RightsHold,   \* mprotect follows the descriptor's rights
  KeepsView,    \* a change refused after the move leaves the view in place
  Managed, ManagedSends,  \* the other way a run ends: prepare, then commit
  Refuses,      \* the kernel can refuse a change after the move
  ListFirst,    \* the list of open files is flushed before the file is lent
  NoteRange,    \* a sync of one page leaves the other page unsent and unnoted
  ViewFailEnds, \* a failed update of the view ends the run
  Outside,      \* how often another program changes the host file, unseen
  Dies, Cuts, Fails

VARIABLE s
Cells == {1, 2, 3}
On(c) == IF c = 3 THEN {3} ELSE {1, 2}
Range(c) == IF c = 3 THEN 2 ELSE 1     \* two mapped ranges in each program
Zero == [c \in Cells |-> 0]
None == [k |-> "none", w |-> FALSE, now |-> FALSE, ok |-> TRUE, b |-> Zero, blk |-> {}, new |-> {}]
Idle == [who |-> "nobody", call |-> "none", step |-> "none"]

Init == s = [N |-> Zero, H |-> Zero, S |-> Zero, D |-> Zero, V |-> Zero, B |-> Zero,
  copied |-> FALSE, taken |-> FALSE, mst |-> {}, twice |-> FALSE, view |-> FALSE, sh |-> [p \in Procs |-> None], pr |-> [p \in Procs |-> None],
  during |-> [p \in Procs |-> {}], pc |-> [p \in Procs |-> 1], busy |-> Idle, clock |-> 1, outs |-> 0,
  hist |-> {Zero}, own |-> {}, seen |-> <<0, 0>>, must |-> Zero, mixed |-> FALSE, lost |-> FALSE, saw |-> {}, stray |-> FALSE, short |-> FALSE,
  odd |-> FALSE, refused |-> "none", due |-> FALSE, log |-> {}, prot |-> FALSE, held |-> {}, phase |-> "run",
  born |-> [p \in Procs |-> IF Prog[p] # << >> /\ Prog[p][1][1] = "born" THEN "no" ELSE "yes"]]

Ended(p) == s.pc[p] = 0
Op(p) == IF s.pc[p] \in 1..Len(Prog[p]) THEN Prog[p][s.pc[p]] ELSE <<"none", 1>>
Go == s.phase = "run" /\ s.refused = "none"
Free == Go /\ s.busy.who = "nobody"
Runs(p) == Go /\ s.busy.who # p /\ p \notin s.held
\* The host file is followed until a copy of it was taken.
Stored == IF s.copied THEN s.S ELSE s.H
Bytes == IF s.view THEN s.V ELSE Stored
OnHost == {q \in Procs : s.born[q] = "yes" /\ s.sh[q].k = "host"}
Next1(t, p) == [t EXCEPT !.pc[p] = @ + 1]
\* A new state of the file: every call in progress may answer with it.
New(t, n) == [t EXCEPT !.N = n, !.during = [p \in Procs |-> IF @[p] = {} THEN {} ELSE @[p] \cup {n}]]
Shown(p) == LET m == s.sh[p] IN
  CASE m.k = "host" -> [c \in Cells |-> IF Range(c) \in m.new THEN s.V[c] ELSE s.H[c]] [] m.k = "view" -> s.V [] m.k = "own" -> m.b [] OTHER -> s.N

-----------------------------------------------------------------------------
\* The program's instructions, and kernel calls that Umbra does not see.
Store(p) ==
  /\ Runs(p) /\ Op(p)[1] = "store" /\ s.sh[p].k \in {"view", "own"} /\ s.sh[p].now
  /\ LET c == Op(p)[2]  t == New([s EXCEPT !.clock = @ + 1, !.mst = @ \cup {s.clock}], [s.N EXCEPT ![c] = s.clock]) IN
     s' = Next1(IF s.sh[p].k = "view" THEN [t EXCEPT !.V[c] = s.clock] ELSE [t EXCEPT !.sh[p].b[c] = s.clock], p)
\* A store without the right is not made; the program goes on.
Skip(p) ==
  /\ Runs(p)
  /\ \/ Op(p)[1] = "store" /\ ~s.sh[p].now
     \/ Op(p)[1] = "pstore" /\ ~s.pr[p].now
  /\ s' = Next1(s, p)
PrivateStore(p) ==
  /\ Runs(p) /\ Op(p)[1] = "pstore" /\ s.pr[p].k \in {"own", "view"} /\ s.pr[p].now
  /\ LET c == Op(p)[2]  t == [s EXCEPT !.clock = @ + 1, !.own = @ \cup {s.clock}, !.pr[p].b[c] = s.clock] IN
     s' = Next1(IF s.pr[p].k = "view" THEN [t EXCEPT !.V[c] = s.clock] ELSE t, p)
\* mprotect: only as far as the descriptor's rights allowed at mmap.
Raise(p) ==
  /\ Runs(p) /\ Op(p)[1] = "raise" /\ s.sh[p].k # "none"
  /\ s' = Next1([s EXCEPT !.sh[p].now = @ \/ s.sh[p].w \/ ~RightsHold], p)
\* On a private mapping it always succeeds.
RaisePrivate(p) == Runs(p) /\ Op(p)[1] = "praise" /\ s.pr[p].k = "own" /\ s' = Next1([s EXCEPT !.pr[p].now = TRUE], p)
Drops(t, p) == [t EXCEPT !.sh[p] = None,
                 !.due = @ /\ (KeepsDuty \/ \E q \in Procs \ {p} : s.sh[q].k = "view")]
Unmap(p) == Runs(p) /\ Op(p)[1] = "unmap" /\ s' = Next1(Drops(s, p), p)
End(p) ==
  /\ Go /\ s.busy.who # p /\ ~Ended(p) /\ s.born[p] = "yes"
  /\ Dies \/ (s.pc[p] > Len(Prog[p]) /\ p \notin s.held)
  /\ s' = [Drops(s, p) EXCEPT !.pc[p] = 0, !.pr[p] = None, !.held = @ \ {p}, !.during[p] = {}]
\* A fork copies the memory map. The child stands at a gate until Umbra meets it.
Fork(p) ==
  /\ Runs(p) /\ Op(p)[1] = "fork"
  /\ s' = Next1([s EXCEPT !.born = [q \in Procs |-> IF @[q] = "no" THEN "gate" ELSE @[q]],
       !.sh = [q \in Procs |-> IF s.born[q] = "no" THEN @[p] ELSE @[q]],
       !.pr = [q \in Procs |-> IF s.born[q] = "no" THEN @[p] ELSE @[q]]], p)
Enrol(p) ==
  /\ Free /\ s.born[p] = "gate"
  /\ s' = Next1([s EXCEPT !.born[p] = "yes",
       !.sh[p].k = IF ChecksChild /\ s.taken /\ @ = "host" THEN "view" ELSE @], p)
\* Another program stores into two pages of the host file, one after the other.
OutsideStore ==
  /\ Go /\ s.outs < Outside
  /\ LET h == [s.H EXCEPT ![IF s.outs % 2 = 0 THEN 1 ELSE 3] = s.clock]
         t == [s EXCEPT !.outs = @ + 1, !.H = h, !.hist = @ \cup {h}, !.clock = @ + 1] IN
     s' = IF s.taken THEN t ELSE New(t, h)

-----------------------------------------------------------------------------
\* As built: five requests end the run, each with its own text.
Text(p) == LET o == Op(p)[1] IN
  CASE o = "mapPW" -> "writable mapping of routed file"
    [] o = "mapS" -> "shared writable mapping of routed file"
    [] o = "mapRW" \/ (o = "mapR" /\ s.copied) -> "shared mapping of routed file"
    [] o = "mapOdd" -> "unsupported shared mapping request"
    [] o = "write" /\ s.prot -> "shadow of shared mapped file"
    [] OTHER -> "none"
Served(p) == Free /\ (Serves \/ Text(p) = "none")
Refuse(p) == Free /\ ~Serves /\ Text(p) # "none" /\ s' = [s EXCEPT !.refused = Text(p)]

\* An unchanged file: Umbra lends the host file, and the program maps it itself.
Lend(p) ==
  /\ Served(p) /\ Op(p)[1] \in {"mapR", "mapOdd"} /\ ~s.taken /\ s.sh[p].ok
  /\ s' = [s EXCEPT !.sh[p] = [None EXCEPT !.k = "lent", !.ok = FALSE], !.prot = TRUE]
MapLent(p) == Runs(p) /\ s.sh[p].k \in {"lent", "gone"} /\ s' = [s EXCEPT !.sh[p].k = IF @ = "lent" THEN "host" ELSE "other", !.lost = @ \/ s.sh[p].k = "gone"]
\* The report: Umbra looks at this program's ranges once more.
Confirm(p) ==
  /\ Free /\ p \notin s.held /\ ~s.sh[p].ok /\ s.sh[p].k \in {"host", "view", "other"}
  /\ s' = Next1([s EXCEPT !.sh[p].ok = TRUE, !.sh[p].k = IF s.taken /\ Confirms = "move" /\ @ = "host" THEN "view" ELSE @], p)
\* A second thread of the caller, once: it closes the lent descriptor before the
\* map, or puts the file into the range between Umbra's look and the kernel's msync.
SecondThread(p) ==
  /\ Go /\ Second /\ ~Window /\ ~s.twice /\ p \notin s.held
  /\ \/ s.sh[p].k = "lent" /\ s' = [s EXCEPT !.twice = TRUE, !.sh[p].k = "gone"]
     \/ s.busy.who = p /\ s.busy.step = "kernel" /\ ~s.busy.has /\ s' = [s EXCEPT !.twice = TRUE, !.busy.real = TRUE]

\* A private mapping: the kernel's copy of one moment, inside the call.
PrivateLend(p) ==
  /\ Served(p) /\ Op(p)[1] \in {"mapP", "mapPW"} /\ s.during[p] = {}
  /\ s' = [s EXCEPT !.during[p] = {s.N}, !.pr[p] = [None EXCEPT !.k = IF s.view THEN "lentV" ELSE IF s.copied THEN "lentS" ELSE "lentH"],
           !.busy = IF PrivateBy = "calls" THEN [who |-> p, call |-> "snap", step |-> "page2", got |-> Bytes] ELSE @]
Lent(p) == s.pr[p].k \in {"lentH", "lentV", "lentS"}
PrivateMap(p) ==
  /\ s.during[p] # {} /\ Go /\ Lent(p)
  /\ IF PrivateBy = "calls" THEN s.busy.who = p ELSE Runs(p)
  /\ LET b == IF PrivateBy = "calls" THEN [s.busy.got EXCEPT ![3] = Bytes[3]]
              ELSE CASE s.pr[p].k = "lentH" -> s.H [] s.pr[p].k = "lentV" -> s.V [] OTHER -> s.S IN
     IF Rechecks /\ PrivateBy = "kernel" /\ s.pr[p].k = "lentH"
     THEN s' = [s EXCEPT !.pr[p] = [None EXCEPT !.k = "mapped", !.b = b]]
     ELSE s' = Next1([s EXCEPT !.pr[p] = [None EXCEPT !.k = IF PrivateBy = "shared" /\ s.view THEN "view" ELSE "own", !.w = TRUE, !.now = Op(p)[1] = "mapPW", !.b = b],
                 !.odd = @ \/ b \notin s.during[p], !.during[p] = {}, !.busy = IF PrivateBy = "calls" THEN Idle ELSE @], p)
\* The report. If the run has changed the file since the loan, the bytes can be from
\* outside: the program maps the run's file before its call returns.
PrivateReport(p) ==
  /\ Free /\ p \notin s.held /\ s.pr[p].k = "mapped"
  /\ s' = IF s.taken THEN [s EXCEPT !.pr[p].k = IF s.view THEN "lentV" ELSE "lentS"]
          ELSE Next1([s EXCEPT !.pr[p].k = "own", !.pr[p].w = TRUE, !.pr[p].now = Op(p)[1] = "mapPW",
                      !.odd = @ \/ s.pr[p].b \notin s.during[p], !.during[p] = {}], p)
WriteBetween(p) ==   \* as built, others are served between two pages
  /\ Go /\ s.busy.call = "snap" /\ s.busy.who # p /\ Op(p)[1] = "write" /\ ~s.view
  /\ LET c == Op(p)[2] IN
     s' = Next1(New([s EXCEPT !.S = [Stored EXCEPT ![c] = s.clock], !.copied = TRUE, !.taken = TRUE, !.clock = @ + 1], [s.N EXCEPT ![c] = s.clock]), p)

-----------------------------------------------------------------------------
\* A write, or a shared mapping that needs the view, copies the file first.
Wants(p) == LET o == Op(p)[1] IN o \in {"write", "mapS", "mapRW"} \/ (o \in {"mapR", "mapOdd"} /\ s.taken /\ s.sh[p].k = "none")
After(p) == IF Op(p)[1] = "write" THEN "put" ELSE "place"
TooLong(p) == Free /\ Serves /\ ~Fits /\ Wants(p) /\ OnHost # {} /\ s' = [s EXCEPT !.refused = "the move does not fit its bound"]
Start(p) ==
  /\ Served(p) /\ Wants(p) /\ (Fits \/ OnHost = {})
  /\ s' = [s EXCEPT !.clock = @ + 1, !.busy = [who |-> p, call |-> "change", v |-> s.clock, left |-> {},
                 step |-> IF s.copied THEN After(p) ELSE IF s.taken THEN "copy1" ELSE IF Serves /\ Holds /\ MovesFirst THEN "hold" ELSE "stage"]]
Mine(p, x) == Go /\ s.busy.who = p /\ s.busy.call = "change" /\ s.busy.step = x
To(t, x) == [t EXCEPT !.busy.step = x]
\* One program after another; the others still run, fork, unmap and end.
Unheld(p) == {q \in Procs \ {p} : ~Ended(q) /\ s.born[q] = "yes" /\ q \notin s.held}
Hold(p) ==
  /\ Mine(p, "hold")
  /\ IF Unheld(p) = {} \/ OnHost = {} THEN s' = To(s, "stage")
     ELSE \E q \in Unheld(p) : s' = [s EXCEPT !.held = @ \cup {q}]
Staged(p, t, v) ==
  LET n == [New(t, v) EXCEPT !.taken = TRUE, !.V = v, !.B = v, !.mixed = @ \/ v \notin s.hist,
              !.view = OnHost # {} \/ (Serves /\ s.prot), !.busy.left = OnHost] IN
  To(n, IF Moves /\ MovesFirst /\ Serves THEN (IF Blocks THEN "block" ELSE "move") ELSE "free")
Stage(p) ==
  \/ Mine(p, "stage") /\ StageFrom = "snapshot" /\ s' = Staged(p, s, s.H)
  \/ Mine(p, "stage") /\ StageFrom = "live" /\ s' = To([s EXCEPT !.V = s.H], "stage2")
  \/ Mine(p, "stage2") /\ s' = Staged(p, s, [s.V EXCEPT ![3] = s.H[3]])
\* First no range of the host file can be read any more, then each is replaced.
\* At no point are the old and the new file readable at once.
Block(p) ==
  /\ Mine(p, "block")
  /\ LET open == {<<q, j>> \in s.busy.left \X {1, 2} : ~Ended(q) /\ s.sh[q].k = "host" /\ j \notin s.sh[q].blk} IN
     IF open = {} THEN s' = To(s, "move") ELSE \E x \in open : s' = [s EXCEPT !.sh[x[1]].blk = @ \cup {x[2]}]
Move(p) ==
  /\ Mine(p, "move")
  /\ IF s.busy.left = {} THEN s' = To(s, IF MovesFirst THEN "free" ELSE "done")
     ELSE \E q \in s.busy.left :
       IF Ended(q) \/ s.sh[q].k # "host" THEN s' = [s EXCEPT !.busy.left = @ \ {q}, !.stray = @ \/ ~Ended(q)]
       ELSE \E j \in {1, 2} \ s.sh[q].new :
         LET m == [s.sh[q] EXCEPT !.new = @ \cup {j}, !.blk = @ \ {j}] IN
         IF m.new = {1, 2} THEN s' = [s EXCEPT !.busy.left = @ \ {q}, !.sh[q] = [m EXCEPT !.k = "view", !.new = {}]]
         ELSE s' = [s EXCEPT !.sh[q] = m]
Release(p) == Mine(p, "free") /\ s' = To([s EXCEPT !.held = IF FreesFirst THEN {} ELSE @, !.log = @ \cup {"op"}], "copy1")
\* The kernel refuses the change. Nothing was copied, and the run goes on.
Abort(p) ==
  /\ Refuses /\ Mine(p, "copy1") /\ s.view /\ Op(p)[1] = "write"
  /\ s' = Next1([s EXCEPT !.busy = Idle, !.log = @ \ {"op"}, !.held = {}, !.view = KeepsView, !.taken = KeepsView], p)
Copy(p) ==
  \/ Mine(p, "copy1") /\ s' = To([s EXCEPT !.S = [c \in Cells |-> IF c = 3 THEN @[c] ELSE s.V[c]]], "copy2")
  \/ Mine(p, "copy2") /\ s' = To([s EXCEPT !.S[3] = s.V[3], !.held = {}, !.copied = TRUE], After(p))
Put(p) ==       \* the descriptor write: the store first, then the view
  /\ Mine(p, "put")
  /\ LET c == Op(p)[2]  t == [s EXCEPT !.S[c] = s.busy.v] IN
     s' = IF s.view /\ WritesView THEN To(t, "show")
          ELSE To(New(t, [s.N EXCEPT ![c] = s.busy.v]), IF Moves /\ ~MovesFirst THEN "move" ELSE "done")
Show(p) ==
  /\ Mine(p, "show")
  /\ LET c == Op(p)[2] IN
     s' = To([New(s, [s.N EXCEPT ![c] = s.busy.v]) EXCEPT !.V[c] = s.busy.v,
              !.B = [d \in Cells |-> IF d = c THEN s.busy.v ELSE IF ~NoteBytes /\ d \in On(c) THEN s.V[d] ELSE @[d]]],
             IF Moves /\ ~MovesFirst THEN "move" ELSE "done")
\* A possible writer: the view is made, the list that names it is flushed, and
\* only then is the file lent.
Place(p) ==
  /\ Mine(p, "place")
  /\ LET o == Op(p)[1]  w == o \in {"mapS", "mapRW"}  mark == IF DueByRights THEN w ELSE o = "mapS"
         need == mark /\ Records /\ "open" \notin s.log
         m == [None EXCEPT !.k = IF SharedFrom = "copy" THEN "own" ELSE "view", !.w = w, !.now = o = "mapS", !.b = Bytes]
         t == [s EXCEPT !.sh[p] = m, !.due = @ \/ mark] IN
     s' = IF need /\ ListFirst THEN To(IF s.view THEN s ELSE [s EXCEPT !.V = s.S, !.B = s.S, !.view = TRUE], "list") ELSE To(IF SharedFrom = "copy" \/ s.view THEN t ELSE [t EXCEPT !.V = s.S, !.B = s.S, !.view = TRUE], IF need THEN "late" ELSE "done")
\* The list is appended and flushed. Until the flush only the old list survives.
List(p) ==
  \/ Mine(p, "list") /\ s' = To(s, "listed")
  \/ Mine(p, "listed") /\ s' = To([s EXCEPT !.log = @ \cup {"open"}], "place")
  \/ Mine(p, "late") /\ s' = Next1([s EXCEPT !.busy = Idle], p)
LateList == Go /\ s.due /\ Records /\ ~ListFirst /\ "open" \notin s.log /\ s' = [s EXCEPT !.log = @ \cup {"open"}]
Done(p) == Mine(p, "done") /\ s' = Next1([s EXCEPT !.busy = Idle, !.log = @ \ {"op"}], p)
Read(p) ==
  /\ Free /\ Op(p)[1] = "read"
  /\ s' = Next1([s EXCEPT !.seen = <<(IF ReadsView THEN Bytes ELSE Stored)[Op(p)[2]], s.N[Op(p)[2]]>>], p)

-----------------------------------------------------------------------------
\* Sending: inside an msync or fsync call, and at the end of the run.
Sending(x) == Go /\ s.busy.call = "send" /\ s.busy.step = x
Limit(m, only) == IF only THEN [m EXCEPT ![3] = 0] ELSE m
\* msync of all, of the first page only, or of a range that shows no file; fsync.
Sync(p) ==
  /\ Free /\ Op(p)[1] \in {"sync", "syncP", "syncO", "fsync"}
  /\ LET has == Op(p)[1] # "syncO" IN
     s' = [s EXCEPT !.must = Limit(s.N, Op(p)[1] = "syncP"),
            !.busy = [who |-> p, call |-> "send", at |-> 1, buf |-> Zero, step |-> "kernel",
                      has |-> has, real |-> has, only |-> Op(p)[1] = "syncP"]]
\* The kernel's own msync, inside the window, and then the report.
Kernel == Sending("kernel") /\ s' = To(s, IF SyncSends /\ s.busy.has THEN "look" ELSE "flush")
RunEnd ==
  /\ Free /\ \A p \in Procs : Ended(p) \/ s.born[p] = "no"
  /\ s' = IF s.due /\ EndSends /\ (~Managed \/ ManagedSends)
          THEN [s EXCEPT !.must = s.N, !.log = IF SettlesLast THEN @ ELSE @ \ {"open"},
                !.busy = [who |-> "run", call |-> "send", at |-> 1, buf |-> Zero, step |-> "look", has |-> TRUE, real |-> TRUE, only |-> FALSE]]
          ELSE [s EXCEPT !.phase = "done", !.log = {}]
Piece == IF s.busy.at = 1 THEN {1, 2} ELSE {3}
SendLook == Sending("look") /\ s' = [s EXCEPT !.busy.buf = s.V, !.busy.step =
  IF s.due /\ (~Compares \/ \E c \in Piece : s.V[c] # s.B[c]) THEN "send" ELSE "next"]
\* The whole piece goes: where it equals B, the store has the same bytes.
SendPut == Sending("send") /\ s' = To([s EXCEPT !.S = [c \in Cells |-> IF c \in Piece THEN s.busy.buf[c] ELSE @[c]]], "note")
SendNote == Sending("note") /\ s' = To([s EXCEPT !.B = [c \in Cells |->
  IF c \in Piece THEN (IF NoteSent THEN s.busy.buf[c] ELSE s.V[c]) ELSE IF s.busy.only /\ ~NoteRange THEN s.V[c] ELSE @[c]]], "next")
SendNext == Sending("next") /\ s' = IF s.busy.at = 1 /\ ~s.busy.only THEN [s EXCEPT !.busy.at = 2, !.busy.step = "look"] ELSE To(s, "flush")
Flush ==
  /\ Sending("flush")
  /\ LET d == IF Flushes THEN Stored ELSE s.D
         t == [s EXCEPT !.D = d, !.short = @ \/ (s.busy.real /\ \E c \in Cells : d[c] < s.must[c]), !.busy = Idle] IN
     s' = IF s.busy.who # "run" THEN Next1(t, s.busy.who)
          ELSE [t EXCEPT !.busy = [s.busy EXCEPT !.step = "settle"]]
\* The empty list is flushed before the run is prepared or completed.
Submits == Sending("settle") /\ s' = To(s, "settled")
Settle == Sending("settled") /\ s' = IF Managed THEN [s EXCEPT !.log = {}, !.busy.step = "commit"]
                                    ELSE [s EXCEPT !.log = {}, !.phase = "done", !.busy = Idle]
\* A managed run commits after it prepared. A lost answer repeats the preparation.
Commit == Sending("commit") /\ s' = [s EXCEPT !.phase = "done", !.busy = Idle]
Again == Sending("commit") /\ Fails /\ ~s.twice /\ s' = [s EXCEPT !.twice = TRUE, !.busy.at = 1, !.busy.step = "look"]

\* Storage refuses, the lease is lost, a move fails or its bound passes.
StorageStep == s.busy.who # "nobody" /\ s.busy.step \in {"copy1", "copy2", "put", "send", "flush"}
\* The programs end one after another, still held; then the holds go.
Fail == Fails /\ Go /\ (StorageStep \/ s.busy.step \in {"hold", "stage", "block", "move", "free", "show", "list", "listed", "settle", "settled"})
        /\ s' = IF s.busy.step = "show" /\ ~ViewFailEnds THEN To(New(s, [s.N EXCEPT ![Op(s.busy.who)[2]] = s.busy.v]), "done")
                ELSE [s EXCEPT !.phase = "failing", !.held = IF EndsFirst THEN @ ELSE {}]
Alive == {q \in Procs : ~Ended(q) /\ s.born[q] # "no"}
EndOne == s.phase = "failing" /\ \E q \in Alive : s' = [s EXCEPT !.pc[q] = 0, !.sh[q] = None, !.pr[q] = None, !.held = @ \ {q}]
Failed == s.phase = "failing" /\ Alive = {} /\ s' = [s EXCEPT !.phase = "failed", !.held = {}]
\* Umbra itself ends. The kernel ends every hold with the process that took it.
\* A record that was submitted and not yet flushed survives, or it does not.
Survives == {s.log} \cup (IF s.busy.step = "listed" THEN {s.log \cup {"open"}} ELSE IF s.busy.step = "settled" THEN {{}} ELSE {})
Cut == Cuts /\ Go /\ \E l \in Survives : s' = [s EXCEPT !.phase = "cut", !.held = {}, !.log = l]

\* What the programs do when a move stopped halfway and they run again.
Runner(q) == q \in Alive /\ s.born[q] = "yes" /\ q \notin s.held /\ s.sh[q].ok /\ ~(Go /\ s.busy.who = q)
OldFile(q) == s.sh[q].k = "host" /\ {1, 2} \ (s.sh[q].blk \cup s.sh[q].new) # {}
NewFile(q) == s.sh[q].k = "view" \/ (s.sh[q].k = "host" /\ s.sh[q].new # {})
\* mprotect on a blocked range: the kernel answers EACCES if its maximum is gone.
Reopens(q) == Runner(q) /\ ~Seals /\ \E j \in s.sh[q].blk : s' = [s EXCEPT !.sh[q].blk = @ \ {j}]
\* A load after the end of Umbra or of the run. A blocked range faults instead.
LateLoad(q) ==
  /\ s.phase \in {"cut", "failing", "failed"} /\ Runner(q)
  /\ s' = [s EXCEPT !.saw = @ \cup (IF OldFile(q) THEN {"old"} ELSE {}) \cup (IF NewFile(q) THEN {"new"} ELSE {})]

Next ==
  \/ \E p \in Procs :
     \/ Store(p) \/ Skip(p) \/ PrivateStore(p) \/ Raise(p) \/ RaisePrivate(p) \/ SecondThread(p) \/ Abort(p) \/ Unmap(p) \/ End(p) \/ Fork(p) \/ Enrol(p)
     \/ Refuse(p) \/ Lend(p) \/ MapLent(p) \/ Confirm(p) \/ PrivateLend(p) \/ PrivateMap(p) \/ PrivateReport(p) \/ WriteBetween(p)
     \/ Start(p) \/ Hold(p) \/ Stage(p) \/ Block(p) \/ Move(p) \/ List(p) \/ Release(p) \/ Copy(p) \/ Put(p) \/ Show(p) \/ Place(p) \/ Done(p)
     \/ Read(p) \/ Sync(p) \/ TooLong(p) \/ Reopens(p) \/ LateLoad(p)
  \/ OutsideStore \/ RunEnd \/ Kernel \/ Submits \/ Settle \/ LateList \/ Commit \/ Again \/ EndOne \/ Failed \/ SendLook \/ SendPut \/ SendNote \/ SendNext \/ Flush \/ Fail \/ Cut
Spec == Init /\ [][Next]_s /\ WF_s(Next)

-----------------------------------------------------------------------------
NoMappingRefusal == s.refused = "none"
NeverWritable == s.refused # "writable mapping of routed file"
NeverSharedWritable == s.refused # "shared writable mapping of routed file"
NeverChanged == s.refused # "shared mapping of routed file"
NeverOdd == s.refused # "unsupported shared mapping request"
OnlyTooLong == s.refused \in {"none", "the move does not fit its bound"}
NeverShadow == s.refused # "shadow of shared mapped file"
\* What a program that can run now would load. When a run fails, its programs are
\* told to end before their holds are released, so they do not run again.
SharedShowsFile == \A p \in Procs : (s.phase \in {"run", "done"} /\ s.refused = "none" /\ s.sh[p].ok /\ s.sh[p].k # "other" /\ s.born[p] = "yes" /\ p \notin s.held /\ s.busy.who # p) => Shown(p) = s.N
PrivateIsNative == ~s.odd
PrivateStays == \A c \in Cells : {s.H[c], s.S[c], s.D[c], s.V[c]} \cap s.own = {}
CopyIsOneMoment == ~s.mixed
ReadIsNative == s.seen[1] = s.seen[2]
SyncIsStable == ~s.short
StoreIsWhole == s.phase = "done" => IF s.copied THEN s.S = s.N /\ (s.due => s.D = s.N) ELSE ~s.due
\* Only the log and the flushed store survive. A byte stored through a mapping
\* is in the flushed store, or the log says that such stores were open.
NoSilentLoss == (s.phase \in {"cut", "failed", "done"} /\ \E c \in Cells : s.N[c] \in s.mst /\ s.D[c] # s.N[c]) => "open" \in s.log
CopyIsKnown == (s.phase \in {"cut", "failed"} /\ ~s.copied /\ s.S # Zero) => "op" \in s.log
DeniedStays == \A p \in Procs : s.sh[p].now => s.sh[p].w
\* At every point, also when Umbra ends in the middle of a move: programs that can
\* run never read the old file and the new one at the same time. A thread that waits
\* for Umbra's report, and a child at its gate, cannot go on without Umbra.
NoMixedRun == ~\E p, q \in Procs : Runner(p) /\ Runner(q) /\ OldFile(p) /\ NewFile(q)
LateLoadsAgree == ~({"old", "new"} \subseteq s.saw)
LoanIsNative == ~s.lost
ViewIsKept == (s.phase \in {"cut", "failed"} /\ "open" \in s.log) => s.view
NoStrayMapping == ~s.stray
HoldIsShort == s.held # {} => ~StorageStep
NoHoldLeft == s.held # {} => ((Go /\ s.busy.call = "change") \/ s.phase = "failing")
Finishes == <>(s.phase \notin {"run", "failing"} \/ s.refused # "none")
=============================================================================
