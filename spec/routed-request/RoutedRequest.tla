-------------------------- MODULE RoutedRequest --------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS RequestDeadline, EventRetention, ConnectionGuard, CollectionGuard,
          NestedReadService
Workloads == {[extra |-> 0, renewal |-> TRUE]}
ReplyOutcomes == {"ok"}
InitialPhase == 0
InitialProgram == "running"
CallbackCount == 1
VARIABLE s
vars == <<s>>
Connections == {"platform", "journal", "storage"}
Roles == {"Platform", "Worker", "CleanupOwner", "Guardian", "Relay"}
\* Phases: poll, metadata, renewal, platform-final, flush, journal-close,
\* release, storage-close, collection. Each request is unique and serial.
Endpoint(p) == IF p \in {0,3} THEN "platform"
               ELSE IF p = 5 THEN "journal" ELSE "storage"
Init == \E workload \in Workloads: s = [
  extraMetadata |-> workload.extra, tailRenewal |-> workload.renewal, receipt |-> "none",
  phase |-> InitialPhase, program |-> InitialProgram, trap |-> FALSE, event |-> FALSE,
  req |-> 0, server |-> "idle", response |-> "none", age |-> 0,
  sent |-> {}, answered |-> {}, open |-> Connections,
  namespaceFinished |-> FALSE, failed |-> FALSE, flushed |-> FALSE, released |-> FALSE,
  collected |-> {}, done |-> FALSE, custody |-> "pending",
  decode |-> "none", borrowed |-> FALSE, memory |-> "none", renewal |-> "none",
  callbacksRemaining |-> CallbackCount]

\* Native trace stop and queue insertion are separated so loss is observable.
\* crates/umbra-platform-macos/src/native.rs MacosTraceBackend::intercept:
\* the Delivery::Namespace arm records the stopped thread in Session.entry and queues SyscallEntry.
ProgramTrap ==
  /\ ~s.failed /\ s.program = "running"
  /\ s' = [s EXCEPT !.program = "trapped", !.trap = TRUE]
ObserveTrap ==
  /\ ~s.failed /\ s.trap
  /\ s' = [s EXCEPT !.trap = FALSE, !.event = EventRetention]

\* Supervisor calls serialized platform/storage/journal clients:
\* crates/umbra-supervisor/src/events.rs Supervisor::step and Supervisor::dispatch_syscall_entry;
\* transport.rs Client::start (Send/Transmitted).
\* Native admission Slot (crates/umbra-supervisor/src/native_admission.rs) is owned by this Worker:
\* no second routed dispatch enters while it owns the in-flight request.
Send ==
  /\ ~s.failed /\ s.phase < 8 /\ s.req = 0
  /\ (s.phase # 3 \/ s.program = "exited")
  /\ (s.phase # 1 \/ s.decode = "done")
  /\ Endpoint(s.phase) \in s.open
  /\ s' = [s EXCEPT !.req = s.phase + 1, !.server = "queued",
                    !.response = "none", !.age = 0,
                    !.sent = @ \cup {s.phase + 1}]


\* One-element request queue, one serial server dispatch; no shared Worker lock.
\* crates/umbra-core/src/provider/transport.rs serve dispatch. External backend may remain blocked.
ServerTake ==
  /\ ~s.failed /\ s.server = "queued"
  /\ \E outcome \in {"working", "blocked"}:
       s' = [s EXCEPT !.server = outcome]

\* Platform poll drives event acquisition and returns queued event or bounded Idle:
\* crates/umbra-platform-macos/src/native.rs MacosTraceBackend::poll_event;
\* storage dispatch response: transport.rs serve / Connection::send.
ServerReplyValue(outcome) ==
  /\ outcome \in ReplyOutcomes /\ (s.phase # 1 => outcome = "ok")
  /\ ~s.failed /\ s.server = "working"
  /\ s' = [s EXCEPT !.server = "replied",
       !.response = IF s.phase = 0
                    THEN IF s.event THEN "event" ELSE "idle"
                    ELSE outcome,
       !.event = IF s.phase = 0 THEN FALSE ELSE @]

ServerReply == \E outcome \in ReplyOutcomes: ServerReplyValue(outcome)

\* Matching response id: transport.rs Client::call (ReceiveFrame/ValidateResponse).
\* Resume after routed result: crates/umbra-supervisor/src/events.rs
\* Supervisor::dispatch_syscall_entry, ResolvedAction::Emulate arm.
\* Terminal receipt dependencies: crates/umbra-overlay/src/engine.rs
\* Overlay::prepare_finish, Overlay::persist_custody and Overlay::commit_custody.
WorkerReceive ==
  /\ ~s.failed /\ s.server = "replied" /\ s.receipt = "none"
  /\ s' = [s EXCEPT !.receipt = "frame"]

WorkerReceiveCommit ==
  /\ s.receipt = "frame"
  /\ ~s.failed /\ s.server = "replied"
  /\ s' = [s EXCEPT
       !.answered = @ \cup {s.req},
       !.receipt = "none",
       !.extraMetadata = IF s.phase = 1 /\ @ > 0 THEN @ - 1 ELSE @,
       !.phase = IF s.phase = 0 /\ s.response = "idle" THEN 0
                 ELSE IF s.phase = 1 /\ s.extraMetadata > 0 THEN 1
                 ELSE IF s.phase = 1 /\ ~s.tailRenewal THEN 3 ELSE @ + 1,
       !.program = IF s.phase = 1 /\ s.extraMetadata = 0 /\ @ # "exited" THEN "resuming" ELSE @,
       !.req = 0, !.server = "idle", !.response = "none", !.age = 0,
       !.flushed = @ \/ s.phase = 4,
       !.released = @ \/ s.phase = 6,
       !.open = IF s.phase = 3 THEN @ \ {"platform"}
                ELSE IF s.phase = 5 THEN @ \ {"journal"}
                ELSE IF s.phase = 7 THEN @ \ {"storage"} ELSE @,
       !.collected = IF s.phase = 3 THEN @ \cup {"Platform"} ELSE @]

\* Program may exit after its routed call resumes. No session-age or idle limit:
\* the bounded fixture workload is assumed to terminate, not every user program.
\* crates/umbra-supervisor/src/run.rs:1518-1536.
Resume ==
  /\ ~s.failed /\ s.program = "resuming"
  /\ s' = [s EXCEPT !.program = "resumed"]

ProgramExit ==
  /\ ~s.failed /\ s.program = "resumed"
  /\ s' = [s EXCEPT !.program = "exited"]

\* Platform ABI decode defaults to one callback; the trace profile requests two.
\* Callback action/source conditions are checked through sites.json and Callback.tla.
\* provider.rs Abi::decode_entry: DecodeStart and ReleaseBorrow sites.
DecodeStart ==
  /\ ~s.failed /\ s.phase = 1 /\ s.req = 0 /\ s.decode = "none"
  /\ s' = [s EXCEPT !.decode = "requested", !.age = 0]
\* Server queues memory callback: provider.rs Memory::read, QueueCallback site.
QueueCallback ==
  /\ ~s.failed /\ s.decode = "requested"
  /\ s.callbacksRemaining > 0
  /\ s' = [s EXCEPT !.decode = "callback", !.callbacksRemaining = @ - 1]
QueueNextCallback ==
  /\ ~s.failed /\ s.decode = "result" /\ s.callbacksRemaining > 0
  /\ s' = [s EXCEPT !.decode = "callback", !.memory = "none",
                    !.callbacksRemaining = @ - 1]
\* Borrow release before user TraceMemory: provider.rs Abi::decode_entry, ReleaseBorrow site.
\* TaskMemory may renew the separate storage connection before ReadMemory:
\* crates/umbra-supervisor/src/events.rs TaskMemory::read calls renew_due. Explore both due and not-due renewal.
ReceiveCallback ==
  /\ ~s.failed /\ s.decode = "callback"
  /\ s' = [s EXCEPT !.decode = "callback-received"]

ReceiveCallbackCommit ==
  /\ ~s.failed /\ s.decode = "callback-received"
  /\ \E renewal \in {"none", "queued"}:
       s' = [s EXCEPT !.decode = "memory", !.borrowed = FALSE,
                      !.renewal = renewal, !.age = 0]
\* Separate storage server uses transport.rs serve dispatch. Its I/O may stall.
RenewalReply ==
  /\ ~s.failed /\ s.renewal = "queued"
  /\ s' = [s EXCEPT !.renewal = "replied"]
RenewalReceive ==
  /\ ~s.failed /\ s.renewal = "replied"
  /\ s' = [s EXCEPT !.renewal = "done", !.age = 0]
\* Nested read uses the same platform connection while server awaits callback.
MemorySend ==
  /\ ~s.failed /\ s.decode = "memory" /\ ~s.borrowed
  /\ s.renewal \in {"none", "done"} /\ s.memory = "none"
  /\ s' = [s EXCEPT !.memory = "queued", !.age = 0]
\* Nested service: provider.rs Memory::read calls control_request, MemoryTake/MemoryReply sites.
MemoryReply ==
  /\ NestedReadService /\ ~s.failed /\ s.memory = "queued"
  /\ s' = [s EXCEPT !.memory = "replied"]
MemoryReceive ==
  /\ ~s.failed /\ s.memory = "replied"
  /\ s' = [s EXCEPT !.memory = "done", !.decode = "result"]
\* provider.rs Abi::decode_entry / Memory::read: CallbackResult/ReceiveCallbackResult sites.
DecodeFinish ==
  /\ ~s.failed /\ s.decode = "result"
  /\ s.callbacksRemaining = 0
  /\ s' = [s EXCEPT !.decode = "done", !.age = 0]

\* Abstract two-tick request deadline, not two seconds.
\* transport.rs Connection::begin / remaining / read_exact; registry deadline remains authoritative.
Tick ==
  /\ ~s.failed /\ (s.req # 0 \/ s.decode \notin {"none", "done"}) /\ s.age < 2
  /\ s' = [s EXCEPT !.age = @ + 1]
RequestTimeout ==
  /\ RequestDeadline /\ ~s.failed
  /\ (s.req # 0 \/ s.decode \notin {"none", "done"}) /\ s.age = 2
  /\ s' = [s EXCEPT !.failed = TRUE, !.receipt = "none", !.server = "idle",
       !.response = "none", !.phase = 9]

\* Mutation only: remove lifetime protection, close a connection still needed.
\* Production dependency: crates/umbra-supervisor/src/run_owner.rs:208-213 destroys namespace after finish;
\* transport.rs Client::drop invalidates dropped clients.
PrematureClose ==
  /\ ~ConnectionGuard /\ ~s.failed /\ s.req # 0
  /\ Endpoint(s.phase) \in s.open
  /\ s' = [s EXCEPT !.open = @ \ {Endpoint(s.phase)}]

\* Cleanup owner collection: crates/umbra-isolation/src/managed/owner.rs:1066-1107;
\* Parent child creation/ownership: crates/umbra-isolation/src/managed/guardian_startup.rs:129-132,
\* crates/umbra-isolation/src/managed/relay_startup.rs:133.
\* Parent collection: crates/umbra-isolation/src/managed/guard.rs:765-772.
\* Successful custody is distinct from expiry/error with unresolved children.
\* crates/umbra-isolation/src/managed/guard.rs:378-388 exits on collected OR expired; crates/umbra-isolation/src/managed/owner.rs:1104-1105 errors.
\* Request timeout first fails the protocol; abandonment/teardown is separate.
\* crates/umbra-supervisor/src/run_owner.rs:217-230 fail_stop; this abstracts initiation, not success.
BeginTeardown ==
  /\ s.failed /\ s.phase = 9 /\ ~s.done
  /\ s' = [s EXCEPT !.phase = 8, !.open = {}]
CollectionExpired ==
  /\ s.phase = 8 /\ ~s.done /\ s.collected # Roles
  /\ s' = [s EXCEPT !.custody = "expired", !.failed = TRUE, !.done = TRUE]
CollectionError ==
  /\ s.phase = 8 /\ ~s.done /\ s.collected # Roles /\ s.custody = "pending"
  /\ s' = [s EXCEPT !.custody = "error-observed"]

CollectionErrorCommit ==
  /\ s.custody = "error-observed"
  /\ s.phase = 8 /\ ~s.done /\ s.collected # Roles
  /\ s' = [s EXCEPT !.custody = "error", !.failed = TRUE, !.done = TRUE]

Collect ==
  /\ s.custody # "error-observed"
  /\ s.phase = 8 /\ ~s.done /\ s.collected # Roles
  /\ \E role \in Roles \ s.collected:
       /\ (role # "Worker" \/ s.failed \/ s.namespaceFinished)
       /\ (role = "Platform"
           \/ (role \in {"Worker", "CleanupOwner"} /\ "Platform" \in s.collected)
           \/ (role = "Guardian" /\ {"Worker","CleanupOwner"} \subseteq s.collected)
           \/ (role = "Relay" /\ "Guardian" \in s.collected))
       /\ s' = [s EXCEPT !.collected = @ \cup {role}]

\* Namespace receipt follows Flush, JournalClose, Release and StorageClose in
\* ManagedFinish/commit_custody; this is separate from the platform Final receipt.
FinishReceipt ==
  /\ "Worker" \notin s.collected
  /\ ~s.failed /\ s.phase = 8 /\ s.req = 0
  /\ s.flushed /\ s.released /\ s.open = {}
  /\ ~s.namespaceFinished
  /\ s' = [s EXCEPT !.namespaceFinished = TRUE]

Finish ==
  /\ s.custody # "error-observed"
  /\ s.phase = 8 /\ ~s.done
  /\ (s.failed \/ s.namespaceFinished)
  /\ (~CollectionGuard \/ s.collected = Roles)
  /\ s' = [s EXCEPT !.done = TRUE, !.custody = "collected"]

Next == QueueNextCallback \/ Resume \/ FinishReceipt \/ WorkerReceiveCommit \/ ReceiveCallbackCommit \/ CollectionErrorCommit
        \/ ProgramTrap \/ ObserveTrap \/ Send \/ ServerTake \/ ServerReply
        \/ WorkerReceive \/ ProgramExit \/ Tick \/ RequestTimeout
        \/ PrematureClose \/ BeginTeardown \/ CollectionExpired \/ CollectionError \/ Collect \/ Finish
        \/ DecodeStart \/ QueueCallback \/ ReceiveCallback \/ RenewalReply
        \/ RenewalReceive \/ MemorySend \/ MemoryReply \/ MemoryReceive \/ DecodeFinish
Spec == Init /\ [][Next]_vars
  /\ WF_vars(Resume)
  /\ WF_vars(FinishReceipt)
  /\ WF_vars(WorkerReceiveCommit) /\ WF_vars(ReceiveCallbackCommit) /\ WF_vars(CollectionErrorCommit)
  /\ WF_vars(ProgramTrap) /\ WF_vars(ObserveTrap) /\ WF_vars(Send)
  /\ WF_vars(ServerTake) /\ WF_vars(ServerReply) /\ WF_vars(WorkerReceive)
  /\ WF_vars(ProgramExit) /\ WF_vars(Tick) /\ WF_vars(RequestTimeout)
  /\ WF_vars(Collect) /\ WF_vars(Finish) /\ WF_vars(BeginTeardown)
  /\ WF_vars(DecodeStart) /\ WF_vars(QueueCallback) /\ WF_vars(ReceiveCallback)
  /\ WF_vars(RenewalReply) /\ WF_vars(RenewalReceive)
  /\ WF_vars(MemorySend) /\ WF_vars(MemoryReply)
  /\ WF_vars(MemoryReceive) /\ WF_vars(DecodeFinish)

\* Restated (a): failure invalidation terminates outstanding work; successful
\* execution cannot close any connection before its last required step.
ConnectionsNeeded ==
  s.failed \/
    /\ (s.phase <= 3 => "platform" \in s.open)
    /\ (s.phase <= 5 => "journal" \in s.open)
    /\ (s.phase <= 7 => "storage" \in s.open)
CollectionBeforeCompletion == (s.done /\ s.custody = "collected") => s.collected = Roles
FinishReceipts == (~s.failed /\ s.done) => s.flushed /\ s.released

\* Retain a stopped routed call until delivered to Worker; a dropped event
\* creates a closed wait (tracee waits for Worker, Worker polls for lost trap).
NoLostRoutedCall ==
  (~s.failed /\ s.program = "trapped" /\ s.phase = 0)
    => s.trap \/ s.event \/ s.response = "event"

\* Named (c) invariant, rather than accepting TLC's deadlock exit as a proof.
NoGlobalStall == s.done \/ ENABLED Next
NestedReadServiceAvailable ==
  ~s.failed => ~(s.memory = "queued" /\ ~ENABLED MemoryReply)
RequestCompletion == (s.req # 0) ~> (s.req = 0 \/ s.done)
DecodeCompletion == (s.decode \notin {"none", "done"}) ~> (s.decode = "done" \/ s.done)
FailedCompletion == s.failed ~> s.done
ExitCompletion == (s.program = "exited") ~> s.done
TrapServiced == (s.program = "trapped") ~> (s.program # "trapped" \/ s.done)
NoDeadlineTeardownWitness == ~(s.failed /\ s.phase = 9)
NoExpiredCustodyWitness == ~(s.done /\ s.custody = "expired" /\ s.collected # Roles)
NoErrorCustodyWitness == ~(s.done /\ s.custody = "error" /\ s.collected # Roles)
NoSuccessWitness == ~(s.done /\ ~s.failed /\ s.renewal = "done")
=============================================================================
