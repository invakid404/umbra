---------------- MODULE Trace ----------------
EXTENDS Callback, TLC, Json
CONSTANT TraceFile
CONSTANT CallbackLimit
VARIABLES consumedCount, pending
O == INSTANCE TraceValidation
CallbackInitialPhase == 1
CallbackInitialProgram == "trapped"
ObservedCallbacks == CallbackLimit
TraceInit == CallbackInit /\ O!OrderInit
TraceNext == \E i \in pending:
               /\ O!Eligible(i)
               /\ CallbackStep(O!OEvents[i].observation)
               /\ O!Consume(i)
               /\ PrintT(<<"frontier-summary", consumedCount', pending'>>)
Terminal == c.stage = "complete" /\ s.decode = "done"
NoFullTrace == ~O!TerminalWitness(Terminal)
=================================================
