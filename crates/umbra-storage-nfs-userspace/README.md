# umbra-storage-nfs-userspace

**Current state: a working userspace NFSv4.0 storage provider — the Umbra-owned
protocol state machine, a raw-RPC transport behind an off-by-default feature, the
storage operations surface, and product admission acquired before any run
binding is published.** This crate holds the private facade contracts for
Umbra's userspace NFSv4.0 backend, the client state machine in `src/state/`, the
operations surface in `src/ops.rs` and the modules beside it, the admission,
journal and outage machine in `src/authority/`, the admission binding in
`src/session.rs`, and a `Storage` implementation that creates and opens runs,
resolves paths, stats, enumerates, reads, writes, creates, renames, removes,
sets metadata and truncates. Semantics this provider will not offer answer
`UnsupportedCapability`; `flush` certifies a run-scoped completeness barrier over
writes it has already committed and returns a receipt at the durability the run
qualified for — a zero-I/O bookkeeping barrier, not a new persistence mechanism,
that re-COMMITs nothing. `Durability::Remote` is claimed only when the boundary
was qualified for that `open_run`; otherwise the receipt is `Durability::Local`.
What `Remote` does and does not assert, and what qualifies it, is stated under
Durability below.

`open_run` acquires admission before it returns a binding, so a denied session
receives an error and nothing to use. Admission is granted only by a release the
previous holder recorded — never by elapsed time — and every takeover policy
other than `Refuse` is refused before the marker is touched.

A default build needs no native toolchain, and its tests contact no server:
they run against the in-memory fake in `src/fake.rs`. Building with
`--features transport-raw` adds `transport::raw::LibnfsRawTransport`, which
speaks NFSv4.0 to a real server; `tests/m1_conformance.rs` and
`tests/golden_compat.rs` then drive the same provider against an isolated
NFS-Ganesha container when `UMBRA_NFS_RAW_FIXTURE=<host>:<port>` names one. No
suite in this crate mounts anything.

**Ownership boundary.** This README owns `crates/umbra-storage-nfs-userspace/`:
`src/`, `tests/`, `Cargo.toml`, `build.rs`, `libnfs.pin` and `provider.json`. The
mounted adapter is a separate boundary at
[umbra-storage-nfs](../umbra-storage-nfs/README.md); the contract this crate
implements is [umbra-storage](../umbra-storage/README.md).

## Managed-run custody and completion

Managed macOS runs use this storage provider with a host-side journal and
separate process-cleanup custody. Releasing the storage writer lease is not
proof that the native provider and its children were collected.

The shared `journal_records_completion` reader in `userspace_run.rs` accepts
legacy `RunCompleted` records. For managed runs it instead requires a clean
journal, a latest custody record of `Complete` with both closure proofs set,
and a `FinishPrepared` record carrying an observed root exit rather than the
supervisor-failure sentinel `i32::MIN`. Cleanup without an observed root result
therefore does not become logical run completion. Historical `RunCompleted`
descriptions below record the earlier journal format; current completion
assertions use this shared reader.

Durable managed recovery is also exercised against an explicitly selected raw
storage descriptor in the overlay custody tests. Set
`UMBRA_CUSTODY_REGISTRY_REQUIRED=1` and
`UMBRA_CUSTODY_STORAGE_DESCRIPTOR` to that descriptor's JSON file; the fixture
requires userspace capabilities, an admitted writer lease, and no kernel-visible
root. Its journal remains host-side. The managed-library failed-closure test
uses the same selection and the routed 12-second provider timeout. These checks
cover persisted custody and refusal of competing writers; they do not convert
unconfirmed process cleanup into a released obligation.

Managed cleanup activation is implemented. The final local performance series
passed the owner's whole-invocation and admission criteria with zero guard,
protocol and deadline failures; original stage misses remain follow-up costs.
See the [performance report](../../experiments/fixtures/umbra-fix-299b-performance/checkpoint12-acceptance.md)
for retained distributions and the accepted descriptor census limitations.
The region-cap writer-reopen and exact shutdown cases subsequently passed.
C15's original diagnostic assertion also passed after typed errors were
preserved; its oracle was not weakened or re-pinned. Earlier failed readings
remain historical evidence. The historical after-root-exit tree failure is
tracked separately in #314; the pre-GO preparation failure was repaired.
Hosted endpoint socket provenance and self-hosted SID-1 checkpoint failures
remain CI qualification obligations. Local filesystem success does not settle
those findings or qualify the known provider-loss residuals.

## Packed-spawn qualification

The `fix_243_*` and rank-11 cases in `tests/userspace_run.rs` compare native
controls with mediated spawns and independently read the resulting objects
through NFS. They cover the admitted Darwin attribute/action subset, refused
attributes and virtual descriptors, signal state, logical close-on-exec pruning,
kernel errors and parent/thread association. Secondary threads spawn; the main
thread reaps after joining them. A routed wait for one child, or for any child,
with zero options no longer needs that. The one-thread guard remains for forks
and other waits ([#135](https://github.com/invakid404/umbra/issues/135)). The secondary-thread
null-descriptor case bypasses `SpawnPrepare` and is a comparison control, not
proof of lazy registration.

Proof 1 runs the starting directory cases with the live NFS fixture and
`UMBRA_SLATE_EVIDENCE`. Each `routed: directory-… verified` line follows the
native comparison, independent NFS checks, host checks and writer reopen.

The `routed_chdir_relative_reopen` child writes, closes and reads back its scratch file. The independent NFS client removes it after the writer reopens.
The removal experiment at `1ce29c54` routed bare `unlink` and `rmdir`.
The fixture server removed the tested names but supplied no atomic change
information, so the provider stopped the runs. We expect the same stop if
`unlinkat` requires a pinned server REMOVE and the reply lacks that evidence.
This follows from the shared storage check. The `unlinkat` control for #81
refused a non-empty directory before REMOVE.

Packed spawn uses the platform's exact reviewed layout contract: current
26B131 plus the explicitly historical 25F80 exception, with all other profiles
refused. See the [platform matrix and requalification procedure](../umbra-platform-macos/README.md#packed-spawn-descriptors-experimental).
The earlier qualification covered 51 of the original 54 cases; the managed-run failures
above prevent carrying that count forward as a complete current qualification.

With `UMBRA_NFS_RAW_FIXTURE` and `UMBRA_SLATE_EVIDENCE` set, the routed
`userspace_run` tests selected by `fix_243_group_` compare native and routed
answers, waits and stored bytes. They require a pristine host and a reopened
writer. Build the platform with `shutdown-witness` and run the tests with
`transport-raw` and `--test-threads=1`.
The harness builds `routed-group.c` unless `UMBRA_ROUTED_GROUP_PATH` names
a prebuilt fixture. It sets `UMBRA_GROUP_DIR` and `UMBRA_GROUP_PHASE` on
the platform provider for each test.

Add `mutation-probe-spawn-lifecycle` to both builds for the `_group_exit`
faults and `fix_243_acquired_plain_exit`. Before registration, after insertion
and with only the task birth available, require confirmed cleanup and reopen.
At task acquisition both plain and group children must disappear with shutdown
unconfirmed and the writer fenced. Losing both births or observing conflicting
births also requires that fence, even if image resolution fails immediately
after attach (`fix_243_setup_conflict_group_exit`). Run `fix_243_drop_group_exit` separately:
only the missing stopped receipt assertion after success and clean drain
counts as detection.

`fix_537_held_storage_exit`, `fix_537_held_journal_exit` and
`fix_502_held_journal_exit` keep one provider from exiting until a group sample shows
it with parent PID 1, unless its owner stops it first. A sample showing the held
provider with parent PID 1 fails the group check. `pending_storage_request` keeps a writer release
unanswered instead: that provider must finish by itself and the run must reopen.
All of these cases, and the two startup cases below, start their run in a new session
made by the test. In launchd's session, a guardian's session sweep could otherwise end
a held provider first. Each case prints a `routed: run session` line and fails if the
run still had a separate session.
Build this crate's tests and `umbra-journal-file` with `test-provider-exit-order`,
which implies the lifecycle feature here. The three cases above that hold an exit also
need `umbra-platform-macos` built with `mutation-probe-spawn-lifecycle`. The two
`fix_537_held_startup_` cases need `umbra` built with
`umbra-supervisor/probe-managed-arm-reply-loss`. A missed order fails with a message
containing `exit order`.

The three guardian provider-loss
arms are blocked by [#303](https://github.com/invakid404/umbra/issues/303)
and kept, with unchanged bodies and oracles, out of CI until that defect is fixed.
The separate `fix_243_provider_loss_no_spawn_reading` and
`fix_243_provider_loss_null_reading` comparisons are also blocked by #303:
their own classifications were `NOT QUALIFIED` despite Cargo reporting success,
and the serial census found new zombies. Exclude both comparisons and the three
guardian provider-loss cases by name from local group runs until #303 is fixed.
There is no conditional profile-refusal arm that can make these tests pass
without reaching the requested semantics. Unknown-profile refusal is checked
independently by synthetic profile/witness tests.

Each body retains its native control, outputs, journal and action-specific
oracles. The shared finish path checks no host effect or mount, writer-authority
reopen (or the explicitly required recovery refusal), no observed SIGHUP,
no orphaned tracee, CLEAN cleanup, zero group kills and no zombies, including
deferred cleanup checks for the reopen. Guardian cases additionally require their
COMPLETE sweep. These are concrete checks of the qualified bodies; a historical
profile-refusal reading is not positive coverage.

The optional `mutation-probe-spawn-lifecycle` feature enables lifecycle fault
tests. CI builds both the CLI and platform provider with that feature and
builds the `umbra243relay` example for guardian cases. The selected tests cover
registered cleanup, policy and completion failures, guardian handling of an
unregistered child, overlapping backing regions, the 16-token cap, repeated mapping release,
and allocation/write errors. Tests retain ownership observations separately from
cleanup results. Guardian completion does not prove a child was reaped;
provider-loss comparisons outside the guardian remain distinct
([#198](https://github.com/invakid404/umbra/issues/198)).

`fix_205_refusal_with_an_unenrolled_fork_child` (#205) pins a refused spawn
while a sibling fork is still in its window. The fixture mode
`fix-205-fork-window` forks a first child that spawns with
the new-session flag (0x0400) plus 0x4000 (refused together in routed runs) and, at once, a second child.
The test-only probe `UMBRA_FIX_205_FORK_WINDOW_HOLD` (in builds with the
feature only) stops polling a fork opened while another session exists, for at
most 10 s, so the second child is still unenrolled when the refusal arrives.
The case asserts the exact refusal, that the probe held the window, that the
platform's teardown found and ended the unenrolled second child (its
`unenrolled fork child ended` line), and that nothing outlived umbra: cleanup
`CLEAN` with `group_kills=0` and no zombie.
The intermittent form of the same gap made the backing-overlap and region-cap
cases fail with an unconfirmed cleanup and a group kill; the platform's
teardown now ends such a child (platform README, "Termination").
All live cases require the normal userspace integration prerequisites and a fresh
`UMBRA_SLATE_EVIDENCE` directory. Probe controls are documented by the
[platform provider](../umbra-platform-macos/README.md).

## Codex-configured SQLite characterization

The `slate_r14_01_fresh_sqlite_wal` and `slate_r14_02_existing_sqlite_wal`
cases in `tests/userspace_run.rs` use the fixture at
`experiments/fixtures/umbra-slate-r14-sqlite` (repository relative). It pins SQLx
0.9.0 and bundled libsqlite3-sys 0.37.0 to the inspected Codex dependency graph.
Both native controls select WAL/NORMAL/INCREMENTAL with a 5000 ms busy timeout,
commit exact sentinel rows and return `integrity_check=ok`. The pool limit is
one, isolating opening before later connection-count cases.

Routed connection setup fails before schema creation. SQLx reports `3850`
(disk I/O error) for both fresh and seeded databases. Both fixtures exit 20
and the supervisor reports `ProcessFailed`. At the error and after teardown
the store contains only `state.sqlite`, with no lock directory. The database is
empty or matches the seed byte for byte. Neither WAL nor SHM appears. The host
stays unchanged. Journal completion and a clean resume describe the run,
not a successful transaction. The readings do not identify the failing call.
Positional writes and `fsync` are now served (#610), and the reading is the same with
them. Shared writable mappings are served too (#613), again with the same reading. Locking remains open under #214. Dotlock access and removal are incomplete (#158 tracks rmdir).

Path `statfs` keeps its native host view, while routed `fstatfs` reports synthetic
run identity. These views may disagree, and an overlay-only pathname may fail
`statfs` while descriptor metadata succeeds. Host mounts remain visible.

The approved disposable root contains sibling `project/` and `codex-home/`
directories. State is outside the project subtree but inside the explicitly
approved inventory; this does not qualify arbitrary user-home routing. The
fixture changes cwd to the project and opens state by absolute path. A bounded
loopback observer retains phase/error records independently of provider stdout.
Native and routed apparatus tests cover normal exchange, error records and
abrupt disconnect, with a separate replay test for the instrument repair.

Build the fixture with its locked manifest into the checkout's `target/`, then
set `UMBRA_SLATE_R14_PATH` to its binary and `UMBRA_SLATE_R14_EVIDENCE` to a fresh
evidence directory. Also provide the ordinary `UMBRA_SLATE_EVIDENCE`,
`UMBRA_NFS_RAW_FIXTURE`, pinned `UMBRA_LIBNFS_SRC`, provider binaries and debugger
permission. `UMBRA_INTEGRATION_REQUIRED=1` makes prerequisites mandatory. Run
each named case with `cargo test -p umbra-storage-nfs-userspace --features
transport-raw --test userspace_run <case> -- --exact --nocapture`; local live
runs use the shared serial-test wrapper while the self-hosted runner is idle.
The CI baseline supplies these inputs and uploads rank-14 evidence even on
success. Existing mutation-probe gating keeps these characterization cases on
unmutated binaries. The tests assert the exact refusal, shadow effects,
journal completion and writer-authority release; they never accept an arbitrary
failure as support. The original failed positive-target readings remain in the
rank-14 graph evidence, separate from subsequent refusal qualification.

## Shadow-only executable aliases

The direct-host-image exec coverage below does not establish executable lookup
through a logical shadow alias. A signed twin needs a host image, and the alias
exists only in the run. Before the platform looks in its twin cache it asks the
run about the path (`umbra-platform-macos/src/native/script.rs`), and it ends the
run with a refusal that names the path: only the run has it.

`slate_c15_01_shadow_alias_exec` isolates this boundary. The launcher creates the
same directory, alias and pre-exec sentinel in both modes; only the exec pathname
changes between the absolute host helper and its logical alias. Each mode has a
disposable native control before the routed comparison. The first live reading at
`fe47e2a6` showed a supervisor `twin source` ENOENT refusal, which did not name
the path. The refusal now names it (status 1), before helper effects and without a completed-run journal
record. Native direct/alias and routed direct controls exited 0 with the exact
helper bytes; all four launches reaped cleanly without survivors or zombies.
This characterizes an unsupported alias-exec boundary, not successful alias
execution. Independent NFS reads verify
the placeholder identity, logical-link index and exact target bytes, plus the
pre-exec and helper sentinels. For the refused alias, every output-parent
lookup must succeed and the final leaf LOOKUP must return exact NFS NOENT;
timeouts and other lookup failures fail the observation. The leaf result is
retained in `alias-output-lookup.json`. A focused classifier check rejects
success, deadline expiry, connection failure, access denial and parent-operation
NOENT. The host workspace must remain empty.

Build `experiments/fixtures/umbra-slate-r15-alias.c` normally and with
`-DC15_HELPER`, and provide the resulting absolute paths through `UMBRA_C15_PATH`
and `UMBRA_C15_HELPER`. The test also needs the usual live-server, provider and
`UMBRA_SLATE_EVIDENCE` inputs. Optional `UMBRA_SLATE_R15_EVIDENCE` overrides the
C15 evidence root; CI sets it to a run-and-attempt-specific directory and uploads
that same path. The selected root must not already contain `C15-01`. Missing
optional prerequisites return before creating it; `UMBRA_INTEGRATION_REQUIRED=1`
makes missing prerequisites fail.
Run the named case through the serial-test wrapper while the runner is idle.
It reuses the 60-second slate launcher and its cleanup grace
(10 seconds on normal exit; debugger-count-based after a timeout or census error), requires
clean reap with no zombies, and retains source/binary identities, stdout/stderr,
census, cleanup and disposition records. CI builds both binaries, runs the case
in its baseline suite and uploads the evidence. Locking, readlink, PATH search
and host-spelling collisions are outside this first cut.

## Why a second NFS provider

[umbra-storage-nfs](../umbra-storage-nfs/README.md) needs an NFSv4 mount that
already exists in the OS namespace. This provider speaks NFSv4.0 from user space,
so a host does not need a mount. The mounted adapter stays the qualified fallback
where a mount is already present.

The adapters share the run directory layout and revision 1 manifest. Only one
session may use a run at a time. Userspace can resume a run the mounted adapter
released with an empty retry journal and no `writer.lock`. A version 1 retry
record blocks admission even for a fresh key. In the other direction, userspace
leaves `writer.lock` in place on release, so mounted cannot create it exclusively.

## Scope

- **Wire profile:** NFSv4.0 over TCP with AUTH_SYS. Nothing else. The NFSv4.1
  session model — `EXCHANGE_ID`, `CREATE_SESSION`, `SEQUENCE`, `RECLAIM_COMPLETE`
  — is out of scope and has no variant in `transport::OpCode`, so it is
  unrepresentable rather than merely discouraged.
- **Umbra owns protocol state:** client ids, open and lock owners, stateids,
  seqids, renewal, reconnect, grace, NFSv4.0 `CLAIM_PREVIOUS` reclaim, replay
  buffers and verifier accounting. A transport supplies raw RPC/XDR and task
  primitives only. `LibnfsRawTransport` holds none of that state: stateids and
  open-owner bytes pass through it as opaque owned values inside `Nfs4Op`.
- **Protocol ownership is not writer authority.** A successful `RENEW` proves the
  NFS lease is alive. It never authorises taking over an abandoned session.
  `error::AuthorityError` is a separate domain for exactly that reason.
- **Locking:** the supervisor tracks shared and exclusive `flock` locks on virtual open
  descriptions within one run. A fork shares ownership. `LOCK_UN` or the last
  close releases the lock. The writer lease isolates the run's store. This is
  not a lock on the host file or a cross-client NFS lock: no consumer here
  issues the transport's `LOCK` or `LOCKU`. A verified copy shares its original's lock
  identity at open. Ambiguous reuse is refused. Public calls on regular
  files support shared, exclusive (even on read-only opens) and unlock,
  each with or without `LOCK_NB`. A nonblocking conflict answers
  `EWOULDBLOCK` without dropping an existing lock. A blocking call that
  would wait, an exclusive directory lock or mixed operations end the run
  with `UnsupportedCapability`. Operations 0, 4, 16 and 32 return `EBADF`
  without changing ownership. Direct kernel calls skip the wrapper and
  may see an absent high descriptor or the low reservation pipe.

<!-- memoria:section id="routed-deadline-evidence" files="Cargo.toml tests/userspace_run.rs tests/deadline_capture/**" -->
## Routed deadline evidence

CPU counters are converted from host Mach ticks to nanoseconds before classification. Immediately before sampling, a fresh process census rechecks identity, stopped state and protected ancestry. A small race window remains between this recheck and the stack reading.

The routed integration harness records process state and CPU time twice when a
run reaches its existing deadline. Capture runs in a private process group;
the caller stops it after eight seconds and bounds immediate collection at nine
seconds before continuing the existing forced cleanup. Eligible members receive
short stack samples. Stopped, unknown, workload and platform-held members are
recorded without sampling. CPU progress is a diagnostic hint, not a deadlock
verdict.

An early state record and final report are published atomically beside the case
output as `routed.capture.json`; sample files and sampler custody records share
the evidence directory. A sampler reaper continues while journal/report I/O is
blocked. The report retains the provider journal tail; fixture timestamps and
record-cost measurements describe logging, not response receipt.

The `test-deadline-capture` feature enables the diagnostic request hold and
policy, blocked-I/O and sampler-custody proofs. CI builds the provider fixture
with `UMBRA_BUILD_DEADLINE_CAPTURE=1` for the two routed hold proofs, then restores
the ordinary fixture. The capture proof uses a five-second diagnostic run bound;
ordinary C12 cases retain thirty seconds. All proof cases run explicitly in the
self-hosted routed job. These diagnostics do not identify the historical stall's
cause. Refs #338; the separate late-program cleanup defect remains tracked in
#346.
<!-- /memoria:section -->

<!-- memoria:section id="the-five-facades" files="src/transport.rs src/handle.rs src/error.rs src/replay.rs src/fake.rs" -->
## The five facades

| Facade | File | What it fixes in place |
| --- | --- | --- |
| Transport | `src/transport.rs` | COMPOUND submission, the v4.0 operation set, deadlines, bounded queues, connection epochs, fault-injection points |
| Handle | `src/handle.rs` | Byte-owned filehandles, stable object identity, open-owner sequencing |
| Error | `src/error.rs` | Four disjoint failure domains and retained-error tracking |
| Replay | `src/replay.rs` | Durable intent identity, verifier accounting, bounded buffer, backpressure |
| Fake | `src/fake.rs` | In-memory transport and replay log behind the same traits |

`src/transport/raw/` implements the transport facade against libnfs and is
compiled only under `transport-raw`; see [Raw transport](#raw-transport) below.

`src/storage.rs` holds the provider configuration and the `Storage`
implementation; `src/lib.rs` exports the provider id and the run-layout
constants. `src/state/` and the operations modules consume the facades rather
than adding to them.
<!-- /memoria:section -->

<!-- memoria:section id="protocol-state" files="src/state.rs src/state/**" -->
## Protocol state

`src/state/` is the client state machine: everything that makes raw RPC an NFSv4.0
*client*. It binds no transport of its own.

| Module | Owns |
| --- | --- |
| `state::seqid` | Owner seqids for the window before an `OpenFile` exists |
| `state::client_id` | `SETCLIENTID` then `SETCLIENTID_CONFIRM`, and the retained client verifier |
| `state::open_owner` | Owner allocation, `OPEN`, `OPEN_CONFIRM`, `CLOSE`, `OPEN_DOWNGRADE` |
| `state::lease` | `RENEW` while idle, and the connection-epoch rule |
| `state::reclaim` | `CLAIM_PREVIOUS` reclaim within a bounded grace |
| `state::verifier` | `EXCLUSIVE4` create verifiers, and WRITE/COMMIT matching |
| `state::retained_errors` | Which failures are settled, and for how long |

`state::retained_errors` means one thing by *settled*: `ErrorClass::Permanent`,
a failure that retrying the identical request cannot change. Only a settled
failure may be retained durably; a transient one — a server asking for a retry,
a lost connection, a changed write verifier, a safe stop whose whole meaning is
that the outcome is unknown — is retained volatile or not at all, and asking for
a durable record of one is refused before anything is written. A deadline is in
that group: `Retirement` proves this pump withdrew the call and says nothing
about whether the server acted on it, so `DeadlineExpired` classifies
`NeedsRecovery`, unlike the pre-dispatch `QueueFull` refusal beside it.

Three rules shape it.

1. **Ownership and confirmation constrain transitions.** A `ConfirmedClient` is reachable only
   through a `SETCLIENTID_CONFIRM` the server accepted; an `OwnerLease` is consumed
   by its OPEN attempt; `close` consumes the `OpenFile`. An unconfirmed open's
   `stateid()` refuses access through a runtime check. Seqid authority
   is not duplicable either: `OwnerSequence`, `OwnerLease` and `LockOwnerLease`
   implement neither `Clone` nor `Copy`, because a copy is a second claim on one
   owner's counter — two copies would issue the same seqid, and poisoning one
   would leave the other usable.
2. **Nothing advances further than the server proved.** A server answer resolves
   the seqid by the RFC 7530 section 9.1.7 rule and leaves the owner reusable. An
   answer that never arrived poisons the owner instead, because the seqid the
   server observed cannot be inferred from silence. The cost is one retired owner
   name per lost reply.
3. **Renewal is not authority.** `LeaseClock::takeover_by_timeout` always returns
   `AuthorityError::TakeoverRefused`. An expired lease means this client's own
   state may be gone; it is never evidence that another session terminated.

An OPEN that the server committed is released rather than dropped, on both paths
that can decide it is unusable: an identity lookup that fails after the OPEN, and
a `CLAIM_PREVIOUS` reclaim that comes back naming a different object. Dropping an
`OpenFile` sends nothing — CLOSE is a wire operation `state::open_owner::close`
dispatches — and a client that goes on renewing its lease is the reason that
state would otherwise survive. `OPEN_CONFIRM` runs first where the server asked
for it, because its reply carries the stateid the CLOSE must present. Neither
cleanup changes the answer: an unproven identity is still abandoned with the
owner burned, and a reclaim mismatch is still surrendered as `IdentityChanged`
with any cleanup failure retained beside it.

`OPEN_DOWNGRADE` is a partial seam. `state::open_owner::downgrade_with` owns the
seqid and the share-bit narrowing and takes the wire step as a closure, because
`transport::Nfs4Op` has no `OpenDowngrade` variant to submit. The state transition
is implemented and tested; the operation cannot yet be put on the wire.

### Safe-wrapper invariants

The crate denies `unsafe_code`. `src/transport/raw/` is the single module that
lifts the lint, under a `#![allow(unsafe_code)]` carrying the reason, so the FFI
stays visible in review rather than diffused through the crate.

Two hazards are closed by types rather than by convention:

1. **Nothing borrows across the seam.** A `FileHandle` owns its bytes and a
   `CompoundReply` owns its result bytes, so no reply can alias a caller's freed
   buffer. Ordering that a borrow lifetime would have expressed is carried by
   ownership instead: an `OpenFile` holds an `Arc<SessionCore>`, so a session core
   cannot be dropped while open state derived from it is alive. Closing a session
   makes surviving handles report `IdentityUnproven`, not undefined behaviour.
2. **A deadline cannot be reported without a cancellation.**
   `TransportError::DeadlineExpired` holds a `Retirement`, whose constructor is
   crate-private and reachable only through `RawTransport::cancel`. An
   implementation cannot report a timeout for a call it did not first withdraw
   from the pump. Calls are registered under an integer `CallToken` resolved
   through a pump-owned registry, so a completion for a retired call finds nothing
   instead of dereferencing freed memory.

`OpenFile::sequence` returns a `SequencedOp` guard holding the open-owner's lock,
which makes two concurrent sequenced operations for one owner impossible. The
guard must be resolved: `commit` advances the seqid, `abort` applies the RFC 7530
section 9.1.7 rule about which failures hold it, and both an explicit `abandon`
and an unresolved drop poison the sequence so the next caller is told to recover
rather than silently desynchronising. `OpenFile::next_seqid` reads the same
counter without creating a guard, so inspecting an owner cannot poison it.
<!-- /memoria:section -->

<!-- memoria:section id="operations" files="src/ops.rs src/crud.rs src/anchor.rs src/capability.rs src/identity.rs src/pages.rs src/namespace/**" guidance="../../docs/guides/reviewing-provider-ops.md" -->
## Operations

`src/ops.rs` is the operations surface: one typed `Storage` primitive in, one
typed response out. Every request ends in the typed response, a refusal naming a
capability this provider will not offer, or a refusal naming the node that owes
the wiring — never a success it did not perform.

| Module | Owns |
| --- | --- |
| `anchor` | The `run`, `root`, `control` and `.provider` anchors, containment-checked path resolution, and the session-bound `StorageHandle` mint |
| `identity` | `(fsid, fileid)` as stable object identity, its mapping to `ObjectId`, and the `PinnedObject` every operation addresses |
| `pages` | Bounded `READDIR` paging, cookie-verifier continuity, and the noise filter |
| `crud` | `OPEN` dispositions, reads, writes, and the WRITE/COMMIT verifier flow |
| `namespace` | The typed seam for `REMOVE`, `RENAME`, `CREATE` and `SETATTR` |
| `capability` | The capability matrix, and the error each verdict produces |

Four rules shape it.

1. **An anchor is a handle, never a path.** A userspace client has no mount root
   and no host path, so every `RuntimeDirectoryBinding::physical_path` is `None`.
   A fabricated one would name a path no `open` could use.
2. **Identity is the `(fsid, fileid)` pair, never the name and never the
   filehandle bytes.** An `OpenObject` records the name it was opened under for
   diagnostics and never re-resolves it. A rename therefore cannot retarget it, a
   pathname replacement leaves it on the original object while a fresh lookup
   finds the replacement, and an object whose last name is gone stays readable
   through the open until `CLOSE`.
3. **Escaping an anchor is unrepresentable, not merely checked.** `StoragePath`
   refuses empty, `.` and `..` components; `ComponentName` refuses those again
   along with `/` and NUL; and every intermediate component must resolve to a
   directory, so a server-side symlink stops the walk instead of being followed.
   Path bytes are not containment on their own: the walk also pins the server
   filesystem. `RunAnchors::open` records the `fsid` of the resolved export — the
   pseudo-root to configured-export transition is the one deliberate crossing —
   and every descent below it, including the final component of a resolved path,
   must report that same `fsid`. A `LOOKUP` into a nested exported filesystem
   returns an ordinary directory that no byte check and no symlink check can see,
   so it is refused on its own terms.
4. **A page is bounded at every level.** One `List` issues at most
   `pages::MAX_SERVER_PAGES` `READDIR` operations, each capped by `max_count`,
   and returns at most the requested limit; nothing accumulates a whole
   directory. The *allocation* is bounded independently of the caller's limit: a
   limit is a request, not a measurement of the directory, so reserving for it
   made a three-entry listing cost whatever number was asked for. The initial
   reservation is the smallest of the limit, what those server pages could
   physically carry, and a fixed ceiling; the vector still grows if more arrives. A changed `cookieverf` invalidates outstanding cursors explicitly
   rather than restarting silently or answering from a cached snapshot. The
   invalidation keeps the server's own diagnosis: a `NFS4ERR_BAD_COOKIE` is
   reported as an invalidated cursor *and* carries the original status number and
   failing operation, so a caller can tell why enumeration restarted. Absence and
   failure stay distinct throughout — a `.provider` lookup answered `NFS4ERR_IO`
   is that failure, not a run without a private directory.

Creating a file applies the mode that was requested. The provider supplies a
create verifier for every keyed operation, so a create is `EXCLUSIVE4`, which
carries that verifier in the field `GUARDED4` uses for initial attributes. The
attributes therefore follow in a `SETATTR`, whose returned attrset is checked
before the create reports success; a `SETATTR` failure is surfaced with its
partial effect rather than undone by removing a name another writer may own.

The verifier is derived from the operation id by mixing both halves of it through
MurmurHash3's `fmix64`, with fixed published constants rather than a hasher whose
algorithm may change between compiler releases. It is deterministic, which is
what lets a replayed create be recognised without consulting storage, and it is
**not** unique: 2^128 identities cannot map injectively onto 2^64 verifiers, so
what the module states is a collision probability of about 2^-64 for two random
ids. The earlier fold XORed paired bytes of the two halves together, which made
whole families of ids collide by construction — operation ids `1` and `1 << 64`
derived the same verifier, and an `EXCLUSIVE4` replay treats an equal verifier as
the same create. `CreateVerifierLedger` retains a key's verifier once it has been
used and `authority_recovery` persists that ledger, so a create whose verifier
reached durable storage replays exactly; one interrupted before that presents the
new derivation, is answered `NFS4ERR_EXIST`, and stops as a safe give-up rather
than adopting an object.

A `WriteAt` records a durable intent through the replay facade before dispatch,
reports the count and stability the server actually reached rather than the ones
requested, and writes `UNSTABLE`. An unstable write is durable only once a
`COMMIT` returns the verifier the `WRITE` did; a changed verifier is
`ReplayError::VerifierChanged`, meaning the bytes must be rewritten from the
retained payload. The write itself issues no receipt and makes no aggregate
claim; `flush` is what reads this settled evidence and certifies the run-scoped
barrier its receipt carries.

Successful uninterrupted `WriteAt` calls release their transient replay entry
only after matched COMMIT, durable exact retry settlement and barrier accounting.
The durable journal still answers retries, including after the target changes.
Retirement errors preserve the successful response and a pending transfer proof;
same-key retry attempts cleanup, and fresh mutations refuse before writing an
intent while cleanup fails. Pending maintenance belongs to the original run and
cache, survives close/open, and does not itself prevent flush or writer release.
Replacing the connection's cache ends that cache's maintenance lifecycle.

The default 64-record / 4-MiB budget is unchanged. Uninterrupted successes from an
empty cache retain at most one entry, bounded by the accepted write size. Direct
facade callers retain their explicit admission backpressure. Writes ending in
known server errors, recovered successes after interrupted settlement, and reuse
after unresolved old-run failures remain outside this bound (open issue #196).
No age or inactivity limit is introduced.

Same-authority retry is distinct from writer succession. A new provider opening
a released run advances the writer epoch: the original request is refused as
`LeaseLost`, while replacing its epoch makes it a different durable request and
is refused as `InvalidInput`. The stored answer and bytes remain intact; this
does not qualify successful retry-result retrieval across writer epochs.

### Capabilities

`capability::CONTRACT_SURFACE` is the single source of truth for what each
`Storage` operation does, and `capability::OUT_OF_SURFACE` records a verdict for
the syscall-matrix entries no contract operation maps to. Three verdicts:

- **Supported**, implemented here and exercised by this crate's tests: `Lookup`,
  `Stat`, `List`, `ReadAt`, `WriteAt`, `Create` of a file or a directory,
  `CreateParents`, `Unlink`, `RemoveDirectory`, `Rename`, `SetMetadata` and
  `Truncate`.
- **Unsupported**, answered with `ErrorKind::UnsupportedCapability`: hard links;
  logical symlinks and `ReadLink`, which are overlay-owned; extended attributes;
  whiteouts; `AtomicSwap`; and `RenameMode::NoReplace`, because NFSv4.0 `RENAME`
  always replaces and no v4.0 operation makes "only if the destination is absent"
  atomic. Probing the destination first and renaming second is the
  check-then-rename the syscall matrix prohibits: another client can create the
  destination between the two round trips, and a probe that fails for any reason
  other than `NFS4ERR_NOENT` says nothing about what is there. It is refused in
  preflight, with the other unsupported operations, so it leaves no journal
  record behind; the capability table classifies by operation and cannot express
  an unsupported submode on its own. `RenameMode::Replace` is supported and
  unaffected. `OUT_OF_SURFACE` adds file-backed `mmap`, ACLs,
  `flock`, and — out of scope by the syscall matrix's notifications decision —
  `kqueue`/`kevent` with `EVFILT_VNODE` and FSEvents. Nothing in this crate
  registers, delivers or emulates a file-change notification.
- **Deferred**, answered with `ErrorKind::NotImplemented` naming the owner:
  `CopyUp`, which needs a base-materialisation seam that lives above storage.

`flush` is wired. It is a zero-I/O completeness barrier over the run's
already-committed writes: as of the call, under the current writer epoch, every
mutation in scope is settled and verifier-matched and none is outstanding,
indeterminate or latched-failed. It re-COMMITs nothing — a matched-verifier
`COMMIT` already placed those bytes on the server's stable storage — so it adds
the aggregate the per-write path cannot, not a new persistence mechanism, and it
returns a receipt at the run's qualified durability. The receipt inherits
`capabilities().durability` rather than asserting a constant, so a run whose
boundary was not qualified receives `Durability::Local`; a latched write failure returns the original error verbatim, an unsettled call is
indeterminate, a `Data` or `DataAndMetadata` scope is certified only when every
named object carries settled ledger evidence and is refused when any of them is
missing or still outstanding — an object the run never recorded is refused rather
than certified as a vacuous `Ok` — and no run open is `InvalidState`. A request naming a run other than the one this provider
holds is refused as `InvalidInput`, exactly as `execute` refuses it — a receipt
is issued only to the run that asked for it. An `UNSTABLE` write whose `COMMIT`
failed leaves an unresolved-recovery obligation whatever the server's status
mapped to, so the barrier reports it as indeterminate rather than certifying
bytes no `COMMIT` ever proved.

Known recovery limitation (#294): if the durable success record persists but
its reply is lost, a same-key retry returns that result without reconstructing
barrier ledger evidence. The transient entry remains retained. After the retry
discharges the effect obligation, `EntireRun` and empty object scopes may return
receipts omitting that write. A nonempty object scope refuses only when the
object has no ledger entry. If an earlier write already established an entry,
`Data` or `DataAndMetadata` may return a receipt that omits the later recovered
write as well (#294).
The earlier matched COMMIT still proves the bytes durable. This receipt-evidence
gap is characterized separately and is not repaired by replay retirement.

The live fork, spawn and exec retirement cases write 80 six-byte records before
and 80 after each boundary. Their witness for accumulation is the unchanged
64-record budget, alongside exact bytes, completion and writer release. The
exact one-entry high-water bound is asserted separately by provider tests.

Namespace mutation — `Unlink`, `RemoveDirectory`, `Rename`, `Create` of a
directory, `CreateParents`, `SetMetadata`, `Truncate` — was deferred while the
frozen `transport::Nfs4Op` carried no argument variant for `REMOVE`, `RENAME`,
`CREATE` or `SETATTR`, even though `transport::OpCode` enumerated all four. The
authorised contracts hotfix at `m1_integrate` added those variants plus the
`SAVEFH` a RENAME needs to name its source directory, and
`namespace::dispatch::TransportDispatcher` binds them. A request that carries no
dispatcher — because it holds no writer authority — still receives
`NotImplemented` naming the missing binding, never a fabricated success.

`namespace::apply` enforces one rule whoever dispatches: a rename moves a name,
not an object, so an outcome reporting an identity other than the one the caller
pinned is refused rather than believed. `TransportDispatcher` takes the transport
per call rather than owning one, so a mutation provably travels on the session's
own connection instead of a second one whose epoch authorised nothing.

Three things the dispatcher refuses rather than absorbs:

- **An unlink whose target type the server did not report.** The probe exists to
  prove what a name resolves to, and a reply with no `FATTR4_TYPE` proves
  nothing. `RemoveKind::File` still covers a regular file *and* a logical-symlink
  name, so the refusal is about absent evidence and not about narrowing the kinds
  the contract supports.
- **A removal it cannot show removed the object the caller pinned.** REMOVE is a
  pathname operation and a name is not an object: another client can replace the
  name between the probe and the unlink. No COMPOUND can close that window —
  [RFC 7530 §14.2](https://www.rfc-editor.org/rfc/rfc7530.html#section-14.2)
  guarantees order but not atomicity, so a VERIFY guard would be an atomicity
  claim v4.0 cannot make — but the server can say whether its directory moved.
  The parent's `FATTR4_CHANGE` is captured before the probe and compared against
  the REMOVE's own atomic `cinfo.before`; equal means nothing happened in that
  directory across the window. Anything else stops the run
  `BLOCKED_RECOVERABLE`, because the REMOVE *succeeded* — a name really is gone,
  re-running would unlink whatever holds it next, and there is nothing to roll
  back. A server that never reports atomic change info therefore makes every
  pinned unlink uncertain, which is the conservative direction.
- **A metadata update whose timestamp cannot be represented.** An out-of-range
  time used to be dropped, which left a mixed mode-and-time update applying the
  mode and reporting `AttributesSet`: a partial effect reported as a whole one.
  The conversion is fallible and refuses before any SETATTR reaches the wire.
  Pre-epoch times still floor their seconds and carry a positive remainder,
  because `nfstime4.nseconds` is unsigned.
<!-- /memoria:section -->

<!-- memoria:section id="raw-transport" files="src/transport/** src/pdu.rs" -->
## Raw transport

`transport::raw::LibnfsRawTransport` implements `RawTransport` over
[libnfs](https://github.com/sahlberg/libnfs), pinned in `libnfs.pin`. It is
transport only: it holds no client id, seqid, lease or reclaim state.

`build.rs` does three things, all of them scope enforcement rather than
convenience, and it does nothing at all unless the feature is enabled:

1. **Pins the dependency.** The libnfs checkout is rejected unless it is at the
   commit `libnfs.pin` names, so the generated ABI cannot drift silently. The
   checkout is expected at `third_party/libnfs`, or wherever `UMBRA_LIBNFS_SRC`
   points.
2. **Allowlists the ABI.** Only the public raw RPC, XDR and task primitives are
   generated. `libnfs.h` is parsed because `libnfs-raw.h` needs its `rpc_cb`
   typedef, but no managed-lifecycle symbol is emitted.
3. **Proves the allowlist held.** The generated file is scanned afterwards and
   the build fails if any `nfs_*` entry point or `nfs_context` reached it. An
   allowlist passed to a generator is a statement of intent; the scan is a
   statement about the artefact.

It runs again when something in the libnfs checkout changes, or when the checkout
moves to another commit, so an edited C source is compiled and a moved checkout
meets the pin check again. A repeated build with no change does not compile the
crate; the self-hosted routed job checks that. `build.rs` therefore must not
report a file it writes itself to cargo.

The audited spike’s transport hazards are closed by construction:

- **libnfs never receives the address of a Rust value.** `private_data` is a
  `u64` call id resolved against a registry, so a late or duplicated completion
  for a retired call finds no entry instead of dereferencing freed memory.
- **Argument memory is heap-owned for the whole dispatch.** `rpc_nfs4_write_task`
  references the WRITE payload from the PDU's iovector rather than copying it, so
  a `CallArena` owns every buffer C can reach until the call completes or is
  proven withdrawn. `rpc_cancel_pdu` dereferences the PDU it is given before
  checking that libnfs still owns it, so the pointer is reachable exactly once,
  through `Dispatch::take_for_cancel`.
- **A connection failure frees every outstanding PDU, not just one.** Reachable
  once is not enough on its own: when `rpc_service` returns a negative value,
  `rpc_reconnect_requeue` has already errored every outstanding call and freed
  each PDU, so every pointer the wrapper holds is dangling at once. `pdu`
  counts those connection-wide disposals, each `CallSlot` records the generation
  it was queued in, and retirement makes a stale slot's pointer unreachable
  instead of cancelling it. The rule lives in `src/pdu.rs` rather than behind the
  `transport-raw` feature so it is compiled and tested in a default build.
- **Every service return is reconciled before any cancellation.** The same
  requeue path calls each outstanding completion on its way out, so a connection
  failure can carry a settled answer. The pump consults the completion registry
  on every return, including the failure paths, rather than reporting
  `Disconnected` over a completion that had already arrived.
- **The lifetime rule is asserted, not just stated.** `CallArena` counts its live
  instances, so a harness can observe the *ordering* of C-side disposal against
  Rust-side release — the ordering a use-after-free inverts. The `r3_004_*` tests
  in `src/transport/raw/mod.rs` queue a real specialized READ against a live
  server and drive it through a local poll failure and a real `rpc_disconnect`,
  asserting the arena is still alive when C is told to dispose, that retirement
  never cancels the freed PDU, that no stale registration remains, and that the
  arena is released exactly once afterwards. A third case pins that an ordinary
  completed call does release its arena, so the others cannot pass by arenas
  never dropping. ASan was not used: the workspace pins stable Rust and
  `-Zsanitizer=address` is nightly-only.
- **Retirement happens on every return path.** A reply that fails to decode
  retires its registration, slot and arena before the error propagates. Leaving
  them in flight would accumulate retained slots until `max_inflight` was spent
  and every later submission was refused `QueueFull`.

Replies are copied out of libnfs's buffers inside the completion callback, so no
reply borrows C memory. They are copied with `read_unaligned`: libnfs decodes
into a ZDR bump allocator with four-byte granularity, while `nfs_resop4` and
`entry4` contain `uint64_t` fields, and a misaligned reference is undefined
behaviour in Rust even where C tolerates the same address.
<!-- /memoria:section -->

<!-- memoria:section id="joining-the-two" files="src/integration.rs" -->
## Joining the two

`integration::StateSession` is the seam where the protocol state machine and a
wire transport meet. It owns one `Box<dyn RawTransport>` and one `ProtocolState`
driven over it, and it is constructed either way:

- `StateSession::over_fake` — the in-memory shape fake, no I/O.
- `StateSession::over_libnfs` — the live libnfs transport, behind the
  `transport-raw` feature.

The state machine already consumed `&mut dyn RawTransport`, so joining the two
implementations changed no state-machine code and moved no public surface; the
session only makes the choice explicit and reports which backend answered through
`StateSession::backend`. `split` hands out both halves at once because the driver
methods need `&mut ProtocolState` and `&mut dyn RawTransport` in one call, and
`observe` expresses the epoch comparison that needs both by shared reference.

**No live transport is constructed for `Storage` in this seam.** `NfsUserspaceStorage`
runs its operations over whatever `with_facades` is given — the fake in a default
build. Where a fixture is configured, `m1_conformance.rs`, `live_state.rs` and
`fault_matrix.rs` give the provider a live `LibnfsRawTransport` instead; that live
provider acceptance — the persistence, server-restart and failure-handling cases
that qualify `Durability::Remote` — is done rather than deferred.
<!-- /memoria:section -->

<!-- memoria:section id="authority-and-recovery" files="src/authority.rs src/authority/**" -->
## Authority and recovery

`src/authority/` owns the two questions the protocol state machine deliberately
refuses: whether this session may mutate at all, and what happens when it is
interrupted. `state::lease::LeaseClock::takeover_by_timeout` and
`state::ProtocolState::takeover` both answer `TakeoverRefused` rather than
owning the question; this is where it is owned.

| Module | Owns |
| --- | --- |
| `authority::marker` | The durable ownership record, its fixed-width codec, and the `MarkerStore` seam |
| `authority::server_marker` | That store on the server, over the frozen transport facade |
| `authority::admission` | Acquire, deny, cooperatively release; the epoch ladder |
| `authority::journal` | Durable intent, payload and committed result over the frozen `ReplayLog` |
| `authority::outage` | The finite state machine over the failure model's five states |

The authority rules are:

1. **A held marker denies every acquirer.** Not until a lease elapses, and not
   unless the token matches — denies. No code path leads from elapsed time to
   admission, and a restarted process presenting its predecessor's token has
   proven only that it can read a file, not that the predecessor is dead. A
   crashed owner's own restart is therefore denied exactly like a stranger's and
   the run stops as `BLOCKED_RECOVERABLE` with the marker, the replay data and
   the diagnostic all retained. Every `TakeoverPolicy` other than `Refuse` is
   answered with `TakeoverRefused` before the store is touched.
2. **Release is recorded, never deleted.** The store has no `remove`, so no
   recovery path can reach for one under pressure. A graceful shutdown writes
   `AdmissionPhase::Released` in place, which is the evidence a follow-on process
   reads before acquiring at exactly one higher epoch. A release is withheld
   entirely while outstanding I/O cannot be excluded: `ReleaseOutcome::Retained`
   hands the proof back rather than publishing a handover the session cannot
   stand behind. `OutstandingIo` is derived from the calls the provider actually
   observed — a lost connection or an elapsed deadline leaves a request that may
   already have been applied — not asserted from the shape of the dispatch loop.

   A release whose write fails is reconciled against the marker rather than
   assumed not to have landed. If the marker reads `Released` at this session's
   epoch the write did land and only its reply was lost; if it still reads `Held`
   by this session the release provably did not happen and the proof is handed
   back; anything else is `ReleaseOutcome::Uncertain`, which consumes the proof.
   Reviving authority over evidence the session cannot account for is how one
   failed round trip becomes two live owners.
3. **Succession is decided by the server, not by a read.** Reading a released
   marker and overwriting it is two round trips, so two contenders can both read
   the release and both write themselves in. `MarkerStore::claim_succession`
   serialises it: a `GUARDED4` create of the epoch's claim name means the loser is
   told `NFS4ERR_EXIST` by the server rather than by a local guess. Claims are
   durable evidence of which contender took which epoch and are never deleted, so
   a run that has been succeeded carries one `writer.lock.claim.<epoch>` per
   handover alongside the untouched predecessor evidence.
4. **Nothing dispatches before its intent is durable.** `DispatchTicket` has no
   public constructor; the only way to get one is `MutationJournal::begin`
   returning `Acknowledged::Dispatch`, which happens after the intent, the
   payload and the authorising epoch have reached the log. Backpressure is
   applied before that admit, so an exhausted buffer refuses the mutation instead
   of letting it reach the wire with nowhere to record its outcome.
5. **A stop is terminal, and the first error is latched.** `OutageMachine`
   answers with its existing state as soon as that state `is_terminal` —
   `BlockedRecoverable`, `Corrupted` or `FailedTracee` — before a later window
   can decide anything. Each window is decided on its own evidence with no memory
   of where the run stopped, so without that guard a `Corrupted` run went back to
   `Running` on the next `StaleFilehandle` whose identity happened to prove. A
   stopped machine counts no further attempts and records no later window's
   deferral; only building a new machine reopens it, which is the operator
   intervention the state is for. Within a window that is still live, the failure
   that opened it is kept in a frozen `RetainedError` and later attempts are
   counted without replacing it, so an `NFS4ERR_NOSPC` is still 28 after three
   reconnects. A
   digest-only payload is `PayloadMissing` rather than reconstructed bytes, and a
   namespace intent whose reply was lost is `Indeterminate` rather than a guess:
   its record carries a name, not the before/after proof the failure model
   requires.

`AdmissionMarker` decodes two encodings and produces one. The 16-byte legacy
lock the mounted adapter writes — the one `tests/goldens/writer-lock.bin` pins —
reads as *held* by an unnamed writer, never as released, because absence of a
phase is not evidence of a release. Records this provider writes are a
fixed-width extended encoding, so every overwrite is total: a shorter record
written over a longer one would leave the old tail readable and the next reader
would decode a chimera. `SETATTR` exists on the wire now, so truncation is
available in principle, but a fixed width needs no truncation to be correct and
narrowing the record would reopen a case that is currently unrepresentable.

`ServerMarkerStore` is the one place an operation is expressed here rather than
left to the operations node, because the failure model requires *server-atomic*
admission and that atomicity is an authority requirement. It uses `OPEN` with
`GUARDED4`, not `EXCLUSIVE4`: an exclusive create is designed to let a replay
with the same verifier succeed again, which is right for a retried create and
wrong for admission, where the second session must be told the name exists. It
is four calls on two names and nothing else — the marker, and the per-epoch
succession claim that serialises a cooperative handover — with no path
resolution, no anchoring and no capability. `session::Session` binds it into
`Storage`.

**Split brain and hard partition are not implemented here.** Two hosts holding
conflicting valid ownership evidence needs a fence receipt and a cutoff before a
winner may be selected. `CrashWindow::SplitBrain` and `CrashWindow::HardPartition`
stop *both* sides and record `Deferral::M3Fencing`; `CrashWindow::ServerPowerLoss`
records `Deferral::M3Qualification`. An increasing epoch is not a fence and
nothing here pretends otherwise.
<!-- /memoria:section -->

<!-- memoria:section id="configuration-and-registration" files="src/lib.rs src/main.rs src/storage.rs" guidance="../../docs/guides/reviewing-provider-binary.md" -->
## Configuration and registration

See [provider lifecycle](../../docs/providers.md) for installation, registration
and cleanup.

`NfsUserspaceConfig` carries the server host and port, a server-relative `export`
and `run_parent`, the two anchor components, and a per-COMPOUND deadline. Export
and run parent are validated with the storage contract's own path rule, so neither
can be absolute or contain `.` or `..`. There is no mount root and no host path.

Options are the JSON encoding of that struct, carried as descriptor option bytes.
`provider.json` is an installation template; `tests/provider_template.rs` checks it
decodes as a storage descriptor for id `nfs-userspace` and that its options
validate. A userspace client has no kernel-visible run root, so this provider
supplies opaque session-bound handles and no `physical_path`. `umbra run` selects
it through the **routed** path described below, not by rewriting syscall
operands: there is no path for an operand to be rewritten *to*.

`open_run` establishes a client incarnation, resolves or creates the run's
anchors over the bound transport, acquires product admission, and only then
publishes a binding whose advertised `max_io_bytes` and `max_directory_entries`
come from that transport's own limits. `durability` is derived per run, and a
satisfied `flush` returns that same level, so the provider never advertises less
than it delivers and never more than it proved. It is `Durability::Remote` only
when both gates held for that `open_run` — the bound transport declared
`PersistenceBoundary::RemoteServer`, and a synthetic `WRITE`/`COMMIT`
verifier-compare probe succeeded against the run's own `.provider` — and
`Durability::Local` otherwise, including on a read-only run, on a transport that
declares nothing, and when the probe did not succeed. `Fencing::ReadOnly` stays: no independent
termination verifier exists, and the barrier says nothing about fencing. The
binding includes the `features` names `ownership-fidelity-v1` and
`timestamp-fidelity-v1`. A validated live binding also carries `userspace-nfsv4-v1`
and `experimental-userspace-routing-v1` from the transport probe. The ownership
and timestamp claims are corroborated by the
same two places: `SetMetadata` is `Support::Supported` in the capability table,
and `NamespaceMutation::SetAttributes` maps `update.uid`/`update.gid` onto
`FATTR4_OWNER`/`FATTR4_OWNER_GROUP` as stringified numeric ids and
`update.accessed_nanos`/`update.modified_nanos` onto
`FATTR4_TIME_ACCESS_SET`/`FATTR4_TIME_MODIFY_SET`, which is what those two names
claim. The timestamp name is the one **this** provider carries and the other
three storage backends deliberately do not: they refuse a timestamp update
outright, so the overlay requires the name before it issues one at all, and a
`utimensat` on a backend without it is refused to the tracee at `resolve`
instead of stopping the run from inside `prepare`. It is advertised on an *open* run only, never on the
unbound capabilities, for the same reason the limits are zero there: without a
bound transport there is nothing qualified to claim.

`OpenRunIntent::CreateNew` writes the run directory, both
contract anchors, `.provider/`, `.provider/retries/`, `.provider/epoch` and
`.provider/manifest` with the mounted adapter's names, modes and encodings. It
does not create the export or run-parent directories: those are deployment
configuration, and creating a missing one would silently relocate every run.

The `StoragePolicy` is enforced rather than recorded. `require_kernel_shadow` and
`require_strict_remote_persistence` are **still refused** before the run is
touched: strict remote persistence is a stronger promise than the barrier `flush`
certifies — it says nothing about the export's `fsync` policy or persistence after
power loss — so leaving the refusal in place preserves a guarantee rather than
weakening one. A read-only run cannot be created, because creation is itself a
mutation, and an opened read-only run refuses mutations while still serving reads.

`OpenRunIntent::OpenExisting` reads the run's own evidence before admission.
`.provider/manifest` must decode and must name the requested run, immutable base
and format version; a manifest that is absent or malformed is refused with its
bytes left on the server, never adopted and never read as a release.
The manifest stays at revision 1. Before admission, userspace lists the retry
directory and checks each key file's prefix to avoid taking the writer lock on
an incompatible run. It repeats that check under the lock before returning the
binding, in case another writer added records before admission. A failed second
check attempts release and returns the scan error without a binding. If the
provider proves it still holds the marker, call `close_run` on that provider
before opening another run. Only that explicit close can use the retained
proof. If release is uncertain, close cannot write the marker again.
An unsupported version found during replay stops further
mutations, flush certification and clean release. An empty journal needs no marker.
A version 1 JSON record yields `ProtocolMismatch` even if the caller would use
a fresh key. There is no migration or older reader. A mounted release with an
empty journal can resume in userspace. The reverse handover remains limited:
userspace leaves its released writer marker in place, while mounted requires
exclusive creation of that name.
`.provider/epoch` supplies an epoch floor, so a run the mounted adapter released
cleanly at epoch 7 is admitted at 8 rather than restarting the ladder at 1. An
epoch file that is not eight bytes is refused rather than treated as zero, and so
is one that is absent: every run either adapter creates writes that file, so its
absence in an existing run is missing recovery evidence rather than a run that
never had a writer.

Every request is checked against the admission it claims: a mutation naming a
different run than the open one, or presenting a writer epoch other than the
admitted one, is refused before dispatch. Neither check exists upstream —
`umbra_storage::validate_request` deliberately leaves bound-run and lease checks
to the backend and only requires that some epoch is present.

All of it — the authority latch, the run binding, the read-only policy, the
capability verdict, the input bounds and the epoch — runs as one gate *before the
journal is touched*, so a request that will be refused consumes no operation id
and leaves no record behind. `Operations::preflight` holds the rules and
`Operations::execute` re-runs them, because a direct caller reaches that seam
without a provider in front of it.
<!-- /memoria:section -->

## Running a supervised command over this provider

`umbra run --registry <registry.json>` works against this backend. It reaches a
different mechanism from every other storage backend's, and the difference is
forced rather than chosen: a supervised run ordinarily services the tracee's file
operations by **rewriting** the path operand of an intercepted syscall to a
kernel-visible shadow path, and this backend has none. So the tracee's `open`,
`read`, `write` and `close` are **routed** instead — umbra services them itself,
through the overlay and this client.

### How a routed run is wired

* The storage descriptor must declare `userspace-nfsv4-v1` and
  `experimental-userspace-routing-v1`. Both are earned by `connect`'s live probe
  against the configured export; a build without `transport-raw`, or a provider
  built over the fake, advertises neither.
* The platform descriptor must declare `experimental-userspace-interpose-v1`
  alongside its usual two names. `experimental-open-rewrite-v1` is **not**
  required and must not be declared: it claims kernel-visible rewrite targets.
* `umbra run --state-dir <PATH>` names a host directory holding what a
  routed run cannot keep in its store: umbra's own journal, the single
  directory the enforcement profile grants the tracee, and local copies of mapped files. **`umbra resume` must be
  given the same value** — see *Single-host* below.
* `timeout_ms` in the registry must leave renewal headroom under the 30 s writer
  lease. The supervisor refuses anything at or above 15 s before the run starts;
  12 s is a good value for a live server.

At launch the platform loads umbra's interposer into the target image, lowers the
tracee's `RLIMIT_NOFILE` — soft *and* hard — to 4096, and breakpoints the
interposer's trap instruction. The interposer replaces libc's `open`, `read`,
`write`, `close`, `lseek`, `pread`, `pwrite`, `readv`, `writev`, `preadv`, `pwritev`,
`ftruncate`, `fsync`, `fdatasync`, `dup`, `dup2`, `mmap`, `msync`, `fcntl`, `ioctl`, `fchmod`,
`futimes`, `futimens`, `fsetattrlist`, `getcwd` and public `flock`, and the
`_nocancel` names that the system library uses for its own calls.
The supervisor handles locks on open descriptions. File operations use
the overlay's ordinary
resolve / prepare / emulate / observe / commit sequence, so a routed write is a
journaled transaction exactly like a rewritten one. Ordinary routed allocations start
at 4096, outside the kernel range. Low `dup2` targets and `F_DUPFD` copies are the exceptions.

Public `lseek` on a routed regular file supports SET, CUR and END. END uses
the current overlay size. A successful seek sets the position shared across
fork; a separate open is independent. A write beyond EOF leaves a zero-filled
gap. A negative result or invalid origin gives `EINVAL`, overflow gives
`EOVERFLOW`, and DATA and HOLE give `ENOTSUP`. Directory seek returns `EBADF`.
Creating a child can materialize a shadow of an open base directory. Its base
origin still identifies it for seek and pread; a real replacement ends the run.

Public `pread` leaves that position unchanged, including on EOF, a short read
or an error. One transfer can return at most 1,048,572 bytes. Continue at the
explicit offset plus the bytes returned. Negative offsets give `EINVAL`, a
write-only descriptor gives `EBADF`, and a directory gives `EISDIR`. An
inaccessible destination gives `EFAULT` and releases the prepared read.
Seek and pread follow a known copy-up. Losing the name or finding an unrelated
object ends the run. These claims cover public imports and the
system library's own `_nocancel` names, not raw system calls.

Public `dup` and `dup2` share the open description, including the remaining
directory entries and EOF within one process. A new descriptor clears
close-on-exec. `dup2` detaches the old target; a live self-duplication preserves
flags. A target below 4096 reserves a kernel slot with a pipe read end. Public
close drops the binding, clears alias routing and frees the slot for reuse. The
library's own `__close_nocancel` does the same. A close that does not pass
through the interposer stops the run before partial cleanup. A shell's `echo`
into a redirected file lands: its flush and its restore of stdout are both
served. Exec and spawn require every low alias that `dup2` made to be a file
marked close-on-exec. The stopped image must have closed those numbers. A failed
check ends the run. A copy made by `F_DUPFD` is different: a marked socket holds
its number, and the new image takes the copy over (#487). A number that was
closed without the library's knowledge loses its mark, and is then the program's
own. Fork keeps the aliases and their shared file position. The public wrappers
cannot intercept every libc-internal operation. No concurrent replacement
guarantee is qualified.

Opening `/dev` or `/dev/fd` as a directory follows the ordinary routed path.
Selected routed `open` and `openat` calls on devfs character devices use a
verified directory and one resolved leaf. The handoff excludes relative paths
from a directory descriptor. The controls use absolute paths, including with
`openat(AT_FDCWD, ...)`. The caller receives a native descriptor
below 4096 or a kernel error. No device write enters the shadow or journal.
A literal `/dev/fd/N` with `open` or `openat(AT_FDCWD, ...)` also uses the
kernel when N is canonical decimal and outside the routed table. Proof 1 checks
Bash process substitution, shared pipe reads and `EBADF` for a closed N. The
test client checks the workspace writes in the run's store and the harness checks
the host workspace. Routed bindings, `/dev/stdin`, leading zeros and a real
`openat` directory descriptor stop the run for this shape.
The tests read random bytes and use the null device for output, with ordinary
file writes before and after. Mount topology and device contents must stay
stable. This does not establish general shell redirection support.

### Unsupported operations

The macOS provider refuses `fchmodat` with `AT_SYMLINK_NOFOLLOW_ANY` before
constructing an overlay operation. Flags `0x800`, `0x820`, an unknown bit alone,
and combinations with that unknown bit return `UnsupportedCapability`; `0` and
`0x20` retain decoder acceptance. Decoder acceptance does not imply routed
`Chmod` support. See the [provider flag matrix](../umbra-platform-macos/README.md)
for the exact boundary and the distinction between raw calls and libc retries.
`f302_nofollow_any_enforced_refusal` first observes the raw native success on a
path without symlinks, then checks the enforced refusal and unchanged file mode
and bytes through host and effective userspace views. The separate pass-through
fixture is a native-equivalence control, not evidence of pathname chmod support.

Public `fchmod` on a routed regular file sets any mode from `0000` through
`0777` exactly, without changing the open position. The overlay discards
file type bits (`0170000`) before it records the change and asks the store
to confirm it. A non-regular file stops the run, as do special bits
(`0104755` reports `04000`). A different owner gets `EPERM`: the comparison
uses the owner reported by routed `fstat` and the supervisor's effective uid.
It assumes the child keeps that uid. As with `write`, the descriptor's name
is resolved again. Unlinking and recreating the file can redirect the change
to the replacement. Copy-up can still widen the initial mode before `fchmod`.
The provider opens the object again for later transfers. Continued I/O
through an already open descriptor after dropping owner access (for example
with mode `0000`) is unverified.

The entries distinguish explicit refusals, kernel-bare calls and operations
whose post-effect checks can stop the run. Read this before assuming an
operation is covered; adding one to the interposer is not sufficient, because
umbra must be able to represent it too.

| Operation | Disposition |
| --- | --- |
| **A syscall the tracee issues from memory it wrote itself** | **Not mediated, and not mediable by this architecture.** Measured: a process can allocate memory, write `svc #0x80` into it, flip the page to `r-x` with no entitlement, and execute it. umbra breakpoints `svc` sites in the main image and in its own interposer, so an instruction at neither site is never trapped — under interposition and under syscall-breakpoint tracing alike. What fail-closes host file writes is the **kernel-enforced Seatbelt profile** installed before the target's first instruction, not the interception. Closing this needs kernel-assisted whole-process syscall filtering, which is outside the accepted setup. |
| File mappings | Regular files map natively, private and shared, with the kernel's own errno for a call that is not valid, except for some executable forms at the hard descriptor limit. Stores through a shared mapping are seen by reads and mappings of the same run at once, and reach the export at `msync`, a sync of the file or the end of the run. A run whose recorded mapped files were not settled is refused at reopen, naming each file and its kept local copy; nothing is restored automatically. A shared mapping of an unchanged host file, made through a descriptor that cannot write, shows outside writes until the file gets a local copy. Named refusals: a shared writable mapping, or a first change under a shared mapping, of a file with several names (#685); a first change of a mapped file over 4 GiB or whose pages do not stay in memory; a local volume without room for the copy (a plain private read is still served); at the hard descriptor limit, an executable form unless the kernel answers it with `EINVAL` or `EACCES` whatever code the program may run; a file whose name went or shows another file; shared access that can write when its record cannot be kept. A load past the last page ends the run (#684). Only regular files the run routes: mounted and local modes are unchanged. Anonymous mappings pass through (`slate_c13_05_anonymous_mapping`). |
| `unlinkat` of a shadow object | **A routed run cannot complete server-side unlink successfully against a server that does not report atomic `change_info4` for REMOVE: the server name is deleted, then the provider stops.** Measured against the Ganesha fixture, with the descriptor open *and* after closing it: `LeaseLost during namespace.remove: authority: object identity unproven: BLOCKED_RECOVERABLE: the REMOVE of <name> succeeded, but the server did not report atomic change info`, the run left recovery-required, and the writer release withheld. This is **this provider's own authority layer**, pre-existing and unrelated to routing — the same refusal a non-routed caller of `unlink` meets. Removing a base-only file through an overlay whiteout does not issue this REMOVE and can succeed; that is the path used by the descriptor metadata lifetime control. |
| `rename` on an object **this run created or copied up** | Refused with **`ENOTSUP`** (`Errno(45)`), visibly, and the run survives. `rewrite` needs a kernel path this backend does not have, so `resolve` answers the tracee instead — see the “Intercepted path operations requiring a kernel rewrite target on an object this run created or copied up” row. |
| Descriptor byte I/O after its **name stops resolving** | Routed reads can reuse a successful name walk until a possible mutation. Only the immediately following sequential read on the same open can also reuse the absence of a store copy and hiding markers. Base bytes are read fresh. Walking again can return `ENOENT`; retaining an open description does not supply handle-based storage I/O. Close uses the binding and `F_GETFD` reads only the live descriptor table. Filesystem metadata is different: `fstatfs` uses the immutable filesystem binding captured at open and remains valid after a successful routed unlink. This metadata lifetime does not establish byte-I/O lifetime. |
| **Intercepted path operations requiring a kernel rewrite target on an object this run created or copied up** — `fstatat`, `faccessat` with a read, write or execute bit, `renameat`, `fchownat` | Refused with **`ENOTSUP`** (`Errno(45)` — Darwin's value; routing exists on Darwin only). `rewrite` would have to name a kernel path this backend does not have, so `resolve` answers the tracee instead of stopping the run. Path stat and access checks on ordinary host-only files and directories still use the base path. Routed ownership changes and renames never rewrite to that path. This is a visible refusal, not a supported operation: `create a file then stat it` is what `cp`, `install` and both the Rust and Go standard libraries do, and on a routed run it fails. Routing these properly means answering `Stat`/`Access` through an ABI encoder the way **`Fstat`** already is — the engine resolves the metadata, the ABI encodes it — and that routing deliberately did **not** widen this row: an `fstat` names a descriptor, so it never reaches path resolution. Path `Stat` and permission checks on stored files and directories still give `ENOTSUP`. For a symbolic link itself (a check that does not follow it), the engine answers access checks with 0 even with permission bits. A stat needs a stat encoder, which no product code installs, so by the source such a stat ends the run; this is not measured. A bare existence check (`F_OK`) on a stored file or directory, including `/`, returns 0 for either flag value; a missing name gives `ENOENT`. The `routed_exists_*` tests check these existence and permission answers on files and directories. They omit folders without search permission: the walk can answer 0 when leaving such a folder through `.` or `..`, where macOS gives `EACCES`. `ReadLink` is answered separately: both syscall forms return the logical target in the program's bound buffer, truncated to capacity without a NUL. A non-symlink answers EINVAL and the run continues. The routed readlink tests assert target bytes, returned length and run completion. |
| `openat` | **Routed, via the syscall path** -- not in the `EBADF` class. `__openat` is still breakpointed and syscall 463 is still admitted, so it resolves through the same routed-`Open` arm the interposer's `open` reaches, and returns a virtual descriptor for ordinary routed opens. The devfs handoff described above is an exception: `openat(AT_FDCWD, "/dev/null", ...)` returns a native descriptor below 4096. Measured: exit 0, host destination absent. **`openat` with a *virtual* dirfd is served too**, and this row previously said the opposite: measured, `fd=4096` -> `openat` -> `fd=4097`, a second virtual descriptor. The engine has a complete `DirRef::Fd` resolver -- anchor lookup, directory check, object-identity re-check -- and `__openat`(463)/`__openat_nocancel`(464) are `TRACED_STUBS` rows, so the ordinary routed open never reaches the kernel, which would answer `EBADF` for a virtual number. Pinned by the no-follow walk cases in `userspace_run.rs`: three of them -- `safe-path`, `symlink-in-parent` and `symlink-leaf-follow` -- compose a routed directory open with an `openat` relative to the virtual descriptor it returned, and go on to read the leaf's metadata through it. A fourth, `symlink-leaf`, is refused *at* that `openat`, but by `O_NOFOLLOW` on a symlink leaf -- not by this row's descriptor fence -- and since [#167](https://github.com/invakid404/umbra/issues/167) that refusal is **answered rather than raised**: the routed-`Open` arm returns `Ok(ResolvedAction::Deny(Errno(62)))` in `crates/umbra-overlay/src/engine.rs`, so the tracee gets `ELOOP`(62) and the run continues to the fixture's own stage-(b) exit. The refusal is decided at the `openat` itself, after `resolve_path_follow` and `lookup` have already returned, from the resolved final object's `stat.kind` -- not during the walk. The fifth, `flagscan`, issues no `openat` at all: it scans the directory open's admitted flag set. |
| `fstat` | **Routed, via the syscall path**, and listed separately because it was the first *descriptor-relative* call served. `fstat`(339)/`__fstat`(189) are breakpointed libc stubs, resolved against the descriptor's logical object and answered with an emulated `struct stat`. Every `fstat` in the process traps, including libSystem's own on kernel descriptors, so the supervisor applies the descriptor fence before resolving: below the floor, only descriptors without a routed binding pass through to the kernel. For a low `dup2` alias such as fd 1, the supervisor emulates `fstat` for the routed file, not the reserved pipe. `touch` needs this -- without it the file was created and the utility still exited 1 with `Bad file descriptor`. |
| `ftruncate`, `fsync`, `fdatasync`, `pwrite`, `readv`, `writev`, `preadv`, `pwritev`, `futimes`, `futimens`, `fsetattrlist` with times | **Routed** (#610), for public imports and for the names the system library uses for its own calls (`__write_nocancel` and the like), so C stdio's flush lands (#127). `readv` and `writev` are one call each and move the position once; `preadv` and `pwritev` keep it. A count above 2147483647 gives `EINVAL`. A plain `write` still answers at most one storage transfer; `pwrite`, `writev`, `pwritev` and every append write are whole. `fsync` answers 0 only when the store reports the bytes as durable. `fsetattrlist` with another attribute, another option bit or a buffer size that does not match the requested times ends the run, and the refusal names the descriptor. For an attribute it names the fields and the two times that Umbra translates in this call; for an option it names the options and the two bits that are served; for a buffer it names both sizes. An attribute list or a time buffer that cannot be read answers `EFAULT`. |
| A file's access time | **Not shown** (#676). `fstat` answers the modification time for it. `utimensat` and `futimens` (with `UTIME_OMIT` for one of the two), and `setattrlistat` and `fsetattrlist` with one time, can set one time alone. On a file that only the host has, a modification time that the call leaves out stays the host file's. An access time that it leaves out is lost: the store has the time of the copying, and `fstat` shows the modification time. `futimes` always sets both. `utimes`, and `setattrlist` with a path, are not served: they answer `EPERM` and change nothing. |
| `fcntl` on a routed descriptor | `F_GETFD`, `F_SETFD`, `F_GETFL`, `F_SETFL`, `F_DUPFD`, `F_DUPFD_CLOEXEC`, `F_FULLFSYNC`, `F_BARRIERFSYNC`, `F_GETPATH` and `F_GETLK` are served. `F_DUPFD` takes the lowest free kernel number at or above its argument. `open` and `dup` give numbers from 4096 up, so the two together can leave other numbers free than natively (#678). `F_GETFL` does not show the lock flags of an open (#675). Other commands reach the kernel: on a high number they get `EBADF` and the run survives, as `F_SETLK` does (`slate_c13_03`). |
| Public `flock` and Rust `File::try_lock` | Shared and exclusive locks follow the open description within the run. Duplicates and inherited descriptors share ownership. See Locking above. |
| Directory reads (`getattrlistbulk`) | **Routed, via the syscall path** — no longer in the `EBADF` class, and the routed `open` of a directory is no longer refused. `getattrlistbulk`(461) is a breakpointed libc stub, resolved against the descriptor's logical object and answered from the overlay's shadow-merged view with encoded native records. Like `fstat`, every one of them traps — including any on a kernel descriptor — so the supervisor applies the descriptor fence before resolving. Only the one attribute request `fts` issues without metadata is served; anything wider is refused by name. |
| `open` with `O_APPEND`, and `fcntl(F_SETFL, O_APPEND)` | **Routed** (#161). A `write` or `writev` of at least one byte lands whole at the file's current end, whichever process of the run wrote last, and the position becomes the end of the write. A write of zero bytes leaves the position alone. Copies by `dup`, `fork` and `exec` share the flag and the position. `pwrite` and `pwritev` use their own offset and keep the position. An `O_RDONLY\|O_APPEND` open is a read, also of a file that is already mapped shared. A bare append to an absent path answers `ENOENT`. The `routed_append_*` cases in `tests/userspace_run.rs` compare each line with `experiments/fixtures/umbra-routed-append.expected`, which holds the lines of a routed run and, where they differ, the native ones. The six `_161` cases check the stored bytes, and `ENOENT`, with their own C and Rust fixtures. |
| A write whose buffer is only partly readable | `EFAULT` where natively no byte lands. Otherwise the run ends with a refusal that names the call, its offset, the file's size and the readable bytes: which of them the file keeps depends on the kernel's own copy steps. A plain `write` answers `EFAULT`. |
| `exec` of a new image | **Claimed and shipped.** The interposer follows the exec. `exec` replaces the address space, so the library arrives in the new image mapped and **inert** — dyld re-loads it, using `DYLD_INSERT_LIBRARIES`. Ordinary routed exec restores a missing setting, visible in the new image, and refuses duplicate or conflicting entries. For a program that is not a script, a spawn with a descriptor on the 26B131 layout also restores a missing setting, except in the cases listed with the `routed_spawn_env_` tests below, and leaves an entry of that name as it is; a spawn without a descriptor still depends on the caller passing it (#586, `routed_exec_env_spawn`). A missing mapping stops the run. The library starts with its `__DATA,__umbra_arm` control block at zero. Umbra arms it as it does at launch. **This row previously said the opposite, and the opposite was true**: `install()` compared the running image against a target assigned once at launch and never reassigned, so only an exec of that same image re-armed. Anything else took the "this run routes nothing" arm and ran with an inert interposer, silently: no refusal, no diagnostic, no event. **The consequence is more specific than "unmediated", and the specific version is the measured one**: the tracer re-plants every `TRACED_STUBS` breakpoint after an exec, so the child's `open` **was** routed and did return a virtual descriptor; only the interposer was un-armed, and `write`/`close` reach umbra through the interposer alone. So the write went to libc with a descriptor number the kernel does not own and was answered **`EBADF`**, leaving the object **present and empty** in the export. Nothing read the host and Seatbelt refused nothing — the audit predicted otherwise and was wrong, and a review mutation settled it by reading `[]` back through the client. Every tool call a shell makes execs a different binary, so that was the common case. The image the requirement names is now per-session and follows that session's execs and its attached children. Covered by `a_forked_child_that_execs_a_different_binary_is_mediated_in_the_new_image`, which asserts the exec'd image's own write **through the NFSv4 client** — an exit status cannot tell a write that reached the store from one that never left the process. The `posix_spawn` row below distinguishes the admitted exact-profile descriptor subset from remaining refusals. |
| Calls made before umbra **arms** the interposer | Not routed — and the window is dyld's image loading **and every library initializer**, not just dyld's own loads. There has been no constructor since round 1: the library ships inert and umbra arms it by writing its control block *after* planting breakpoints, so everything an initializer does runs with the interposer dormant. Reads in that window reach the host; writes are refused by the Seatbelt profile, so it fails **closed** — but a program that writes from an initializer works on every other backend and fails here. The window is strictly larger than a rewrite-backed run's, which plants its breakpoints at the dyld image-notifier stop, before any initializer. Measured both ways in `umbra-platform-macos/README.md`, which also carries the arming order (`ARMING`, and `Session::arm_interposer`). |
| Ordinary routed descriptor range exhausted | Allocations search `[4096, 8192)` and return `EMFILE` when all 4096 high numbers are in use. Low `dup2` targets and `F_DUPFD` copies also appear in `ProcessContext::fds` but reserve kernel slots separately. |
| A routed `wait4` with sibling threads | Any number of callers can park on syscall 7 or 400, for a positive PID or -1, with zero options. PID 0, a process group and `WUNTRACED` or `WCONTINUED` are refused, except for the one poll that `routed_wait_terminal_any` checks. Siblings keep their routed descriptors. **Qualify routed parked waits** in CI runs `routed_park_exec_reply` with `transport-raw,test-routed-park`, the `test-park-order` platform and the NFS fixture. Both readers and an independent client must see `ABCD` in the run's store, the host destination must be absent, and the completed run must reopen without reconciliation. `routed_park_single` checks the session wait. `routed_park_disposition` checks zero default calls, one caught `SIGCHLD` call with restart for both main and worker waiters and refusal for explicit ignore, no-child-wait or an unavailable action. Without `SA_RESTART`, it checks native `EINTR`, untouched status and one handler call against a routed refusal before any answer. `routed_park_worker_close_child_first` and `routed_park_worker_close_signal_first` force the order in which the platform reads the child's end and the parent's stop for its `SIGCHLD`, and the answers must be native in both. In `routed_park_worker_close_blocked` no thread can take the signal, and the check point for it has to fail. With an order as well (`_blocked_child_first`, `_blocked_signal_first`), and if the child's end is never read (`_no_end`) or the child cannot be looked up (`_no_record`), the held report does not wait for ever: the run ends and names what is missing. All cases with an order and the blocked ones have a home folder of their own. `routed_park_handler_ack` bounds the handler’s wait for a sibling. The handler reaps first natively; routed, the sibling is held and the outer wait reaps (#242). `routed_park_two_children` checks that the sibling reaps B with one handler call before releasing A, then the waiter reaps A with two calls in total. `routed_park_competing` has two waits for one child: one gets the status, the other `ECHILD`. `routed_park_all_parked`, `routed_park_overlap` and `routed_park_reverse` check native answers when both threads wait or another child leaves during the handler. The `routed_waits_*` and `routed_notice_*` tests compare several waits, nested calls, exit details, masks, ordinary signals (also while every thread is parked, beside a sleeping or a busy thread, and while a `SIGCHLD` stays blocked), the event queues left by ended children, handlers that leave a wait or wait themselves, handlers of two waiting threads that depend on each other or both take `SIGCHLD`, a handler or a call beside one waiting thread's handler, a child that ends or an ordinary signal that comes while another end is handled (`near_*`, `ended_*`, `held_*`), a `SIGCHLD` that a thread took but a resume answered with no signal (a lost one), which the platform sends to that thread again (`lost_*`, `exec_loses`), also before an `exec`, `sigwait` and discarded notices (#603, #609). 192 of these 220 cases compare line by line with a native run. The other 28 require a diagnostic: the six gap cases, the case of a blocked signal that comes again while it is still pending, the never-named case, `cross_hidden` (a handler whose frames do not tell that it is open), `one_needs` and `one_needs_alt` (a `SIGCHLD` handler that needs a held thread's handler, #242), `near_two_return_two_usr1`, `held_two_usr1` and `held_sent_two_usr1` (two ends could belong to one call without details), `held_again_usr1` (a second ordinary signal's call can have taken the details natively), `lost_ended` and `lost_exit` (a thread that lost its `SIGCHLD`, or the program, has ended before the signal can be sent again), `lost_sent_sigwait` and `lost_exit_blocked` (the signal was sent again, and the program takes it with a direct `sigwait` system call or ends before the handler began; both runs name the program's end), `lost_taken_own_collected`, `lost_taken_collected`, `lost_taken_collected_more` and `lost_taken_before` (the thread that is owed the call, or another one while that thread blocks the signal, calls `sigwait` for `SIGCHLD` after the child of the lost signal was collected; in the last two another child has ended and is still there, or the child was collected before its signal was lost), `lost_exec_blocked` (an `exec` waits for the call, and the thread blocks the signal), `lost_removed`, `lost_replaced` and `mixed_changed` (the handler was removed or replaced since the loss), and `lost_unknown` (the platform could not learn which handler was installed). `open_call` checks a handler call beside another thread's blocked `close`. In `open_call_calls` that handler's own traced call waits for the `close`, and in `open_call_parked`, whose thread waits for a child, the handler call itself does. In `open_call_two` two threads run their handlers beside one `close`. In the four `open_flag_*` cases a waiting thread takes `SIGUSR1` during such a `close`, and another thread then installs a handler with the other `SA_RESTART` flag. The flag of the first handler decides about the wait. In `lost_taken_own`, `lost_taken_blocked` and `lost_taken_inside` the child of the lost signal is not collected yet, and `sigwait` takes the signal as natively for a child that has just ended; in the last one a signal handler returns to the system call inside the library's stub. In `lost_taken_waits` the child is collected, and the `sigwait` waits until the owed call has begun; in `lost_taken_usr1` one for another signal goes on. In `lost_taken_set` and `lost_taken_unreadable` the memory of the set gets `SIGCHLD`, or can be read, only after the call has begun; the answer is the one for the set as it was. In `lost_taken_ends` a thread ends after such a `sigwait`, and a later `sigwait` waits as natively. In `lost_taken_later` a `sigsuspend` follows from the same place. In the four `lost_taken_cancel_*` cases the thread has a cancel request and ends in its `sigwait`. In `open_call_returns` and `open_call_again` a handler calls `sigwait` beside another thread's open call. In the `lost_inside_wait` cases the lost signal is sent again as its thread comes to a wait of its own. The handler begins at the entry of that call, with and without `SA_RESTART`, and then the wait gives its answer. In `lost_taken_kept`, `lost_taken_early` and `lost_taken_waits_seen` a real signal comes to such a thread right before its call begins, or while the platform holds it there. The handler keeps the pointer that it finds in the argument register: `lost_taken_early` checks the original set, `lost_taken_kept` a later call, and `lost_taken_waits_seen` the pointer and the PC. In `lost_taken_asleep` another thread reads the registers of one that sleeps in `sigwait`, after a stop, and finds the program's own values. It does not check the signal number: a thread that sleeps in `sigwait` under a trace can get success with 0 (#655). `sigwait_late_changed` does not distinguish the set used after release (#652). In `lost_twice_behind` two calls that one thread is owed wait behind a `close`, and each has its own notice. `open_call_calls` and `open_call_parked` also check that the notice is given (#646). `routed_park_siginfo` checks caught delivery and reap of exit 37 in both runs. `routed_park_nested_suspend` checks delivery, mask restoration and routed file contents. The ordinary handler tests cover a no-hang wait and close, a 4 GiB seek and a delayed child exit report. `routed_park_caught_close` closes a pipe in a handler on the waiting thread. Native reaps with one handler call; the routed run refuses the traced close before answering the wait. In `routed_park_worker_close` a worker waits, so the first thread runs that handler and the answer is native. The `routed_park_nest_*` tests interrupt a passthrough `close` (or a `wait4`) with a child-exit notice and compare the handler's calls with a native run (#508). In the three `_free` cases the notice interrupts no call, and the handler's `open`, `close` or `wait4` is answered as natively. Otherwise served calls match native output; the open, dup, parked-wait, nested-notice, step-signal (`SIGUSR1`), creation, long-jump and helper cases end with a refusal before any answer. |
| Calls of other processes while a path stat or an access check is in the kernel | In a routed run with NFS persistence, a stat or access check that resolves to a file or directory the store does not hold is rewritten and answered by the kernel. It takes no overlay transaction (#608), so other processes' calls, starts, ends, returns and signals are handled as the platform delivers them, in any number, and several such checks can be in the kernel at once. The check's own answer and errno are the kernel's. A `SIGCHLD` handler of the checking process can also run before the check returns. If it runs on the checking thread and makes a traced call, such as an `fstat`, before the check returns, the run ends: only an interrupted `close` serves its handler's calls (#508, #615). If it runs on another thread, its traced call waits until the check returns (#646; read from source, measured only beside a `close`). A read that waits in the shared page (#564) has not stopped: the platform accepts it only when no call is between its entry and its return. A call Umbra carries out itself still keeps its transaction, and its return is the next event, with one exception, read from source and not measured (#622): a root exit put off while a child's cleanup runs can be delivered before that return, and the run then ends if the call's effect on its descriptor is not applied yet; an entry that arrived in between and reached the overlay would end the run with a refusal that names both calls. A call Umbra only refuses takes no transaction. Local and mounted runs keep a transaction for every rewritten call. **Qualify routed parked waits** in CI runs the `routed_stat_order*` and `routed_entries_*` cases. Their order control delivers an answer Umbra gives itself first, wherever it is in the queue, so they do not show the exception. |
| A **forked** child of a routed run | **Supported, and measured both ways.** The child is mediated from its first instruction: `fork` copies the armed interposer, so umbra finds its load address in the child's own image list and does not re-arm — re-running the address search resumed the child to a `main` it had already passed, leaving it unmediated until its first routed call took `SIGSYS`, which is the defect CodeRabbit found on PR #116. A routed descriptor also survives the fork *with its offset*, so a child's write continues the parent's in the store, and **the offset is SHARED, as POSIX requires: both descriptors refer to one open file description** (#172). Until #172 was fixed it was copied instead: `track_process` cloned the parent's `ProcessContext` by value, so the parent's third write in `seed` / `child` / `parent` landed where its own first write ended and the object held `seedparent` (10 bytes). The supervisor now keeps the position in a runtime-only open-file-description table (`umbra-supervisor/src/ofd.rs`) and writes every advance through to every process's view, and the object holds **`seedchildparent`** (15 bytes), asserted by `a_forked_child_s_write_and_its_parent_s_next_write_share_one_offset`, which replaced the characterization that pinned the copy; its host control runs the identical binary unrouted and gets the same 15 bytes. **Not claimed:** a shared *directory* enumeration cursor (still per process, #194), or `O_CLOFORK` in an open (not decoded, #195). `F_SETFD` with `FD_CLOFORK` is served. **`exec` is the other case and it is governed by the row above, not by this one** — the two are opposites and this row used to describe the wrong one. `fork` inherits an already-armed control block and must **not** be re-armed; `exec` gets a zeroed one and must be. What keeps the two apart is the parent test in `install()`: a session with a parent finds the interposer in the image list `fork` copied and is never resumed to a `main` it has already passed, which is the `SIGSYS` defect CodeRabbit found on PR #116. A forked child that then execs falls to the fresh-image branch, because the exec cleared the image list that test reads. Covered by `a_forked_child_of_a_routed_tracee_is_mediated_and_the_run_finishes`, `a_routed_descriptor_survives_a_fork_and_the_child_s_write_reaches_the_store`, `a_forked_child_that_execs_a_different_binary_is_mediated_in_the_new_image` and `a_grandchild_of_a_routed_tracee_routes_and_so_does_every_generation_above_it`. **Not claimed: a fork from a multithreaded tracee**, which is refused outright with `fork/deferred wait requires one thread` and stops the run. |
| A **`posix_spawn`ed** child of a routed run | **Null descriptors and a bounded exact-profile packed subset are admitted.** Null actions/attributes and initialized empty file actions retain their existing path. Initialized empty attributes and both empty objects are now measured supported-and-correct (`slate_c11_02_empty_attributes`, `slate_c11_02_empty_both`). The packed path admits kernel CLOSE/DUP2/INHERIT, default attributes, SETSIGDEF, SETSIGMASK and CLOEXEC_DEFAULT after supervisor authorization. CHDIR starts the child in the requested directory of the run's view. The kernel starts it at `/`; `getcwd` and routed relative calls use the logical directory across exec. Bare `unlink` and `rmdir` are not routed (#158); the kernel resolves their relative names from `/`. Missing names, non-directories and denied search access fail in action order. CLOSE, DUP2 and INHERIT may also name an `F_DUPFD` copy. Other path actions, other virtual operands and unadmitted attributes are refused. SETPGROUP asks the kernel to start a new group or join an existing one. The child keeps its routed descriptors and is followed by PID and start time. The new-session flag (0x0400) makes the child its own session and group leader. The kernel decides requests that also set the group flag. The child keeps the run’s view across exec. E8 pairs the new-session flag with 0x4000. Routed runs refuse that combination before CHDIR (`slate_c11_10_e8_pipe_refusal`, #482). This subset remains under lifecycle qualification; see [platform limits and re-qualification](../umbra-platform-macos/README.md). Historically these attribute leaves were refusals. Until #186 was fixed they were NOT QUALIFIED on the self-hosted runner: the refusal's teardown killed debugserver while it still held the tracee, and in launchd's session the kernel's orphaned-process-group SIGHUP killed the supervisor before the guard diagnostic. The platform now tears each session down in order (see `crates/umbra-platform-macos/README.md`), and the ordinary routed rank-11 leaves and C10-10 assert that no sampled member of the run's group is observed with PPID 1 (reparented to launchd) and that cleanup ends CLEAN. An admitted child gets the parent's routed descriptors **as POSIX `posix_spawn` with null file actions does**: its close-on-exec routed descriptors are dropped before it runs, so the child's `write` on such a number answers `EBADF` and the parent's object is untouched (#189, `slate_c11_05_cloexec_null_spawn`); and the rest **share** their parent's open file descriptions, so parent `AA`, child `BBB`, then parent `C` after the reap gives `AABBBC`, the native bytes (#190, `slate_c11_09_inherited_offset`). Both cases were characterizations of the opposite until #189 and #190 were fixed: the close-on-exec descriptor survived and the child's write landed in the parent's object, and the offset was copied, giving `AACBB`. `a_parent_and_its_spawned_child_writing_one_descriptor_at_once_lose_no_record` puts both processes on one inherited descriptor at once, 200 records each with nothing ordering them, and asserts all 400 land exactly once, against its native control; it exercises the schedules that occur, not every schedule. The 4096 `RLIMIT_NOFILE` fence excludes kernel allocations from the high range. With a kernel pipe as source, `dup2` onto a high routed number gets `EBADF` (`slate_c11_05_collision_premise_apparatus`). Public `dup2` from a routed source can replace a live routed target. **Not claimed: other path actions, spawn actions on virtual descriptors other than `F_DUPFD` copies, unadmitted attributes and combinations, PTYs, a directory enumeration cursor shared across processes (#194), or `O_CLOFORK` in an open (#195).** |
| **Plain `ls`, and directory reads on a virtual descriptor** | **Claimed and shipped.** `umbra run --registry <nfs-userspace> -- /bin/ls <dir>` lists the shadow's merged entries and exits 0, host untouched, measured against the live fixture. Four calls were routed together because `fts` needs all four and no fewer: `getattrlistbulk`(461), the directory read `ls` actually issues; `fchdir`(13), because once the opens are routed its operand is a *virtual* descriptor the kernel would answer `EBADF`; and `__close_nocancel`(399) with `close`(6), which release it. The routed `open` of a directory, previously refused outright, is served. **This row previously said the opposite, and described a state master could no longer reach**: it claimed `fts` falls back to `readdir` with the names printing and `ls` exiting 1 at every errno, and dying on `SIGTRAP` with the dirfd `close` refused. That was a snapshot of an older tree. Once the directory-open refusal existed the run *stopped* at the routed `open` — `UnsupportedCapability`, no tracee errno, before `getattrlistbulk` was ever reached — for **every** operand shape, including a plain file and an absent path, because `fts` opens `"."` before it looks at the operand. |
| **Metadata-requesting `ls` modes (`-l`, `-la`, `-t`, `-i`, `-p`, `-S`, `-F`, `-s`, `-n`), `ls -@`** | **Not claimed. Fail-closed on this registry, and out of umbra's way on the others.** The trigger is not a flag list: it is **any mode that makes `fts` ask for metadata**, which widens the `getattrlistbulk` attribute request from `common=0x8200000b file=0x00000001` to `common=0x82079e0b file=0x0000022d`. The bitmap *is* the layout of the reply, so a set umbra cannot encode is refused rather than answered with the wrong buffer — with **`ENOTSUP`, bound to the tracee**, so the run survives and the program sees an errno it can handle (measured: `ls -l` exits 1, run `finished: Some(Code(0))`). **`ENOTSUP` is umbra's own answer, not the kernel's** — measured, the kernel *serves* the wider set — which is exactly why the refusal is evaluated **after** the descriptor fence and never for a descriptor umbra does not own. `ls -l` additionally needs `listxattr`(240), in neither the interposer nor `TRACED_STUBS`. `ls -@` and ACLs need `getxattr`(234)/`acl_get_link_np`, and no ACL model is qualified. Also not claimed: symlink following inside a directory read (`DirectoryEntry` carries a name and a stat, and `FsOp::ReadDir` carries no follow semantics), extended attributes inside `getattrlistbulk`, `getdirentriesattr`(222) (permanently unsupported — a legacy bulk API whose records umbra will not fabricate), and the legacy `getdirentries`(196). |
| **`ls -R`, and recursive `fts` generally** | **Not claimed, and not tested — but it is not refused either, and "fail-closed" would be false.** This row previously called the whole unclaimed set fail-closed. For the metadata modes above that is accurate; for recursion it is not, and the two were separated rather than left sharing an adjective that fits only one. Measured on this registry against host controls: `/bin/ls -R` and `/usr/bin/find` produce byte-identical output to the host on a three-level tree, and a recursive `fts` fixture yields the same entries with `errno` 0. Recursion therefore **appears to work** and is nonetheless **not claimed**: it is outside the ratified slice, no test covers it, and nothing here qualifies it. There is also nothing to refuse it *with* — when `fts` declines to descend it issues no syscall, so umbra is never asked. **A review round did once measure silent truncation here, and the cause is known: it was the descriptor-cache defect, not recursion.** A fixture that calls `fts_children` on a directory *and* lets `fts_read` descend reads that directory twice; the first enumeration ran to EOF and released its descriptor, the second got the same number back and hit a cached empty remainder, so `fts` saw an empty parent and never yielded the child. Evicting the cache on close fixed recursive traversal without anyone aiming at it — and fixtures that read each directory once, which is how this was first checked, could not have shown either the defect or the fix. Treat recursion as unqualified, not as supported. |
| **`chdir`(12)** | **Claimed and shipped**, on the tracer rather than the interposer. `chdir` is a breakpointed libc stub — measured, `_chdir` is `movz x16, #12; svc #0x80` and nothing else, exactly the shape `install()`'s verifier reads — decoded to `FsOp::Chdir`, resolved through the same path machinery every other path operand goes through, and answered by emulation. Its success moves `ProcessContext::cwd`, which is what `DirRef::Cwd` resolution anchors against, to the **absolute logical** path the namespace resolved; a relative one is refused, because `cwd` is the anchor and a relative value would anchor against itself. **This row previously said `FsOp::Chdir` was declared and inert, and that was the defect**: the call reached the kernel, moved the *host* working directory, and left umbra's logical copy at the launch directory, after which every relative path in that process resolved against the wrong anchor. Measured reachable by the two commonest real shapes there are — `git status --short` issues one `chdir` and forks nothing at all, and `bash -c 'cd ... && ...'` issues one too. Per-process by construction, because the context it moves is per-process, so a forked or exec'd child moves only its own anchor. Covered by `a_chdir_in_an_exec_d_child_moves_the_logical_cwd_its_relative_write_resolves_against`, which asserts on the **entry name** in both directions — the bytes are at the moved-to name, and nothing exists at the launch-directory name — because a wrong anchor does not lose a write, it puts it somewhere else. Mounted NFS passes `chdir` through without updating the logical cwd. In local development mode, failed native `chdir` or `fchdir` keeps the prior cwd state. Success publishes a verified logical cwd when available. Any other success marks cwd unverified and later cwd-relative access stops. |
| Public `getcwd` and Rust `current_dir` | The armed interposer asks the overlay for the verified logical directory, including after `chdir` or `fchdir`. The caller gets the full path and terminator, `ERANGE` for a short buffer or `EINVAL` for zero capacity. A null buffer requests allocation regardless of size. Deleted directories return `ENOENT`; an unverified identity or invalid output mapping stops the run. This does not implement a syscall numbered 326 or general relative `realpath`. |
| C `readdir` and Rust `read_dir` | The routed platform traces `__getdirentries64` (344). It returns whole Darwin records from the merged directory, including dot entries, and zero bytes at EOF. Close detaches that descriptor; surviving duplicates in the process keep the shared cursor, including EOF. The cursor survives exec for descriptors kept open. Switching to bulk attribute reads skips any remaining dot entries. Parent and child cursors remain separate (#194). This does not qualify seeking or watch delivery. |
| **`touch`, `cat` and `mkdir`** | **Claimed and shipped**, on the tracer rather than the interposer. `cat` uses a traced `fstat` for its virtual descriptor. Its locale lookup can also reach the public mapping wrapper. `mkdir` needed bare `mkdir`(136). `touch` needed `fstat`(339) for the create path and `setattrlistat`(524) — which is how `utimensat` reaches the kernel — for the existing-file path. **`touch` on an existing file is served on this registry only**: it is the one backend that applies a timestamp, and the other three refuse it with `ENOTSUP` at `resolve` while the run survives. |

**What the shipped claim above rests on.** Routing for all three utilities is
proven **by execution against a live NFS-Ganesha fixture**, not inferred. The
end-to-end case is `standard_utilities_run_over_the_userspace_client` in
`tests/userspace_run.rs`: six cases -- `mkdir` into the shadow, `touch` on an
absent and on an existing operand, `cat` on a present and on an absent one, and
`ls` on the workspace root -- all six asserting the host workspace is untouched,
and the three that write also asserting the store holds the result *read back
through this client*. What the other three assert is their exit status: `cat` on a
present operand and `ls` exit 0 with the journal recording completion, and `cat`
on an absent one exits non-zero with its own *No such file or directory* on the
tracee's stderr; the listing entries read back through the client are proven
separately, by
`a_directory_listing_through_fts_reaches_the_tracee_over_the_userspace_client`.
Seven mutation probes cover the two routed data directions, the four metadata
and directory calls this slice routed, and the residual-page eviction a closed
directory descriptor triggers, and a mismatch between the selector and the
binaries fails the case rather than passing it, so a passing probe means the
mutation was detected rather than that the case was skipped.

What that does *not* extend to: the rewrite-backed matrices in `run_fixtures.rs`
(`--local-dev` and the kernel-mount `nfs` adapter) cannot substitute for the above,
and one asymmetry shows why rather than leaving it as an assertion -- with the new
stub rows removed, `touch` on an absent operand still exits 0 on `--local-dev`,
because its descriptor there is a real kernel one, so that matrix cannot
discriminate the `fstat` case even in principle. The suite needs this crate's
`transport-raw` feature, a vendored `third_party/libnfs` at the pinned commit and a
live fixture at `UMBRA_NFS_RAW_FIXTURE`; without all three it does not run, and its
provisioning gate is a hard failure under `UMBRA_INTEGRATION_REQUIRED` rather than a
silent skip, because a skip that reports success is how these proofs sat inert once
already.

### Single-host: a routed run's journal is not in its store

`JournalControlBinding` carries a `PhysicalPath`, and this backend has none, so a
routed run's journal lives under `--state-dir` on the host that created it. Two
consequences, neither of them silent:

1. **A routed run cannot be reopened on another host.** Reopening needs the store
   *and* the log, and the log is on this host's disk. Nothing in this slice moves
   it. Fixing it means widening `JournalControlBinding` beyond a `PhysicalPath`
   plus a journal backend that writes through `Storage`.
2. **A reopen that cannot find the log refuses.** It does not report that the run
   needs no recovery. This is not politeness: a writer `journal.open` against an
   existing-but-empty directory establishes a *fresh* log, a fresh log has nothing
   pending, `Overlay::bind` therefore does not poison, and `requires_recovery()`
   would answer `false` — for a run that may have crashed mid-transaction. `run`
   mints a nonce, writes it to the store's `control/journal-id`, and writes it
   **into the log itself**, as the log's own first record; `resume` requires the
   log to open with that identity. Missing or mismatched is a structured refusal
   naming the missing evidence.

   The in-log half is what makes the check mean anything, and it is the half that
   was missing: an earlier shape compared the store's copy against a `journal-id`
   file sitting *beside* the log, and removing the log alone left that sidecar
   matching, so the reopen created a fresh log and reported "requires no
   reconciliation", exit 0.

   **Scope, precisely.** This closes the *vanished* log: one whose first record is
   not this run's identity, or which has no records at all. It does **not** close
   a log silently truncated to a shorter but still-valid prefix — catching that
   needs the run's reached sequence persisted where the log cannot forge it, which
   is durability-barrier work this slice does not do. A *torn* tail is caught
   separately, by `JournalTailRecovery`, and `resume` refuses that too.

Do not "fix" that refusal by creating the directory, seeding a nonce, relaxing the
comparison, or giving the sealing record a fresh operation id. Each one turns a
missing-evidence refusal back into a clean verdict.

### Proving it

`routed_host_map_*` runs in Proof 1 with `UMBRA_NFS_RAW_FIXTURE` set.
The tests compile `umbra-host-map.c` unless `UMBRA_HOST_MAP_PATH` names
the compiled `umbra-host-map`. They check native and routed loads, including
an outside writer, and the first change of a mapped file (a write-open, a truncating open, new times): the
mapping must keep its bytes, the store must have the copy and the host file must stay as it was. The two renames expect the errno 45
of any routed rename (#158, #475). The first change of a file with two names is refused (#685).
The `copy_swap` case uses `probe-copy-swap` to replace the host name after
one chunk. While the run has a shared mapping of a host file
that it has not changed, also after an unmap, each copy of another host file reads one checked handle into an anonymous temporary file, then checks the
names again before recording intent. Allow temporary space for that copy.
The `no_mapping` case checks that a run without a shared host mapping copies
directly into the store without staging. The `unlinkat` case removes the
name from the run without copying the file or changing the host.
Each case prints `routed: host_map_<case> verified` only after its checks.

`routed_mapping_*` compiles `umbra-userspace-mapping.c` unless
`UMBRA_MAPPING_PATH` names it. Each of its 70 cases must first pass natively.
Then 64 must complete under Umbra. If such a run stored the case's result file, its stored size and
the first 128 bytes of each page must match the native file. If it stored none, the native bytes must
be the untouched ones. In `outside_after` the one byte that was
changed outside after the run's first change must be the run's own instead. Six cases expect a named stop: three at a memory fault (#684),
`several_names` (#685), `no_room`, and `script_marker`, which starts a file the run changed. For three
sync cases the store is read while the program waits after the sync. `no_room` gives
the run a volume of 8 MiB, and `many_moves`, `many_reads` and `many_stores` map 280 files under a soft limit of 256. In
`private_outside`, `parked_wait`, `second_thread`, `signal_in_loan` and `signal_ends_in_loan` the program's
first process holds the one that maps between the loan and its `mmap`, and the case fails if that did not happen. `many_threads` and
`port_names` fail if the program does not say that the port slot was in use. What a run prints is
read while the test waits for it, and is part of each failure.

The rank-13 `slate_c13_` cases independently probe Rust `File::try_lock`,
exclusive nonblocking `flock`, `fcntl(F_SETLK)`, shared file-backed mapping and anonymous
mapping. Each native control succeeds. Rust and C exclusive locks and unlocks succeed
in routed runs. A shared file mapping is stored to as natively.
Only the record lock returns `EBADF`(9), with tracee exit 9, `RunCompleted`, pipe bytes and EOF intact.
The anonymous mapping is supported and correct:
tracee exit 0. The anonymous case still opens, reads and closes the seed before
its `MAP_ANON` call, so the seed's unchanged copy-up is observable; the mapping
itself gets no descriptor.

They require prebuilt fixtures at `UMBRA_C13_C_PATH` and
`UMBRA_C13_RUST_PATH`, plus the live-server and evidence variables below. CI
builds the C fixture normally and once with `C13_RUST_BRIDGE`, linking that
object into the Rust fixture. Each case runs its disposable native control
before its routed comparison, with a 30-second execution deadline and a
five-second cleanup grace. When the call returns, the report and sentinel are separately named shadow
objects, read through the client; the probe seed and the host routing root must
remain unchanged on a refusal. A reported success never substitutes for exact
stored bytes, pipe EOF, journal completion and writer-authority reopen.

`fix_271_shutdown_journal_and_inheritance` uses the spawn apparatus with
`mutation-probe-spawn-lifecycle` enabled in both test and provider builds. Its
native control completes; the routed provider deliberately withholds Final after
cleanup. The case requires nonzero supervisor status, no durable `RunCompleted`,
a durable `RecoveryRequired` marker and refused writer admission on reopen.
Existing slate cases retain their successful-reopen assertions. The self-hosted
routed job pairs this negative case with `fix_274_live_sibling_inheritance` and
records Final-to-owned-exit timing through `shutdown-witness`.

Proof 1 also runs `routed_exec_env_` with the live `UMBRA_NFS_RAW_FIXTURE`
server and a fresh `UMBRA_SLATE_EVIDENCE` directory. Use the command below
with that filter in place of `slate_`. Build the platform binary with
`signal-witness,shutdown-witness` first. The deadline case uses the latter
to spend the lookup budget without sleeping. The tests compile
`experiments/fixtures/routed-exec.c` locally. Each `checked=1` line follows
a native comparison, an independent store read and a host check. Successful
writers leave one byte in the store; refusals leave no output object.

The `routed_spawn_env_` cases and `routed_spawn_replaced_env` use the same
setup and compile `experiments/fixtures/routed-spawn-env.c`. They cover spawns
with a descriptor of a program that is not a script, on the 26B131 layout. When
the list leaves the setting out, it is added at the end of the child's list, and
the caller's own entries stay as they are. The call is left alone if the list
has an entry of that name, is null or cannot be read, if the argument list is
null, empty or cannot be read at its start, if the lookup budget is spent, or if
the longer list does not fit after the file actions. `routed_spawn_env_lifetime` and `routed_spawn_env_overlap` run in the
packed spawn completion step, because they need
`mutation-probe-spawn-lifecycle` in both the platform and the test build. The
second holds two spawns at once and compares both regions, added list included.

The slate thread/fork/spawn tests also require `UMBRA_SLATE_EVIDENCE`, an absolute
writable evidence directory, and so does
`a_parent_and_its_spawned_child_writing_one_descriptor_at_once_lose_no_record`,
which uses the same spawn apparatus without the `slate_` prefix. C10-10 checks the live `native.rs` content SHA-256
against its characterized pin using `/usr/bin/shasum`. A mismatch fails with
`RE-CHARACTERIZE C10-10`: repeat the structural and runtime characterization
before updating the pin. No snapshot file or Git history is required:

```sh
export UMBRA_SLATE_EVIDENCE="$(mktemp -d /tmp/umbra-slate.XXXXXX)"
# With live Ganesha, UMBRA_NFS_RAW_FIXTURE and the provider binaries prepared:
"$UMBRA_SERIAL_TEST" cargo test \
    -p umbra-storage-nfs-userspace --features transport-raw \
    --test userspace_run slate_ -- --test-threads=1
```

Set `UMBRA_SERIAL_TEST` to the path of your serial wrapper; it is a local test prerequisite. C10-10 builds its guard-test
executable before entering the bounded execution window; build failure is a
prerequisite failure. The launcher defaults to a 60-second execution deadline.
The routed 400-record parent/child race uses 120 seconds, and the routed
four-hundred-small-writes regression uses 180 seconds; their native controls
and reopen checks retain 60 seconds. These finite limits preserve loud failure
with partial evidence on expiry. After a timed-out launch returns from cleanup,
the caller prints `external execution deadline elapsed (limit: …)` to stderr
before queuing the failure. The line survives a later completion assertion
that fails before the queued failures are reported; a test whose output carries that line was cut by its limit.
The constants in `userspace_run.rs` record
measured durations and sizing margins (Refs #324).
Timeout or census-error cleanup has a separate grace of
`9 + 4 * max(D, 1)` seconds after debugger drain, where `D` is the recorded
debugger count. Normal-exit cleanup keeps a 10-second grace; if remaining
members require debugger drain, that grace pauses during the drain. The group-scoped census permits at most three attempts for missing readings,
each capped at 400ms including a 100ms kill/reap reserve and by the phase
deadline. Completed readings return immediately; cleanup actions may produce
progress observations while grace remains. Terminal failure or exhausted
unavailable census denies qualification; case oracles are recorded before final
cleanup qualification. `ZOMBIES_ONLY` records dead table entries explicitly and
requires no live survivors, direct-child reap and pipe EOF.
C10-10 and every routed rank-11 leaf also require two things of their routed
run (`slate_assert_tracee_not_orphaned`): no census reading or snapshot ever shows
a member of the run's group with PPID 1, and cleanup ends `cleanup CLEAN`. Before
#186's ordered teardown, a refusal commonly left its tracee reparented to launchd as
a PPID-1 zombie: 21/21 runs in the arc's E1/E2, and 3 of 4 cases on the pre-fix
readings of this assertion. In launchd's session that orphaned the group with
SIGHUP.

A run that reaches its deadline, or whose census fails, is ended
debugger-last before the group kill (#205, `slate_debugger_last`), because
killing a debugserver while its program is held hands the program to launchd
as a zombie nobody collects:

1. The launched `umbra` is killed first. In launchd's session that is the
   relay, whose death starts the guardian's own debugger-last ending.
2. The launcher waits until a readable census shows no live member of the
   run's group or session that is a debugserver or traced, capped at 3 s +
   4 s per debugserver at the first readable census, and records a `DRAIN`
   census event. A census that cannot be read never ends the wait: the drain
   runs to its cap, reports `exceeded=true` unless a later census reads
   nothing left, and records the error. A member whose trace state cannot be
   read counts as traced, so it also keeps the drain waiting.
3. The cleanup grace grows to at least 9 s + 4 s per debugserver
   (`slate_cleanup_budget`: the guardian's drain cap, its 3 s sweep and 1 s
   reap, and a 2 s margin), and the group kill follows.

A run that exits on its own but leaves members (in its group or session, or
escaped from it) is drained the same way, once, before the cleanup kills
anything; the cleanup's 10 s grace pauses while that drain runs, and the
members are read again before any kill (`slate_drain_before_kill`).

Both slate launchers also fail a case on any zombie under launchd of one of
this suite's fixtures (`umbra-userspace-*`, `umbra-slate-*`, `umbra-fix-*`,
by the full process name, since the 15-byte short name cuts
`umbra-userspace-spawn` to `umbra-userspace`) that started in the case's window
(`slate_launchd_zombies`). A `ps` that fails is no reading, and fails the case. The group census
still accepts zombies inside the run's group as dead-table residue.

In launchd's session (CI's self-hosted runner) a supervised `umbra run` stays
in the launched group only as a relay; the run itself is in the session its
guardian leads ([umbra-isolation](../umbra-isolation/README.md), #193). So the
launcher also censuses that session. It finds the guardian by parentage, the one
`umbra` child of the launched `umbra` that leads its own session, and confirms
that sighting on every census pass while the relay is alive. Every pass also
records the session's live members that started before the latest sighting, as
separate `SESSION_READING` rows. Those
members count toward cleanup exactly as group members do, the watch's snapshots
include them, and `slate_assert_tracee_not_orphaned` reads those rows too.
Ownership is by session and start time, never by name (a process cannot enter an
existing session, and a session id cannot be reused while the guardian is
unreaped). Native fixtures, and any run outside launchd's session, are censused
exactly as before.

The rank-11 spawn cases and C10-10 launch their native and routed runs through
`slate_launch` with a watch, which adds three things and changes none of the
above:
- **The test-only signal observer** (`experiments/fixtures/umbra-slate-signals.c`,
  built as a dylib) is injected by `DYLD_INSERT_LIBRARIES`. It records SIGHUP,
  SIGINT, SIGQUIT, SIGPIPE and SIGTERM with sender PID and UID, then re-raises
  under the default action. It reaches a native fixture tree, and in a routed
  run `umbra` and the providers, which inherit its environment. It never
  reaches debugserver or the routed tracee, whose environments umbra builds
  from nothing.
- **External snapshots** come from `proc_pidinfo`: PID, PPID, PGID, `getsid`,
  session leader, controlling terminal and its foreground group. They are taken
  at launch, on each group change, on each delivery record and at exit.
  Measured: once its debugserver attaches, a traced process's `getppid()` and
  `pbi_ppid` both report that debugserver. A spawned child's snapshot shows the
  spawning tracee only before the attach.
- **A birth-identity ledger** (PID plus `proc_pidinfo` start time) covers
  fixture children that leave the group. The routed group tests use a fresh
  directory for each run. The platform built with `shutdown-witness` sends
  the stopped child's PID and start time. The observer matches them before
  acknowledging, samples through drain and counts each birth once. Samples
  do not prove continuous parentage. Other fixtures use the same ledger:
  a fixture announces
  `ledger pid=<n>` and waits for an acknowledgment on stdin, so the child is
  identified before it is released. Cleanup signals an escaped child only by a
  matching identity. Any unannounced process parented, grouped or sessioned
  under one is a cleanup failure. `slate_c11_ledger_escaped_session_cleanup`
  qualifies the ledger against a child in its own session the r10 census cannot see, and
  shows the r10 launcher alone failing on the same fixture.

Results qualify measured runs, not all schedules. C10-10 requires both the
behavioural refusal and the unchanged structural assertion; together they still
do not prove the guard fired at the guarded instruction. C10-15 observes Tokio
task-level results plus independent stored bytes and lengths, not blocking-worker
syscall errno or TID attribution. Attribution loss, wrong data, premature
completion and timeout remain falsifiers. Writer-authority reopen is separate
from journal completion. The isolated Tokio fixture builds with its own locked
Cargo package; it is not a root workspace member.

`tests/userspace_run.rs` (feature `transport-raw`, macOS arm64, gated on
`UMBRA_NFS_RAW_FIXTURE`) drives the real `umbra` binary against a live server and
checks the result three independent ways — through the raw client, through the
run's journal, and against the host. Seven **mutation probes** — cargo features
on `umbra-overlay` (`read`, `write`, `fstat`, `dircache`),
`umbra-platform-macos` (`mkdir`, `setattrlistat`) and `umbra-supervisor`
(`readdir`), so no product build contains any of them — break one routed
direction, one routed call, or one cache invariant each, and each must fail
distinguishably from the other six:

```sh
# end to end: the toy, the Rust I/O fixture and the utility matrix must pass
cargo build --workspace --bins
cargo build -p umbra-cli --features probe-idle-renewal,probe-copy-swap
cargo test -p umbra-storage-nfs-userspace --features transport-raw --test userspace_run

# probe A -- read routing corrupted; the toy's compare must reject (exit 8),
# and the export must still hold the correct bytes
cargo build -p umbra-cli --features mutation-probe-read
UMBRA_MUTATION_PROBE=read cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe B -- write routing dropped but reported successful; the read-back must
# come up short (exit 7), and the export object must be absent or zero-length
cargo build -p umbra-cli --features mutation-probe-write
UMBRA_MUTATION_PROBE=write cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe C -- `fstat` on a virtual descriptor answers EBADF; `touch` on an absent
# operand must fail with its empty file still in the export
cargo build -p umbra-cli --features mutation-probe-fstat
UMBRA_MUTATION_PROBE=fstat cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe D -- the `mkdir`(136) decode arm removed; the directory must appear
# nowhere while `touch` on an absent operand still exits 0.
# NOTE the crate: this probe is on the provider executable, not on `umbra`, and
# `cargo build -p umbra-cli --features mutation-probe-mkdir` does not exist.
# Building it does not rebuild `umbra`, so clear probe C first or two probes are
# live in one run.
cargo build -p umbra-cli
cargo build -p umbra-platform-macos --features mutation-probe-mkdir
UMBRA_MUTATION_PROBE=mkdir cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe E -- `setattrlistat`(524) refused; `touch` on an existing file must fail
# while `touch` on an absent one still exits 0. Same crate as probe D, so this
# feature swap rebuilds the provider and clears the previous probe on its own.
cargo build -p umbra-platform-macos --features mutation-probe-setattrlistat
UMBRA_MUTATION_PROBE=setattrlistat cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe F -- each directory entry's name reversed; the listing must come back
# with the right number of entries, each a permutation of a real name, while the
# run still exits 0 -- no refusal of a directory read changes the exit status, so
# only the names discriminate. Probe D's note in the other direction: this probe
# is on `umbra`, so clear the provider first.
cargo build -p umbra-platform-macos
cargo build -p umbra-cli --features mutation-probe-readdir
UMBRA_MUTATION_PROBE=readdir cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run

# probe G -- a closed descriptor's residual directory page is never evicted, so
# a second enumeration of a reopened directory is served the first one's empty
# remainder. The run still exits 0 and the first pass is still correct, so only
# the second listing's names discriminate: it must come back empty where the
# unmutated run reports the whole tree. Same crate as probe F, so this feature
# swap rebuilds `umbra` and clears the previous probe on its own.
cargo build -p umbra-cli --features mutation-probe-dircache
UMBRA_MUTATION_PROBE=dircache cargo test -p umbra-storage-nfs-userspace \
    --features transport-raw --test userspace_run
```

`cargo build -p umbra-cli --features ...` overwrites `target/<profile>/umbra` and
`cargo build -p umbra-platform-macos --features ...` overwrites the provider
executable beside it, so rebuild **both** without mutation features before
running the baseline again, then build the CLI with `probe-idle-renewal` and
`probe-copy-swap` for the quiet-run renewal and copy replacement checks.

## Golden fixtures

`tests/goldens/` pins the shared layout and the two distinct record formats:

| Fixture | Purpose |
| --- | --- |
| `run-layout.txt` | Names, kinds and modes under a run directory |
| `manifest.json` | `.provider/manifest`: `[run_id, immutable_base, format_version]` |
| `epoch.bin` | `.provider/epoch`: a little-endian `u64`, created as zero |
| `writer-lock.bin` | `.provider/writer.lock`: mounted writer token (16 UUID bytes) |
| `retry-intent.json` | Mounted v1 intent: `[request, null]` |
| `retry-result-ok.json` | Mounted v1 success: `[request, {"Ok": …}]` |
| `retry-result-err.json` | Mounted v1 failure |
| `rj2-pending.bin`, `rj2-ok.bin`, `rj2-err.bin` | Userspace intent, success and failure with binary write data |
| `retry-file-names.txt` | `key-<hex idempotency key>` and the `op-<uuid>` index |

`journal::amend_bytes` checks the RJ2 encoder and decoder against the binary
fixtures. `tests/goldens.rs` rebuilds the mounted examples from the same `umbra-core` DTOs the mounted
adapter serialises and compares bytes, so an encoding drift fails a test instead of
surfacing on a live run. Regenerate deliberately with `UMBRA_GOLDEN_UPDATE=1` and
review the diff.

## Tests

With the raw fixture above, `cargo test -p umbra-storage-nfs-userspace
--features transport-raw --lib routed_copy_requests_and_inflight -- --show-output`
replays the 16 MiB copy writes under four directories. Without
`UMBRA_NFS_RAW_FIXTURE` it returns early. The routed CI job requires the marker
for 17 chunks of 49 requests each, with each registration completed and retired
before the next one. This counts storage work, not elapsed time.

`tests/workflow_evidence.rs` checks the slate CI evidence roots, consumers and
artifact names against an explicit reference inventory. It evaluates two attempts
of one run and rejects stale, missing, duplicate or unexpected references. This
ordinary test needs no live server; it checks workflow isolation, not the routed
cases themselves.

`cargo test -p umbra-storage-nfs-userspace` runs the unit tests, the golden and
provider-template suites, `tests/fake_fault_matrix.rs`,
`tests/operations_surface.rs`, `tests/authority_recovery.rs`,
`tests/review_round_1.rs`, `tests/review_round_2.rs`,
`tests/coderabbit_round_1.rs`, and the fake half of `tests/m1_conformance.rs` and
`tests/golden_compat.rs`. Each review suite names the findings it closes in its
test names, so a regression points at the finding it reopens. There is no network, mount, service, fixture directory
or environment gate: the two harnesses that can use a server compare against the
fake when none is configured.

`tests/review_round_1.rs` covers the findings of the first independent review,
one case per finding id, each stating in its own doc comment what the pre-fix
code did and asserting the corrected behaviour: latched authority loss and
outstanding-I/O derivation, bound-run and writer-epoch validation, run-policy
refusal, persisted-manifest and epoch-floor validation, durable replay through
the retry journal, the no-replace refusal, the applied create mode, preserved
NFS statuses, and the filesystem-boundary check. Two of them install a transport
decorator rather than a fault plan, because a nested export and a changed `fsid`
are answers a server gives rather than faults it injects.

The fake transport is a shape fake: it answers the operations M1 needs and models
OPEN_CONFIRM, exclusive-create verifier reuse, short writes, write/commit
verifiers, grace and reclaim, and cookie invalidation. Everything else answers
`NFS4ERR_NOTSUPP` rather than pretending.

Its directory change attribute is faithful in both directions, which matters
because the interrupted-create recovery decides on that attribute. A create —
through `CREATE` or through a creating `OPEN` — advances the parent's
`FATTR4_CHANGE`, as [RFC 7530 §5.8.1.4][rfc-change] requires of a server whose
directory has changed, and the operation's `cinfo` reports that same transition
rather than a canned pair. An `OPEN` that creates nothing leaves it alone.
A fake that suppressed the create-through-`OPEN` bump would let a recovery accept
evidence no conforming server can produce.

[rfc-change]: https://www.rfc-editor.org/rfc/rfc7530.html#section-5.8.1.4

`tests/fake_fault_matrix.rs` drives ten state transitions against all five
`FaultPoint` values and the five `FaultAction` values other than `Proceed`, and asserts each
transition's invariant rather than one expected outcome — a fault may
legitimately produce success, a server rejection or an unknown result, and what
must hold in all three is that no state advanced beyond what the transport
proved. The fake acts on a given action only where it means something (`Fail` at
`BeforeDispatch` and `BeforeReturn`, `Substitute` at `AfterDispatch`,
`DropReply` at `OnDeadline`, `RotateVerifier` at `BeforeReturn`); `OnConnection`
is never consulted and short writes are driven by `FakeTransport::set_write_cap`.
Cells where the action is inert at that point still run and still assert the
invariant, so no cell claims coverage the fake does not provide.

`tests/operations_surface.rs` drives the operations surface over
`integration::StateSession` carrying a real client incarnation — SETCLIENTID,
SETCLIENTID_CONFIRM, open-owner minting, OPEN_CONFIRM sequencing and CLOSE all
happen as they would on the wire, with only the transport faked. It asserts
`Backend::is_live` is false, so no result there can be read as a live-server
one. It covers identity across a rename, in-place edit visibility through an
open handle, a pathname replacement leaving open handles on the original object,
retention until `CLOSE`, bounded paging with explicit cursor invalidation,
`UNSTABLE` to `COMMIT` verifier matching and its typed failure, and the refusal
of every unsupported and deferred operation.

`tests/authority_recovery.rs` is one test per crash window in
`authority::outage::CrashWindow::ALL` — the failure model's taxonomy, with its
umbra-crash row split into the before, mid and after-write windows — driven
through a `StateSession::over_fake` under fault injection. Each asserts the
state-machine transition and, wherever the window produced a failure, that the
original `NFS4ERR_*` is still readable verbatim afterwards; the tracee-crash and
in-grace-reclaim windows produce none and assert no status. Every crash-window
test then reads the durable marker back and asserts who holds it, at which epoch,
and that no timeout moved either. The competing-session test runs two genuinely
separate sessions, with separate client ids and separate open owners, over one
shared fake server: the first is admitted at epoch 1 and the second is denied,
repeatedly, naming the actual holder.

Because `FakeReplayLog` is in memory, every `RetainedError` it carries reports
`is_durable() == false`, and the suite asserts that. Consequently those tests
assert the *recovery plan* a durable journal would license rather than performing
a replay: under the fake no evidence survives a process to replay from, and a
test that pretended otherwise would be passing on volatile evidence.

The suites that use a server — `tests/raw_smoke.rs`, `tests/fault_matrix.rs`,
`tests/live_state.rs`, `tests/live_connect.rs`, `tests/m1_conformance.rs` and
`tests/golden_compat.rs`, besides `tests/userspace_run.rs` (described above) —
need `--features transport-raw` and use one only when
`UMBRA_NFS_RAW_FIXTURE=<host>:<port>` names it. They speak NFSv4.0 from user
space and mount nothing.

The [`experiments/nfs-raw/`](../../experiments/nfs-raw/) NFS-Ganesha container is
the reference fixture for this suite. It exports two paths off the pseudo-root:
`/export/{probe,pagedir}` (seeded with the files the fault-matrix and live-state
cases open by name plus 120 entries for the paging case) and `/umbra/runs`
(where the conformance and golden-compat suites create run directories). CI
runs the whole raw-transport suite against it on `ubuntu-latest`, skipping
`m1_conformance::the_namespace_mutations_the_hotfix_added_run_end_to_end`
because Ganesha's VFS FSAL cannot report atomic REMOVE `change_info4`. The
same test passes under the mounted adapter, which is why this skip is a
fixture-capability gap and not code drift. Lifting it needs a Ganesha FSAL
with atomic REMOVE, and is out of scope here.

`tests/m1_conformance.rs` drives the provider through the public `Storage`
contract over both backends, asserting which one answered. It covers admission
before any binding is published, a second session denied by name, denial that
repeats because no clock is consulted, release-then-admit at the next epoch, the
whole namespace surface end to end, and that an open run answers a qualified
`flush`, keeps `Fencing::ReadOnly`, and claims no kernel shadow and no physical
path.

`tests/golden_compat.rs` is the sequential existing-run compatibility half:
it creates a run through the provider, reads the result back over NFSv4.0, and
compares the layout, `.provider/manifest` and `.provider/epoch` byte for byte
against `tests/goldens/`. The layout comparison is taken on the run as
`CreateNew` left it; a cooperative succession additionally leaves a
`writer.lock.claim.<epoch>`, which is this provider's own state rather than part
of the layout the mounted adapter writes, so it is asserted separately. It also asserts the one-way `writer.lock` limit rather
than leaving it to prose. `fault_matrix.rs` drives every `FaultPoint` against
every `FaultAction` — `assert_eq!(cells.len(), 30, "5 fault points x 6 fault
actions")` — asserting for each cell both that the transport consulted that fault
point and that the outcome matched, so an action that carries no meaning at a
point is asserted to be ignored rather than left untested. It also carries the
retirement case: a one-byte reply budget makes a real `GETATTR` overflow inside
`decode`, and with one concurrent call allowed, a registration that survived the
failure would refuse the next submission `QueueFull`. Ten consecutive over-budget
calls each reporting the decode failure, followed by ordinary calls that succeed,
is what "retirement happens on every return path" means in practice rather than
in prose.

`tests/live_state.rs` is the same idea one layer up: the protocol state machine
driven over the **live** transport. It runs the six transitions this layer can
fault meaningfully (SETCLIENTID, SETCLIENTID_CONFIRM, OPEN, OPEN_CONFIRM, CLOSE,
`OP_RENEW`) against all five fault points and five fault actions —
`assert_eq!(cells, 150, "6 transitions x 5 fault points x 5 fault actions")` —
asserting the one-directional invariant the fake matrix settled on: the client
may never claim more than the transport proved. It matters alongside the fake
matrix because the fake never consults `OnConnection` and honours each action at
a single point, while `LibnfsRawTransport` consults all five, so cells that are
inert against the fake are real here. The same file carries the acceptance
scenarios — anchored OPEN with the OPEN_CONFIRM the server actually demands,
bounded READDIR paging with cookie-verifier continuity, WRITE UNSTABLE to COMMIT
with verifier matching and a typed retained error when a restart changes the
verifier, an idle longer than the lease held open by `OP_RENEW`, and v4.0
`CLAIM_PREVIOUS` reclaim in grace with a safe surrender outside it.

Tests that restart the server, and the `routed_append_times_kept*` and
`routed_append_times_omit_*` cases, which read stored times inside the container,
additionally need `UMBRA_NFS_FIXTURE_CONTAINER=<name>` and skip without it rather
than proving less. **Run the live suite with `-- --test-threads=1`**: several tests restart
the shared fixture. A server that has just restarted answers `NFS4ERR_GRACE` to
any open that is not a reclaim, which is correct behaviour, so the harness waits
that window out under a bounded budget instead of reading it as a failure.

## Deferred

`authority::AdmissionControl` is bound: `open_run` acquires admission and
`close_run` releases it.

<!-- memoria:section id="durable-replay" files="src/journal.rs" guidance="../../docs/guides/reviewing-provider-ops.md" -->
### Durable replay

Durable replay is bound too. Every supported mutation `execute` dispatches goes
through [`journal`](src/journal.rs) first: the exact request is recorded in
`.provider/retries/key-<hex>` before the operation reaches the wire, and the
exact settled result is written back afterwards. Each RJ2 record starts with
`RJ2` and two little-endian `u32` lengths for request metadata and data.
The JSON request carries an empty byte vector for `WriteAt`; its exact bytes
follow the metadata. Other operations have no data section. The remaining
JSON is `null` until settlement, then the success or error. Both writes retain
the entire request for exact comparison, including the writer epoch. Only an
identical request can replay a settled result without dispatch. An unresolved wire outcome
can leave an unfinished intent. The post-effect REMOVE identity refusal is
different: its BLOCKED_RECOVERABLE error is recorded durably, while the provider
keeps authority stopped and withholds release. A recorded error is not evidence
that the mutation had no effect. Reads are not journalled.

An **interrupted** intent is recovered rather than stalled. Beside each record,
`.provider/retries/pre-<hex>` holds the object and parent identities the mutation
was dispatched against — the preconditions the failure model requires.
The sidecar and operation index are written before the intent.
Recovery compares that before-state against the server now: proven-not-applied
re-dispatches under the same key, proven-applied settles the record from the
observed state without repeating the effect, and evidence matching neither is a
blocked-recoverable stop with the record and the server state both retained.
A create is never settled from observation at all — the `EXCLUSIVE4` verifier is
the only thing that can say whose object is behind the name, so the decision goes
back to the server. Which is why the parent directory's change attribute does not
gate a create whose name is now present: a successful create moves that attribute
itself, so requiring it to stand still would require evidence success rules out.
Where the name is still absent, a moved parent is somebody else's work and the
run stops rather than guessing. An intent without its sidecar stops for the same reason. Nothing answers "requires reconciliation": the failure model
forbids that standing in for recovery in a window this provider supports.

**A stop is a state, not a return value.** A blocked-recoverable refusal, a record
that cannot be decoded, and any failure while resolving an interrupted intent —
including one whose own error says nothing about recovery, such as a target path
that no longer resolves — put the run into `BLOCKED_RECOVERABLE`: later mutations
are refused with the original diagnosis carried forward, the evidence is left
exactly where it is, and a cooperative release cannot succeed. It clears only by
reopening the run, which is the operator intervention the state is for.

Separately, a call whose server-side disposition could not be established stops
the run admitting *new* work. The failure model asks for both halves — "stop new
mutations and quiesce; resolve bounded outstanding operations" — and resolving an
outstanding operation means retrying its own key, so a request under an unrelated
key is refused while the outstanding key's own retry is the recovery.

**The ledger is an obligation per call, not a list of error strings.** Each entry
carries the mutation's *idempotency key* — the identity `.provider/retries` is
keyed on, and the one a caller keeps when it mints a fresh operation id for a
retry — and the dispatch phase the call was interrupted in. That is what makes
the second half reachable. A reply lost on the journal lookup or the precondition
observation is lost on a strictly read-only round trip, before any intent exists;
when that key's next attempt reads the journal cleanly and finds no record, the
absence proves the obligation discharged, because nothing that mutates was ever
submitted under it. The gate then admits the retry as its own operation.

The discharge is deliberately narrow. A reply lost on the intent write itself, or
on the mutation, leaves a create or an effect that may still land, so absence
alone proves nothing about it: only that key's own settled record discharges it —
recovery reconstructing the outcome, or a redispatch that settles. Obligations
under other keys are untouched by either. Blocked recovery (including a retry
version refusal during replay) and a latched write failure are terminal states
rather than obligations, so neither is ever discharged. A run whose obligations are all discharged mutates and releases
normally again; one still holding any of them does neither.
<!-- /memoria:section -->

Records are read in bounded chunks to end of file and written in as many round
trips as the server needs, because a short `READ` or `WRITE` is a legal answer
rather than a frame boundary, and the raw transport caps a reply well below the
size a `WriteAt` record reaches.

Every small whole-file reader in the crate works the same way, through
`crud::read_whole`: `.provider/manifest` and `.provider/epoch` on the run-open
path, and the admission marker. [RFC 7530 §16.25.4](https://www.rfc-editor.org/rfc/rfc7530.html#section-16.25.4)
lets a server answer with fewer bytes than requested and leave `eof` clear, so a
reader that decoded the first reply as the whole object turned a healthy run into
a corrupt-file refusal or a healthy marker into a malformed one. The loop
advances by what arrived and asks only for the capacity that remains; a reply
with no bytes *and* no end of file is refused rather than looped on, and reaching
the bound before end of file is reported to the caller, which decides what its
own format makes of it.

How much it asks for is derived from `TransportLimits::max_read_payload`, not
from `max_reply_bytes`. A reply's budget is not all payload: `RawTransport::read`
sends the four-byte `READ_TAG`, the server echoes it, and the raw decoder charges
the echoed tag and the READ data against the same figure. Asking for the whole
budget therefore asks for a reply that cannot fit inside it — under a 128-byte
budget a full reply costs 132 and is refused as malformed, so a healthy file
failed to read. A budget with no room for the tag *and* a byte of progress is
refused before anything is dispatched, because there is no chunk size that would
work and rounding back up to one byte would reissue the over-budget request. The
retry journal's own record reader derives its chunk the same way, and the
`max_io_bytes` a binding advertises is the read payload rather than the whole
budget, so a `ReadAt` of exactly the advertised size is one the provider can
actually answer.

A write commits and compares verifiers before its open is released: an `UNSTABLE`
write is durable only once a `COMMIT` returns the verifier the `WRITE` did. A
journalled mutation that fails with an I/O status is latched — later mutations
stop with the original status carried forward, and the release that follows is
not reported clean. That covers a failed `FILE_SYNC4` journal write for a rename
or a create, not only a failed `WriteAt`.

`flush` issues a receipt over the run's already-committed writes rather than
reporting a gate; it performs no I/O and re-COMMITs nothing. Its claim is the
durability the run qualified for, and a `Remote` claim rests on the
matched-verifier `COMMIT` each `WriteAt` already performed — writing a record `FILE_SYNC4` asks the server for stability, but the
barrier's claim is not made from the journal write. `authority::MutationJournal`
remains the typed lower-layer model over the `ReplayLog` facade and is not itself
on the `Storage` path.

Held-object coherence is demonstrated against a real server.
`tests/live_state.rs`'s `r2_006_*` case runs two NFSv4 clients — separate client
ids, separate open owners — and holds client A's open while client B edits in
place, truncates, renames, replaces the name with a different object and finally
removes the object's last name. A's handle keeps its `fsid`/`fileid` throughout,
sees B's edit and truncation, still reads after the replacement and after the
unlink, while a fresh open and a `READDIR` see the replacement instead. B is an
external editor, not a second admitted Umbra session.

A second live case, `r3_005_*`, covers the branch the first one does not: B stages
a distinct object under a temporary name and atomically `RENAME`s it over a name
that is *still occupied* by the object A holds open. A's `fsid`/`fileid` and its
exact bytes are unchanged; a fresh open, stat and `READDIR` all see the
replacement; the staging name is gone; and A's open is the only remaining
reference to the now-unnamed original. Renaming the old object away first and
creating into the vacated name is name reuse, not atomic replacement, and the two
are asserted separately.

`tests/operations_surface.rs` still covers the same shape against the fake, whose
object table is permanent by construction; that case is a shape check, and the
live ones are the acceptance.

`OPEN_DOWNGRADE` remains unavailable: `transport::Nfs4Op` has no variant for it,
and the hotfix that added the four namespace mutations deliberately did not widen
further. `LOCK`/`LOCKU` are allocated and sequenced but never dispatched.
`CopyUp` needs an immutable-base materialisation seam that lives above storage.

`writer.lock` compatibility is one-way. This provider reads the mounted adapter's
16-byte legacy token, but writes the 256-byte extended record that also carries
epoch and phase, so a run this provider has admitted is not one the mounted
adapter can parse as a bare token. `tests/golden_compat.rs` pins that rather than
leaving a reader to assume byte equality.

Overlay and session recovery, fencing, and remote-storage power-loss
qualification are later milestones; split-brain resolution is explicitly deferred
to M3 fencing authority.

### Durability — what `Remote` asserts, and what it does not

The only remote durability this crate qualifies is the matched-verifier `COMMIT`
barrier `flush` certifies: **the server acknowledged, via a `COMMIT` whose
verifier matched the `WRITE`'s, that every byte in scope reached its stable
storage, and nothing in scope is outstanding.** That is exactly what a
`Durability::Remote` receipt asserts, and no more. It asserts **nothing** about
the server's hardware, the export's `fsync` policy or its media; nothing about
fencing (`Fencing::ReadOnly` is unchanged); no atomic snapshot; and no continuous
persistence. `require_strict_remote_persistence` — a stronger promise than this
barrier — is still refused. Running against a live server proves the barrier
holds; it proves nothing about persistence after power loss, and the advertised
capabilities say exactly that.

`Remote` is not a constant. It is claimed for a run only when **both** gates held
during that run's `open_run`:

1. the bound transport declared `PersistenceBoundary::RemoteServer` — a defaulted
   `RawTransport` method whose default is `PersistenceBoundary::Unqualified`, so a
   transport that declares nothing degrades rather than over-claims; and
2. a synthetic `OPEN` / `WRITE(UNSTABLE)` / `COMMIT` / verifier-compare / `CLOSE` /
   `REMOVE` probe against the run's own `.provider` succeeded, proving the
   matched-verifier `COMMIT` cycle on that mount for that invocation.

Neither gate suffices alone: an in-memory fake returns a matching verifier and so
passes any probe, while a declaration alone says nothing about a particular mount.
A read-only run cannot be probed and therefore claims `Durability::Local`. The
qualification is per `open_run` and is dropped with the run, so a reopened run is
probed again. A build with no live transport linked — the default, since the live
backend sits behind the off-by-default `transport-raw` feature — therefore ships
`Local`, never an unproven `Remote`.

### Rank-12 publication and deletion characterization

The C12-01 through C12-04 cases in `tests/userspace_run.rs` run native controls
before enforced userspace-registry runs against live Ganesha. Closed replacement
and replacement with an open destination currently return tracee ENOTSUP before
storage dispatch, preserving both files. The run can finalize and release its
writer despite the fixture's nonzero exit. These cases do not qualify successful
publication or routed old-descriptor identity.

Regular-file unlink, with and without an open descriptor, removes the server
name and then stops with BLOCKED_RECOVERABLE because Ganesha did not supply
atomic change evidence. The tests independently inspect server bytes and use a
test-only forwarding provider to verify that the same failed backend rejects a
subsequent write, flush, release and close. Persisted admission stays Held;
absence of RunCompleted is checked separately. A failed run is not evidence of
rollback. All four statuses are exact refusal characterizations, not production
fixes or permission to accept arbitrary failures.

Build the libraries together with `cargo build -p umbra-core -p umbra-storage
-p umbra-storage-nfs-userspace --features umbra-storage-nfs-userspace/transport-raw
--lib`, then run `python3 experiments/fixtures/umbra-slate-r12-build.py` from the
repository root. Set `UMBRA_R12_PATH` and `UMBRA_R12_PROVIDER` to the resulting
`target/debug/slate-r12/publication` and `provider` executables. The existing
live-fixture and `UMBRA_SLATE_EVIDENCE` variables are required; use a fresh
evidence directory. CI builds these fixtures and includes the cases in its
baseline userspace test invocation. Mutation-probe invocations do not qualify
these baseline statuses. Follow the shared-host serialization and disk rules
when running locally.

## Rank-17 native watcher characterization

The `slate_r17_*` cases use the bounded slate launcher and the fixtures documented
in `experiments/fixtures/README.md`. They take a native control before each routed
run; framed evidence is read independently through the NFS client. Constructor,
registration, callback delivery, and post-operation directory enumeration are
separate claims.

| Case | Required routed result |
| --- | --- |
| C17-01 | notify 8.2.0 FSEvents constructor returns Ok and tears down with complete evidence. This qualifies construction only. |
| C17-02 | Registration succeeds. The nonce is written, read back and listed. Only the native control sees a matching callback in the observation window. Both reports include teardown and COMPLETE. |
| C17-03 | EVFILT_VNODE returns one EV_ERROR receipt with data EBADF. No mutation or event observation follows. The caller reads SEED, lists just `seed`, closes the queue and completes. |

C17-02 and C17-03 retain the old partial reports and diagnostics from #225
as offline controls. Those reports are
not passing no-event observations or a claim that both failures share a cause.
All three native controls complete successfully; the recorded native registration
case delivers matching events, and the native vnode case receives NOTE_WRITE.
The preregistered Expected values remain in the unchanged rank-17 ideation.
C17-01/02 use newly identified readings from a clean build of the committed
notify source. The earlier local binary predated source formatting, so its
claimed committed-source provenance is withdrawn. The identified C17-02 panic
is at `src/main.rs:112:24`, matching the runner, rather than the old `101:23`.
C17-03's fixture and reading are unchanged. Offline replay checks the retained
identified local and original runner bytes, rejecting the stale location, wrong
exits, wrong registration results, and unrelated diagnostics.
CI must still run the final live assertions on the reviewed head. Refs #217.

### Rank-16 hard-link/no-clobber publication characterization

`linkat` is excluded from the returned-`ENOTSUP` row above. The Link
operation reaches the resolver’s unsupported-operation arm in
`umbra-overlay/src/engine.rs`, which returns `UnsupportedCapability` with
`operation requires descriptor or metadata support beyond MVP`. Nonzero
`renameatx_np` flags are rejected separately by the macOS ABI decoder.
The rank-16 expectations below distinguish these run-ending errors from
a returned tracee errno.

The `c16_*` cases in `tests/userspace_run.rs` compare native publication with
userspace routing for absent and occupied destinations. C16-01/02 reproduce
the Codex E13 hard-link decision; C16-03/04 enter its pinned tempfile helper
independently. The preregistered expectations are supervisor refusals at Link
resolution and the nonzero renameatx_np flags boundary respectively. These
expectations are not positive publication support or evidence that E13 reaches
the fallback after an abort. Refs #79.

Original instrument readings on Darwin 25.5.0 with rustc 1.99.1 did not reach either
publication boundary. All four native controls passed, but each routed run
aborted during seed preparation with Rust's `IO Safety violation: owned file
descriptor already closed`. Independent server reads found the complete source,
no destination (including in the intended incumbent cases), and no readiness
file. The supervisor exited 1 without journal completion; the recorded cleanup
checks passed. For C16-02/04, cleanup qualification is limited as described below.
The later host-invariance assertions were not reached, so these readings do
not certify an unchanged host namespace.
Neither Link nor no-clobber publication is qualified by those original
readings. The setup defect is tracked as #227.

The revised instrument retains the source File across publication, reports
through the inherited stderr pipe, and exits explicitly to avoid its teardown. For modes 2/4,
`umbra-slate-r16-prepared` uses the supervisor’s prepared observer to write the
incumbent natively in the loopback Ganesha export before tracee launch. It uses
the existing CLI composition and isolation entry points; the slate launcher
still bounds execution and performs the remaining cleanup checks, with the
C16-02/04 census limitation below. This companion requires `docker`
and the standard `umbra-m1-transport-raw-ganesha` fixture container. Source
creation and writing remain routed. This keeps the publication cases independent
of File teardown. C16-05 now requires successful routed write-plus-drop, exact source bytes,
journal completion and `finished: Some(Code(0))`, with a passing native control.
It also rejects the former IO Safety diagnostic and abort signal. C16-05 reuses the
identifier of the committed ideation’s deferred forced-secondary-link-fallback
case; that forced-fallback case remains deferred. Earlier local characterization readings passed all five old oracles: C16-01/02
reach the exact Link resolver refusal, C16-03/04 reach the exact
`renameatx_np` flags `0x4` refusal, and the old C16-05 oracle demonstrated #227.
The publication cases preserve source bytes and any incumbent; all five
qualify host invariance. For C16-02 and C16-04, the guardian-session census
does not run: the routed launch is led by the prepared companion (pbi_comm
`umbra-slate-r16`), while `slate_run_session` matches only a session whose
leader is `umbra` or the qualification relay (`tests/userspace_run.rs`). Their
cleanup records prove the remaining cleanup checks, but NOT guardian-session cleanup.
C16-01/03/05 are unaffected. Refs #233 and #217. Earlier reporting and
incumbent-path preparation failures remain separate instrument evidence;
they do not qualify publication. These local readings do not replace CI.

Build the isolated `experiments/fixtures/umbra-slate-r16-publication` package
with its lockfile into the workspace target and set `UMBRA_SLATE_R16_PATH`.
Build the separate workspace launcher with
`cargo build --locked -p umbra-slate-r16-prepared` into the same target directory.
The existing live-server configuration, `UMBRA_SLATE_EVIDENCE`, and
`UMBRA_INTEGRATION_REQUIRED=1` are required for qualification. CI builds the
fixture and includes all five cases in the baseline userspace invocation.
Each case uses the existing slate launcher with a 30-second execution deadline
and the same cleanup grace (10 seconds on normal exit; debugger-count-based after a timeout or census error),
retains logs and journal evidence, and independently
checks server bytes and the unchanged host namespace. Evidence directories must
be fresh. Mutation-probe invocations do not qualify these baseline statuses.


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
existing 60-second launcher and its cleanup grace
(10 seconds on normal exit; debugger-count-based after a timeout or census error), running its native
control before its routed comparison. Evidence includes native/routed streams,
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

### Public descriptor queries

`F_GETPATH` copies the descriptor's absolute logical binding, including its
terminating NUL. It never consults a store path. This is the recorded name,
not a fresh search after removal or rename. `F_GETLK` reports `F_UNLCK` for
read or write lock queries because routed descriptors cannot acquire record
locks. This is independent of whole-file `flock`.

The armed macOS interposer serves dyld-bound public `fcntl(F_GETFD)` on routed
descriptors. A live descriptor returns its descriptor-local `FD_CLOEXEC` bit;
a closed or never-issued virtual number returns `EBADF`. The query does not
look up a path, move an OFD offset, or journal an intent. `F_SETFD` sets
close-on-exec and close-on-fork (`FD_CLOFORK`); every other bit is ignored, as
natively. Apple's published kernels xnu-11215.1.10 (macOS 15) and xnu-12377.1.9
(macOS 26) accept the close-on-fork bit and drop it. The supervisor therefore sets
it on a file of its own and reads it back, once a program asks for it, and drops it
too where the kernel does. That answer was
measured on macOS 27.2.1 only; for those two it follows from the source. `FIOCLEX` and `FIONCLEX` change close-on-exec alone. On low numbers all
three also change the number that holds the place. Where the kernel keeps the
close-on-fork flag, setting it on a `dup2` copy ends the run with
`unsupported low alias flags`, the flag and the number: a fork child could not tell
that the number is closed. `F_GETFL`, `F_SETFL`, `F_DUPFD` and
`F_DUPFD_CLOEXEC` are served; copies share the status flags and the position. No
fcntl kernel stub is breakpointed.

The `fix_227_` cases run disposable native controls before the routed cases and
check exact flags, close/reuse, fork and exec payloads, sweep behaviour and
ordered cross-thread close. The spawn slate also requires exact surviving and
swept GETFD results. ABI controls compare argument shapes and errno values,
while native-descriptor GETFD/fstat timings remain a bounded reading rather
than a general performance claim. The sibling-progress test explicitly does
not prove kernel waiting; it is paired with the no-fcntl-stubs structural guard.

The reproduced File-drop abort was in the debug-assertion-enabled Rust fixture.
No impact on a release Codex executable was measured.

### Packed-spawn lifecycle apparatus

`mutation-probe-spawn-lifecycle` enables explicit fault tests in `userspace_run`.
Use a provider built with its matching feature only for these readings, then
rebuild it normally before semantic qualification. Required surviving-provider
cells assert no pre-commit child effects, identity-checked disappearance and
clean teardown without harness survivor kills. Non-isolated provider-loss
controls are local comparison readings labelled NOT QUALIFIED; harness recovery
is recorded separately and never establishes production cleanup success.

## Quiet-run provider deadlines

`fix_262_routed_sleep` and `fix_262_routed_idle_renewal` use the existing bounded
slate launcher and native sleep controls. Both require Code(0) with a 5000ms
registry timeout and a 60000ms platform session limit. The latter sleeps for
17 seconds and additionally requires at least one successful writer-renewal
marker. Build `umbra-cli` with `--features probe-idle-renewal` for this reading;
normal builds emit no marker. The normal live-server, pinned libnfs, provider
binaries and fresh `UMBRA_SLATE_EVIDENCE` prerequisites apply, with
`UMBRA_INTEGRATION_REQUIRED=1`. CI builds the probe feature before its baseline
userspace suite. This qualifies the observed quiet run, not cancellation,
unlimited session lifetime, or new storage semantics.

The #274 `fix_274_live_sibling_inheritance` and
`fix_274_parked_wait_parent_exit` cases run in the existing userspace registry
harness with native controls and journal reopen. They retain a live descendant
through sibling or parent retirement, then require exact shared-description
write bytes and child wait statuses. They exercise offsets through routed
writes, not host `lseek`. Their self-hosted job is `native-userspace-routing`;
the separate 200-child resource census belongs to `native-qualification`.

The parent-exit case obtains native descendant status from a registered kernel
exit watch. The routed case enables `UMBRA_RSP_LOG` only for its test provider
and reads `descendant.pid` back through storage to bind the actual terminal
packet to that PID's `vAttach` connection. The identity file contains exactly
one decimal PID and a newline; shared stderr is not an identity channel. A
done marker or a fixed record is not accepted as exit evidence.
`fix_274_descendant_exit_status_controls` uses the same self-hosted userspace
job and fixture prerequisites. A nonzero descendant must produce native
status 7 and routed `W07`; a killed descendant must produce native signal 9
and the existing routed fatal `T09` refusal with no completed journal.
Both controls must fail the normal `W00` oracle. All three lifecycle leaves
also aggregate cleanup errors after the existing reopen and cleanup checks.

`fix_274_interleaved_identity_regression` replays a retained interleaved-stderr
fragment. Set `UMBRA_FIX274_RETAINED_RSP` to a full retained log for the same
PID to replace that fragment; the default needs no external evidence file.
`fix_274_identity_and_status_controls` rejects missing, malformed, duplicate or
mismatched identities and connections, and missing, duplicate or wrong terminal
statuses. These parser controls run in the same `transport-raw` test target
without requiring a live server; the lifecycle cases still require the live
fixture and test the actual identity-object readback.

## Inherited root streams

The `stdio201` cases in `tests/userspace_run.rs` pair native controls with the
production CLI over this registry. They require exact pipe/FIFO/socket/pty and
regular-file bytes, preserved offsets/append behavior, fork/exec delivery,
unsupported-endpoint refusal and EOF while a non-isolated control remains alive.
The EOF case creates and verifies its own non-SID-1 session. Launchd's isolated
EOF-at-exit behavior is qualified separately by the CLI's
`f201_pipe_eof_isolated` case. Rust closed-slot sanitation is a native control.
Default SIGPIPE requires a confirmed signal-13 exit and journal completion;
ignored SIGPIPE requires EPIPE and continued execution. A self-pipe control
checks the same behavior independently of inherited stdout.
These streams bypass storage and are neither journaled nor replayed. The CLI
README states the endpoint and terminal limitations.

The `signals284` cases add native/routed disposition pairs for SIGPIPE, SIGTERM,
SIGUSR1, SIGUSR2 and SIGALRM, handler filesystem I/O, timer and inherited-socket
sources, fork/exec, completed-run reopen, concurrent runs and thread-directed
delivery. They use the live raw-NFS setup above and compile
`experiments/fixtures/umbra-fix-284-signals.c`, or use `UMBRA_F284_SIGNALS` as an
absolute fixture override. The unsafe-stop cases also require a platform binary
built with `signal-witness`; a missing witness fails the case. Each requires the
matching owned-stop witness and named refusal.
Identity and ambiguity cases inject metadata faults after a genuine signal
packet; Park proves delayed observation after child release.

`signals284::f284_return_window_rate` is ignored by default. Run it explicitly
with `--exact --ignored --nocapture --test-threads=1` in the same `userspace_run`
target and set `UMBRA_F284_RATE_EVIDENCE` to the output JSONL path. It attempts
six routed metadata trials and records delivery, return-window refusal, or a
separate non-signal failure with its diagnostic. The two-worker local metadata
reading delivered all six signals with no refusal or non-signal failure.
This small workload does not establish a general refusal rate.

`f284_send_error_reaps_owned_tree` additionally requires `shutdown-witness`.
It uses the existing bounded owned-group launcher, requires child-before-parent
confirmed teardown after a possibly completed signal send, and rejects journal
completion. Set `UMBRA_F284_CLEANUP_EVIDENCE` to a fresh directory to retain its
shutdown records and cleanup census. Controlled-transport platform unit tests
separately cover timeout, disconnect, partial acceptance, full acceptance with
an error, duplicate tokens, exec-generation mismatch and cause-before-PC
classification. The controlled sibling-window state test does not qualify a
live sibling-in-window schedule.
