# umbra-cli

Clap command interface for the `umbra` binary, plus provider composition that
turns an explicit provider registry into a run request. This crate owns
`src/lib.rs`, `src/main.rs`, `src/composition.rs`, the `src/commands/` handlers and
the CLI tests; `[dependencies]` names no implementation crate, so nothing links a
backend into the binary. Exactly two reach the tests — `umbra-journal-file` and
`umbra-storage-local`, for the reason recorded over `umbra-core` in
`Cargo.toml`'s `[dev-dependencies]`. `umbra-isolation` is a runtime dependency
but not a backend: it supervises managed cleanup and moves a run started in
launchd's session into a session of its own (#193, below). It permits
`unsafe` for process and descriptor ownership, while
this crate keeps `#![forbid(unsafe_code)]`.

On macOS, `run` enters the managed supervisor through `RegisteredRole`; other
targets call the synchronous supervisor entry. `resume` classifies persisted
recovery state through its separate reopen path.

`run` and `resume` are operational. `stop`, `checkpoint` and `inspect` are stubs
that report `not implemented` on stderr and exit 1; they no longer echo their
parsed arguments, because argv and environment carry paths and secrets.

`resume` reopens an existing run and reports whether what the last session left
can be reconciled. It does not relaunch the program — that would need checkpoint-based
recovery, which is unimplemented. A run that requires recovery prints a status line
on stderr and exits nonzero, so a script cannot read success from a run it cannot
use; a healthy run exits 0. For each file whose mapped stores may be missing from the
run it also names the local copy that has them; it restores nothing. Run enumeration is out of scope: the run ID is an
argument.

```text
umbra run --registry PATH [--workspace PATH] [--state-dir PATH] --experimental
      [--local-dev | --strict-remote] [--agent ID]
      [--env NAME=VALUE]... [--inherit-env NAME]... -- COMMAND [ARGS...]
umbra [--storage-root PATH] stop|checkpoint|inspect RUN_ID
umbra resume --registry PATH RUN_ID [--workspace PATH] [--state-dir PATH]
      [--local-dev | --strict-remote]
umbra providers --registry PATH [--role ROLE]
```

## No prompts

Missing configuration, capabilities, permissions, tools or mount prerequisites
produce an actionable error and a nonzero exit. The CLI never asks for
confirmation, reads stdin for setup, invokes `sudo`, runs an installer, mounts
anything, or falls back from the requested storage to something weaker. stdin
belongs to the supervised program. Noninteractive CLI error tests redirect stdin
to `/dev/null`; stream and terminal tests supply their own input.

<!-- memoria:section id="selecting-a-run" files="src/commands/**" -->
## Selecting a run

`--registry` is required and is the single source of storage configuration.
`--experimental` is required: it acknowledges a bounded experimental tracing mode
as an argument, and disables nothing.

Storage mode is chosen by flag and enforced by negotiated capability, not by
provider identity. The default is NFSv4 with client-fsync durability, requiring
the storage descriptor to declare `mounted-nfsv4-v1` — a validated kernel mount —
or `userspace-nfsv4-v1`, a userspace client that mounts nothing. Both deliver the
same run mode by different clients, and each is earned by a live probe in its own
backend; `--local-dev` requires `local-development-v1` instead. Descriptors are checked
before any provider is started, and the provider handshake then rejects a
connection whose backend does not actually advertise the name.

`run` additionally requires `sandboxed-stopped-launch-v1` plus
`experimental-syscall-rewrite-v1` from the platform descriptor, and one of two
alternatives for reaching the run's storage. A descriptor declaring
`experimental-userspace-routing-v1` — storage with no kernel-visible path —
additionally requires `experimental-userspace-interpose-v1` from the platform;
every other descriptor requires `experimental-open-rewrite-v1` from storage.
They are alternatives rather than a fallback pair: a backend with no
kernel-visible path cannot be handed a rewrite target at all, and a backend that
has one needs no interposer.

`--state-dir` names the host directory where a **routed** run — one over storage
declaring `experimental-userspace-routing-v1` — keeps what it cannot
keep in its store: umbra's own journal, the single directory the enforcement
profile grants the tracee, and local copies of the routed files that programs map.
Those copies are removed when the run completes. After an interrupted run a copy can
have mapped stores that the run's store lacks. The directory defaults to
`$HOME/Library/Caches/umbra/runs`, beside the tracer's twin cache, and
**`umbra resume` must be given the same value**: a reopen that cannot find the
run's journal evidence refuses rather than reporting that the run needs no
recovery. Storage that exposes kernel paths never reads it. `resume` requires
neither set: it resolves nothing, rewrites nothing and launches no program, so
demanding capabilities it never exercises would turn an unqualified claim into a
passing check. On macOS local resume connects the platform to capture a fresh mount
table before namespace binding, so its registry needs a platform descriptor.
Routed resume captures no host mounts and needs no platform descriptor.
Linux retains inspection-only resume without a tracing backend. It enforces
the persistence mode exactly as `run` does.
`--strict-remote` is a deterministic `UnsupportedCapability` error: no storage
provider qualifies strict remote durability. A registry that configures a
`namespace` role is refused the same way, whatever that descriptor declares: the
supervisor does not yet route a run to a configured namespace provider, so
neither `umbra run` nor `umbra resume` can use one — both go through the same
admission, so a registry one refuses the other cannot accept. `namespace-run-lifecycle-v1` names the capability such
a provider will have to advertise; adding it to a descriptor changes the error
message, not the outcome. Capabilities in a registry are operator-written claims,
qualified by the provider handshake only for roles the run actually connects.

Omitting `--agent` runs the trailing `--` arguments as a command; the executable
argument must be absolute, because PATH is never searched. The program runs from
a signed copy. In a routed or local run `argv[0]`, `_NSGetExecutablePath` and
`proc_pidpath` still name the requested program, and it finds the files beside its
own executable. In a mounted run they name the copy. The platform's README lists
[the answers and the exceptions](../umbra-platform-macos/README.md#a-programs-own-location).
Supplying
`--agent ID` requires the registry's agent provider to have that exact ID and then
reports `NotImplemented`, since adapters are not implemented.

The supervised environment is built, not inherited: `--env NAME=VALUE` sets a
variable and `--inherit-env NAME` forwards one from the caller, failing if it is
unset rather than passing an empty value. Repeated names across either flag are
rejected, so the child never receives duplicate environment entries. The supervisor
adds `TMPDIR`.
<!-- /memoria:section -->

<!-- memoria:section id="exit-codes-and-streams" files="src/main.rs src/lib.rs" -->
## Exit codes and streams

Clap usage diagnostics exit 2. Every structured failure exits 1, including a
supervised program that exited nonzero, which surfaces as `ProcessFailed` after a
clean teardown. Exit 0 requires confirmed platform resource closure and collection
of its provider process. It means the root process succeeded **and** the run's data,
journal and writer lease were closed cleanly. The child's own exit code is not
propagated: a 0 would describe the child while saying nothing about persistence.

Run status and errors go to stderr. The root program receives the caller's
stdin, stdout and stderr as the same open file descriptions: tty, pipe/FIFO,
Unix stream socket, regular file (including offset and append flags), or
`/dev/null`. Directories, other devices and other socket kinds are refused
before provider launch with `UnsupportedCapability` at `stdio-endpoint-kind`.
This also restricts fd 2 kinds that previously passed through unchecked.

Managed-role failure details precede the original structured error, which stays
on the last line. Normal helper exits report their decoded exit code; the
structured error renders its errno suffix once.

Managed helpers release their unused stdin/stdout references after transfer.
The worker releases its copies after the platform acknowledges ownership.
Early EOF while a tracee continues running is qualified in non-SID-1 sessions;
SID-1 coverage requires EOF by CLI exit. The CLI retains stderr for diagnostics; stderr EOF waits for
umbra and its providers to exit. Embedded callers retain their own descriptors.
Rust startup replaces closed standard slots with `/dev/null` on the qualified
macOS host; closed-slot EBADF behavior is not preserved.

Inherited-stream bytes are host state: they are neither journaled nor replayed.
`resume` currently reopens filesystem state without launching a program; it does
not restore terminal descriptors, modes or input. A subsequent launch captures
its invocation's current endpoints.

Foreground terminal reads from fd 2 are supported. Background terminal reads
from fd 2, and now stdin, encounter the existing fatal `T15` stop and CLI exit
1; stdin previously returned EOF. Job-control stop/continue parity is deferred.
Routed scripts can now pass the `/dev/tty` open through to the kernel. Local
devfs pathname operations receive native handling.
`pty_t1_local_terminal_read_uses_devfs` opens the local `/dev/tty`, polls
successfully and reads the harness's six input bytes; it requires the same
qualified macOS host as the other `isolation` pty cases. Terminal-mode changes
are not newly qualified. Existing SIGWINCH and SIGCONT absorption remains a
limitation. Routed runs forward ordinary SIGCHLD at safe stops. When a routed
run detects a discarded SIGCHLD for an installed handler, it tries to deliver it
to the same thread, possibly late. A library `sigwait` for SIGCHLD can then wait
or end the run. A direct system call can bypass that check. See the
[platform README](../umbra-platform-macos/README.md) for the limits (#609, #645,
#646, #650). Other modes can lose notifications (#506).

At safe stops, SIGPIPE, SIGTERM, SIGUSR1, SIGUSR2 and SIGALRM use the
tracee's kernel disposition. A default SIGPIPE confirms a signal-13 exit;
umbra reports `ProcessFailed` and exits 1 after ordered cleanup, with journal
completion only after the tree and provider are confirmed finished. Ignoring
SIGPIPE permits the native EPIPE return and continued execution. Installed
handlers run through normal filesystem mediation. Root spawn resets only
SIGPIPE to default, matching a shell launch; programs can then install their
own disposition. No caller mask or other disposition is changed by that reset.
An invoker that deliberately ignores SIGPIPE therefore starts a tracee with
default SIGPIPE under umbra.

Delivery is limited to clean stable stops. A signal during an exposed return
window, at an armed syscall entry, during bootstrap or exec, or with ambiguous
interrupt/stop identity is refused with a named capability error. For a waiter that
is held in a routed run, the platform handles the ordinary signals listed below,
subject to the stop conflicts and possible losses described here. A caught signal
delivered to a begun wait gives `EINTR` without `SA_RESTART` or retries with it. Before
the wait begins the wait follows the handler. The signals are the five above and
SIGHUP, SIGINT, SIGQUIT, SIGABRT, SIGURG, SIGTSTP, SIGCONT, SIGTTIN, SIGTTOU, SIGIO,
SIGXCPU, SIGXFSZ, SIGVTALRM, SIGPROF, SIGWINCH and SIGINFO. A default job-control stop
ends the run with the signal number. A concurrent wake interrupt or another signal step
can prevent delivery and end the run.

If a parked thread takes a signal after the check but before the resume, the
debug helper can discard it and erase its number. When the platform detects
unexplained CPU time on that thread, it ends the run with a reason, even for one
wait and even if the program would ignore the signal. A child's exit can hide the
loss (#632): the program can then continue without a warning, or wait for ever for
its handler. The [platform README](../umbra-platform-macos/README.md) describes the
known orders in which nothing reports a loss.

The refusals above never record successful command completion. Cleanup custody may reach
Complete independently while the command remains failed. When a wait stops the whole
parent, as for a parent with one thread, a signal can be delayed until child
exit and refused at the return window. In local development without
interposition and in routed runs, a blocking `wait4` (syscall 7, positive direct
child PID, zero options) can leave siblings running. A routed run also allows
this for pid -1, for the no-cancel call and for several waits at a time. For a
routed wait with siblings, explicit `SIGCHLD` ignore, no-child-wait, an unknown
action or a handler without `SA_RESTART` stops the run before the answer. A
handler with `SA_SIGINFO` and restart gets the child's real exit details when
Umbra can tell which exit the call is for. The handler runs on the thread that
the kernel chose when that thread does not wait itself, except inside a return
window or while Umbra is interrupting the process. Otherwise a thread parked in a
routed wait that does not block the signal can run it. That thread needs a signal stop
before its wait can return. If none can run it, the call may come later. A
caught signal for another child can run the handler while the selected child is
still running. The wait stays parked afterward. If a `SIGCHLD` handler on a
parked thread makes a traced call, even to the same `wait4` stub, the run stops
before the wait answer. Meanwhile the threads that are in no handler stay held, so a
handler that waits for one of them does not return (#242). If no other thread has an
unfinished wait, threads in other handlers stay held too, but a thread that takes an
ordinary signal then runs until the next stop. When the handler has run alone for five
seconds, the run ends with a reason if a held thread is at a traced call, or is or may be
in a handler. A slow handler
beside such a thread ends the run in the same way. These are temporary limitations tracked
by #284 and its signal-progress follow-ups, not full native signal parity.
Ctrl-C role protection and foreground SIGINT delivery remain slice 2 of #284;
SIGINT keeps its existing behavior, including killing the CLI in the foreground
pty case.

### In launchd's session

A launchd job, or a CI runner, starts `umbra` in launchd's session (session id
1). On macOS, managed helper entry runs before argument parsing. The CLI
becomes the relay, which starts a guardian in a fresh session when its caller
is in SID 1. Terminal callers retain their controlling session.

The guardian owns the worker and a separate cleanup owner. The worker must
persist Armed custody before launch; completion requires validated cleanup,
actual parent collection and durable journal completion. A helper failure or
unconfirmed cleanup makes the command fail. These are the managed run path's
records and bounds; the legacy `isolate_run` entry remains separately available.
After managed children are collected, a guardian that leads its own session
applies the existing drain and sweep to remaining ordinary journal and storage
clients. A complete sweep permits the guardian to send the worker's actual wait
status to the CLI, which mirrors it after collecting the guardian. Incomplete
cleanup stays a command failure; the sweep is not a parent collection.
The own-session paused-journal regression passes with the worker's signal
preserved and no survivors. The unchanged SID-1 case still needs CI qualification.
The `test-exit-before-wait` feature also forces worker and provider exit
notifications before their parent waits become ready. Its own-session regression
requires both hook records, the mirrored worker status and no survivors; the
self-hosted native job builds the feature-enabled CLI before running it.
SID-1 behavior requires its named CI qualification. See
[umbra-isolation](../umbra-isolation/README.md).
<!-- /memoria:section -->

## Compatibility changes

`--agent` no longer defaults to `codex`; the default prevented a raw command
route. `--storage-root` no longer defaults to `.umbra` and is rejected outright by
`run` and `resume`, since storage lives in the registry.

The registry's top-level `timeout_ms` is a provider request budget; omitting it
uses 5,000 ms. Preparing a large executable can need more time than this
budget. Set an explicit request budget appropriate to measured launch time;
it must remain below half the writer lease and satisfy renewal headroom.
For a large program such as Codex, start with an explicit 29,999 ms for local
storage, or 14,999 ms for userspace NFSv4 with a 30,000 ms writer renewal
interval. On macOS 27.2.1, one Codex 0.174.0 version run in each mode returned
the launch handle in 6,437.2 ms locally and 6,566.6 ms over userspace NFSv4,
with protocol logging off. Both exited 0. These are individual observations,
not worst-case bounds; measure on the target host. The NFS renewal guard
rejects 15,000 ms and above for that interval. Defaults and leases are unchanged.
This field is separate from the macOS provider's optional lifetime setting in
`options`. See [provider configuration](../../docs/providers.md).

<!-- memoria:section id="composition" files="src/composition.rs" -->
## Composition

`composition::load_registry(path)` performs a bounded read, decode and validate.
`composition::run_spec(args, registry, observer)` builds a `RunSpec` without
provider I/O: it canonicalizes the workspace, preserves argument and path bytes,
validates executable and cwd paths, and constructs the explicit environment.
`composition::build_supervisor(run_id, registry)` remains the `providers`
diagnostic path, connecting platform and optionally an agent. Without a namespace
provider it connects storage and journal and delegates standard namespace
construction to `umbra-overlay`. A configured `namespace` provider instead
supplies the namespace proxy, without connecting storage or journal; `run` refuses one, because the
supervisor does not yet route a run to a configured namespace provider — see
[Selecting a run](#selecting-a-run).

`umbra providers --registry PATH [--role ROLE]` validates installed provider
connections and starts trusted provider processes but no tracees. See
[registry configuration](../../docs/providers.md).
<!-- /memoria:section -->

```sh
cargo check -p umbra-cli
cargo test -p umbra-cli
```

`tests/readlink_answers.rs` checks both readlink forms against native controls:
non-symlinks answer EINVAL, and created and host symlinks return exact target bytes
at zero, short, ordinary and oversized capacities without a terminating NUL.
Build the macOS, local-storage and file-journal providers with `cargo build --release`
first. The test needs `UMBRA_INTEGRATION_REQUIRED=1`, debugger permission and a C
compiler; the self-hosted Readlink local answers step supplies these prerequisites.

`tests/preference_sync.rs` compares native and supervised test-domain preference
sync, including the user lookup and a missing key's forced status.
`tests/routed_pace.rs` uses `UMBRA_NFS_RAW_FIXTURE` to compare native and
routed file reads, shared offsets and directory records. For bad buffers, a
protected page gives native's errno 14 and position, and native's bytes with the
exception named below, while a routed read into an unmapped page ends the run.

The `routed_certificate_*` cases require a loopback fixture. They compare the
certificate database counter open and each domain's certificate status and
count with native answers on the same Mac. An unrelated shared memory name
must still return `EPERM` under the profile.

The `routed_exists_*`, `routed_climb_start` and `routed_parent_*` cases also
require a loopback fixture (#590). They check existence checks on stored
objects, a file watcher's search for its start folder, and paths with a `..`
part at `/`. The stored rows, the search and the missing-name controls are
compared with a native run. The parent cases have fixed expected answers, and
check the exact refusal and exit code where a run ends. Each run gets a new host
folder, which a routed run must leave unchanged.

Its `routed_channel_*` cases check routed sequential reads by the path that
answered them (#564): 15 cases over answers, 4 and 100 readers, return windows of
the same and of another process, a held wait and its handler, a handler that waits
for another process's read, signals, forked,
spawned and replaced images, exit with requests waiting, descriptor numbers, a
missing or closed channel, and bad destinations. Each pairs the program's answers
with counts, never with a time. A handler's request left waiting, and a live reader
left without an answer, are counted and end the run; an alarm of ten minutes only
stops a run that hangs. Build the platform with
`--features read-path-witness` and run
`cargo test -p umbra-cli --features read-path-witness --test routed_pace -- routed_channel_ --nocapture --test-threads=1`.
The feature prints one `routed: reads` line for each image and reads
`UMBRA_READ_PATH_CASE`, which names the order a case forces. Normal builds have
neither. Before a protected page native can leave up to 15 bytes fewer than the
routed read; `routed_channel_faults` allows that much, only when the extra bytes
are the file's.
For the descriptor cases on Apple silicon, build the workspace binaries,
then build `umbra-storage-nfs-userspace` separately with
`--features transport-raw,descriptor-work`. Building it with the test CLI
enables frame tracing at both ends and counts each frame twice.
Set `UMBRA_NFS_RAW_FIXTURE` to the fixture's `host:port` and run
`cargo test -p umbra-cli --features descriptor-work --test routed_pace -- routed_descriptor_ --nocapture --test-threads=1`.
Run the same command with `routed_listing_` for the listing cases.
Use `prefix_` for open and listing work and visibility. The counted tests
compare storage sends, NFS registrations and storage frame bytes with
reuse disabled (`UMBRA_PREFIX_CONTROL=1` in the test build). Each total
must fall by a factor of three for opens and at least 1.5 for listings.
The tests check open paths and listing page counts before comparing totals.
They also bound work on the repeated deep open, later base pages and end
of listing. The continuation test checks registrations with reuse off and on.
The visibility case compares native and routed answers after a child
creates a file, renames it to itself and removes a base file.
Use `routed_base_read_` for the base file cases. `routed_base_read_answers`
compares native and routed bytes, shared positions, short reads, EOF, `EBADF`
and null-buffer `EFAULT`, including a child write and `dup2` replacement.
`routed_base_read_work_live` compares consecutive pieces with the same reads
separated by position queries. Both workloads require at least eight times
fewer store and NFS requests per read and store frame bytes per returned byte.
The piece case also requires at most half as many provider pairs per read.
Bytes fetched must equal bytes returned. These checks do not time the calls.
Proof 1 requires `checked=1` for each case. The listing cases count child
marker checks and the work from binding to cursor selection on each
continuation, including repeated EOF. Identity checks include a shared
offset and a handler that calls fstat and close. Work checks count provider
registrations and path walks, including positive open controls.

`tests/exclusive_create.rs` compares native and supervised exclusive create:
the first succeeds, the second returns EEXIST, and the first file's byte stays
intact. The supervised target must stay absent on the host. Both use C check
programs in `experiments/fixtures/` and the same prerequisites as the readlink
test. The self-hosted Local preference sync and Local exclusive create steps
run them with `UMBRA_INTEGRATION_REQUIRED=1`.

`tests/special_mount.rs` qualifies local devfs I/O, cross-boundary `EXDEV`,
descriptor aliases, native access/listing/create/unlink results, and the
root-plus-devfs write policy. Its lifecycle case resumes the completed run and
checks fresh mount capture. Build provider binaries first and set
`UMBRA_INTEGRATION_REQUIRED=1` on a qualified macOS ARM64 host; hosted skips are
not native evidence. Boundary tests use the intercepted `renameat`/`linkat`
forms; bare rename/link interception is not added by this change.

`tests/native_transaction_order.rs` runs the native `f311_native_tree5` and
`f311_native_parent_child` regressions on macOS with
`UMBRA_INTEGRATION_REQUIRED=1`; otherwise they skip tracing. Build providers with
`cargo build --workspace --bins` first, then run
`UMBRA_INTEGRATION_REQUIRED=1 cargo test -p umbra-cli --test native_transaction_order -- --nocapture --test-threads=1`.
The host needs debugger permission and a C compiler. Both cases require CLI exit
0 and exact successful child waits: five program records and four waits for
tree5, two records and one wait for parent-child. The self-hosted
`native-qualification` job runs both cases explicitly.

Managed resource readings separate readiness from startup. Readiness inventories
measured 21 CLI / 32 library managed descriptors within the 22/33 ceilings,
with no retained caller descriptors or observed owned survivors. A separate
startup census observed conservative managed counts of 24/35; the owner accepts
those startup-only counts under the documented sequential census method.
[Isolation's resource report](../umbra-isolation/README.md) states the discovery
limits and keeps helper standard I/O separate. These are not absolute maxima.

`tests/cleanup_performance.rs` requires immutable baseline/head manifests and
retains every attempted sample. All four final workloads completed three warmup
pairs and thirty measured pairs, including registry_tree5. The owner accepts D6
on whole-invocation median, with a margin of max(5 ms, 10% of base median) for the
three command workloads, zero guard/protocol failures, and the unchanged
admission limits of 1 ms median / 5 ms p95. All four passed. The whole medians
base/head were 2064.537/2013.619 ms native, 1984.507/1946.255 ms routed-true,
3948.046/4263.257 ms routed-tree5, and 15.087/24.348 ms admission-only.

Known costs remain: command helper startup misses the original 25/50 ms
median/p95 limits (native 52.520/67.723 ms, routed-true 162.330/179.389 ms,
routed-tree5 147.948/171.091 ms). Tree5 teardown p95 is 217.193 ms versus
135.431 ms base. Admission-only adds 9.261 ms to whole-invocation median.
These are PR3 follow-ups, not further performance changes in PR2. The
[final report](../../experiments/fixtures/umbra-fix-299b-performance/checkpoint12-acceptance.md)
retains the distributions, outliers and two pre-launch registry configuration
failures. The historical after-root-exit tree failure remains a separate issue;
the new pre-GO preparation deadline failure has a failing-first regression and
phase correction. Ordinary workspace tests do not replace opt-in qualification.
SID-1 readings remain CI-only.

The committed `tests/run_fixtures.rs` runs seven cases each against local storage
and an existing NFSv4 mount. Build providers with `cargo build --workspace --bins`
and compile `experiments/fixtures/umbra-test-child.c` first. Set
`UMBRA_TEST_FIXTURE_PATH` and `UMBRA_TEST_NFS_ROOT`, then run
`UMBRA_INTEGRATION_REQUIRED=1 cargo test -p umbra-cli --test run_fixtures -- --nocapture`.
Mounted-NFS cases are opted out of CI as described below and have not been
requalified for managed cleanup; agent sessions must not mount NFS or set
`UMBRA_TEST_NFS_ROOT`. Required mode fails on missing inputs;
ordinary developer tests may skip. Failed
commands report their captured stderr before any required run-ID parse. Cleanup
uses an emitted prepared ID even when that status assertion fails; without one,
it touches no directory in the shared NFS mount.

The local collision cases additionally require `UMBRA_EEXIST_LOCAL_PATH` to name
`experiments/fixtures/umbra-eexist-local.c` compiled as an executable. They seed
existing targets before launch, require EEXIST and later writes, and reopen the
completed run with `resume`. Resume must report no reconciliation and leave the
journal and stored objects unchanged; it does not restore process execution.
The native CI job binds this fixture before both the exact collision selections
and the whole fixture suite.

`tests/child_retention.rs` qualifies #274 on the same production CLI/local
storage path. Its native control waits for 200 successful children; the
supervised census samples provider fds and direct child zombies three seconds
after the fixture reports completion, with its root still alive. Build the
platform with `--features retirement-witness` and set
`UMBRA_RETIREMENT_WITNESS=1` to also require all 200 child ownership witnesses to
be released before the root is released for final shutdown. This test runs in self-hosted `native-qualification`, with
`UMBRA_INTEGRATION_REQUIRED=1`; it does not require mounted storage.
With `UMBRA_RETIREMENT_WITNESS` set, it records the executed provider path and
SHA-256 and checks the `retirement-ownership` build marker immediately before launch.

The `shutdown-witness` feature forwards test-only closure instrumentation to
`umbra-platform`. With `UMBRA_FIX_271_EVIDENCE_FILE` set, it records validated
ledger proof and decoded-Final-to-owned-exit timing, including validation.
External fixtures that link the CLI
library can enable `umbra-cli/shutdown-witness` through Cargo; the provider build
needs its own `shutdown-witness` feature for acquisition and owner-thread records.

`tests/isolation.rs` retains the #193 production-path guards. Its discovery
distinguishes the guardian's worker and cleanup-owner children and checks the
platform provider beneath the cleanup owner. Managed collection records must
match observed process birth identities and actual parent waits. Enable
`--features shutdown-witness` on the test command to collect those records.
It compiles `experiments/fixtures/umbra-isolation-fixture.c`, `umbra-pgroup.c`
and the signal observer at test time. Provider cases need
`UMBRA_INTEGRATION_REQUIRED` or, except for supervised `pgroup::` cases, `UMBRA_TEST_ISOLATION`.
On macOS arm64, the two `jobc_` cases need no debugger permission or SID-1 session:
they check how the sampler selects readings and how the harness judges its log.
The selection case requires a C compiler. Five `isolation_reader_`
cases also run without provider qualification: they exercise stderr completion,
terminal bytes, read errors, disconnects and the original finish deadline. The
reader publishes captured bytes before reporting EOF; finish waits only within
its existing deadline and reports incomplete capture loudly after saving the
outcome. The provider cases include:

- **`pgroup::` cases.** These exercise local spawn requests for a new group,
  the parent's group, another child's group and a group that does not exist.
  When the parent exits first, a second reader checks the child's workspace
  write. The tests check ordinary retirement and forced teardown against the
  child's PID and start time, including a final check for zombies. A single
  30-second test deadline covers the native control, the supervised command
  and both output pipes. `writer_held_after_exit` and `stalled_launcher_is_reaped`
  run without supervision: they check partial output on missing EOF and
  collection of a stalled launcher after the deadline.

- **`sid1_` cases.** They need launchd's session and are qualified by name on
  CI's self-hosted runner. Worker terminal sessions cannot qualify them and
  must not submit launchd jobs to obtain that prerequisite. Elsewhere they skip,
  unless `UMBRA_REQUIRE_SID1` is set, which makes another session a failure.
  Each drives `umbra run` from a launcher in its own process group. That group
  also holds a passive sentinel, and a sampler outside it records the group's
  `pg_jobc`. It reads only the entries of each listing whose own group is that
  group: the kernel can list a process in the group and fill its entry after it
  has left, as the relay's guardian does around its `setsid`, and such an entry
  is logged as moved, never read
  ([#209](https://github.com/invakid404/umbra/issues/209)). A run with no valid
  reading, a failed listing, or own entries that disagree fail the case. The
  cases are:
  - P1 to P4 (no SIGHUP to `umbra`, its providers or the caller's group, the
    group never orphaned, nothing left). P2 kills a *running* tracee and,
    once it is dead, its debugserver: killing a debugserver while its tracee
    is held hands the tracee to launchd as a zombie nobody collects (#205),
    which no software can prevent, so that order is no longer exercised. The
    debugserver usually ends by itself after its tracee's death; P2 records
    whether it did or the test ended it, and proves by pid and start time
    that the process it did not kill is gone;
    P1 additionally enables teardown diagnostics and requires a confirmed
    barrier with no timeout or unconfirmed report. That strengthened #300
    assertion awaits a SID-1 CI reading;
  - the run's topology, the mirrored status, the isolation record, and
    debugserver's arguments left as on master (no `--kill-on-error`);
  - a descendant refused entry to the caller's group, and the tracee's own
    `setsid`;
  - cleanup after a `killpg` of the caller's group, a SIGTERM to the relay, and
    a same-named process outside the run left untouched.
- **Other cases.** The fresh-session test requires the complete managed tree
  to retain the launcher's session and checks actual helper/provider collection.
  The ten pty cases run in any session.
  They put `umbra run` under a mini job-control shell
  and pin today's terminal semantics: Ctrl-C, Ctrl-Z then `fg`, Ctrl-\,
  TOSTOP, SIGWINCH, hangup, exit status and terminal ioctls. After a hangup
  the harness finds nothing of the run left to kill (`survivors=0`): the
  platform provider ends with its owner, not the terminal (#198, #205).

The harness signals only pids it found by parentage from its own launcher.
It uses session cleanup only when the run's guardian leads that session.
Its cleanup is debugger-last (#205): it ends
the supervisor first, waits (capped at 3 s + 4 s per debugserver) until no
recorded debugserver is live, and only then kills what is left. Every case
that asserts nothing survives, every pty case, and
`sid1_sigterm_to_the_relay_cancels_the_run`, also count zombies whose parent is
launchd, by the fixture's name and a start time inside the case's window, and
fail on any.

`tests/run_fixtures.rs`'s `local_utility_matrix` and `nfs_utility_matrix` run
standard utilities behind the same gating as its fixture cases — `/usr/bin/touch`,
`/bin/mkdir`, `/bin/rm`, `/bin/cat` and `/bin/ls` — one `umbra run` per
invocation, each against its own freshly seeded workspace.

`/bin/mkdir` **now succeeds and is captured as a directory in the shadow**
([#114](https://github.com/invakid404/umbra/issues/114)). Bare `mkdir(2)` joined
the tracer's stub table, so the call is intercepted instead of reaching the
kernel — and then it is **emulated, not rewritten**. `Overlay::resolve` answers
`FsOp::Mkdir` on an absent target with `success()`, which is `ResolvedAction::Emulate`, above both
the routed fallthrough and the `_ => self.rewrite(…)` arm; the directory is
created through `StorageOperation::Create` in `prepare`. The repo carries a test
whose name is the whole finding:
`mkdir_resolves_to_an_emulated_answer_with_no_rewrite_to_depend_on`.

For ordinary paths, `mkdir` is emulated and does not consult the operand table.
Local devfs `mkdir` uses native operand rewriting instead, preserving the host's
result without creating a shadow directory.

`/bin/rm` holds the row `mkdir` vacated — it issues bare `unlink`(10), which is
in neither table, so its operand reaches the kernel unrewritten, the
unconditional sandbox refuses it, and the workspace is byte-identical
afterwards. That case is the matrix's only live coverage of enforcement as the
containment of last resort, which is why the row was re-populated rather than
deleted.

`/usr/bin/touch` on an operand that **already exists** *is* in these matrices,
as `Expect::RefusedByBackend`, and what it pins is the refusal rather than the
timestamp. Both matrices here are rewrite-backed and those backends refuse a
timestamp update, so the tracee is answered `ENOTSUP`, the run survives, nothing
is materialised in the shadow and the workspace is byte-identical. The case
additionally requires the tracee to have printed `Operation not supported`,
which is what distinguishes umbra's own refusal from the sandbox's `Operation
not permitted` on the `/bin/rm` row. The times actually moving is served on the
`nfs-userspace` registry only and is asserted there. See `umbra_interpose.c`'s
LIMITS item 8.

Both `/bin/cat` and plain `/bin/ls` run on present and absent operands;
`/bin/ls -l` and `/bin/ls -t` also run on the workspace to exercise metadata
requests. The failure leg pins that the program ran at all, by requiring its own
`No such file or directory` line on stderr: a tracee's stderr reaches the caller
alongside inherited stdout, so that line is evidence nothing a no-op could
produce. Neither leg pins *which* resolver answered — each operand is present or
absent on the host exactly as it is in the run — so redirection into the shadow
is pinned by the `/usr/bin/touch` case's exact-bytes assertion instead.

Three further cases re-execute the test binary itself as the tracee to pin the
exit surface: a child that exits 41, one that raises `SIGKILL` and one that
raises `SIGSEGV`. The exit-41 case leaves `umbra` at exit 1 because a child's
status is never propagated. The two signalled cases never reach that rule: the
platform backend refuses a stop it cannot resume from, so the run fails with the
platform's error, records no successful command completion, and still exits 1.
Independently confirmed cleanup may still produce Complete custody.

Set `UMBRA_TEST_SKIP_NFS_MATRIX=1` to skip the `nfs_fixture_matrix` and
`nfs_utility_matrix` cases even under `UMBRA_INTEGRATION_REQUIRED=1`. CI uses
this because the current storage-nfs adapter needs a real NFSv4 kernel mount
and macOS Sequoia/Tahoe gates that path from a launchd context without
user-approved MDM. Local dev runs the cases normally. A userspace NFSv4 backend
has since landed (`umbra-storage-nfs-userspace`, #116) and the hatch has not
retired: these two cases exercise the *kernel-mount* adapter, so it retires when
they stop needing a mount, not when a mountless backend exists.

`tests/fix_262_idle.rs` runs on macOS arm64 when `UMBRA_INTEGRATION_REQUIRED`
is set, and otherwise prints `SKIP`. The opted-in host needs debugger permission. Build
`umbra`, the macOS platform, local storage and file-journal executables first.
It compares native controls with supervised short sleep, an 8-second sleep and
an 8-second CPU loop, requiring Code(0) under the default registry deadline.
The optional `probe-idle-renewal` feature forwards the supervisor's test-only
successful-renewal marker; it changes no storage or deadline policy. The
userspace integration job builds it for its renewal observation.
Proof 1 also enables `probe-copy-swap`, which forwards the supervisor's
test barrier after the first chunk of a staged host copy. The routed tests
use it to replace a name during a copy and to check that a run without a
shared host mapping never enters the barrier.

Launch requires runtime platform support for `bounded-event-poll-v1` and
`platform.shutdown-ledger.v1` even
when the registry omits that capability. Update the platform provider alongside
the CLI; an old provider fails before Launch rather than waiting indefinitely.

`f201_pipe_eof_isolated` separately qualifies exact stdin/stdout delivery and EOF
at CLI exit in SID 1. It does not promise early EOF while the tracee remains
alive. The userspace `f201_pipe_eof_control_alive` case creates and verifies a
non-SID-1 session, where early EOF is guaranteed.

## Local directory descriptor qualification

`tests/local_descriptors.rs` compiles `experiments/fixtures/umbra-dirfd.c` and
compares native and supervised answers. It covers workspace and host reads,
store-only create/readback with a direct host-unchanged assertion, copies and
number reuse, non-directory errno answers, and relative opens after cwd changes.
After removal and recreation, a successful `fchdir` on the old descriptor
must stop the next relative create before it reaches the replacement.
Aliases with conflicting provenance and a duplicate after its original closes
expect the unverified-directory stop. Fixture result lines precede assertions.

Build the release platform, local-storage and file-journal providers, then run
`cargo test -p umbra-cli --test local_descriptors -- --nocapture --test-threads=1`
with `UMBRA_INTEGRATION_REQUIRED=1` on macOS ARM64 with debugger permission.
Without that variable the tests skip; hosted success is not native evidence.
The self-hosted Qualify local directory descriptors step enforces the gate.
