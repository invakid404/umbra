---------------------------- MODULE RoutedAppend ----------------------------
(* Writes to one routed file: where each one lands, and what each descriptor's
   offset is after it. The native layer gives every call in one step. The Umbra
   layer gives it in several, as the code does. `nat` is the set of all native
   states that fit what the programs have seen; an answer that no native state
   allows makes it empty. *)
EXTENDS Integers, Sequences, FiniteSets

CONSTANTS
  Procs,         \* the calling processes
  Desc,          \* process -> the open file description that it uses
  Prog,          \* process -> its calls, in order
  StartAppend,   \* description -> opened with O_APPEND
  Chunk,         \* the most bytes in one storage write
  OpenRefuses,   \* an open with O_APPEND ends the run
  Offset,        \* "end": size read in the call; "opened": size kept from the
                 \*   open; "position": the description's position
  Indivisible,   \* no other call is admitted from a call's entry to its exit
  OneRun,        \* the run's store has one writer: this supervisor
  Compare,       \* the storage write first compares the file's size
  Whole,         \* one call goes on until all its bytes have landed
  SetsPosition,  \* the position becomes the end of the write, not old + count
  SharedFlag,    \* the append flag is the description's, not the descriptor's
  PwriteOwn,     \* pwrite lands at its own offset, also with O_APPEND
  ZeroStays,     \* a write of no bytes leaves the position alone
  Setfl,         \* F_SETFL is answered; otherwise it answers EBADF
  SameOffset,    \* a write sent again after a lost reply keeps its offset
  LooksFirst,    \* and is sent again only over an unchanged file
  Frees,         \* the exit of a call lets the next call in
  MaxLost,       \* lost storage replies
  MaxStops,      \* storage failures that stop a call between two pieces
  SaysWhole,     \* a stopped call answers its full count and the run goes on
  Resends        \* the next run of the store writes a stopped call again

VARIABLES file, pos, app, own, next, at, off, put, busy, refused, lost, seen,
          outside, stops, opened, nat

vars == <<file, pos, app, own, next, at, off, put, busy, refused, lost, seen,
          outside, stops, opened, nat>>

Descs == {Desc[p] : p \in Procs}
EBADF == -9
Max(a, b) == IF a > b THEN a ELSE b
Min(a, b) == IF a < b THEN a ELSE b

----------------------------------------------------------------------------
(* Bytes. A byte is its writer and its call, so a lost or split record shows. *)

Length(call) == CASE call = "write" -> 2 [] call = "pwrite" -> 1
                  [] call = "big" -> 3 [] OTHER -> 0
Data(p, k, call) == [i \in 1..Length(call) |-> <<p, k, i>>]
Hole == <<"hole", 0, 0>>
Land(f, o, d) ==
  IF Len(d) = 0 THEN f
  ELSE [i \in 1..Max(Len(f), o + Len(d)) |->
          IF i > o /\ i <= o + Len(d) THEN d[i - o]
          ELSE IF i <= Len(f) THEN f[i] ELSE Hole]
Cut(f, n) == [i \in 1..n |-> IF i <= Len(f) THEN f[i] ELSE Hole]
OutsideByte == << <<"outside", 0, 1>> >>

----------------------------------------------------------------------------
(* The native layer: measured with the check program (README, Native rules). *)

Native(s, p) ==
  LET call == Prog[p][s.count[p]]
      d == Desc[p]
      data == Data(p, s.count[p], call)
      o == IF s.app[d] THEN Len(s.file) ELSE s.pos[d]
  IN CASE call \in {"write", "big"} ->
            [s EXCEPT !.file = Land(@, o, data), !.pos[d] = o + Len(data),
                      !.res[p] = Len(data)]
       [] call = "zero"   -> [s EXCEPT !.res[p] = 0]
       [] call = "pwrite" -> [s EXCEPT !.file = Land(@, 0, data), !.res[p] = 1]
       [] call = "add"    -> [s EXCEPT !.app[d] = TRUE, !.res[p] = 0]
       [] call = "drop"   -> [s EXCEPT !.app[d] = FALSE, !.res[p] = 0]
       [] call = "rewind" -> [s EXCEPT !.pos[d] = 0, !.res[p] = 0]
       [] call = "cut"    -> [s EXCEPT !.file = Cut(@, 1), !.res[p] = 0]

None == -1      \* no call under way
Asked == -2     \* a call under way with no effect yet

RECURSIVE Close(_)
Close(S) ==
  LET more == S \cup UNION {{Native(s, p) : p \in {q \in Procs : s.res[q] = Asked}} : s \in S}
  IN IF more = S THEN S ELSE Close(more)

Begins(p) == {[s EXCEPT !.res[p] = Asked, !.count[p] = @ + 1] : s \in nat}
Ends(p, r) == {[s EXCEPT !.res[p] = None] : s \in {t \in Close(nat) : t.res[p] = r}}

----------------------------------------------------------------------------
Init ==
  /\ file = << <<"seed", 0, 1>> >>
  /\ pos = [d \in Descs |-> 0]
  /\ app = StartAppend
  /\ own = [p \in Procs |-> StartAppend[Desc[p]]]
  /\ next = [p \in Procs |-> 0]
  /\ at = [p \in Procs |-> "closed"]
  /\ off = [p \in Procs |-> 0]
  /\ put = [p \in Procs |-> 0]
  /\ busy = {}
  /\ refused = "no"
  /\ lost = 0
  /\ seen = << >>
  /\ outside = 0
  /\ stops = 0
  /\ opened = [d \in Descs |-> 0]
  /\ nat = {[file |-> file, pos |-> pos, app |-> app,
             res |-> [p \in Procs |-> None], count |-> [p \in Procs |-> 0]]}

Call(p) == Prog[p][next[p]]
Bytes(p) == Data(p, next[p], Call(p))
Appends(p) == IF SharedFlag THEN app[Desc[p]] ELSE own[p]
Running == refused = "no"

\* The open. Processes that share a description get it from one open.
Open(p) ==
  /\ Running /\ at[p] = "closed"
  /\ LET d == Desc[p] IN
     /\ IF OpenRefuses /\ StartAppend[d]
        THEN refused' = "append" /\ UNCHANGED <<at, opened>>
        ELSE /\ at' = [q \in Procs |-> IF Desc[q] = d THEN "program" ELSE at[q]]
             /\ opened' = [opened EXCEPT ![d] = Len(file)]
             /\ UNCHANGED refused
  /\ UNCHANGED <<file, pos, app, own, next, off, put, busy, lost, seen, outside,
                 stops, nat>>

\* The supervisor takes a call's entry.
Enter(p) ==
  /\ Running /\ at[p] = "program" /\ next[p] < Len(Prog[p])
  /\ Indivisible => busy = {}
  /\ next' = [next EXCEPT ![p] = @ + 1]
  /\ at' = [at EXCEPT ![p] = "entered"]
  /\ put' = [put EXCEPT ![p] = 0]
  /\ busy' = busy \cup {p}
  /\ nat' = Begins(p)
  /\ UNCHANGED <<file, pos, app, own, off, refused, lost, seen, outside, stops, opened>>

\* The overlay reads the size and fixes where the bytes go.
Resolve(p) ==
  /\ Running /\ at[p] = "entered" /\ Call(p) \in {"write", "big", "pwrite"}
  /\ LET ends == IF Call(p) = "pwrite" THEN Appends(p) /\ ~PwriteOwn ELSE Appends(p)
     IN /\ off' = [off EXCEPT ![p] =
             IF ends /\ Offset = "end" THEN Len(file)
             ELSE IF ends /\ Offset = "opened" THEN opened[Desc[p]]
             ELSE IF Call(p) = "pwrite" THEN 0 ELSE pos[Desc[p]]]
  /\ at' = [at EXCEPT ![p] = "placed"]
  /\ UNCHANGED <<file, pos, app, own, next, put, busy, refused, lost, seen, outside, nat, stops, opened>>

Piece(p) == LET n == Min(Chunk, Len(Bytes(p)) - put[p])
            IN SubSeq(Bytes(p), put[p] + 1, put[p] + n)

\* One storage write at a fixed offset. With Compare, a size that moved since
\* Resolve ends the run.
Put(p) ==
  /\ Running /\ at[p] = "placed" /\ put[p] < Len(Bytes(p))
  /\ IF Compare /\ Appends(p) /\ Len(file) # off[p] + put[p]
     THEN /\ refused' = "moved"
          /\ UNCHANGED <<file, put, at>>
     ELSE /\ file' = Land(file, off[p] + put[p], Piece(p))
          /\ put' = [put EXCEPT ![p] = @ + Len(Piece(p))]
          /\ at' = [at EXCEPT ![p] = IF put'[p] = Len(Bytes(p)) \/ ~Whole
                                     THEN "landed" ELSE "placed"]
          /\ UNCHANGED refused
  /\ UNCHANGED <<pos, app, own, next, off, busy, lost, seen, outside, nat, stops, opened>>

\* The reply to a storage write is lost. The write landed or it did not.
LoseReply(p) ==
  /\ Running /\ lost < MaxLost /\ at[p] = "placed" /\ put[p] < Len(Bytes(p))
  /\ seen' = file
  /\ \/ file' = Land(file, off[p] + put[p], Piece(p))
     \/ UNCHANGED file
  /\ lost' = lost + 1
  /\ at' = [at EXCEPT ![p] = "unsure"]
  /\ UNCHANGED <<pos, app, own, next, off, put, busy, refused, outside, nat, stops, opened>>

Recover(p) ==
  /\ Running /\ at[p] = "unsure"
  /\ IF LooksFirst /\ file # seen
     THEN refused' = "unknown" /\ UNCHANGED <<off, at>>
     ELSE /\ off' = [off EXCEPT ![p] = IF SameOffset THEN @ ELSE Len(file) - put[p]]
          /\ at' = [at EXCEPT ![p] = "placed"]
          /\ UNCHANGED refused
  /\ UNCHANGED <<file, pos, app, own, next, put, busy, lost, seen, outside, nat, stops, opened>>

\* A storage write fails for good. Earlier pieces have landed; this one did not.
Stop(p) ==
  /\ Running /\ stops < MaxStops /\ at[p] = "placed" /\ put[p] < Len(Bytes(p))
  /\ stops' = stops + 1
  /\ IF SaysWhole
     THEN /\ put' = [put EXCEPT ![p] = Len(Bytes(p))]
          /\ at' = [at EXCEPT ![p] = "landed"]
          /\ UNCHANGED refused
     ELSE refused' = "stopped" /\ UNCHANGED <<put, at>>
  /\ UNCHANGED <<file, pos, app, own, next, off, busy, lost, seen, outside, opened, nat>>

\* The next run opens the store of a stopped one: it refuses the store.
NextRun(p) ==
  /\ refused = "stopped" /\ p \in busy
  /\ refused' = "unusable"
  /\ file' = IF Resends THEN Land(file, Len(file), Bytes(p)) ELSE file
  /\ UNCHANGED <<pos, app, own, next, at, off, put, busy, lost, seen, outside, stops,
                 opened, nat>>

\* Calls that move no bytes take effect in the supervisor in one step.
Descriptor(p) ==
  /\ Running /\ at[p] = "entered" /\ Call(p) \in {"zero", "add", "drop", "rewind", "cut"}
  /\ LET c == Call(p) d == Desc[p] flag == c = "add" IN
     /\ app' = IF Setfl /\ c \in {"add", "drop"} THEN [app EXCEPT ![d] = flag] ELSE app
     /\ own' = IF Setfl /\ c \in {"add", "drop"} THEN [own EXCEPT ![p] = flag] ELSE own
     /\ pos' = IF c = "rewind" THEN [pos EXCEPT ![d] = 0]
               ELSE IF c = "zero" /\ ~ZeroStays /\ Appends(p) THEN [pos EXCEPT ![d] = Len(file)]
               ELSE pos
     /\ file' = IF c = "cut" THEN Cut(file, 1) ELSE file
  /\ at' = [at EXCEPT ![p] = "landed"]
  /\ UNCHANGED <<next, off, put, busy, refused, lost, seen, outside, nat, stops, opened>>

\* The exit: the position moves, the program gets its answer.
Answer(p) ==
  /\ Running /\ at[p] = "landed"
  /\ LET c == Call(p)
         d == Desc[p]
         r == IF c \in {"add", "drop"} /\ ~Setfl THEN EBADF ELSE put[p]
     IN /\ pos' = IF c \in {"write", "big"}
                  THEN [pos EXCEPT ![d] = IF SetsPosition THEN off[p] + put[p] ELSE @ + put[p]]
                  ELSE pos
        /\ nat' = Ends(p, r)
  /\ at' = [at EXCEPT ![p] = "program"]
  /\ busy' = IF Frees THEN busy \ {p} ELSE busy
  /\ UNCHANGED <<file, app, own, next, off, put, refused, lost, seen, outside, stops, opened>>

\* A writer that no supervisor of this run sees, if the store lets one in.
OutsideWrite ==
  /\ Running /\ ~OneRun /\ outside = 0
  /\ file' = file \o OutsideByte
  /\ outside' = 1
  /\ nat' = {[s EXCEPT !.file = @ \o OutsideByte] : s \in Close(nat)}
  /\ UNCHANGED <<pos, app, own, next, at, off, put, busy, refused, lost, seen, stops, opened>>

Next ==
  \/ \E p \in Procs :
       \/ Open(p)
       \/ Enter(p)
       \/ Resolve(p)
       \/ Put(p)
       \/ LoseReply(p)
       \/ Recover(p)
       \/ Stop(p)
       \/ NextRun(p)
       \/ Descriptor(p)
       \/ Answer(p)
  \/ OutsideWrite

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

----------------------------------------------------------------------------
Quiet == \A p \in Procs : at[p] \in {"program", "closed"}
Finished == Quiet /\ (\A p \in Procs : at[p] = "program") /\ \A p \in Procs : next[p] = Len(Prog[p])

\* What the programs have seen is native, or the run was refused. Between
\* calls the file, the positions and the append flags are native too.
AsNative ==
  Running => /\ nat # {}
             /\ Quiet => \E s \in nat : s.file = file /\ s.pos = pos /\ s.app = app
NoAppendRefusal == refused # "append"
\* The run ends only for a lost reply over a file that changed, or for a storage
\* write that failed.
OnlyNeeded ==
  /\ refused \in {"no", "unknown", "stopped", "unusable"}
  /\ refused = "unknown" => lost > 0 /\ file # seen
  /\ refused \in {"stopped", "unusable"} => stops > 0
\* A run that ended inside a call leaves the first n bytes of that call, once, at
\* the native place, and all calls that were answered. The next run sees the same.
PrefixOnly ==
  refused \in {"unknown", "stopped", "unusable"} =>
    \E p \in busy : \E s \in {t \in nat : t.res[p] = Asked} : \E n \in 0..Len(Bytes(p)) :
      LET o == IF Call(p) = "pwrite" THEN 0
               ELSE IF s.app[Desc[p]] THEN Len(s.file) ELSE s.pos[Desc[p]]
      IN file = Land(s.file, o, SubSeq(Bytes(p), 1, n))
\* Every call gets its answer, or the run ends.
Settled == <>(Finished \/ ~Running)
=============================================================================
