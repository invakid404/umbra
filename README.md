# Umbra

Umbra is a Rust prototype for supervising coding-agent process trees with a
per-run filesystem shadow. The intended guarantee is that each regular-filesystem
mutation reaches the selected shadow or is denied by an independent enforcement
boundary. Strict remote persistence requires qualified remote storage; local
storage is an explicit development or local-persistence mode.

Start with [ARCHITECTURE.md](ARCHITECTURE.md) for the workspace,
per-trait extension points, runtime provider design, dependency rules, and links
to crate documentation. The [engineering handoff](docs/handoff.md) explains the
product contract, namespace semantics, feasibility plan, and qualification work.
Its illustrative `fsvirt-*` crate names are superseded by the `umbra-*` topology
in the architecture document.

M1 and M1.5 have delivered the pluggable workspace, a working
[Darwin arm64 Rust tracer](crates/umbra-platform-macos/README.md), real local,
NFS and tar storage backends, and an overlay with copy-up, read-through,
whiteouts and logical symlinks. All thirteen Rust fixture cases are CAPTURED and
the M2 post-exec breakpoint gap is closed.
[M0 Gate 2](docs/m0/gate-2.md) preserves the separate Python prototype evidence.

`umbra run` is now wired end to end: the [CLI](crates/umbra-cli/README.md) turns
an explicit provider registry into a run request, and the
[supervisor](crates/umbra-supervisor/README.md) opens storage, takes the single
writer lease, opens the [file journal](crates/umbra-journal-file/README.md),
binds the namespace, renders a per-run Seatbelt profile, launches the target
stopped behind an installed sandbox, drives the syscall loop, and tears the run
down in order. Nothing in that path prompts: a missing capability, provider,
mount or permission is an actionable error and a nonzero exit.

Successful completion also requires a complete platform shutdown ledger and
collection of the provider process before the journal records completion.
Missing closure proof fails the run and records recovery-required when the
journal remains writable.

On macOS, CLI runs and registered executable-library runs use a cleanup owner
that retains the provider while the worker unwinds. Resource admission precedes
native acquisition, and durable journal custody precedes permission to launch.
Cleanup completion and the command's outcome remain separate: collecting every
resource does not turn a failed command into success. The
[isolation crate](crates/umbra-isolation/README.md) documents the per-run bounds
and the residual cases where notification or actual parent collection is lost.
Local managed qualification retains explicit limits: SID-1, mounted NFS and
known provider-loss residuals are not qualified here. All four paired workloads
passed the owner's whole-invocation and admission criteria. Helper startup,
the routed-tree teardown tail and fixed costs on short commands remain known
performance costs. The [CLI report](crates/umbra-cli/README.md) distinguishes
these costs from acceptance and documents the startup resource census limits.

```sh
umbra run --registry providers.json --workspace . --experimental   -- /absolute/path/to/program args...
```

Earlier qualification on macOS 26.5.1 / Apple Silicon captured all seven fixture
subcommands into the run's shadow with exact expected bytes, no host writes, the writer lease
released and a durable run-completion record, in both the local-development and
mounted-NFSv4 storage modes. Mounted-NFSv4 has not been requalified for the
managed cleanup path.

Vendor agent adapters remain stubs, so `--agent` reports `NotImplemented`.
`umbra resume <run-id>` reopens an existing run and reports whether it can be
reconciled, exiting nonzero when it cannot; it does not relaunch, and reconciling
such a run — repairing the tree rather than detecting that it cannot be trusted —
is still unimplemented. Checkpoint and strict remote
durability are not implemented or not qualified; a run's base layer detects
workspace change rather than snapshotting content. Resume means restarting an
agent from persisted filesystem and session state, not migrating a live process.

The workspace defaults to Rust edition 2021; the rank-16 test launcher uses
edition 2024. The toolchain is pinned in
[rust-toolchain.toml](rust-toolchain.toml).
[CI](.github/workflows/ci.yml) runs formatting, Clippy with warnings denied,
workspace checks, tests, and doctests on macOS and Linux for pushes to `master`
and pull requests. It builds the workspace's provider executables before testing,
because `cargo test` compiles other packages' binaries only as test harnesses and
the reopen suites spawn them for real. The additional native qualification job
runs the sandbox, IPC, tracer fixture, local-storage CLI matrix and reopen suites
on an `umbra-integration` macOS ARM64 runner, with
`UMBRA_INTEGRATION_REQUIRED=1` so a missing prerequisite fails there instead of
skipping. It requires debugger permission and also checks local child starting
directories, packed-spawn layout admission, the kernel-readable attribute
boundary and sibling progress during local parked waits. The routed job
checks parked waits separately against the NFS fixture, including sibling
writes, child exec, several waits at once and `SIGCHLD` delivery.
The [macOS provider documentation](crates/umbra-platform-macos/README.md)
records the exact supported profiles, the weaker legacy admission contract,
and the requalification procedure; unknown profiles fail closed.
Slate evidence roots and artifact names include both the workflow run ID and
attempt, so a later attempt cannot reuse an earlier case directory. Cases still
refuse an existing directory; evidence is never cleared to obtain a fresh reading.
A successful attempt removes its own evidence at the end of its job. A failed or
cancelled attempt keeps it on the runner for diagnosis; a step at the start of
each later run removes evidence more than three days old. That step never
touches the current attempt's evidence, so cleanup is never a way to obtain a
fresh reading. The routed job also uploads its whole evidence root when a
failure is detected before that upload step; a failure first seen at fixture
teardown or the final census leaves it on the runner only.
In the routed job, Proof 1 defers a failing `userspace_run` exit until after
the later tests if all required markers are present. A failed build, a failed
supervisor test or a missing marker stops the step immediately. This includes
the supervisor marker `routed: bound-before-stub checked=1`.
Proof 1 also requires every case of the append and descriptor check program.
It requires the CLI's sequential read, bad buffer and directory
comparisons to pass and print their individual `checked=1` markers.
The same goes for its `routed_channel_*` cases, which count routed sequential
reads by the path that answered them and force the orders that could go wrong.
They use a platform build with counts, which the step replaces afterwards.
It requires the same evidence for descriptor identity and work: both close
entries submit no storage requests, and repeated reads, seeks and stats on
a stable descriptor skip the name walk.
Proof 1 counts storage requests and bytes for repeated opens and listings.
Routed NFS runs can reuse absent store names and clear whiteout markers
until a possible name change. A second process checks visibility through
fresh opens and listings after a child changes names.
Proof 1 also compares native and routed base reads. Consecutive pieces on
one open can skip the store lookup. The next read after a child writes
must return the child's bytes while the host file stays intact.
Its jobs run in launchd's session,
where `umbra run` moves the run into a session of its own
([umbra-isolation](crates/umbra-isolation/README.md), #193), so the same job also
runs the isolation suites with `UMBRA_REQUIRE_SID1=1`: a session other than
launchd's fails them instead of skipping.

Both self-hosted jobs fail on new zombies whose parent is launchd (#205).
These persist until reboot. The before and after counts cover the runner
user, including concurrent local runs.

For live processes started during the job, the final check identifies `umbra*`
executables by their paths in the checkout and job temporary directories.
Other builds outside those paths and mentions in command arguments do not
count. For fixtures in shared temporary directories, cached twins, debugserver
and unreadable paths, the check follows parent links to rule out local runs.
It fails if it cannot rule out a leftover, including a twin
or reverse-connect debugserver adopted by launchd.

The NFS-backed CLI matrices (`nfs_fixture_matrix` and `nfs_utility_matrix`) are
opted out of CI via `UMBRA_TEST_SKIP_NFS_MATRIX` because the current storage-nfs
adapter needs a real NFSv4 kernel mount and macOS Sequoia/Tahoe blocks that path
from a launchd context without user-approved MDM; those tests still run in local
dev when `UMBRA_TEST_NFS_ROOT` is set. The
[userspace NFSv4 backend](crates/umbra-storage-nfs-userspace/README.md) removes
the local-mount requirement by speaking NFSv4.0/TCP/AUTH_SYS itself: it carries
the Umbra-owned client state machine, a raw transport behind an off-by-default
feature, an operations surface that creates and opens runs, and writer admission
with bounded outage recovery. Its suites run against an isolated NFS-Ganesha
container from user space, with no mount anywhere. An open run advertises
`Durability::Remote` only when its transport declares a remote-server boundary
and its WRITE/COMMIT probe succeeds; otherwise it advertises `Durability::Local`.
Its `flush` receipt carries that qualified level over already-committed writes.
Strict remote persistence remains refused, and no fencing is qualified.

`umbra run` can now use it. Because that backend has no kernel-visible path for
a run, a supervised command over it cannot have its file operations serviced by
rewriting a syscall's path operand, so umbra loads an interposer into the tracee
and serves `open`, `close`, `lseek`, reads, writes, `ftruncate` and `fsync` on
routed regular files. An append of at least one byte lands whole at the file's
current end. A sync call needs a run with `Durability::Remote`; any other receipt
stops the run. Public `fchmod` sets ordinary permission bits in the run's store
when the run's user owns the file. Copies of a descriptor share the position changed by seek;
positional reads leave it alone. A routed regular file can be mapped, private or shared, for reading and
writing: the program makes the kernel's own `mmap` on a local copy, or on the host file while the run
has not changed it and the descriptor cannot write. Stores through a shared mapping reach the run's file at `msync`, a sync of
the file or the end of the run. The first change of a file that programs map shared
moves those mappings to the run's own copy; a file over 4 GiB is refused there. A file with several
names can be neither changed while it is mapped shared nor mapped shared for writing (#685). A load past the last page of a mapped file ends the run (#684). `F_GETPATH` returns the logical
name and `F_GETLK` reports no record locks because none can be acquired. Selected devfs character devices and literal
`/dev/fd/N` opens for descriptors outside the routed table go to the kernel.
Ordinary files still
use the overlay and the NFS client. Routed programs can query their logical working directory, iterate
merged directory entries and hold shared and exclusive file locks within the run. `touch`, `cat`,
`mkdir` and `ls` work over it too, routed through
the tracer rather than the interposer. A sequential `read` of a routed file is
answered through a page shared with the program, without stopping it (#564); a read
that cannot use the page stops the program like the other calls. The userspace-routing CI job proves all of it against
the same Ganesha container on the macOS runner: an end-to-end
create/write/close/reopen/read/compare for the toy, the four standard utilities
against the store read back through the client, and seven mutation probes that
break one routing direction, routed call or cache invariant each and must make
the case fail. The two oldest probes assert distinct exit codes; the three
utility probes assert distinct observable pairs instead, because Apple's
utilities all exit 1. The two directory probes assert on neither: they compare
the *entry names* read back through the client, because an exit code cannot tell a correct listing from an empty one.
Inherited standard streams have separate exact-byte controls. One
corrupts the encoded names; the other stops a closed descriptor's cached
directory page being evicted, so a second enumeration of the same directory
comes back empty while the run still exits 0. What the routed
path does **not** claim, and why, is enumerated in that crate's README. The
`UMBRA_TEST_SKIP_NFS_MATRIX` opt-out above is unaffected: it is about the mounted
`storage-nfs` adapter, which the routed path does not replace.

The rank-14 SQLx fixture characterizes a persistence blocker: with Codex's
WAL options, both fresh and seeded databases fail at routed connect with
SQLite `3850` (disk I/O error). Neither store has a lock directory at the
observation point or after teardown. Native controls
complete their transactions and integrity checks. The userspace job builds the
pinned fixture and retains its phase, sidecar and cleanup evidence; a passing
refusal test does not qualify SQLite compatibility.

Fork pull requests cannot run either self-hosted job -- the `native-qualification`
qualification job or the `native-userspace-routing` routing job -- and neither
checkout persists job credentials. A labeled runner must be provisioned before
those checks can supply a CI signal; a queued job is not enforcement evidence.

On a push to `master`, CI skips both jobs only if the pushed commit merged a
PR and both jobs passed in its latest completed CI run at the final PR head.
If GitHub has not yet linked the commit to its PR, the `(#N)` at the end of
the squash commit's subject names the PR, whose recorded merge commit must
match the pushed commit.
Both job logs must show the same checkout. Its parents must be the pushed
commit's first parent and the final PR head, in that order, and its Git tree
must match the pushed tree. The summary names the run, checkout and tree.
If any evidence is missing or disagrees, CI runs both jobs again.

The separate [managed performance workflow](.github/workflows/managed-performance.yml)
runs only through manual dispatch and selects four D6 workloads (`native_true`, `registry_true`, `registry_tree5`,
and `admission_only`) in both own-session and CI-only SID-1 modes.
It excludes `native_tree5` and retains failed samples
without rerunning them. Each case uses three warmup pairs and thirty alternating
measured pairs, stopping that workload on a terminal failure.
The native admission fix for #311 makes `native_tree5` measurable: one invocation
of the existing harness completed with exit 0, five process exits and four
successful waits. The four-workload D6 selection above remains unchanged; D6 was
not re-run for this fix, and this reading makes no performance comparison.

The runner must retain the original frozen baseline from commit
`c85722bf4bb6f6818f42172e65b4bfce2cae2b17`. Repository variables
`UMBRA_D6_BASE_MANIFEST`, `UMBRA_D6_BASE_REGISTRY_MANIFEST`, and
`UMBRA_D6_BASE_REGISTRY` must name its absolute manifest and registry paths.
The preparation script verifies the original observation patch, artifact hashes,
compiler/profile and workload bytes before freezing the current head.
Missing configuration fails; CI never rebuilds the baseline or counts a skip as
a sample. The routed baseline registry must select the raw fixture at
`127.0.0.1:12105`. These runner variables still require provisioning; adding the
workflow does not establish a passing performance result. Provisioning paths and frozen hashes are documented in
`experiments/fixtures/umbra-fix-299b-performance/baseline-provisioning.md`.
The first SID-1 performance dispatch is tracked in #315; it is not a merge
requirement for PR #313.

<!-- memoria:section id="ci-checks" files=".github/workflows/ci.yml" -->
## CI checks

Both Rust jobs force interrupted local file calls through managed finish.
They check the store and journal and preserve the original run error. The
supervisor tests supply a collection proof; they do not collect a live child.

The [protocol models](spec/README.md) check abstract request and completion
ordering, where routed appends land and how mappings of
routed files are served, on hosted CI. They state their fairness assumptions and deliberately
check missing safeguards; a passing model does not exclude runtime stalls.
An opt-in callback trace also checks the real paired-control ABI exchange on
hosted macOS and Linux. Its recorder is absent from ordinary dependency graphs.
The hosted trace job requires complete artifacts from both platforms and rejects
failed capture or clock qualification before checking the finite model.
The self-hosted routed job also exercises the deadline-capture instrument with
explicit policy, blocked-I/O, sampler-custody and provider-deadline proofs before
its ordinary workload tests. These prove the diagnostic instrument, not a cause
for the historical stall. The same job repeats its first NFS provider build with
nothing changed and fails if cargo compiles that crate again.
Ordinary routed exec restores the interposer setting after an environment
reset. So does a routed spawn of a program that is not a script, on the
current macOS spawn layout, when the call has a descriptor (attributes or file
actions) and the longer list fits. Its environment list must be non-null and
readable within the lookup budget, and have no entry of the setting's name;
other entries are passed on unchanged. Its argument list must not be null or
empty, and its first pointer must be readable. The new image can see the
setting. Without a descriptor, a program that is not a script still needs its
caller to pass it (#586); a missing interposer stops the run.

Both self-hosted jobs run one program with and without Umbra and compare what it
is told about its own location, and whether it finds the files beside it.

The routed job compares native and routed spawn groups and sessions. It checks
child cleanup even when a child leaves the run’s session. Dropping a stopped child's receipt must fail the count check even
when the program succeeds and the run drains cleanly.

The routed job also holds a storage or journal provider's exit until a sample of
the run's group shows it still present after its owner is gone. A sample showing
the held provider with parent PID 1 fails the group check.
In a control case, a provider still answering a writer release must finish by
itself instead, and the finished run must reopen. These cases start their run in
a session made by the test, so the control says nothing about a run started from
launchd's session.

The routed job also delivers calls of other processes while the kernel return of
a rewritten path stat or access check awaits delivery, and compares every answer
with native (#608). The cases cover up to twelve other processes with calls of
different kinds in both orders, a process start and end, an unrelated return, a
call on a host descriptor, a signal, and a run of only two processes. Fault
cases replace or withhold the check's return. A hosted step checks the same rule
and the other run modes with supervisor unit tests.

The routed job also counts the exchanges with the platform's helper process
for selected routed calls (#545). The counted cases are scripted: they drive
selected calls against a scripted helper over Unix socket pairs and compare
each affected path with the same stop read the old way, one case at a time by
exact name. Scripted cases also drive the page that carries routed sequential
reads (#564) through the real interposer library: its slots, gate, close order,
setup failures and a replaced image. A fixture run against the NFS fixture checks that fstatfs and close
succeed and fail as they do natively, in the same order, with values kept in
callee-saved registers and a signal handler's own calls; the routed fstatfs
answer describes the run's store, not the host's.
<!-- /memoria:section -->

If you're contributing, [the Memoria guide](docs/memoria.md) explains how we keep
READMEs connected to the code they describe. It covers the review flow and the
documentation check that runs in CI.

Quiet programs use bounded platform polls so the supervisor can renew writer
authority between idle replies. This retains the provider request deadline and
independent opt-in platform session watchdog. Managed cleanup has a separate
notification route that can cancel accepted debugger work.
The macOS provider has no default lifetime or inactivity limit and monitors
supervisor exit and transport EOF for cleanup.

A passthrough call blocked while sibling threads are held, such as a pipe read
whose only writer is a frozen sibling, waits until it returns, supervising umbra
goes away (including when the user stops umbra), or an opt-in lifetime expires;
there is no default bound for this known residual ([#242](https://github.com/invakid404/umbra/issues/242)).

Provider executables can be checked through the [runtime registry](docs/providers.md).

## Crate and experiment index

The index links the production crates and experiments. The test-only rank-16
launcher is documented with the fixtures.

- [crates/umbra-agent](crates/umbra-agent/README.md)
- [crates/umbra-agent-claude](crates/umbra-agent-claude/README.md)
- [crates/umbra-agent-codex](crates/umbra-agent-codex/README.md)
- [crates/umbra-cli](crates/umbra-cli/README.md)
- [crates/umbra-core](crates/umbra-core/README.md)
- [crates/umbra-isolation](crates/umbra-isolation/README.md)
- [crates/umbra-journal](crates/umbra-journal/README.md)
- [crates/umbra-journal-file](crates/umbra-journal-file/README.md)
- [crates/umbra-overlay](crates/umbra-overlay/README.md)
- [crates/umbra-platform](crates/umbra-platform/README.md)
- [crates/umbra-platform-linux](crates/umbra-platform-linux/README.md)
- [crates/umbra-platform-macos](crates/umbra-platform-macos/README.md)
- [crates/umbra-spec-trace](crates/umbra-spec-trace/README.md)
- [crates/umbra-storage](crates/umbra-storage/README.md)
- [crates/umbra-storage-local](crates/umbra-storage-local/README.md)
- [crates/umbra-storage-nfs](crates/umbra-storage-nfs/README.md)
- [crates/umbra-storage-nfs-userspace](crates/umbra-storage-nfs-userspace/README.md)
- [crates/umbra-storage-tar](crates/umbra-storage-tar/README.md)
- [crates/umbra-supervisor](crates/umbra-supervisor/README.md)
- [experiments/fixtures](experiments/fixtures/README.md)
- [experiments/nfs](experiments/nfs/README.md)
- [experiments/nfs-raw](experiments/nfs-raw/README.md)
- [experiments/seatbelt](experiments/seatbelt/README.md)
- [experiments/tracer](experiments/tracer/README.md)
