# umbra-test-child

Single-file C11 fixture for the umbra M0 Gate 2 tracer. Build with `./build.sh`,
then run `./smoke.sh`. The build prints its command and all compiler diagnostics;
it uses the exact flags requested in TASK.md. Explicit `-std=c11` syntax checking
also passes.

Bare-name commands take exactly one path; commands spelled as `--options` take
that path plus their own operands. Every command creates/truncates with mode
0644 (subject to umask), and exits zero on success or nonzero on failure.
Errors are individual stderr lines containing an operation, numeric errno, and
its description.
Parents print `<subcommand>: child exit=0` on success; abnormal child status is
reported on stderr with ECHILD, following the child's original error if any.

| Argv | File bytes | smoke.sh |
| --- | --- | --- |
| `./umbra-test-child open-libc <path>` | `libc\n` | PASS |
| `./umbra-test-child open-svc <path>` | `libc\n` | PASS |
| `./umbra-test-child fork-write <path>` | `fork\n` | PASS |
| `./umbra-test-child posix-spawn-write <path>` | `libc\n` | PASS |
| `./umbra-test-child exec-write <path>` | `libc\n` | PASS |
| `./umbra-test-child grandchild-write <path>` | `grandchild\n` | PASS |
| `./umbra-test-child dup-inherit-write <path>` | `dup\n` | PASS |
| `./umbra-test-child --argv0-check <path> <vendor-argv0>` | `argv0\n` | not covered |
| `./umbra-test-child --wnohang-wait <path>` | `wnohang\n` | PASS |
| `./umbra-test-child --dirfd-rename <root>` | `dirfd\n` at `<root>/db/c` | PASS |
| `./umbra-test-child --symlink-cycle <root>` | links under `<root>/sl` | PASS |

Verified on macOS 26.5.1 (25F80), native arm64, Apple clang 21.0.0 on
2026-09-07 (`--wnohang-wait`, `--dirfd-rename` and `--symlink-cycle` added
2026-09-09): warning-free build and all ten smoke cases PASS. Smoke uses a fresh
temporary directory, compares exact bytes including newlines, and cleans up on
exit. Additional checks passed for missing-parent errors in every command, raw
open returning fd zero, truncation through both open paths, invalid argv, and
exec/spawn via PATH with relative paths containing spaces. Disassembly confirms
`svc #0x80` in `raw_open`, without a libc open call.

Limitations and integration notes:

- Native arm64 Darwin only; the private syscall ABI may change. Darwin returns
  positive errno with carry set, so the inline assembly negates errors before
  C checks the result. Descriptor zero is valid. See
  [Apple's syscall macros](https://github.com/apple-oss-distributions/xnu/blob/main/libsyscall/custom/SYS.h).
  Only `open-svc`'s open is raw; write and close use libc.
- The grandchild writes immediately; its middle parent waits for it, then calls
  `_exit` with its status. This makes command completion deterministic without
  sleeps or polling; it does not exercise an orphaned grandchild.
- Fork/grandchild/inherited-fd writers rely on `_exit` to close their descriptors;
  close-time failures are not observable there. No fsync/durability test is made.
- Exec/spawn resolve this executable before child creation using
  `_NSGetExecutablePath` and `realpath`, with a PATH_MAX buffer. The executable
  must remain accessible. Inherited-fd coverage uses fork inheritance, without
  an explicit dup syscall.
- `--argv0-check` is the one case smoke.sh does not run. It asserts the tracer's
  unsandboxed launch contract: `argv[0]` must equal the `<vendor-argv0>` operand byte for
  byte *and* differ from the image actually running (`_NSGetExecutablePath`,
  compared raw and through `realpath`). Only then does it write `argv0\n` and
  print `CAPTURED argv0-check` to stderr. Running the binary directly makes
  `argv[0]` the running image, so the second leg fails by construction; POSIX
  `sh` cannot set a different `argv[0]`. Its coverage is
  `tests/fixtures.rs::argv0_check` in `umbra-platform-macos`, which launches a
  signed twin with a decoy `argv[0]`. Required-profile launches instead expose
  the twin path as `argv[0]`, so this case is outside the enforced CLI matrix.
- `--wnohang-wait` polls with `WNOHANG` — mask value 1, the least significant
  bit, not `1 << 1` — through five entry points: the public `wait4`, the
  `__wait4` and `__wait4_nocancel` stubs resolved with `dlsym(RTLD_DEFAULT, …)`
  exactly as the tracer resolves them, and raw `svc #0x80` naming syscall
  numbers 7 and 400 in `x16`. A sixth poll repeats number 7 with unspecified
  bits set in the upper half of `x2`, which the kernel's argument munger drops.
  Each poll must return zero and leave its `status` and `rusage` sentinels
  untouched. The child is held on a pipe rather than sleeping, so a poll that
  wrongly blocks deadlocks instead of passing on timing; the case then releases
  and reaps it, and checks that a repeated reap reports `ECHILD`. Untraced this
  exercises the kernel; the tracer coverage is
  `tests/fixtures.rs::wnohang_wait` in `umbra-platform-macos`.
- `--dirfd-rename` takes a directory rather than an output path and leaves its
  result at `<root>/db/c`, with `<root>/da` emptied. It creates two
  directories with `mkdirat(AT_FDCWD, …)`, opens each with
  `O_RDONLY | O_DIRECTORY`, creates and writes the source by relative name
  through the first descriptor, renames across the two descriptors with
  `renameat(a, "a", b, "b")`, reads the destination back through the second,
  confirms the source name is gone with `ENOENT`, then repeats with
  `renameatx_np(AT_FDCWD, "<root>/db/b", b, "c", 0)` — an absolute source and a
  descriptor-relative destination. Untraced it runs against the host, so
  smoke.sh passes a real directory; traced, the same argument is a logical
  namespace root that exists nowhere on the host, so an operand the tracer
  fails to rewrite lands somewhere absent and fails loudly. Its tracer coverage
  is `tests/fixtures.rs::dirfd_rename` in `umbra-platform-macos`.
- `--symlink-cycle` also takes a directory. It creates a link with `symlink(2)`
  whose target is deliberately not valid UTF-8, reads it back with
  `readlink(2)` — exact bytes, no appended NUL, and again into a three-byte
  buffer to check truncation — then repeats through `symlinkat(2)` and
  `readlinkat(2)` with an absolute target. It traverses a relative and an
  absolute link to the same file, requires `fstatat(…, AT_SYMLINK_NOFOLLOW)` to
  report `S_IFLNK` with the target length, and requires a two-link loop to fail
  `open(2)` with `ELOOP`. The non-UTF-8 byte stays in the *target* only:
  targets are opaque bytes, while APFS rejects the same byte in a file name, so
  traversal uses a plain name. Untraced this exercises real symlinks; traced,
  the same checks run against the overlay's logical links, which are stored as
  a placeholder object plus control metadata rather than as filesystem
  symlinks. Its tracer coverage is `tests/fixtures.rs::symlink_cycle` in
  `umbra-platform-macos`.
- These are untraced fixture checks. Descendant capture, signing/attach access,
  syscall redirection, and NFS behavior remain the Track A tracer's tests.

## Shared host reads

`umbra-host-map.c` takes a case, a base file and a second name. The routed
tests seed those names and run the same program natively for the mapping
controls. In `before` and `writer` the child sends `A` after opening or
mapping the file. The harness replaces the name, writes the original object
and sends `B` before the child continues. In `copy_swap` the supervisor
pauses after the first chunk so the harness can replace the source with a
hard link to the mapped file, which must stop the run.
`alias`, the first change of a file with two names, must stop it too (#685). After a
write-open or a change of times the mapping must still show the file's bytes. After
truncation a new open must be empty. A routed run refuses the two renames with errno 45. `unlinkat` must succeed without
copying. `no_mapping` skips `mmap` and requires an ordinary write-open to
copy the file without entering the staging barrier.

`umbra-userspace-mapping.c` takes a case, a file and a second name. It checks one rule
of `mmap`, `msync`, `mprotect` or `fork` per case and exits 1 with the value it got.
Pipes, atomic variables in shared memory, or a hold of one process by its parent order
its processes. Atomic variables or a lock order its threads. A failed precondition exits 81. Where the harness has to act,
the program writes one byte to its output and waits for one on its input.

## Routed descriptor permissions

`umbra-userspace-descriptor.c` exercises `fchmod` after shared lock, stat
and read on a new file and a copied file. `umbra-userspace-descriptorstd.rs`
uses Rust `File::set_permissions`. The routed tests check the mode and bytes
through a separate NFS connection, the host file and the special-bit refusal.

## Routed appends and descriptor calls

`umbra-routed-append.c` takes a case name and a folder and prints one line per
call: its answer, the errno and the position after it. Overlapping processes wait
for each other over pipes. `umbra-routed-append.expected` holds the native lines of
all 171 cases and names each one that a routed run answers in its own way. The
`routed_append_*` tests compare a routed run with it and read the stored file
through a separate NFS connection. Five cases on file times also read the stored
times inside the fixture's container and need `UMBRA_NFS_FIXTURE_CONTAINER`.

## Rank-12 publication fixtures

The build/smoke instructions and command table above describe `umbra-test-child`.
They do not build or run these rank-12 fixtures:

- `umbra-slate-r12-publication.c`: modes 1 and 3 replace a destination with it
  closed or held open; modes 2 and 4 unlink a source with it closed or held open.
- `umbra-slate-r12-provider.rs`: forwards to the real NFS backend and records
  same-authority write, flush, release and close probes after uncertain REMOVE.
- `umbra-slate-r12-build.py`: builds both executables under
  `target/debug/slate-r12` using this checkout's prebuilt debug libraries.

See the [userspace NFS README](../../crates/umbra-storage-nfs-userspace/README.md)
for preparation and measured statuses, and [CI](../../.github/workflows/ci.yml)
for provisioning. Native controls succeed; routed cases characterize pre-effect
rename refusal and post-effect unlink failure. They do not qualify routed
publication or retained-descriptor semantics after successful publication.

## Rank-14 SQLite fixture

`umbra-slate-r14-sqlite/` is an isolated Cargo package for the Codex-configured
SQLite workload. Build with its checked-in lockfile and use the
`slate_r14_*` integration tests in `umbra-storage-nfs-userspace/tests/userspace_run.rs`
to drive it; it requires a bounded host observer that acknowledges phase frames.
The harness owns native controls, seed verification and enforced routed readings.
Routed connection setup fails with SQLite `3850` (disk I/O error) on fresh and
seeded databases. Neither store has a lock directory at the observation point
or after teardown. Native
controls commit and read exact sentinel rows. This characterizes a
refusal, not WAL support. The two `repair-*` inputs preserve original instrument
failure data for the checked-in L46 replay test. See the
[userspace-storage README](../../crates/umbra-storage-nfs-userspace/README.md#codex-configured-sqlite-characterization)
for prerequisites, evidence and limitations.

## Rank-17 watcher fixtures

`umbra-slate-r17-notify/` pins notify 8.2.0 and separates construction from
non-recursive registration. `umbra-slate-r17-vnode.c` submits one
EVFILT_VNODE registration with EV_RECEIPT before a same-thread native writer.
Both emit framed records through raw writes to `evidence/result`, outside the
watched `work/` directory. The harness reads routed records through the NFS
client; provider stdout is not the evidence channel. Missing terminal records
are incomplete evidence, never proof of zero callbacks.

Build the Rust package with `cargo build --locked --manifest-path
experiments/fixtures/umbra-slate-r17-notify/Cargo.toml --target-dir target` and
the C fixture with `cc -Wall -Wextra -Werror
experiments/fixtures/umbra-slate-r17-vnode.c -o target/debug/umbra-slate-r17-vnode`.
The `slate_r17_*` cases in `userspace_run.rs` require `UMBRA_R17_NOTIFY_PATH`,
`UMBRA_R17_VNODE_PATH`, a fresh `UMBRA_SLATE_R17_EVIDENCE` directory, and the
usual enforced userspace/Ganesha inputs. They use the existing bounded slate
launcher. Construction, registration and remote event delivery are distinct
claims; these fixtures do not implement remote notifications or polling.

The rank-17 `readings/` directory retains six qualified framed reports and
nonces, plus the two failing routed stderr logs, for an offline assertion test.
In those archived runs C17-02 stops on Rust directory iteration with EBADF; C17-03 aborts on the libc
readdir error after the expected vnode refusal. Neither failing report has a
COMPLETE frame. The offline test preserves that fact and rejects missing frames
as successful event observations. The live tests now require both lists, teardown
and COMPLETE, including after the vnode registration refusal. Refs #225.

`umbra-routed-startup.rs` compares public `getcwd`, Rust `current_dir`,
directory iteration and shared `flock` with native callers. The harness checks
the workspace while the caller waits at a handoff and again after teardown.
It checks raw page positions and EOF flags, reads intended writes through a
separate NFS connection and matches journal writes to the observed objects.

C17-01/02 now use a clean rebuilt notify binary identified against the committed
source. Their earlier local binary predated source formatting; those earlier
readings do not qualify the committed fixture. `provenance.json` records the
source, lock and rebuilt binary hashes. `ci-C17-02/` retains the runner's exact
report and stderr: the corrected `112:24` panic pin accepts those original bytes.
`unidentified-C17-02.stderr` is retained only as a rejected `101:23` provenance
control. The independent C17-03 fixture and its reading remain unchanged.

## Rank-16 publication fixture

`umbra-slate-r16-publication/` is an isolated Cargo package pinning tempfile
3.27.0 and rustix 1.1.4. Modes 1/2 reproduce Codex's hard-link publication
choice with absent/existing destinations; modes 3/4 enter its no-clobber helper
directly. Sync, timestamps and decompression are excluded so publication has
its own reading. Build with `cargo build --locked --manifest-path
experiments/fixtures/umbra-slate-r16-publication/Cargo.toml --target-dir target`.
Set `UMBRA_SLATE_R16_PATH` to the resulting executable and use the `c16_*`
userspace tests, which run disposable native controls before enforced routing.
See the userspace-storage README for evidence and prerequisites.

Build the workspace launcher with `cargo build --locked -p umbra-slate-r16-prepared`.
Its package lives in `crates/umbra-slate-r16-prepared` and follows workspace
dependency versions. The launcher uses the
supervisor’s prepared observer to seed an incumbent natively in the standard
Ganesha container before tracee launch. Keep it beside the publication binary.
The revised fixture retains its written source File across publication, reports
through the inherited stderr pipe and exits explicitly to keep publication
independent of File teardown. Mode 5 independently executes write-plus-drop and
requires successful drop, exact source bytes and Code(0) completion. The incumbent companion requires
`docker` on the harness PATH and the loopback fixture container.


## Rank-10 deferred characterization

The `slate_r10_deferred_` tests add independent-open offsets (C10-07),
cross-thread close (C10-08), fork after helper join (C10-11), polling wait with
a helper (C10-13), and concurrent Tokio files (C10-16). These are proposed
positive contracts; adding a test does not certify its result. C10-09 remains
fix-phase work under #242, and C10-12 remains under #135.

Prebuild `umbra-slate-r10-deferred-threads.c` with `clang -arch arm64 -O1`
and the existing `slate-r10-tokio` Cargo fixture with `--locked`, into this
checkout's `target/`. Set `UMBRA_R10_DEFERRED_PATH` and `UMBRA_R10_TOKIO_PATH`
to the binaries. Tokio remains pinned to `=1.48.0`; this does not qualify
version parity with Codex 44fe510's Tokio 1.52.3. Existing fixture modes are
unchanged. The new mode retains task Results and joins, not blocking-worker
syscall errno or TID attribution.

Use a fresh `UMBRA_SLATE_EVIDENCE` directory, the live userspace Ganesha fixture,
and `UMBRA_INTEGRATION_REQUIRED=1`. Run through the serial wrapper while the
shared runner is idle, with at least 5 GiB free. Select one
`slate_r10_deferred_` test with `--exact --nocapture`. Each leaf uses the
existing 60-second launcher, running its native control before its routed
comparison. Timeout or census-error cleanup uses a separate grace of
`9 + 4 * max(D, 1)` seconds after debugger drain, where `D` is the recorded
debugger count. Normal-exit cleanup keeps a 10-second grace, paused during
debugger drain when remaining members require it. Evidence includes native/routed streams,
cleanup and census records, independent NFS objects, run ID and resume output.
No mounted-NFS run is needed. Missing census evidence does not qualify cleanup.

C10-13 uses a pipe-held child and an in-memory helper rendezvous. The parent
records the focal WNOHANG result on inherited stderr, joins the helper, then
writes the child release byte and reaps it. The child emits a post-release
sentinel; the harness checks its exact status and the record order. This
replaces the initial proposed external ledger protocol, which predated inherited
stdio delivery. Native and routed controls retain the same amended protocol. No passing result is
inferred from setup, compilation or a timeout.

Local native/routed pairs for C10-07, C10-08, C10-11 and C10-16 passed their
complete contracts. C10-13's protocol and launch cleanup matched Expected,
but its test failed afterwards: the namespace oracle assumed a read-only
workload materialized its logical workspace in the shadow. The corrected
oracle accepts only explicit NFS NOENT below the existing run root. The
original failed reading remains retained; journal/reopen and final host checks
were not reached and its temporary state was removed on unwind. C10-13 is
therefore not fully qualified by that reading. The offline retained-record test
validates its protocol evidence and rejects corrupted records; it cannot recover
the missing checks. Future readings preserve scratch state under the evidence
root. Final CI must exercise the corrected instrument independently.

## Descriptor flags and prepared-observer regressions

The routed descriptor caller checks the logical path, an unlocked record
query before and after refused lock acquisition, shared positions and separate
flags across `dup` and `dup2`, and a stdout redirect with restore. Directory
controls check actual entries and EOF through duplicates and replacement,
opens of `/dev` and `/dev/fd`, and seek and pread after creating a child.
A low alias permits kernel slot reuse after public close; traced internal close
must stop before reuse. Plain `MAP_PRIVATE` with `PROT_READ` checks snapshot
bytes and cursor. The shared read
and the private writable case must show the file's bytes; a store through the private one
must not reach the file. Both runs complete.

`umbra-low-alias.c` compares the routed close-on-exec bit with the reservation,
then checks exec, plain spawn and packed spawn. The new image must see the low
numbers closed and reopen the bytes it wrote to the run's store. Survivor
cases require the refusal instead. After a public close, an unrelated pipe
that reuses the reservation handle must not prevent exec.

The `umbra-fix-227-fdflags.c` fixture checks public F_GETFD, the commands that
read or change flags and make copies, close/reuse, fork/exec I/O, and ordered
cross-thread close. Build it with `clang -arch arm64 -O1 -Wall -Wextra -Werror` and set
`UMBRA_FIX_227_FDFLAGS_PATH` for the userspace suite.

`umbra-fix-227-native-fcntl.c` compares native, inactive-interposer, routed, and
rewrite-backed kernel-descriptor calls. Set `UMBRA_FIX_227_NATIVE_PATH` and
`UMBRA_FIX_227_INTERPOSER_PATH` (the built universal interposer). The two timing
loops have 16 calls each; elapsed time is retained separately from ABI equality.
`umbra-fix-227-lock-progress.c`, selected by `UMBRA_FIX_227_LOCK_PATH`, uses an
owned helper and a pre-mapped shared control page to check sibling progress.
Its generic waiting-state observation does **not** prove a kernel lock wait;
the test retains that limitation explicitly.

The isolated `umbra-fix-227-observer-providers` package wraps real local storage
and the file journal to record terminal calls and inject separate cleanup errors.
Build its locked manifest into the workspace target. The supervisor's
`observer_failure` tests require `UMBRA_TEST_OBSERVER` or
`UMBRA_INTEGRATION_REQUIRED`; CI supplies required mode. A platform sentinel
accepts the capability handshake and checks that failed preparation never
requests Launch. It also speaks `platform.shutdown-ledger.v1` with an empty
accepted inventory and matching Final, so the fixture remains compatible with
the supervisor's pre-launch capability requirement. It accepts and drops the
`launch-stdio-v1` descriptor payload before failed preparation.

## Routed certificate answers

`routed-certificates.c` links Security and CoreFoundation. `counter` opens
the database change counter without changing its contents. `domains` reports
the status and count for user, admin and system certificates. `other` requests
a new, unrelated shared memory name. The CLI compares the first two cases with
native answers and requires `EPERM` for the third under the launch profile.

## Routed descriptor calls

The CLI's `routed_pace` tests compile `routed-descriptors.c` with `cc` on
Apple silicon. With `descriptor-work` and `UMBRA_NFS_RAW_FIXTURE`, they
compare native and routed calls on base and store files and directories.
Both close entries must succeed, a second close must return `EBADF`, and a
duplicate must read the next byte. A signal handler checks size and closes
the file before the program checks `EBADF` again.

`routed-base-read.c` reads regular files in pieces and checks positions,
errors, a child write and descriptor replacement on separate native and
routed copies. The work cases read outside the workspace. The controls
query the shared position between reads to force a fresh store lookup.

`routed-read-channel.c` drives the `routed_channel_*` cases, one mode each. It
checks every byte it reads and prints lines that the tests compare with a native
run. Modes that need an order wait for a state or for their process priority to
reach 19, which the test build of the platform sets; none waits for a time. In
`handler`, a child handler asks another process for one read. If the platform leaves
that read waiting, its test build counts this and sets the priority, so the handler
ends and reports the read as unanswered.

`routed-entries.c` runs several processes whose calls arrive while one process's
path check is pending (#608). Its `last_call` mode is one process that ends with
such a check. The routed tests compile it and compare its lines with a native
run; the order is forced by the platform's test control. It has no time limit of
its own and prints its case first, so a run that hangs can be named.

`routed-exists.c` makes access checks on stored, host-only, removed and missing
names, and `routed-parent.c` makes the same calls with and without `/..` in
front. `routed-climb.c` links CoreFoundation and repeats the search a file
watcher makes for a reachable start folder, capped at 64 steps. The CLI's
`routed_exists_*`, `routed_parent_*` and `routed_climb_start` tests give each run
a new host folder and check that a routed run leaves it unchanged.

The listing cases use `routed-pace.c` with a workspace path. `markers`
reads directories of one and 16 base files. `cont` reads 128 files across
pages. Both check each name and type once and read again after EOF.

## Filesystem metadata fixture

`umbra-fix-214-statfs.c` drives the `f214_` userspace tests. Native controls
check host syscall relationships; routed descriptor results are compared
byte-for-byte with the virtual filesystem contract. Path `statfs` remains native. Fork/exec phase markers use retained
files to check mediated persistence independently of inherited stdout.

## Local twin launches

`umbra-twin.c` drives the platform's `twin_launch` tests. It checks plain
spawn, spawn with file actions, exec and PATH search. After a refused launch
the same caller launches `echo`; a failed spawn must leave no child. The
`Local twin launch answers` step compiles the program and sets
`UMBRA_TWIN_FIXTURE`. Each launch uses a fresh workspace, store and twin cache.

## A program's own path

`umbra-own-path.c` and `umbra-own-path-lib.c` drive the platform's `own_path`
and `own_path_routed` tests. `umbra-own-path.sh` builds their installs. The
program prints what it is told about its own location, and opens or starts the
files beside it. The tests compare those lines with a run without Umbra.

## Packed-spawn fixtures

`routed-group.c` compares the group a child requests with the one it gets.
It checks a new group, the caller's group, a held sibling's group and an
absent group. The routed harness checks the child's writes independently,
including after the parent's pipe closes, and checks teardown while a child
is held. The plain control starts a child without SETPGROUP.

`umbra-userspace-spawn.c` and its separate child fixture exercise the experimental
exact-profile packed-spawn subset: initialized attributes, signal policy,
ordered kernel pipe actions, CLOEXEC_DEFAULT, kernel-error recovery and precise
unsupported-action/attribute refusals. The `fix-243-no-spawn` mode exits without
creating a child and supplies the native control for a local provider-loss
comparison. Existing null-spawn modes retain their separate coverage.

Signal-policy modes remove only the child's diagnostic signal-observer setting:
the observer installs a SIGPIPE handler and would otherwise alter the disposition
being measured. A negative control retains an ignored SIGPIPE and requires the
strict disposition oracle to reject it. Native E8 needs a soft descriptor limit
of at least 1024 so the diagnostic observer can relocate its output to fd 900;
the exact descriptor census remains unchanged. The relocation failure under a
lower limit is tracked by [#249](https://github.com/invakid404/umbra/issues/249).

`umbra-fix-243-relay.rs` is the `umbra243relay` Cargo example in the
userspace-storage crate, enabled only with `mutation-probe-spawn-lifecycle`.
It invokes the real isolation relay with the real CLI to drive guardian
qualification outside launchd's session. The caller supplies
`UMBRA_FIX_243_RELAY_EXE` and `UMBRA_FIX_243_RELAY_RECORDS`; the latter holds
relay and guardian records. Build it with `cargo build -p
umbra-storage-nfs-userspace --features mutation-probe-spawn-lifecycle --example
umbra243relay`. The guardian fault cases require a COMPLETE sweep, independent
child-identity disappearance and CLEAN cleanup without harness kills. Retained local
readings passed the provider-loss, unregistered-child, copyout-failure and
free-failure guardian cases. Those historical readings did not establish actual
parent collection. CI now selects only the unregistered-child case; the provider,
copyout and free-failure loss cases remain excluded because they leave
launchd-parented zombies. A COMPLETE sweep alone does not establish reap.

## Quiet-program regression fixtures

`umbra-fix-262-cpu.c` runs arithmetic until a monotonic-clock deadline, with no
file calls during that phase. `umbra-fix-262-tree.c` forks four children, parks
the parent in wait, and execs sleep in each child. The CLI and macOS integration
tests compile these fixtures themselves and run native controls before traced
comparisons. The CLI requires Code(0) for an 8-second quiet interval; the native
platform test requires Idle across child/exec phases and all exits successful.
These tests require macOS arm64, a C compiler and debugger permission. They do
not qualify arbitrary workloads. The platform has no default session-age or
inactivity limit; an explicitly configured watchdog is a separate mechanism.

## Inherited stdio controls (#201)

`umbra-fix-201-stdio.c` supplies exact-byte pipe, FIFO, Unix stream, regular-file,
null and private-pty controls, fork/exec inheritance, descriptor exclusion and
EOF while a non-isolated CLI remains alive in a verified new session. The
SID-1 CLI case separately checks delivery and EOF at exit. The additive isolation-fixture modes reuse
the private terminal harness. `umbra-fix-201-sanitize.rs` establishes Rust's
closed-standard-slot sanitation on the qualified host.

The paired SIGPIPE controls require native signal termination and routed
signal-13 completion for the default disposition, and EPIPE with continued
execution when ignored. The self-pipe case checks delivery independently of
inherited stdout.

## Supervised signals (#284)

`umbra-fix-284-signals.c` supplies default, ignored and handler dispositions,
initial SIGPIPE state, timers, inherited sockets, handler filesystem I/O,
fork/exec, thread-directed signals and a routed-metadata rate workload. Build with
`clang -arch arm64 -O1 -Wall -Wextra -Werror experiments/fixtures/umbra-fix-284-signals.c -o target/debug/umbra-fix-284-signals`.
The userspace-storage `signals284` suite accepts its absolute path through
`UMBRA_F284_SIGNALS` and otherwise compiles it. Live cases require macOS arm64,
debugger permission and the raw-NFS fixture; unsafe-stop cases additionally
require the platform's `signal-witness` feature. The storage crate's README
describes the paired acceptance bars and separately invoked rate measurement.
The `transport-tree` mode keeps an owned child alive while the parent receives
SIGUSR1, for uncertain-send cleanup qualification with `signal-witness` and
`shutdown-witness`. The bounded launcher requires the owned group to disappear.

## Replay retirement fixture

`umbra-fix-196-writes.c` issues 400 checked six-byte writes, cumulative payload
beyond the replay budget, and ordered fork, spawn and exec transitions. Each
transition writes 80 six-byte records before and 80 after the boundary. The
unchanged 64-record budget witnesses live accumulation; provider tests separately
assert the exact one-entry high-water bound. Native
and routed controls compare exact byte streams; exec also checks a CLOEXEC
control. Build it with `clang -arch arm64 -O1 -Wall -Wextra -Werror
experiments/fixtures/umbra-fix-196-writes.c -o umbra-fix-196-writes` and supply
`UMBRA_FIX_196_WRITES_PATH`, or let the userspace harness build it.

The existing `ofd-race` mode now issues 200 records per writer and checks all
400 six-byte records while recording alternations. The listing-project fixture
keeps its batched output and listing assertions. These cases target successful
write retirement; failure-continuing workloads remain tracked under #196.

## Launchd-zombie teardown (#205)

`umbra-fix-205-exitwin.c` is a native control with no umbra code. It shows how
the kernel hands a debugger-held program back when its debugger process ends.
It forks a program and a debugger process that attaches as debugserver does
(`task_for_pid`, its own exception port, `PT_ATTACHEXC`) and holds the attach
stop. Its four modes are the orderings that leave nothing behind:
`exit-held-release`, `kill-held-release`, `term-held-release` and `held-end`.
Each ends with `RESULT mode=<mode> C=<pid> <outcome>`, and a correct run
reports the program collected by its original parent. The orderings that leak a
zombie under launchd (the debugger ending while the program has an exit pending
or is held at a breakpoint) are deliberately absent: each run of one leaves a
zombie only a reboot clears. Build it with `clang -arch arm64 -O1 -Wall -Wextra
-Werror experiments/fixtures/umbra-fix-205-exitwin.c -o umbra-fix-205-exitwin`
and sign it with `umbra-fix-205-exitwin.entitlements` (get-task-allow), as CI
does.

`umbra-userspace-spawn` gains the mode `fix-205-fork-window`. The root forks a
first child, which waits on a pipe, sleeps 1 s and then spawns the helper with
the new-session flag (0x0400) plus 0x4000, and the root writes the pipe and forks a second child at
once, which only exits. Natively it completes and records
`fork-window spawn result=0 completed=2`. In a routed run that combination is
refused, and a test probe keeps the second fork unenrolled
across that refusal.

`routed-session` compares native and routed starts with the new-session flag
(0x0400), including group requests and the shell’s pipe and directory actions.
It checks shared descriptors, writes, exec after parent exit, and teardown of a
session leader with a spawned or forked child.

`umbra-session-spawn` checks the local new-session flag (0x0400) against
native answers. The child waits for the test to request a private file write
and readback, then exits or triggers a RESETIDS refusal for forced teardown.
`umbra-session-watch` checks for HUP and CONT with a stopped peer in the
caller and provider groups.

`umbra-test-child` gains three modes:

- `--spin <unused>` loops without a system call after `main`, so a test can
  prove the program is running, not held, by its CPU time advancing. It never
  returns; the test ends it.
- `--signal-threads <path>` starts a second thread that makes a file call, so a test can
  hold it there, send signals to the program and then end it (#633).
- `--fchmodat <root>` runs `fchmodat` on a file and on a symlink to it with no
  flag, `AT_SYMLINK_NOFOLLOW` and `AT_SYMLINK_NOFOLLOW_ANY`. It records one
  `<label> rc=<rc> errno=<errno> mode=<octal>` line per case in
  `<root>/fchmodat.txt`, so a traced run compares byte for byte with a native
  one. On macOS 27.2.1 `fchmodat` is a wrapper that calls `__fchmodat` and can
  retry it with masked flags, so a case may issue more than one system call.

In pty mode, `umbra-isolation-fixture` no longer waits a fixed second before it
counts survivors. It waits until the run's session holds no live debugserver,
no traced member and no live platform provider, capped at 3 s + 4 s per
debugserver at the first readable census, so the run's own ordered teardown
has its time. A census it cannot read never ends that wait: it waits to its
cap and reports `ISO DRAIN census_unreadable=<n>` on stderr.

`umbra-dirfd.c` checks local directory descriptors, native non-directory answers,
copy/reuse and cwd behavior. Build it with `clang -O0 -o umbra-dirfd experiments/fixtures/umbra-dirfd.c`.
The CLI `local_descriptors` test target supplies isolated native and supervised
workspaces, compares answers and asserts that host files remain unchanged.
The `retired` case removes and recreates an empty directory, then checks that
`fchdir` on its old descriptor cannot direct a create into the replacement.
