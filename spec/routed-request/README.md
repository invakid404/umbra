# Routed request and completion protocol

Current state: checked protocol abstraction; it does not rule out the historical stall. Scope: the routed request and completion model in this directory.

The model covers a bounded workload with one routed metadata call, optional
renewal during decode memory access, another renewal, and terminal finalization.
Program trap, event retention, delivery, synchronous provider request, backend
dispatch, response queue and Worker consumption are separate actions.

Platform decode has an outer callback, a released client borrow, a possible
storage renewal, and a nested read-only request on the same platform connection.
The platform server services that nested request while waiting for the callback
result. Source mappings are comments on every action.

Only one ordinary request can be outstanding, matching the serial client/server
contract. The callback path explicitly permits its documented nested read.
Queue payloads, actual request IDs, file bytes and paths are abstracted away.
The integer request label identifies a phase, not a wire ID. RequestCompletion
checks each nonempty outstanding-request interval, including repeated polls.

The native admission slot is represented by Worker phase ownership; concurrent
mutating routed operations are excluded. This does not model every possible
multi-threaded admission interleaving. The model is evidence about the stated
protocol, not proof that the implementation is free of races.

Each abstract IPC wait has a two-tick deadline. These ticks are not seconds.
Nested callback work is finite (one representative callback rather than the
implementation's limit of 256); the model checks qualitative eventual progress or termination of a teardown
attempt; it does not guarantee successful custody or a wall-clock bound. The original decode
deadline restoration and each concrete nested timeout must remain separately
reviewed in the source.

The platform can close after its Final and actual collection. Journal/storage
service Close and later socket destruction are combined after their last required
step. Failure invalidates pending work and enters parent collection. Parents
collect children in dependency order before successful completion.

Properties:

- ConnectionsNeeded and FinishReceipts protect unfinished successful steps.
- CollectionBeforeCompletion protects actual parent custody.
- NoLostRoutedCall checks event retention; NestedReadServiceAvailable checks nested service availability, not absence of a closed wait cycle.
- NoGlobalStall requires an enabled protocol/deadline/cleanup action until done.
- RequestCompletion, DecodeCompletion, TrapServiced, FailedCompletion and ExitCompletion
  check temporal progress under weak fairness of the corresponding actions.

The as-built configuration must pass. Five configurations remove, individually,
request deadline, event retention, connection lifetime, parent collection,
and nested read service. Each must violate its named
property. These sensitivity checks do not claim a matching defect exists in the
current code. A long-running program, macOS scheduling, NFS implementation,
debugserver internals, and historical host load are not explained by this model.

An additional event-loss configuration checks temporal progress with its immediate
safety oracle disabled. A success-witness configuration intentionally violates
NoSuccessWitness only after successful completion with renewal inside decode;
this establishes that the success path is reachable. These are witness checks,
not two further production configurations.

An earlier borrow-retention mutation was discarded: RefCell re-entry panics in
the implementation, rather than producing the modelled blocking wait. The current
model represents released borrows without claiming that mutation as proof.
ObserveTrap assumes an admitted routed trap can eventually be recognized. This
is a fairness boundary, not a proof of debugserver delivery. No as-built matching
historical stall was found inside the modelled boundary.

Run with Java 21 and verified tla2tools v1.7.4:

```
JAVA=/path/to/java TLA_JAR=/path/to/tla2tools.jar TLC_RESULTS=/path/to/results sh check.sh
```

The shell creates a temporary root and installs a cleanup trap. Each configuration
uses a fresh `mktemp -d` state directory; Python removes it after the run, with the
shell trap as a backup. Checkpoints are disabled and Java heap is capped at 2 GiB.
The checker refuses less than 6 GiB free before starting and stops on less than
5 GiB free, over 1 GiB state allocation, 120 seconds or one million states.
It records wall time, states, maximum sampled allocated state bytes, and final
`du -sk` immediately before removal. Sampling cannot capture every transient peak.
Parse errors, deadlock exit 11, and wrong property violations are never success.

Checked collection abstraction: done means the modeled
teardown attempt ended; custody=collected alone denotes successful collection.
Expiry/error witnesses preserve unresolved children. These outcomes are not a
repair for the cleanup defect tracked in #346. Deadline failure enters a separate teardown phase before
connection abandonment. CollectionBeforeCompletion applies only to successful
custody; it does not certify every forced cleanup.

NestedReadServiceAvailable is a service-availability invariant, not a closed
wait-cycle oracle. The mutation can still escape through Tick/RequestTimeout.
All temporal claims here are qualitative under fairness. The single abstract
age resets across callbacks and does not model preservation of the outer ABI
decode deadline at crates/umbra-platform/src/provider.rs:514-518. Therefore this model does not
establish a real-time completion bound; that remains a concrete timeout
implementation/qualification obligation. RequestCompletion means eventual
answer or terminal teardown attempt, which may have failed custody.

Expected checker results:

| Configuration | Exit | Required result |
| --- | ---: | --- |
| as-built | 0 | Model checking completed. No error has been found. |
| no-request-deadline | 12 | Invariant NoGlobalStall is violated. |
| no-event-retention | 12 | Invariant NoLostRoutedCall is violated. |
| no-connection-guard | 12 | Invariant ConnectionsNeeded is violated. |
| no-collection-guard | 12 | Invariant CollectionBeforeCompletion is violated. |
| no-nested-read-service | 12 | Invariant NestedReadServiceAvailable is violated. |
| no-event-retention-liveness | 13 | Temporal properties were violated. |
| success-witness | 12 | Invariant NoSuccessWitness is violated. |
| deadline-teardown-witness | 12 | Invariant NoDeadlineTeardownWitness is violated. |
| expired-custody-witness | 12 | Invariant NoExpiredCustodyWitness is violated. |
| error-custody-witness | 12 | Invariant NoErrorCustodyWitness is violated. |

Before TLC starts, the checker rejects configuration files without manifest rows, rows without configuration files, and duplicate rows.

`TLC_STATE_LIMIT_BYTES` may lower the state-allocation limit for qualification; values above 1 GiB cannot raise it. Both sampled and final allocation measurements participate in the verdict.
