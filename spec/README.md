# Protocol models

Current state: executable protocol models, expected-result checks, and opt-in
validation of the real ABI callback trace. Scope: models and trace-checking
conventions under `spec/`.

Keep one model per protocol, named for its subject. Every action identifies the
implementation site it abstracts. Update those mappings whenever code moves.
Document omitted behavior and fairness assumptions beside the model.

Each model provides a checker and an explicit expectation manifest: the
current design passes, and the manifest names the property that a removed safeguard
violates. The model's README explains each removal that still passes. A model can
also keep the behavior before a change, with the violation it must show.
When changing product behavior, include failing-first executable tests and the
appropriate before/after model configurations. Model success never substitutes
for exercising the implementation.

Run all checkers on every pull request on hosted Ubuntu with Java 21 and
tla2tools v1.7.4. The job runs in three parts, and each one runs roughly a third of
every model's configurations. Verify the pinned jar SHA256 before use. Source-only changes
can invalidate a model, so do not path-filter the job to this directory.

Before each configuration require 6 GiB free. Use a fresh temporary state
directory, remove it on every exit, disable checkpoints and cap heap at 2 GiB.
Stop above 1 GiB of state, below 5 GiB free, at two minutes or one million distinct
states. Record states, time and observed peak state allocation per configuration.
Simulation is exploratory evidence, never a successful exhaustive check.

For routed-request, executable coverage includes the deadline-capture provider
hold proof, ordinary routed C12 cases, transport timeout/framing tests, ABI
callback tests, and existing managed collection tests. The capture proof tests
the diagnostic instrument; it is not a reproduction of the historical stall.

Current models: [routed requests and completion](routed-request/README.md),
[parked waits and signal calls](park-signals/README.md),
[routed appends](routed-append/README.md),
[mappings of routed files](routed-mmap/README.md), and
[a program's own location](twin-identity/README.md).

Before TLC starts, the checker rejects configuration files without manifest rows, rows without configuration files, and duplicate rows.

## Trace validation

The callback foundation is part 1 of 3 for Refs #350. Transport-test and C12
profiles remain future work. The hosted `trace-capture` matrix captures the exact callback
test on macOS and Linux; `protocol-traces` depends on capture and workspace jobs and runs
even when they fail. It requires both artifacts before model checking. Fork
pull requests need no native artifact for this profile.

`umbra-spec-trace` supplies the opt-in recorder. Ordinary builds erase macro
arguments, do not inspect trace environment variables, and exclude that crate
from their dependency graphs. The test harness opens its file and socket before
creating routed connections. The approved D1 exception streams each event
instead of buffering until process exit: records are limited to 4096 bytes,
connection startup to one second, and each record write to a two-second absolute
budget with a requested 256 KiB socket buffer. The first failure closes the
stream; subsequent calls return immediately. Failure counts are printed and
uploaded, and any nonzero count prevents a successful trace verdict.

Sequence, monotonic timestamp, thread and context are reserved together at the
source boundary. Encoding follows reservation; publication preserves that
order. Start, exact-count End and EOF establish producer completeness. The
checker requires declared producers and the model's terminal predicate; a
valid prefix is insufficient.

Each producing job uploads 64 parent/child clock brackets from that run.
All child samples must fall within their brackets. The upper median bracket
(sorted width at index 32) must be at most 50 microseconds: a strict majority
of the 64 samples must fit. This tolerates isolated scheduling delays without
retrying calibration. `clock.json` records every sample, `widths_ns`, `max_ns`
and the upper median as `bound_ns`. This statistic qualifies measurement
quality; it does not set the merge window. The ordering window stays fixed at 50 microseconds:
same-process order is strict, and every event more than that window earlier
precedes the later event. Overlapping windows do not form transitive buckets.
Missing or failed calibration gives no verdict.

`lib/check_trace.py` loads a model's schema and preparation plug-ins, then runs
TLC through `lib/tlc.py`. Every launch verifies both pinned jars
(`lib/tools.py`) and compiles the JSON-only Java adapter from source. The adapter
caches one immutable input per JVM; the runner verifies its hash before and
after TLC. Resource limits above apply to trace checks too. Only the named
`NoFullTrace` witness after every event is consumed counts as acceptance.
The first unmatched event is a deterministic diagnostic at a deepest frontier,
not a unique causal explanation.

This is testing, not proof of implementation correctness. Unlogged behavior
remains unchecked; logging changes timing, and clock brackets do not measure
action-to-log delay. A passing trace establishes one permitted execution within
the declared finite abstraction.

## Adding a model

1. Define a finite model, its properties, fairness assumptions and omitted
   behavior. Keep the exhaustive configuration/expectation checker independent
   of trace acceptance.
2. Provide `manifest.json` with model/action identities, profiles, expected
   producers, typed domains and finite limits. Implement `schema.py` with
   `validate(events, settings)` and `prepare.py` with
   `prepare(work, trace, domains, settings)`, returning a TLC configuration.
   The runner copies the model's `.tla` files and shared `TraceValidation.tla`.
   A new model must require no generic runner or Java edits.
3. Conjoin each observable model action with `Consume(i)` for an eligible event.
   Define a per-profile `Terminal` predicate and
   `NoFullTrace == ~TerminalWitness(Terminal)` (using the ordering instance
   qualifier when applicable). The shared operator emits the terminal witness
   required by the verdict checker only when the trace is consumed and the
   terminal predicate holds. Report
   `<<"frontier-summary", consumedCount', pending'>>` after consumption.
   Explicitly declare internal actions in the site manifest, leave the ordering
   variables unchanged for them, and bound their closure in the model.
   Exhausting a closure bound must violate `ClosureWithinBound` or
   `ClosureBound` and yield no verdict. The callback profile permits no internal
   steps; its initial state declares the pre-existing stopped task.
4. Add literal source observations and a `sites.json` inventory of action names,
   enclosing conditions and helper call sites. Run the Rust syntax parser and
   `lib/static_sites.py` in both directions. An absent, added or conditionally
   filtered site must fail; comments do not count as sites. Review manifest
   changes rather than regenerating them to suppress a failure.
5. Add normalized good and bad fixtures, including ordering, missing/extra
   events, wrong fields and cut-off input. Exercise terminal-prefix refusal,
   producer completeness, clock qualification, resource limits and adapter
   immutability. Show that a temporary real implementation mutation is detected
   by both the original test and its trace, then revert it.
6. Tag tests in each model's `traced-tests.json`: declare the model, profile,
   cargo package and target, exact test name, features, platforms and producers.
   The shared CI planner derives an artifact key from model/profile/test/platform.
   Several tests may target one platform; duplicate and missing keys fail.
   Each matrix entry uploads its own artifact named from that tuple.
   Adding a model or test requires no workflow or generic runner edits.
   Build traced dependencies before capture, select each test with `--exact`,
   require exactly one pass with no ignored tests, and upload even on failure.
   Run inventory validation before Java on hosted Ubuntu. Never run TLC on a
   self-hosted native runner.
7. Record ordinary and traced readings, failure counts, states, time and state
   allocation. Check ordinary dependency isolation and macro argument erasure.
   Document every gated test's CI execution and validation step, limitations,
   and any required native qualification.
