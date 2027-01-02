# umbra-core

Shared byte paths, stable IDs, filesystem IR, storage/journal/namespace/agent DTOs,
and structured errors. Persisted and wire DTO families support serde; BytePath, RegisterSet and
StoragePath validate during deserialization, and write payloads have an explicit bound.
Storage types are available both at the root and through `storage` for compatibility.
This document covers the crate's manifest, `src/` and tests. Ordinary core builds
have no Umbra dependencies and the crate forbids unsafe code. The optional
`spec-trace` feature adds `umbra-spec-trace` for protocol observations.
Without that feature, `spec_event!` erases its arguments before name resolution.
The [callback trace profile](../../spec/routed-request/README.md) checks send,
transmission, receipt and validation as separate observations.

`special_mount::Mount` carries copied filesystem type bytes, native flags and
mount-point bytes. `Rule` is a small data predicate; the production list contains
only `FsType(b"devfs")`. Matching uses the longest mount point on a component
boundary across all mounts, so an ordinary nested mount overrides a selected
ancestor. Platform code captures the data; core performs no mount-table I/O.

`ResolvedAction::LocalHost(PhysicalOperation)` delegates selected host operations.
This includes devfs character device opens during routed runs.
It preserves the original operation and resolved operands for native execution,
without allocating a journal operation or entering namespace preparation.
Neither mount snapshots nor native completion state is persisted for replay.

`FsOp::Seek` carries a signed displacement and origin. `FsOp::Read` with a
position reads without advancing the open description. The supervisor publishes
an absolute seek result only after success, including to inherited views.

## Managed cleanup contracts

`AdmissionLedger` is the pure per-run state machine used by the cleanup owner.
The exported default simultaneous capacity is 64; callers negotiate the limit. Reserve commits a charge
before returning a grant; Entering commits permission before the
caller may acquire a resource. Retiring keeps the charge. Release requires a terminal
creator checkpoint and actual parent collection, a definitive creation failure
with no resource, or proof that entry never occurred. EOF and disappearance are
not collection certificates.

Exclusive mutable access serializes Freeze with grants and entries. Freeze
forbids both. Capacity refusal reports the configured capacity and current count;
it performs no resource side effect. A lost reply retains its charge. Exact
retransmission of the latest request returns the committed result, while older
or conflicting requests fail and freeze admission. Nonce, generation, sequence
and checked arithmetic guard transitions. The replay cache holds one response,
so unlimited session duration does not accumulate a transaction history in
memory. Capacity counts current obligations, never session age or inactivity.

`CustodyRecord` adds Armed, FinishPrepared, Complete and Failed phases to the
authoritative journal, under its writer epoch and a separate run generation.
`RecoveryState::custody` carries replayed custody independently of the permanent
`RecoveryRequired` latch. The wire field is required even when its value is null;
an older reply that omits it fails decoding. Existing unarmed journal records
remain readable. Nonterminal or Failed custody permits recovery inspection only,
and a new writer epoch cannot erase it. Complete remains durable history and
permits normal work and finalization after reopen. A later writer may start a
distinct Armed generation at custody sequence one only with a strictly newer
writer epoch; same-epoch or reused-generation restart is refused.

The macOS runtime uses these contracts for CLI and registered executable-library
runs. `managed::Ticket` retains the first cleanup origin and deadline; progress
and forwarding cannot renew it. `CleanupPath` allocates `26.35 + 4C` seconds for
trusted cleanup and `30.6 + 8C` seconds for notified failure, where `C` is the
negotiated simultaneous obligation capacity. These are conditional cleanup
windows, not command lifetime limits. Runtime process ownership belongs to
`umbra-isolation`; this crate defines and validates the messages.

The accepted activation residuals remain explicit: total loss of all caller
notification routes before any Start has no proven finite caller-return bound.
Custody is retained and the outcome remains failed or unconfirmed; there is no
session-age or inactivity timeout. Cleanup-owner, guardian or relay loss can
leave orphaned helpers; a stalled owner requiring forced fallback and late
kernel creation after Entering can also leave collection unconfirmed. The kernel
case where the tracer itself ends while holding a program remains outside this
work. These conditions never establish clean completion. Admission and custody
state-machine transitions perform no I/O; runtime peers supply durable and
parent-collection evidence before invoking them.

On Unix, `launch_stdio::LaunchStdio` owns validated copies of the caller's
standard streams. It accepts tty, pipe/FIFO, Unix stream, regular-file and
descriptor-identified null endpoints. Its private ancillary transfer preserves
open descriptions and offsets, validates the three received handles, and sets
CLOEXEC. Only a platform advertising `launch-stdio-v1` can receive this payload;
an invalid transfer or uncertain acknowledgement invalidates the connection.
The handles are runtime capabilities, never serialized run metadata.
Owned sources in standard slots are duplicated above fd 2 before admission,
preserving their open descriptions while preventing overlapping spawn mappings.
Ancillary send and receive share the frame's absolute request deadline. Each
attempt refreshes the remaining socket timeout instead of restarting the budget.
Sends retry only no-payload EINTR/EAGAIN results; short sends and other uncertain
outcomes invalidate the connection without resending descriptor rights.

With the test feature `descriptor-work`, `Connection` logs the role, direction
and framed byte count (including the length header) to `UMBRA_DESCRIPTOR_WORK`
when set. The test counts requests on send and bytes in both directions.

`capabilities` holds the open capability names crates negotiate over the provider
handshake, so every consumer spells the same requirement the same way. They are
configuration strings, not a backend enum: a name maps to no implementation, and
advertising one is a claim to be qualified by measurement.

`sandbox` carries `SandboxProfile` and `SandboxRequirement`, the rendered
enforcement policy attached to every `LaunchSpec`. The requirement has no default
and no `Option`, so a launch cannot become unsandboxed by omitting a field;
running without a policy is the explicitly named `UnsandboxedExperiment`.

`UmbraError::launch_tree_terminated` carries explicit backend evidence that a
failed launch's tracees were reaped; it defaults to false, including when absent
on the wire. Error categories alone provide no termination evidence.
Supervised completion requires the separate complete shutdown ledger and owned
provider-exit confirmation; this legacy flag cannot replace either.

`UmbraError::diagnostics` carries preceding context across managed result
forwarding. Display writes those details before the original category, operation,
context and errno line. The primary error remains typed rather than being
embedded in another error's context.

`ErrorKind::ProcessFailed` reports a supervised child that exited nonzero or was
signalled, which is a run result rather than an Umbra malfunction.
`TraceEvent::Signal` carries a single-use `SignalToken`; the matching
`ResumeMode::Signal` must return its task, thread, exec generation, stop sequence
and signal unchanged. A token is live backend authority, never durable replay
state. Backend qualification determines which signals and stopped states admit
delivery; the type alone does not grant a capability.
`PersistencePolicy::NfsClientFsync` distinguishes a mounted run whose durability
boundary is the client fsync from local development and from unqualified strict
remote persistence. `StorageCapabilities::features` is the open extension point
for narrowly qualified storage behavior, defaulting to empty so older encodings
still decode and an absent name grants nothing.
`capabilities::STORAGE_OWNERSHIP_FIDELITY_V1` is another name that uses it: a
backend advertising it applies the `uid`/`gid` a `MetadataUpdate` names and
reflects the result in the next `BlobStat`. It claims what the kernel permits is
applied and a refusal reported, never that every chown succeeds, so a consumer
requires the name to decide whether to attempt an ownership carry and still
handles `ErrorKind::Denied` on the attempt. Adding it changed no struct and no
`PROTOCOL_VERSION`, which is the property the `features` set exists to give.
`capabilities::STORAGE_TIMESTAMP_FIDELITY_V1` is its sibling and reads the same
way: a time the backend can represent is applied and anything else is refused
whole, never that every time is settable. `umbra-storage-local`,
`umbra-storage-nfs` and `umbra-storage-tar` refuse timestamps outright and do not
advertise it. A consumer requires it to decide whether to *try*: without it a
`utimensat` is refused to the tracee at `resolve`, before any journal record
exists, rather than reaching a backend that answers `UnsupportedCapability` from
inside `prepare` where the durable intent is already flushed and the only outcome
left is a stopped run.
`FinishRunRequest`,
`FinishRunReceipt` and `FailedRunRequest` describe the namespace run lifecycle,
which `capabilities::NAMESPACE_RUN_LIFECYCLE_V1` names for the handshake,
and `JournalLifecycle::RunCompleted` is the durable completion record for a fresh
command run — not a checkpoint, and no authority for takeover.
`JournalLifecycle::RecoveryRequired` is the session's own verdict that its effects
could not be accounted for; since
[#65](https://github.com/invakid404/umbra/issues/65) it has a writer, and
`RecoveryState::recovery_required` is how a backend reports that verdict back to
the namespace owner. It carries no `#[serde(default)]`, so a payload from a peer
that predates the field fails to decode rather than silently reading as "no
verdict"; adding it changed no on-disk format and no `PROTOCOL_VERSION`. `OperationId::derive`
mints distinct storage operation identities from one logical transaction, because
a backend may bind an operation ID to the single idempotency key it was first
used with.

`JournalLifecycle::MappedStoresOpen` names a file that programs can store to through a
mapping, before the first of them can. With no file it settles all files named before.
`RecoveryState::mapped_stores` has those that no record settled. It too has no
`#[serde(default)]`. A log written before this record decodes as it did.

`AbortReason::KernelRefused(Errno)` is the one abort reason that reports an
observed syscall outcome rather than a failed interception: the rewritten call
reached the kernel and the kernel refused it, and the tracee is owed the errno in
its own return register. Every other variant still means the interception broke
down. It is a licence for the namespace to reconcile instead of poisoning, not an
instruction to — a namespace that cannot account for the aborted transaction's
effects, or cannot take them back, must still refuse, and may discharge that
obligation with a conservative approximation that refuses more often than
strictly needed. Rolling anything back is the namespace's own business: this
crate neither promises it nor requires it. The overlay now records an undo for
every prepare-time creation it makes — file (`unlink`), directory materialised
over nothing (`remove_directory`), and logical symlink (three ordered `unlink`s
of its backing index, target blob, and placeholder) — and on a corroborated
`KernelRefused`, `abort` unwinds the recorded list in reverse insertion order;
the three `unlink`s inside a symlink entry run in field order (backing index
first, so no later removal outlives the identity-dependent name that resolves
the index — see [#69](https://github.com/invakid404/umbra/issues/69)). An undo
that
itself fails still poisons. Unlink destruction is deferred to commit, so abort
does not restore deleted shadow data (see
[#66](https://github.com/invakid404/umbra/issues/66)). A `KernelRefused`
whose errno the session did not observe never reaches the reconcile path at
all — no recorded undo runs, and the abort poisons unconditionally. See
[#53](https://github.com/invakid404/umbra/issues/53) →
[#55](https://github.com/invakid404/umbra/issues/55) →
[#64](https://github.com/invakid404/umbra/issues/64) →
[#69](https://github.com/invakid404/umbra/issues/69) for the arc. The variant is
appended, so already-encoded values still decode; a peer built without it cannot
decode the new name. That enum's own growth did not move
`provider::PROTOCOL_VERSION`, because both ends ship together in-tree; the
version does move for a change to the *transport's* request or launch shapes,
which is what took it to 3 below.

`provider` contains runtime registry descriptors, JSON encoding and bounded private
Unix transport primitives. Common protocol version 4 requires current installation
descriptors and rejects older peers before sandbox/rewrite request decoding. Version
2 added the sandbox launch policy and the rewrite messages; version 3 added the
platform's `IoBuffer` request and the two `LaunchPolicy` fields below. Both are
wire-visible, so the number moves with them rather than after them: a version-2
platform provider handed a version-3 `Launch` would deserialize a policy with
neither field and launch a tracee that is neither interposed nor descriptor-fenced.
Version 4 encodes role bytes as text when they are UTF-8 without C0 controls,
otherwise as a byte array. The 32 MiB bound counts encoded bytes at each layer.
Role-specific schemas, proxies and dispatch belong in the
five trait crates. Runtime executable paths/options never belong in checkpoint identity.
`provider::accept_connection` exposes the same identity/role/version/capability
handshake as `accept` for injected private connections such as test socketpairs.

Frame I/O failures on established provider connections retain
`StorageUnavailable` and `provider.transport`, while naming the connection's
provider role. For these operations, EOF and broken-pipe messages report an
observed peer closure; invalidated connections and expired request deadlines
report local closure. Other I/O errors retain their underlying cause without
attributing who closed the connection. The role survives managed handoff. This
context identifies the connection, not the process or event that caused its end.
The one-shot launch-stdio descriptor transfer is an exception: its send and
receive I/O failures are `Io` errors in `launch.stdio` without the provider role,
while its deadline checks and socket-timeout setup use the transport context.
Received-descriptor validation can also return `UnsupportedCapability` errors.

A registry's `timeout_ms` (default `provider::DEFAULT_TIMEOUT_MS`, 5000, bounded to
1–60000) is the authoritative deadline for a whole request, callbacks included: it is
the bound a backend's own in-process timeouts are sized to fit inside, so the backend's
outcome surfaces instead of a deadline miss. A missed deadline invalidates the
connection. For a client that owns its provider child, dropping the client kills
the provider and reaps it with a bounded
wait — a child still stuck in the kernel is handed to a detached reaper thread rather
than blocking the caller, so teardown proceeds and at worst a zombie outlives the drop.
An owner about to exit without destructors calls `Client::stop_idle` instead. It
stops and waits for the provider only when every request sent has its matching
answer, and never waits past the instant the caller gives. This call leaves alone a
provider that may still be working on a request. Collection can still go
unconfirmed: the call then logs a warning and the owner exits.
Managed connection setup places the child in the cleanup owner's custody and
hands the stream to the worker separately. Dropping that worker connection
invalidates the stream without taking over the owner's collection responsibility.

`shutdown` defines `platform.shutdown-ledger.v1`: instance-scoped slots reserved
before acquisition, a frozen accepted inventory, and final resource dispositions.
Slots retain parent, generation, captured identity and exec-replacement
relationships. Never-created slots need explicit disposition; acquired tracees,
owned tracers and Mach rights need their respective accounting, collection and
release evidence. Validation rejects pending, omitted, duplicate, unknown or
mismatched obligations. Parents must be earlier tracee slots; every tracer and
task right needs one. Native child reservations retain the creator's generation,
while acquired rights and tracers use their tracee's attachment generation.
These records are ephemeral protocol data, with no
journal format change.

After a validated platform Final, `Client::confirm_provider_exit` waits for its
owned child without killing it, using the existing 100 ms reap grace. Failure
preserves the ledger proof but prevents successful closure. Emergency Drop of a
client with an owned child retains its existing kill/reap behavior and never
establishes ledger proof. A managed worker client has no owned exit waiter; its
cleanup owner supplies the separate parent receipt.

Check with `cargo check -p umbra-core`.

Derived operation IDs are reproducible for a fixed seed and `(salt, index)` pair
and distinct across pairs for that seed. They are opaque 128-bit values; consumers
must not rely on UUID version or variant bits. Transport retries reuse the
already-built request context.

<!-- memoria:section id="userspace-routing" files="src/namespace.rs src/provider.rs src/provider/** src/lib.rs" -->
## Userspace routing

Three types exist for a run whose storage has no kernel-visible path, where the
tracee's file operations are serviced by umbra rather than by rewriting a
syscall's path operand.

`IoBuffer` is a tracee memory buffer a routed data transfer names. It is
runtime-only in exactly the sense `PhysicalPath` and `MemoryWrite::address`
already are: an address in one stopped task at one moment, never an object
identity, and never a manifest or journal payload. It exists because `FsOp` is
deliberately ABI-independent, so the address has to travel beside the operation.

`RoutedRequest` carries the four things such an operation needs and its `FsOp`
cannot: the descriptor to answer an `Open` with, the buffer a `Read` fills, the
bytes a `Write` persists, and their `WriteExtent`. The extent says whether the
answer may be short, must be whole, or that a later byte could not be read; a vector
read also uses `Whole`. `FdState` gained the `offset` those transfers move,
because `FsOp::Read`/`Write` carry `offset: Option<u64>` where `None` means "at
the descriptor's current position" -- and without the field there was no position
to mean. For a write of at least one byte on an append descriptor, `None` means the
file's current end.

`FsOp::GetDescriptorFlags { fd }` queries the live descriptor table. It carries
no pathname or memory buffer and changes neither the shared file offset nor the
journal. The public macOS `fcntl(F_GETFD)` shim supplies it for high routed numbers and tracked low aliases. Ordinary native descriptors
remain on the kernel path. Public `F_GETPATH` returns the recorded logical name;
`F_GETLK` reports unlocked because routed record locks cannot be acquired.
`FsOp::SetDescriptorTimes` sets the times of an open file and names no path.

`LaunchPolicy::interpose` and `LaunchPolicy::descriptor_limit` are set together
or not at all. Lowering both soft and hard `RLIMIT_NOFILE` keeps the kernel
below the ordinary routed allocation range (4096 and above). Public `dup` and
`dup2` share the position but clear close-on-exec on the new descriptor. A live
self-duplication changes nothing. A routed `dup2` below the fence reserves a
kernel pipe read end, so calls outside the wrappers and traced stubs can see a
pipe instead of `EBADF`. A copy by `F_DUPFD` reserves its number with a marked
socket instead, which `DescriptorInspection::Reserved` reports. Close releases the
slot, also from the system library; a close that does not pass through the
interposer stops the run before partial release of a `dup2` alias.
<!-- /memoria:section -->

`spawn` defines the action plan and authorization records used by the
experimental packed-spawn protocol. `SpawnToken` identifies the parent, issuing
thread, run and exec generations, and request sequence. `SpawnAuthorization`
binds that token to the plan digest and descriptor-table generation. Platform
validation and supervisor authorization remain separate; these wire types alone
make no ABI portability or cleanup guarantee.
`SpawnAction::Unsupported` retains an opcode's position until the supervisor
can compare it with virtual operands in caller order. It never authorizes that
opcode; the platform also rejects it before kernel execution.
`TraceEvent::ScriptLookup` asks about one absolute path for a stopped task
and thread, or in a routed run about a library's plain name in the working folder. `ResumeMode::ScriptBase` reports an unchanged path, a modified
path, a host file the run removed, a run file or link known not to lead to a
script, an unchanged path that leads to no file, or an unverified lookup. It carries no file data and grants no
descriptor actions.

`SpawnAction::Chdir` carries the original starting directory bytes.
`SpawnDirectories` binds ordered `SpawnPath` replacements and the expected
kernel directory identity to the same authorization in a separate message.

## Logical filesystem metadata

`FilesystemBinding` is the full `(RunId, overlay-v1)` authority key captured
in `FdState::filesystem` at routed open. Inheritance serializes that key;
missing legacy bindings refuse metadata with ENOTSUP. `FilesystemMetadata`
describes the composed namespace, not an inode or physical export.
`FilesystemStatistic::Undefined` denotes unavailable aggregate statistics,
not zero or unlimited space. `FilesystemQueryToken` and `FilesystemReply`
carry runtime request, task, thread and image identity; they are not
journal or manifest data. No independent stop generation is tracked.

The v1 capability serves descriptor queries only. Pathname filesystem metadata
retains the native host view; no path/descriptor equality or host-mount isolation
is promised.

`PLATFORM_BOUNDED_EVENT_POLL_V1` names the platform's bounded Event/Idle exchange.
It is a role capability under common protocol version 4, not a change to common
framing or the registry timeout. The role request/response remains in
`umbra-platform`; legacy NextEvent encodings are retained.

## Local open provenance

`PreparedOpen` carries the resolved logical path and optional directory object
identity in `PreparedAction`. `DescriptorIdentity` carries native device, inode,
birth time and type, without a pathname. `DescriptorInspection` distinguishes
a directory, a non-directory descriptor, the marked stand-in of a routed copy
(`Reserved`) and a closed number; inspection failure
uses the ordinary error channel. These values describe transient runtime state.
