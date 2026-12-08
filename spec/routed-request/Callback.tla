---------------- MODULE Callback ----------------
EXTENDS RoutedRequest, Sequences
CONSTANT RequestIds
VARIABLE c

CallbackInit ==
  /\ Init
  /\ c = [outer |-> 0, token |-> 0, bytes |-> 0, memory |-> 0, address |-> 0,
          rawToken |-> 0, rawBytes |-> 0, rawOuter |-> 0, badReceipts |-> {},
          resultBytes |-> 0, decodedSuccess |-> FALSE,
          stage |-> "idle", attempts |-> {}, transmitted |-> {}, taken |-> {},
          replies |-> {}, received |-> {}, completed |-> {}, launchRejected |-> FALSE,
          classes |-> [id \in RequestIds |-> "none"]]
NoImplicitResume == s.program = InitialProgram

\* The concrete envelope refinement shares the approved core's callback guards.
\* Wrapper observations do not perform a second abstract transition.
CallbackTransition(e) ==
  CASE e.action = "DecodeStart" ->
       /\ c.stage = "idle" /\ DecodeStart
       /\ c' = [c EXCEPT !.outer = e.id, !.stage = "intent"]
  [] e.action = "Send" ->
       /\ e.id \in RequestIds \ c.attempts
       /\ e.id = Cardinality(c.attempts) + 1
       /\ e.class \in {"Decode", "ReadMemory", "Launch", "Poll"}
       /\ (e.class = "ReadMemory" => e.token = c.token)
       /\ c' = [c EXCEPT !.attempts = @ \cup {e.id}, !.classes[e.id] = e.class]
       /\ UNCHANGED s
  [] e.action = "Transmitted" ->
       /\ e.id \in c.attempts \ c.transmitted /\ c.classes[e.id] = e.class
       /\ c' = [c EXCEPT !.transmitted = @ \cup {e.id}] /\ UNCHANGED s
  [] e.action = "ServerTake" ->
       /\ e.id \in c.attempts \ c.taken /\ c.classes[e.id] = e.class
       /\ e.class \in {"Decode", "Launch", "Poll"}
       /\ (e.class # "Decode" => s.decode = "done")
       /\ c' = [c EXCEPT !.taken = @ \cup {e.id}] /\ UNCHANGED s
  [] e.action = "QueueCallback" ->
       /\ c.outer \in c.taken /\ e.outer = c.outer
       /\ c.stage \in {"intent", "result-received"}
       /\ e.token = c.token + 1 /\ e.bytes > 0
       /\ (IF c.stage = "intent" THEN QueueCallback ELSE QueueNextCallback)
       /\ c' = [c EXCEPT !.token = e.token, !.bytes = e.bytes,
                         !.address = e.address, !.stage = "queued"]
  [] e.action = "ReceiveCallbackFrame" ->
       /\ c.stage = "queued" /\ ReceiveCallback
       /\ c' = [c EXCEPT !.stage = "arrived",
                         !.rawToken = e.token, !.rawBytes = e.bytes, !.rawOuter = e.outer]
  [] e.action = "ValidateCallback" ->
       /\ c.stage = "arrived" /\ e.outer = c.outer
       /\ e.token = c.token /\ e.bytes = c.bytes
       /\ e.token = c.rawToken /\ e.bytes = c.rawBytes
       /\ e.outer = c.rawOuter
       /\ c' = [c EXCEPT !.stage = "validated"] /\ UNCHANGED s
  [] e.action = "ReleaseBorrow" ->
       /\ c.stage = "validated" /\ e.outer = c.outer /\ e.token = c.token
       /\ e.valid /\ ReceiveCallbackCommit /\ s'.renewal = "none"
       /\ c' = [c EXCEPT !.stage = "released"]
  [] e.action = "MemorySend" ->
       /\ c.stage = "released" /\ e.outer = c.outer /\ e.token = c.token
       /\ e.id \notin c.attempts
       /\ e.bytes = c.bytes /\ e.address = c.address /\ MemorySend
       /\ c' = [c EXCEPT !.memory = e.id, !.stage = "memory-sent"]
  [] e.action = "MemoryTake" ->
       /\ c.stage = "memory-sent" /\ e.id = c.memory /\ e.outer = c.outer
       /\ e.token = c.token /\ e.id \in c.attempts /\ e.class = "ReadMemory"
       /\ c' = [c EXCEPT !.taken = @ \cup {e.id}, !.stage = "memory-taken"]
       /\ UNCHANGED s
  [] e.action = "MemoryReply" ->
       /\ c.stage = "memory-taken" /\ e.id = c.memory /\ e.outer = c.outer
       /\ e.token = c.token /\ e.success /\ e.bytes = c.bytes /\ MemoryReply
       /\ c' = [c EXCEPT !.replies = @ \cup {e.id}, !.stage = "memory-replied"]
  [] e.action = "ReceiveFrame" ->
       /\ e.id \in c.replies \ c.received
       /\ c' = [c EXCEPT !.received = @ \cup {e.id},
                        !.badReceipts = IF e.valid THEN @ ELSE @ \cup {e.id}]
       /\ UNCHANGED s
  [] e.action = "ValidateResponse" ->
       /\ e.id = c.memory /\ e.id \in c.received
       /\ e.success /\ e.id \notin c.badReceipts
       /\ c' = [c EXCEPT !.completed = @ \cup {e.id}] /\ UNCHANGED s
  [] e.action = "MemoryReceive" ->
       /\ e.id = c.memory /\ e.id \in c.completed /\ e.outer = c.outer
       /\ e.token = c.token /\ e.bytes = c.bytes /\ e.success /\ MemoryReceive
       /\ c' = [c EXCEPT !.stage = "memory-done"]
  [] e.action = "CallbackResult" ->
       /\ c.stage = "memory-done" /\ e.outer = c.outer /\ e.token = c.token
       /\ e.success
       /\ c' = [c EXCEPT !.stage = "result-sent", !.resultBytes = e.bytes] /\ UNCHANGED s
  [] e.action = "ReceiveCallbackResult" ->
       /\ c.stage = "result-sent" /\ e.outer = c.outer /\ e.token = c.token
       /\ e.bytes = c.bytes /\ e.bytes = c.resultBytes /\ e.success
       /\ c' = [c EXCEPT !.stage = "result-received"] /\ UNCHANGED s
  [] e.action = "LaunchCapabilityReject" ->
       /\ e.id \in c.taken /\ c.classes[e.id] = "Launch"
       /\ e.valid /\ ~e.success
       /\ c' = [c EXCEPT !.launchRejected = TRUE] /\ UNCHANGED s
  [] e.action = "ServerReply" ->
       /\ e.id \in c.taken \ c.replies /\ e.class = c.classes[e.id]
       /\ IF e.class = "Decode" THEN c.stage = "result-received" /\ e.success
                                      /\ s.callbacksRemaining = 0
          ELSE ~e.success /\ (e.class = "Launch" => c.launchRejected)
       /\ c' = [c EXCEPT !.replies = @ \cup {e.id}] /\ UNCHANGED s
  [] e.action = "ReceiveDecoded" ->
       /\ c.stage = "result-received"
       /\ e.outer = c.outer /\ c.outer \in c.replies
       /\ c' = [c EXCEPT !.stage = "decoded-arrived", !.decodedSuccess = e.success]
       /\ UNCHANGED s
  [] e.action = "ValidateDecoded" ->
       /\ c.stage = "decoded-arrived" /\ c.decodedSuccess
       /\ e.outer = c.outer /\ e.valid /\ DecodeFinish
       /\ c' = [c EXCEPT !.completed = @ \cup {c.outer}, !.stage = "decoded"]
  [] e.action = "OperationError" ->
       /\ e.id \in c.received \ c.completed /\ ~e.success
       /\ e.id \notin c.badReceipts /\ ~e.failed
       /\ c.classes[e.id] \in {"Launch", "Poll"}
       /\ c' = [c EXCEPT !.completed = @ \cup {e.id}] /\ UNCHANGED s
  [] e.action = "ResponseReject" ->
       /\ e.id \in c.received /\ e.failed
       /\ (e.id \in c.badReceipts \/ e.reason = "malformed response payload")
       /\ c' = [c EXCEPT !.stage = "failed"] /\ UNCHANGED s
  [] e.action = "CallbackReject" ->
       /\ c.stage = "arrived" /\ e.outer = c.outer
       /\ e.received = c.rawOuter /\ e.token = c.rawToken
       /\ (c.rawOuter # c.outer \/ c.rawToken # c.token)
       /\ c' = [c EXCEPT !.stage = "failed"] /\ UNCHANGED s
  [] e.action = "DecodeReject" ->
       /\ c.stage = "decoded-arrived" /\ c.outer \in c.replies /\ e.outer = c.outer
       /\ e.reason \in {"application error", "malformed decoded payload", "platform.decode response"}
       /\ (e.reason = "application error") = ~c.decodedSuccess
       /\ c' = [c EXCEPT !.stage = "failed"] /\ UNCHANGED s
  [] e.action = "MemoryReject" ->
       /\ e.id = c.memory /\ e.token = c.token
       /\ (e.expected # e.actual \/ e.reason = "platform memory bounds")
       /\ c' = [c EXCEPT !.stage = "failed"] /\ UNCHANGED s
  [] e.action = "CallbackReplyReject" ->
       /\ e.outer = c.outer /\ e.token = c.token
       /\ CASE e.reason = "mutating request" ->
                  e.incoming \in c.attempts /\
                  c.classes[e.incoming] \notin {"ReadMemory", "Registers", "Capabilities"}
            [] e.reason = "callback budget exceeded" -> e.token > 256
            [] e.reason = "length mismatch" ->
                  c.stage = "result-sent" /\ c.resultBytes # c.bytes
            [] e.reason \in {"invalid callback reply", "nested request decode",
                            "callback result error", "memory bounds"} ->
                  e.incoming \notin c.attempts
            [] OTHER -> FALSE
       /\ c' = [c EXCEPT !.stage = "failed"] /\ UNCHANGED s
  [] e.action = "TestComplete" ->
       /\ c.stage = "decoded" /\ e.valid /\ c.launchRejected
       /\ c.attempts = c.transmitted /\ c.attempts = c.completed
       /\ {c.classes[id] : id \in c.attempts} = {"Decode", "ReadMemory", "Launch", "Poll"}
       /\ c' = [c EXCEPT !.stage = "complete"] /\ UNCHANGED s
  [] OTHER -> FALSE
CallbackStep(e) == c.stage \notin {"failed", "complete"} /\ CallbackTransition(e)
=================================================
