# Routed request and completion protocol

Current state: checked protocol abstraction and real ABI callback trace
validation; neither rules out the historical stall. Scope: the routed request
model and callback profile in this directory.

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
Nested callback work is finite (one representative callback in the exhaustive
configurations, two in the callback trace profile, rather than the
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
decode deadline in `Abi::decode_entry` in
`crates/umbra-platform/src/provider.rs`. Therefore this model does not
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

## Callback trace profile

`manifest.json` declares the callback profile and its finite bounds;
`traced-tests.json` tags the test for macOS and Linux; the shared planner derives
the required artifact inventory from that declaration.
The selected test is
`provider::tests::abi_callbacks_can_use_the_paired_control_proxy_without_deadlock`
in `umbra-platform`. Its real socketpair exchange includes two memory callbacks,
with the paired control proxy issuing nested reads while ABI decode remains
outstanding. The original byte and decode assertions still decide test success.

`sites.json` is the checked source mapping, replacing line-number citations for
this profile. It names each literal `routed-request.*` observation in core
transport and the platform provider, its enclosing conditions, and relevant
rejection-helper callers. `Callback.tla` maps those observations to the shared
`RoutedRequest.tla` actions and concrete request/callback state. Send attempts,
completed transmissions, received frames, validation and rejection are distinct.
`QueueCallback.address` must match the nested `MemorySend.address`. Memory completion requires a successful result; launch rejection requires the launch operation, the unsandboxed request and an error result.
`ValidateResponse` does not resume a task. `TestComplete` follows thread join;
the harness then writes an exact-count End and closes the stream.

Each callback uses a fresh memory request ID and its nested Send carries the
active callback token. Receipt validity is tracked per request. Failed
operations, duplicate decoded replies, an outer reply before both callbacks
finish, and observations after TestComplete are rejected. The bad fixtures
`reused-memory`, `receipt-overwritten`, `wrong-send-token`, `duplicate-decoded`,
`failed-operation`, `early-decode-reply` and `after-complete` cover these guards.
The shared terminal witness requires complete consumption and the callback
terminal state. The exhaustive model also prevents collection from reporting
clean custody after an observed collection error.

The initial phase is decode with an already stopped task. Launch and poll
exchanges are tracked as concrete setup observations, not evidence of native
trap delivery. The profile has no internal steps, allows five request IDs and
at most 128 protocol events, and requires both callbacks to finish. It makes no
storage-renewal, native supervision, cleanup-custody or full C12 trace claim.
Default core parameters retain the original exhaustive workload and all eleven
configuration expectations.

Hosted CI runs these steps:

| Checks | Execution step | Trace validation |
| --- | --- | --- |
| Exact callback test, `spec-trace` | `trace-capture`: Collect declared protocol traces, both platforms | `protocol-traces`: Check declared protocol traces (reports exact test name) |
| Clock test, `spec-trace` | `trace-capture`: Collect declared protocol traces | Artifact inventory and trace runner |
| Conflicting-borrow memory regression, traced build | `rust`: Check recorder contracts and traced build | Original error and no-send assertions |
| Recorder unit tests and missing-sink test | `rust`: Check recorder contracts and traced build | Test assertions |
| Ordinary macro erasure tests | `rust`: Test workspace | Test assertions and ordinary-build-free-of-trace |
| Rust source parser tests and mapping | `protocol-traces`: Build and check source-site parser | Static inventory assertions |
| Python refusal, ordering, inventory and resource tests | `protocol-traces`: Check trace checker contracts | Test assertions |
| Bad traces, receipt guards, adapter and extension tests | `protocol-traces`: Check declared model fixtures and receipt guards | Named TLC outcomes and test assertions |
| Eleven exhaustive configurations | `protocol-models`: Check every protocol model, roughly a third in each part | `expectations.tsv` |

For a local capture, set `UMBRA_SPEC_TRACE_OUTPUT` to a new harness directory
and `UMBRA_SPEC_TRACE_RUN` to the producing run identity. Build the traced test,
run `cross_process_clock_spread` from `umbra-spec-trace --test clock` with
`spec-trace`, then run the exact callback test with the same environment.
`lib/ci.py produce` records identity and test outcomes for each declaration; the checker
consumes `events.ndjson`, `clock.json` and `identity.json`.
Run `python3 spec/lib/check_trace.py --help` from the repository root for the explicit
model/profile/output/tool arguments. Use Java 21 and both pins in `lib/tools.py`.
There is no automatic clock retry or wider ordering window.

`TLC_STATE_LIMIT_BYTES` may lower the state-allocation limit for qualification; values above 1 GiB cannot raise it. Both sampled and final allocation measurements participate in the verdict.
