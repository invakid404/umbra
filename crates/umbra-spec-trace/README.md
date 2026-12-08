# umbra-spec-trace

Current state: opt-in Unix protocol recorder, callback-test capture harness,
clock calibration and Rust source-site parser. Scope: this crate and its tests.
There are no Umbra dependencies.

The default feature set is empty. `spec_event!` then discards its arguments
without evaluating or resolving them. With `spec-trace`, the caller explicitly
installs a recorder before any observations. `start_from_env` connects eagerly
to a loopback TCP sink; `harness::Capture` instead opens a file and Unix
socketpair before the callback test creates routed connections. The harness
owns file I/O. A missing sink is a capture failure.

The recorder reserves sequence, `CLOCK_MONOTONIC` timestamp, OS thread identity
and scoped thread context together. Encoding happens after reservation and a
condition variable preserves publication order. A record is at most 4096 bytes;
startup connection has a one-second limit, and publication has a two-second
absolute budget. The requested socket send buffer is 256 KiB. Failure closes
the stream and subsequent calls return immediately. `finish` seals reservation,
writes an exact-count End and closes the stream. A panic retains the prefix
without fabricating End. Capture failures are printed and saved in
`capture.json`; they prevent a successful trace verdict.

`spec-trace-clock` uses a child process to measure 64 monotonic-clock brackets.
Its Unix socket lives in a fresh private directory under `/tmp`, independent
of the artifact key and output directory. Returning or unwinding removes it.
It writes every sample, all `widths_ns`, `max_ns`, the upper median as
`bound_ns`, and the run/platform identity to `clock.json`. A peer outside any
bracket fails qualification. The upper median (sorted index 32) must fit
50 microseconds, requiring a strict majority of the 64 widths to fit while
tolerating isolated scheduling delays. There is no calibration retry. The
merge window stays fixed at 50 microseconds; the statistic does not widen it.
`tests/clock.rs` requires `UMBRA_SPEC_TRACE_OUTPUT` and
`UMBRA_SPEC_TRACE_RUN`. Run it separately from the recorder unit tests.

The separate `static-check` feature enables `spec-trace-sites`. It parses Rust
syntax, including enclosing conditional expressions and cfg attributes, and
reports literal observation names and rejection-helper callers. The Python
checker compares this output to the reviewed model manifest.

Hosted CI runs recorder unit tests and the missing-sink integration test with
`spec-trace`, the clock test by exact name, and the parser tests with
`static-check`. Ordinary workspace tests exercise macro erasure.
The clock binary's `declared_capture_socket_paths_fit_both_platforms` test checks
the longest declared artifact name against both Unix socket path limits and
verifies local binding and directory cleanup. Three binary contracts also
exercise isolated scheduling outliers, out-of-bracket peers, and majority-wide
samples; hosted Rust CI runs each by exact name.
The [protocol guide](../../spec/README.md) defines the pinned tools, resource
limits and model-extension contract; the
[callback profile](../../spec/routed-request/README.md) lists the exact CI
capture and validation steps. Logging changes timing, and unlogged behavior
remains unchecked.
