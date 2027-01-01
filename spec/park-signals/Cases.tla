------------------------------- MODULE Cases -------------------------------
\* The programs that the configurations run.
EXTENDS ParkSignals
One == 1..1
Two == 1..2
Three == 1..3
Nobody == {}
First == {1}
LaterOnes == Threads \ {1}
Kid == {"child 1"}
TwoKids == {"child 1", "child 2"}
ThreeKids == {"child 1", "child 2", "child 3"}
Wait == <<"wait">>
File == <<"file">>
Block == <<"block">>
Unblock == <<"unblock">>
Suspend == <<"sigsuspend">>
Sigwait(number, set) == <<"sigwait", number, set>>
Send(t, sig) == <<"send", t, sig>>
Cancel(t) == <<"cancel", t>>
Join(t) == <<"join", t>>
Write(set) == <<"write", set>>
Do(op) == {op}

\* Two threads wait, each for a child.
TwoWaits == [t \in Threads |-> <<Do(Wait)>>]
\* The thread that loses its signal comes to a wait or a file call of its own.
OwnCall == [t \in Threads |-> IF t = 1 THEN <<{File, Block}, {Wait}>> ELSE <<Do(File)>>]
\* It blocks SIGCHLD later, takes it with sigwait, and unblocks it.
OwnSigwait == [t \in Threads |-> IF t = 1 THEN <<Do(Block), Do(Sigwait(330, {"C"})), Do(Unblock)>>
                                 ELSE <<Do(File)>>]
\* The child is collected before sigwait is called for its signal.
Collected == [t \in Threads |-> IF t = 1 THEN <<Do(Wait), Do(Sigwait(330, {"C"}))>> ELSE <<Do(File)>>]
\* A child of another end is still there when the lost one's was collected.
OtherChild == <<<<Do(Wait), Do(Block)>>, <<Do(Sigwait(330, {"C"}))>>>>
\* The same after an earlier handler call, with three children.
ThirdChild == <<<<Do(Wait)>>, <<Do(File), Do(Sigwait(330, {"C"}))>>>>
\* The child is collected, and its thread ends, or sleeps in a sigwait for
\* another signal, or leaves a call by a cancel request.
WaitEnds == <<<<Do(Wait)>>, <<Do(File)>>>>
WaitSleeps == <<<<Do(Wait), Do(Sigwait(330, {"W"}))>>, <<Do(File)>>>>
WaitCancel == <<<<Do(Wait), Do(Sigwait(330, {"W"}))>>, <<Do(Cancel(1))>>>>
\* The child is collected, and its thread blocks SIGCHLD and sleeps.
BlockSleeps == <<<<Do(Wait), Do(Block), Do(Sigwait(330, {"W"}))>>, <<Do(File)>>>>
\* A signal is lost beside another thread's open call.
BesideCall == <<<<Do(Block)>>, <<Do(File)>>>>
\* Another thread changes the set of a sigwait.
SetChanges == <<<<Do(Block), Do(Unblock)>>, <<Do(Sigwait(330, {"mem"}))>>, <<Do(Write({"C"}))>>>>
\* A handler interrupts a sigwait right before its system call.
Interrupted == <<<<Do(Block), Do(Unblock)>>, <<Do(Sigwait(330, {"W"}))>>, <<Do(Send(2, "A")), Do(Send(2, "W"))>>>>
\* A held sigwait has another signal, and its thread ends. A later one waits.
KeptEnds == <<<<Do(File)>>, <<Do(Send(2, "W")), Do(Sigwait(330, {"C", "W"}))>>,
              <<Do(Join(2)), Do(Send(3, "W")), Do(Sigwait(330, {"W"}))>>>>
\* A cancel request meets a set that the kernel refuses, or a good one.
CancelRequest == <<<<Do(Block), Do(Unblock)>>,
  <<{Sigwait(n, set): n \in {330, 422}, set \in {{}, {"W"}}}>>, <<Do(Cancel(2)), Do(Send(2, "W"))>>>>
\* A sigwait returns at once, and sigsuspend follows from the same place.
ThenSuspend == <<<<Do(Block), Do(Unblock)>>,
  <<Do(Send(2, "W")), Do(Sigwait(330, {"W"})), Do(Suspend)>>, <<Do(Send(2, "A"))>>>>
\* Every sequence of these calls.
Sets == {{"C"}, {"W"}, {"C", "W"}}
Some == {Wait, File, Block, Unblock, Suspend} \cup {Sigwait(330, set): set \in Sets}
AnyTwo == <<<<Some, Some>>, <<Some \cup {Send(1, "W"), Send(1, "A")}, Some>>>>
\* The same with less, for the hosted limits.
Few == <<<<Some \ {Suspend}, Some \ {Suspend}>>, <<{Wait, Send(1, "A"), Sigwait(330, {"C"})}>>>>
FewThree == <<<<{Wait, Block}>>, <<{Wait, Sigwait(330, {"C"})}>>,
              <<{Send(2, "W"), Send(2, "A"), Cancel(2)}>>>>
FewWrites == <<<<{Wait, Block}>>, <<{Sigwait(330, {"mem"})}>>, <<{Send(2, "W"), Write({"C"})}>>>>
FewCancel == <<<<Do(Block)>>, <<{Sigwait(n, set): n \in {330, 422}, set \in {{}, {"W"}}}>>,
               <<Do(Cancel(2)), Do(Send(2, "W"))>>>>
AnyThree == <<<<Some>>, <<Some \cup {Sigwait(330, {"mem"})}>>, <<{Send(2, "W"), Send(2, "A"), Cancel(2), Write({"C"}), Wait}>>>>
Map == <<"map">>
No == FALSE
\* One thread maps lent files while another waits, blocks or is owed its handler.
LoanWaits == <<<<{Wait, File, Block}, {Wait, File}>>, <<Do(Map), Do(Map)>>>>
LoanBeside == <<<<Some \ {Suspend}, Do(Block)>>, <<{Map, File}, Do(Map)>>>>
\* A thread sleeps in wait4 and takes a signal while another one maps.
LoanSignal == <<<<Do(Wait), Do(File)>>, <<Do(Send(1, "A")), Do(Map), {File, Map}>>>>
LoanSignalThree == <<<<Do(Wait)>>, <<Do(File)>>, <<Do(Send(1, "A")), Do(Map)>>>>
\* It sleeps in sigsuspend, or runs, and takes one outside a parked wait.
LoanSuspend == <<<<Do(Suspend), Do(File)>>, <<Do(Map), {File, Map}>>>>
LoanKept == <<<<Do(Suspend), Do(File)>>, <<Do(Send(1, "A")), Do(Map), {File, Map}>>>>
LoanKeptRuns == <<<<{File, Block}, {Wait, File}>>, <<Do(Send(1, "A")), Do(Map), {File, Map}>>>>
LoanKeptThree == <<<<Do(Suspend)>>, <<Do(Wait)>>, <<Do(Send(1, "A")), Do(Map)>>>>
LoanThree == <<<<{Wait, Block}>>, <<Do(Map)>>, <<{Map, Sigwait(330, {"C"})}>>>>
=============================================================================
