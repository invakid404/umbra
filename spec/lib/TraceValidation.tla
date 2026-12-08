---- MODULE TraceValidation ----
EXTENDS Naturals, Sequences, FiniteSets, Json, TLC

CONSTANT TraceFile
VARIABLES consumedCount, pending

\* Preparation supplies a timestamp-sorted sequence and per-process links.
\* time_predecessors is the last index strictly more than the tie window
\* earlier. Only the next event of each process is a candidate.
OEvents == ndJsonDeserialize(TraceFile)
Eligible(i) == /\ i \in pending
               /\ \A j \in pending: j > OEvents[i].time_predecessors
OrderInit == /\ consumedCount = 0
             /\ pending = {i \in 1..Len(OEvents):
                              OEvents[i].process_predecessor = 0}
Consume(i) == /\ Eligible(i)
              /\ consumedCount' = consumedCount + 1
              /\ pending' = (pending \ {i}) \cup
                   (IF OEvents[i].process_successor = 0
                    THEN {} ELSE {OEvents[i].process_successor})
AllConsumed == pending = {} /\ consumedCount = Len(OEvents)
TerminalWitness(terminal) ==
  /\ AllConsumed /\ terminal
  /\ PrintT(<<"terminal-witness", consumedCount, pending>>)

\* A mapping conjoins Consume with its observable action. Internal actions
\* leave these variables unchanged and use the mapping's finite closure bound.
\* Acceptance requires a reachable AllConsumed AND the mapping's terminal
\* predicate; exhausting the graph alone is not acceptance.
====
