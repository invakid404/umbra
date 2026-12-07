# Protocol models

Current state: executable protocol models and expected-result checks. Scope: the conventions and disk limits for models under `spec/`.

Keep one model per protocol, named for its subject. Every action identifies the
implementation site it abstracts. Update those mappings whenever code moves.
Document omitted behavior and fairness assumptions beside the model.

Each model provides a checker and an explicit expectation manifest: as-built
passes, and each safeguard removed separately violates the named property.
When changing product behavior, include failing-first executable tests and the
appropriate before/after model configurations. Model success never substitutes
for exercising the implementation.

Run all checkers on every pull request on hosted Ubuntu with Java 21 and
tla2tools v1.7.4. Verify the pinned jar SHA256 before use. Source-only changes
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

Current model: [routed requests and completion](routed-request/README.md).

Before TLC starts, the checker rejects configuration files without manifest rows, rows without configuration files, and duplicate rows.
