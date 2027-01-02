# umbra-supervisor

Synchronous run composition and the debug-control event loop. Runtime
dependencies include `umbra-core`, the five contracts, and, on macOS,
`umbra-isolation` for managed process ownership. On macOS the supervisor
uses `rustix` and `libc` to check long names in a spawn's starting directory
in local development without interposition and in routed NFS runs. The
read-only lookup needs a host directory. If the directory exists only in
the routed store, the walk refuses names longer than 255 bytes.
`rustix` also asks the kernel, once a program sets it, whether it keeps `FD_CLOFORK`.
The supervisor also uses `libc` for the open flags on a guarded host copy
and `tempfile` to stage the bytes before recording intent.
`umbra-storage-local` and `umbra-journal-file` are dev-dependencies: the
integration tests bind a real overlay over real storage on tempdirs, and build a
run's durable journal state directly before reopening it. The reopen suite skips
when provider executables are absent, and fails instead under
`UMBRA_INTEGRATION_REQUIRED` (`tests/reopen.rs::provider_bin`). Observer-failure
scenarios require `UMBRA_TEST_OBSERVER` or `UMBRA_INTEGRATION_REQUIRED`; enabled
cases require their provider binaries. The same-process native overlap and
managed-library cases require `UMBRA_INTEGRATION_REQUIRED`.
This document covers the crate's manifest, `src/` and tests, including managed
dispatch, observer forwarding, namespace custody and finish arbitration.
`directory.rs` holds the
`DirectoryEncoder` the overlay requires for `FsOp::ReadDir`: the engine resolves
the merged entries and this side turns them into the native records the tracee's
`getattrlistbulk` reply expects, using the wire format in `umbra_platform::dirents`
so the encoder and the macOS backend read one source rather than two copies of
the layout. For `getdirentries64`, the encoder instead emits Darwin dirents
and reports the byte count. The last nonempty page sets the EOF flag;
only a zero-byte reply uses the end position. Other positions are opaque
cursors in the merged listing. The encoder is injected in `launch_prepared`, which is the single path every
launched run takes, and gated on the run being routed and on the negotiated ABI —
a rewrite-backed run never reaches the encoder and never gets one.
It links no backend and selects none: storage,
journal, platform and agent arrive as contracts, and backend choice stays in
registry descriptors.

For a successful sequential read over routed NFS with `darwin-arm64-abi-v1`,
the supervisor sends only the outcome to `emulate_result` after all writes
succeed. The bytes are already in the program's buffer. A failed write stops
before that register request. `pread` keeps the full answer; `readv` and `preadv`
send only the outcome.

Those bytes go through `copyout_read`, which reports where the copy ended. At a
protected page the read fails with errno 14. The position of the open file
description, shared by every descriptor that refers to it, then moves to the last
whole 16 KiB file page copied, and never behind the start, as native's does. The
move is a routed effect like any other: it is recorded at the entry and applied
after the failure is observed. An unmapped destination ends the run as before
(#126). A vector read also keeps each part it filled whole, and an unmapped part
answers errno 14 instead. A range that ends past the last address counts as one that
cannot be read or filled: the supervisor checks it itself, because the platform client
ends the run on it. If the task has gone, the call is aborted and the position stays.
The supervisor cannot tell whether a read's thread was stopped: the platform sends
the same entry and return events for a read it took from a shared page.
A successful routed `dup`, `dup2` or `F_DUPFD`, and the drop of a copy that lost its
mark, call `descriptor_alias_changed` on the overlay. Replacing a descriptor can leave its path, object and offset equal
even though the next read uses a different open description.

Routed children inherit the directory identity captured at launch or a
successful directory change. The supervisor uses checked copyout for `getcwd`
before any transaction, so an invalid address leaves no pending operation.
Shared and exclusive `flock` owners are open descriptions in `ofd.rs`; inheritance shares
the lock and the last close or an explicit unlock releases it. When live
open descriptions have the same file ID but different copy origins or
creation operations, new lock requests are refused until the ambiguity ends.
This state is
local to the run and is not journaled.

`umbra_supervisor::run(spec)` retains the unarmed synchronous composition path.
On macOS, managed library callers register helper entry and use
`RegisteredRole::prepare` with `external_caller=true`, followed by `execute`;
registration alone does not change the plain `run` call. The relay and guardian
collect their children, while a separate cleanup
owner retains the platform connection through worker failure. The worker
persists Armed custody before launch and requires validated closure and actual
provider collection before preparing durable completion. See
[managed isolation](../umbra-isolation/README.md) for registration, bounds and
failure guarantees.

Helper readiness is validated before namespace preparation under the shared
two-second cutoff. Preparation runs outside that allocation, as it did in the
original supervisor. The existing five-second Armed persistence allocation starts
once afterward; authorization carries that cutoff through forwarding. A delayed
preparation test covers success past two seconds and a separate late failure
checks callback refusal and actual helper collection.

Managed startup, observer forwarding and parent collection wait on descriptor
readiness or process-exit events under their original cutoffs. A silent observer
does not prevent independent cleanup notification. Once the managed completion
channel delivers a structured result, reported errors retain their original cause;
helper failure details precede it, with normal helper termination reported as an
exit code. Before arming, storage setup failures use the existing worker-to-relay route
and caller channel to carry the structured cause. Delivery makes one nonblocking
flush attempt under the original readiness cutoff; failed delivery is reported
and leaves the run failed. When a run owner cannot deliver its final failure
report, it prints the delivery error and the original failure on stderr.
Parent collection retains its existing allocation.
The CLI can also print helper rollback diagnostics alongside the primary error.

`umbra_supervisor::resume(spec)` — also reachable as `Supervisor::resume`, and as
`Supervisor::recover`, which is the same call — reopens an existing run and
reports whether what the last session left can be reconciled. Checkpoint and
handoff remain `NotImplemented`, and so does reconciliation itself: a reopen
diagnoses, it does not repair.

## `resume(ResumeSpec) -> Result<ResumeOutcome>`

`ResumeSpec` carries the provider registry, the run ID, the workspace as it was at
creation, and the persistence selection. No program is launched, so there is
no `RunLaunch` and no observer.

Admission is **shared with `run`, not restated**. `admit_run` holds everything
that describes the run: registry validation, the strict-remote refusal, the
workspace checks, the refusal of any registry configuring a `namespace` role, the
storage descriptor's persistence-mode capability, and the presence of the journal
role. `validate` calls it and then adds what describes the *launch* — the
`--experimental` acknowledgement, the `RunLaunch` shape,
`experimental-open-rewrite-v1` and the required platform capabilities. `resume` calls it
and adds nothing, because it resolves nothing, rewrites nothing, launches no program
and requires no launch capabilities. On macOS local resume connects the platform
to capture mounts before storage acquisition. Routed resume requires no platform
and captures no host mounts; Linux retains inspection-only resume.
`ResumeOutcome::captured_mount_count` reports that capture, not a tracing claim.

That split is a correction, and worth stating as one: this path first re-derived
`run`'s admission and dropped a clause twice — the persistence capability, then the
namespace-role refusal — each time letting a reopen accept a registry `run`
refuses. One list means a third omission cannot be written.

The sequence is then `run`'s opening half with three differences. Storage is opened
with `OpenRunIntent::OpenExisting` rather than `CreateNew`. The journal gate is
narrower: `run` refuses *any* non-fresh journal, which is right for what it guards
— a `CreateNew` that comes back non-fresh is a storage/journal disagreement, not
recovery — while a reopen refuses only what `Overlay::bind` refuses, a checkpoint
or a torn tail, and lets `bind` classify the rest. And no program launches, so
teardown is `fail_run` with `tree_terminated: true`: honest rather than
pessimistic, because no tree was ever started, and the only teardown a poisoned
session accepts.

`ResumeOutcome::recovery_required` is the verdict, read from the bound session
through `NamespaceSession::requires_recovery` rather than re-derived. `Ok` means
the reopen worked, **not** that the run is usable; a caller that ignores that
field has ignored the point of the reopen. `ResumeOutcome::mapped_stores` names the files
that programs could store to through a mapping when the run was cut off, and the local
copy kept of each in `<state_root>/<run-id>/mapped`. Such a run always needs recovery.
A run that completes removes that folder.

The writer epoch is not managed here. Every backend already advances it across a
reopen: `umbra-storage-{local,nfs,tar}` read the run's persisted epoch in
`acquire_writer`, add one and write it back durably on every acquisition, and
`umbra-storage-nfs-userspace` derives an `epoch_floor` in `open_run` that is zero
for `CreateNew` and the run's own recorded epoch otherwise, then admits at
`floor + 1` and treats a marker below the floor as the regression it is. A bump
here would be a fifth mechanism racing four.

## `run(RunSpec) -> Result<()>`

`RunSpec` carries the provider registry, a `RunLaunch` (a `CommandLaunch`, or an
`AgentLaunchRequest` that is refused as unimplemented), the approved workspace,
a `RunPersistence` selection, the experimental acknowledgement, and an optional
`RunObserver`. The observer carries run status to the caller; the synchronous
`run` path reads no stream. Local descriptor capture and cwd lookup warnings
write diagnostics to stderr. Managed dispatch also reports failed
cleanup and abrupt worker termination on stderr. The test-only renewal probe
described below writes a successful-renewal marker to stderr.

The staged order is fixed, and each stage's failure decides what may be released:

1. Validate the request and the registry's declared capabilities. Nothing is
   opened until this passes, so an unqualified configuration fails first. A
   registry that configures a `namespace` role is refused outright at this stage,
   whatever its descriptor declares: stage 5 always binds the built-in overlay
   (`standard_namespace`) and never opens a namespace descriptor, so admitting one
   would silently discard it. `namespace-run-lifecycle-v1` names the capability
   such a provider will have to advertise, and an unqualified descriptor is told
   so first, but declaring it does not admit the run.
2. Capture and validate owned copies of the caller's standard streams, then
   inventory the approved workspace and derive the run's `ImmutableBaseContract`.
   No stream bytes are read or recorded. Capture the platform mount table before
   opening storage: managed runs use the existing connection in the read-only
   preparation phase; unarmed runs connect once and retain the session.
3. Connect storage, `open_run(CreateNew)`, then `acquire_writer` with
   `TakeoverPolicy::Refuse`. There is no stale-writer takeover. The writer
   identity is the backend's when the backend already has one:
   `RunBinding::admitted_writer` reports the identity a backend that admits in
   `open_run` has already written into a durable marker, and acquiring under a
   different name is asking it to report an admission that writer never
   obtained. An identity is minted here only when the binding reports none.
4. Open the journal against the run's `control/` binding with the same run,
   writer identity and epoch, rejecting a non-fresh recovery state for CreateNew.
   A **routed** run -- storage with no kernel-visible path -- instead journals
   under `RunSpec::state_root`, and mints a nonce into both the store's
   `control/journal-id` and the log's first `Started` record. See *Routed runs*.
5. Bind the namespace over those already-open sessions, handing it the lease so
   one owner renews, releases and mutates.
6. Render enforcement from the run's own root, re-verify the workspace inventory,
   then finish platform adoption, require exactly one advertised architecture and one
   matching ABI capability `<platform>-<arch>-abi-v<decimal version>`,
   require `bounded-event-poll-v1` and `platform.shutdown-ledger.v1`, and launch stopped.
   Before launch, the platform must acknowledge the one-shot `launch-stdio-v1`
   transfer. `RunObserver::stdio_adopted` then allows the CLI to release its
   stdin/stdout references. The default leaves embedding callers' originals
   unchanged; stderr remains available for CLI diagnostics. Provider stdin/stdout
   remain null. The platform consumes its received copies at root spawn.
   Endpoint adoption does not mean every role has been constructed; startup can still fail after this event.
   Ordinary and hostile-payload unwinds from `stdio_adopted` become
   `run.observer` errors. Once Armed, managed failure handling retains unresolved
   custody; the unarmed preparation path closes the journal and releases writer
   ownership. As with `prepared`, this contains unwinding panics, not a process
   configured to abort on panic.
7. Drive events, then consume the platform session through confirmed shutdown:
   freeze its resource inventory, validate every final disposition after backend
   destruction, and collect the owned provider process. Managed finalization
   uses PrepareFinish and CommitCustody with the same terminal certificate.
   PrepareFinish flushes data and the durable decision; CommitCustody records
   Complete before releasing writer authority. The unarmed path retains
   `finish_run` and its completion record.

Before a routed worker ends itself, because its run owner was abandoned or arming
failed, it makes one attempt to stop and collect its idle storage and journal
providers. Both share one 100 ms ceiling, never past the guardian's cutoff. The
worker leaves alone a provider with a request outstanding, a pending writer release
for example. That provider can finish or fail on its own. In a dedicated guardian
session, the session sweep described below can stop it first. The overlay forwards
the stop to both sessions. The supervisor's `TerminalJournal`, which shares the
journal with the terminal recovery marker, forwards it on to the journal's provider
client. It never waits for a journal in use elsewhere: that provider counts as busy
and is left alone. Local development and mounted runs make no such attempt, and no
code in the worker runs when something else ends it.

When the worker ends abruptly in a dedicated guardian session, the guardian
first collects its managed children, then applies the existing session drain and
sweep to ordinary journal and storage clients. Their sweep outcome is separate
from managed parent collection. After a complete sweep, the guardian can report
the actual worker wait status on the existing ordered observer channel within
the committed cleanup cutoff. Interrupted exchanges or incomplete cleanup stay
failures. The CLI mirrors that status after collecting the guardian; a library
caller receives an error and remains alive. A guardian sharing a terminal
session has no authority to sweep it.

During a routed parked wait, a signal to a running sibling still goes through
the supervisor. The platform keeps parked callers out of the resume, queues
stops during quiesce and closes delivery at shutdown. It handles the selected
child's `SIGCHLD` when a saved waiter wakes or a sibling waits first. A caught
`SIGCHLD` that the kernel gives to a running sibling runs its handler there,
beside the parked waits, except inside a return window or while the platform's
own interrupt is on its way. While the wait for A is parked and A is unfinished,
a signal for B that stops a parked thread or meets an open return window can run
on a parked thread that does not block it once the window closes. That handler
returns to the saved entry with A still parked. If no thread can take the signal,
delivery may be later. The platform delivers a caught
signal with `SA_RESTART`, including `SA_SIGINFO`, on that continuation without a
supervisor signal token. For an exit that the platform identifies, it gives the
handler the child's PID, code, status and user. For `SIGCHLD`, the platform
refuses before answering if restart is off or the handler makes a traced call,
including a nested call to the same `wait4` stub. While a waiting thread runs its
`SIGCHLD` handler, threads with handlers of their own can run beside it, but only while
another thread's wait is unfinished, or from an ordinary signal to such a thread until the
next stop. Other siblings stay held, and the platform ends the run if a handler that runs
alone passes its limit while a held thread is at a call, or is or may be in a handler (#242). Several callers can be parked at once. Another `SIGCHLD`
during the handler nests on the handler's own thread; a second eligible waiter can also
start its own handler before the first returns; otherwise the call may follow. An
ordinary signal that a parked thread takes while it is held is also delivered by the
platform, without a token and without an event for the supervisor.
Its handler can run beside another waiting thread's `SIGCHLD` handler. One moment
remains in which such a signal can be lost; the
[command README](../umbra-cli/README.md) says when the run ends for it and when
nothing reports it (#632).

A qualified signal event is resumed with the exact backend-issued token. The
supervisor does not infer a disposition or retry a failed delivery. Handlers use
the ordinary event/namespace path. Signal stops themselves are not journaled;
a completed-run reopen does not replay delivery or launch a program. The library
installs no process-wide signal guard and does not change an embedding caller's
dispositions or thread mask, including overlapping run calls.

`Ok(())` requires a successful root status **and** a clean teardown. A nonzero or
signalled child after a clean teardown is `ErrorKind::ProcessFailed`. A failure
after the lease is taken releases writer authority only when the supervised tree
is provably gone; otherwise the run is left recovery-required with the writer
marker retained, and the primary error is preserved with cleanup damage appended.
A failed launch uses the same shutdown barrier. The legacy
`launch_tree_terminated` diagnostic alone cannot establish closure.

`RunObserver::prepared` returns `Result<()>`. It runs after namespace preparation
and the platform capability handshake, before target launch. Managed runs also
require the cleanup owner's successful setup result, published within the existing
GO authorization deadline. Failed owner setup reports neither `prepared` nor
`finished`; `stdio_adopted` may come first. Cleanup can close the result route
before the caller receives the original setup error, leaving an aggregate role
or transport error. A returned error or
an unwind panic enters failure cleanup. An Armed managed namespace remains
recovery-only unless its terminal custody proof is completed; an unarmed
namespace can release its writer with a proven-empty launch tree. No `finished`
or teardown-warning callback is produced. A caught panic has a fixed diagnostic; its arbitrary payload is
neither formatted nor dropped, preventing a second panic from interrupting
cleanup. A terminal callback unwind fails the managed observer exchange while
parent guards continue collecting their children. The unarmed path lets it
unwind.

A preliminary termination error may be superseded by a complete shutdown proof
and provider collection; its diagnostic remains a teardown warning. Missing or
invalid Final, unconfirmed obligations, and provider-exit failure prevent
completion. A validated ledger retains `tree_terminated=true` even if provider
collection fails. Loop errors stay primary, with closure diagnostics appended.

Before failure cleanup, a supervisor-private forwarding journal appends and
flushes the existing `RecoveryRequired` marker when platform closure fails.
Marker-write failures remain errors and cannot permit completion. A loop refusal
with confirmed closure does not add that marker. Managed custody records are
additional durable transitions. A logical loop failure may still complete
cleanup custody when independent terminal proof exists, while returning the
original error and suppressing `finished`.
`RunObserver::finished` runs only after managed custody commit or unarmed
`finish_run` succeeds. A finish error
enters namespace failure cleanup; an error after a durable completion record
cannot erase that record and still suppresses the success callback.

Provider `timeout_ms` must be positive. Renewal is checked at every provider
boundary and scheduled at half the lease interval, with a 100 ms floor
(`umbra_overlay::renewal_interval`). The overlay uses the same interval between the
storage pieces of one call.
Configurations are rejected when the provider timeout consumes half the lease
or the floored interval leaves no timeout headroom before expiry.

<!-- memoria:section id="event-loop" files="src/events.rs src/lib.rs src/native_admission.rs src/ofd.rs" -->
## Event loop

A routed `mmap` stops twice. At the first stop the supervisor asks the overlay which
local file to lend and the platform to lend it. At the second the program has made the
kernel's call and says whether it worked. If the overlay then wants a private mapping made
again, both stops come once more, and the program's other threads wait until the last one. With no descriptor number free, Umbra places the mapping at a stop in between.
A zero length, or an offset or a fixed address that is not aligned, gets `EINVAL` before any
loan. A missing descriptor returns `EBADF`. If Umbra has no file to lend (a limit of Umbra,
no room, or a name that went or shows another file), the platform first asks the kernel
about the same form on an empty file, if there is room for one. A call that is not valid
gets that errno. Any other failure ends the run at once. With no room for the local copy a
plain private read is copied; any other valid call ends the run. `msync` also has two stops: which parts of which views the range shows is noted
before the kernel's call, and they are sent to the store after it, if it worked.
Closing or reusing the number has no effect on a mapping.

The first change of a host file that programs map shared makes `resolve` name a view. The supervisor
has the platform move the mappings and resolves the call again, once per mapped file.

For `ScriptLookup`, the supervisor records the stopped thread, asks the
namespace to classify the requested path in the run and replies
with `ScriptBase` on that thread. An unchanged script can prompt a second
lookup for its interpreter while the same launch stays stopped.
This happens before any packed spawn
preparation. It neither prepares a write nor records a child.

In a routed run the path can also be a library's plain name. The supervisor joins it
with the run's working folder and asks about the full name. The namespace gives the
folder's present name after it has checked the folder's identity, as for a relative read.
If the full name is unchanged or missing on the host too, the supervisor puts it into the
stopped call before it replies. If the run removed the file, it replies so, and the
platform tells the loader that the file is missing. Otherwise the run ends, and the
message gives the reason: the run added or changed the file, the name is too long, the
lookup failed, or the folder is not known. If the run removed the folder itself, the
file is missing too.

The data volume shows most files of the host a second time, and the run keeps its changes
by name. If the run did not change the name it is asked about, or removed it, the
supervisor also asks about the file's names on the other side, for each link on the way
too. Two names belong together if they lead to one entry of the host. A file that was
removed under one of them, and not changed under the other, is missing. If the run has a
file of its own under the other name, the supervisor replies that the file is changed. The
platform then refuses to load or start it, and the message names both names, but it still
tells a running program its own path. For a library's plain name the supervisor refuses by
itself. A change that cannot be ruled out ends the run. A mounted run is asked about one
name, as before.

`Supervisor::launch_prepared` takes ownership of the stopped tree.
`run`/`step`/`handle_event` maintain process, thread and exec-generation
inventory, service lease renewal between provider/namespace calls (including
ABI memory callbacks and before resuming), and process one syscall at a
time: decode through the negotiated ABI, resolve through the namespace, prepare
(which journals intent and performs copy-up or creation), ask the platform to
prepare the physical rewrite, apply it, then resume to the matching exit, observe
the outcome and commit or abort. In a run with routed NFS persistence a
rewritten stat or access check is only rewritten and resumed, with no
transaction, as described at the end of this section.
Not every operation reaches the kernel: when the
namespace answers `resolve` with a refusal for the tracee, `deny_to_tracee`
emulates that errno into the return register and resumes, so no intent is
journalled, no rewrite is prepared and the syscall never executes. Its call sites share that implementation, and the refusals that reach it are
enumerated over it in `src/events.rs`. Overlay collision answers use this path
for existing-target exclusive creates, mkdirs and symlink creates, including
namespace-root targets. A kernel errno is an observed outcome, not
an
interception failure: it is aborted as `AbortReason::KernelRefused(errno)`, which
the namespace reconciles instead of poisoning, so the tracee is resumed and the
errno already sitting in its return register stands
([#53](https://github.com/invakid404/umbra/issues/53)). No register work is
needed there, because the rewritten syscall actually executed.

For local exclusive create, the overlay first creates the absent target in the
run's store. The platform then clears the program's exclusive bit for the
rewritten open, preserving every other bit, including create. A second exclusive create
returns EEXIST and keeps the first file.

The launch profile permits the directory lookup service
`com.apple.system.opendirectoryd.libinfo`, so preference sync can find the current
user. It adds no preferences-service access or file-write allowance. In an
earlier reading, preference writes reached the known two-path rename limit
(#381) and ended with a pending-transaction overlay error. Resume of that
store is unmeasured.

`LocalHost` is handled before operation-ID allocation and namespace preparation.
The platform plans resolved operands in task-owned scratch; the supervisor applies
the writes and ABI rewrite and retains one transient frame for that thread.
At the matching exit it drops the frame and leaves the kernel return registers
unchanged. Thread/task retirement clears the frame too. No storage mutation or
journal operation is created, and ordinary transaction handling remains separate.

Native file entries and launch lookups use a per-run FIFO admission queue.
A lookup takes its turn without reserving a return slot. Time in the queue
counts against the platform's existing launch deadline.
An entry waits for the
current operation's matching return and successful commit or abort before it
resolves; an entry answered without prepare retains admission until its real or
emulated return. Reads also wait, so a slow operation delays other file entries
for that operation's existing lifecycle. No additional timeout is introduced.
Saved entries carry task, thread and image identity; Exec and thread/task exit
discard affected held entries. Losing the owner without its outcome stops
admission. Cancellation discards the volatile queue before tree termination;
held entries have no journal records.

Only after confirmed collection and cleanup can managed finish settle a
prepared local call. The overlay cancels an unanswered read with no effects,
commits a recorded success or undoes a recorded refusal with the same errno.
For an unknown change it records recovery before Abort and keeps the file and
journal history. Unconfirmed closure still refuses completion. Settling the
call preserves the original run error, including a spawn directory lookup
refused while the call was pending.

Lock-at-open entries preserve uncontended behavior. A lock owner with a
competitor, or a queued lock entry reaching the front with peers behind it,
refuses with `InvalidState` before those peers can depend on its completion.
The original open flags are classified before decoding loses the lock bits.
Routed admission and finish still refuse conflicting work while a call is
pending. An unusable session cannot settle a call at finish.

Transaction and mediation failures in that chain poison the run: nothing resumes afterwards — including
an abort the namespace refuses to reconcile, which is its verdict to give and not
an error the supervisor may swallow. Two things can produce that refusal, and after
[#69](https://github.com/invakid404/umbra/issues/69) only two: an abort whose
claimed errno this session never observed, and a recorded undo the storage backend
would not perform. The overlay now records an undo for *every* prepare-time
logical creation — a shadow file, and so an ordinary creating open
([#55](https://github.com/invakid404/umbra/issues/55)); a materialised shadow
directory since [#64](https://github.com/invakid404/umbra/issues/64), whether an
explicit `mkdir`'s or an ancestor `parents` created over nothing; and since #69 a
logical symlink's backing index, target blob and placeholder as one entry, plus
the ancestors materialised for that placeholder. There is no third case, and in
particular no latch: `Pending.created` was retired with the last arm that set it.

The two exit-path refusal tests in `src/events.rs` drive two different ops and
script two different verdicts: `creating_open_under_an_absent_parent`
(`/newdir/fresh`, which the overlay rolls back down to the ancestor) reconciles,
and `a_symlink_whose_undo_the_backend_can_refuse`, whose four-object undo gives a
backend four chances to refuse, does not. The supervisor only ever *reads* that
verdict and never computes it, so the namespace double reports a scripted one and
models none of `Overlay::abort`'s rule; the op choice is a fidelity claim about
which real verdict each test stands for.

That claim is now checked rather than restated in prose. `tests/kernel_refusal.rs`
binds a real `Overlay` over `LocalStorage` on tempdirs into a real `Supervisor`
through `Supervisor::with_namespace` and drives real syscall entry/exit pairs
([#57](https://github.com/invakid404/umbra/issues/57)): a reconciled `Fchownat`
refusal that resumes the tracee and leaves its copy-up standing, an uncorroborated
abort claim that poisons and undoes nothing, a rollback the storage backend
refuses — which reports the backend's own `Denied`, never the engine's
`InvalidState` — and two transactions in one session reconciled independently.
Since [#60](https://github.com/invakid404/umbra/issues/60) and
[#61](https://github.com/invakid404/umbra/issues/61) it also drives the ownership
carry through the real stack: a write to a read-only base file, which copies up
and takes the base object's ownership, and a creating open beneath a base
directory, which materialises the ancestor with that directory's ownership.
Neither can *discriminate* a carry from a missing one on a single-user CI, where
the base tree is already owned by the test process — the engine's own tests
assert on the emitted `SetMetadata` for that — but they are the only place the
carry runs against a real filesystem through a real syscall pair.
Deleting that file un-pins `Overlay::abort`'s rule, because the double no longer
carries a copy of it.

Write-mode `Open` and `Fchownat` are the operands that reach a *kernel refusal*
end to end, which is why the double still carries the rest: `Overlay::resolve`
refuses `Chmod` and a non-routed `Write`, and it emulates a logical symlink rather
than letting the kernel execute one, so the supervisor's `syscall_exit` never
reaches a real refusal of that op. What those tests pin is the supervisor's
behaviour when the namespace refuses, not that the op refuses today.

A `Deny`, including a whiteout-hidden non-mutating path or a GETFD query for an
absent routed descriptor, is answered here without
minting an operation: the supervisor asks the platform to emulate its errno, which
steps the tracee past the trapped syscall so the still-present base object stays
hidden ([#49](https://github.com/invakid404/umbra/issues/49)), or the absent
descriptor reports `EBADF`. A backend whose
`emulate_result` cannot skip the trap, such as the Linux stub, fails closed
instead.

For `readlink` and `readlinkat`, delivery obtains the program's buffer through
`SyscallAbi::io_buffer` in both local and routed modes and binds it before
resolution. A wrapping address range stays unbound so native routes, missing
paths and non-symlink EINVAL keep their precedence. An ordinary symlink with
that range still ends the run when its answer needs a buffer. Normal targets
are copied without a terminating NUL; zero capacity returns zero without a write.
Readlink adds no journal record.

**`Emulate` is now executed rather than refused**, and that is not only the
routed `Open` it was wired for. The entry path asks the platform to install the
emulated result and skip the trapped syscall, so `Symlink`, `Mkdir`, `Unlink`, a
same-path `rename` and `ReadLink` are all answered on any backend. A stat of a
symbolic link itself would be too, but needs a `StatEncoder`, which only tests
install; without it the run ends. This closed a defect rather than widening a surface: the refusal it
replaced fired *after* `prepare` had already applied the namespace change, so
every intercepted `mkdir` left a created directory and a dangling `Prepare`
behind and then abandoned the run into recovery. `prepare` performed the
operation, so reporting success is reporting what happened.
`kernel_refusal.rs::an_emulated_mkdir_is_answered_to_the_tracee_rather_than_killing_the_run`
and its `unlink` sibling pin it on a plain `local` run with no routing at all.
A backend that cannot skip the trap still fails closed, because rewriting return
registers alone would execute the very call the namespace answered. The loop ends when every
process has exited, not when the root
does. An Exit for an uncaptured task poisons the run without reducing its live
process count, and duplicate exits do not count twice.

**Routed descriptors across fork, spawn, exec and exit.** A routed descriptor's
position lives in an *open file description* the supervisor owns (`src/ofd.rs`,
runtime-only like `ProcessTree`, never serialized). Every routed `open` makes a
new one; a fork child shares the description of each routed descriptor it inherits,
which is all but those marked close-on-fork, so a write by either moves the position the other sees (#172). A
`posix_spawn` child arrives as a `Child` event for a null descriptor or a
`SpawnChild` event for the packed protocol, rather than an Exec, so its
close-on-exec and close-on-fork routed descriptors are swept before it runs -- a write on such a
number answers `EBADF` (#189) -- and the rest share their parent's
descriptions (#190). Exec sweeps close-on-exec descriptors and keeps the
others' descriptions. Exit closes every descriptor the process held: its
`context.fds` is left empty and each description loses that reference; the
last reference frees it. `ProcessContext::fds` keeps one `FdState` per
descriptor as that process's *view*, and the supervisor writes every advance
through to every view of the description, while the filesystem binding is carried separately in each `FdState`. A `Clone` child is refused rather than treated as a
fork: `CLONE_FILES` would share the descriptor *table*, which this does not
model, and no backend emits it today.

The description also holds the status flags that `F_GETFL` shows. `F_SETFL` changes
them for every descriptor that shares it, in every process (#161). `F_SETFD` with
`FD_CLOFORK` keeps a descriptor out of a fork child and out of a spawned one. A
kernel that drops this flag (xnu-11215.1.10 of macOS 15 and xnu-12377.1.9 of macOS
26, from their source) is asked first, and then the flag is dropped here too.

What this is not: the whole of a POSIX open file description. A routed directory's
enumeration cursor is still kept per process by the overlay (#194), and `O_CLOFORK`
in an open is not decoded, so such a descriptor is still inherited (#195).

Public `dup` and `dup2` share the source description. Replacement releases the
target's old reference. In one process, duplicates also share the directory
listing position through EOF, including across exec when both survive. The new
descriptor clears close-on-exec; duplicating onto itself leaves its flags
intact. For a routed source and a target below 4096, the interposer reserves the
kernel slot with a pipe read end. The supervisor tracks the alias in the process
descriptor table. Public close releases the binding and reservation and clears
the routing bit. The library's own `__close_nocancel` releases it the same way.
A program that calls a close stub without the interposer stops the run before
partial release. Public `F_SETFD`, `FIOCLEX` and `FIONCLEX` keep the
close-on-exec bit in the table and on the reservation. Close-on-fork on such an
alias stops the run where the kernel keeps that flag, and the refusal names the number and the flag. Exec and
plain or packed spawn require every low alias that `dup2` made to be a file
marked close-on-exec. Before resuming the new image, the supervisor checks its
kernel descriptors. A failed listing or an open alias number stops the run. A
copy that `F_DUPFD` made is not in this check: a marked socket holds its number,
and the new image takes the copy over, with its number, position and flags
(#487). A spawned child gets the copies its actions leave, in the kernel's
order: close-on-fork, the actions, close-on-exec. A copy whose number is not in
the new image is dropped, and so is one that a traced call finds without its
mark. After admission the sweep releases the bindings. A failed exec leaves the
old image and its marks in place. The public write and restore sequence is
tested; concurrent replacement is outside that result.

For ordinary routed exec the platform restores a missing loader setting
before the image changes. The supervisor still checks the run's view and
accounts for children. A packed spawn of a program that is not a script gets
this repair on the 26B131 layout when the longer list fits. A plain spawn
does not (#586). If the new
image lacks the interposer, the loaded-image check stops the run.

Proof 1 enables `descriptor-work` for the CLI and the raw storage provider.
The supervisor marks entry, open path bytes, prepare, exit, commit and writer
renewal in the test's `UMBRA_DESCRIPTOR_WORK` file. The test joins stops by operation ID
and excludes renewals when counting provider registrations.
For base reads, event boundaries include the work before resolution and
after commit but exclude the poll between entry and return.
For directory listings the overlay also marks the child marker loop and
the interval from binding to selection of a committed cursor. The listing
tests count registrations in those intervals, excluding renewals.
For opens and listings the prefix tests count storage sends, both frame
directions and NFS registrations from resolution through prepare. Each
prepared ID must reach exit and commit once. The overlay can reuse exact
store misses while this supervisor remains the writer and no operation
has prepared a possible name change.

**The ordering contract a shared position depends on.** A routed operation reads
the position at its entry and advances it at its exit, after the outcome is
observed, so nothing may be dispatched between the two. The macOS backend
guarantees that by construction: `poll_event` polls only while its queue is
empty and stops after the first stop that queued anything, a routed entry is
the only event its stop queues, and `resume` of an emulated entry queues the
matching exit synchronously -- so the exit is the next event, with one exception.
A root exit that is put off while a child's cleanup runs stays queued. If the
cleanup is over by the next poll, that exit is delivered before a surviving
child's emulated reply (#622). This is read from source, not measured.
`admit_during_routed_effect` does not rely on that silently: while a routed
effect is pending, the only event it admits is the `SyscallExit` of the thread
that owns it, and anything else stops the run as `InvalidState`, naming the
event, its process and the call in flight, or only that call's thread when its
details were not kept. It matches
thread identity only, so it checks that a correct backend's events arrive in
the proved order; it is not a validator for a backend that misattributes them.
A future backend must re-establish the same order, and until it does, a
violation is refused, never tolerated.

A rewritten stat or access check has no descriptor effect, and its exit comes
from the kernel, not synchronously, so other processes can stop at entries,
start, end or return first. In a run with routed NFS persistence such a check
opens no overlay transaction (#608). The overlay stores no plan for it, and
`finish_entry` rewrites the path and resumes the thread without an operation ID.
Nothing is lost by that: a routed run's changes go to its store and never to the
base, a rewrite there always names a base object, and the check records no
intent, copy or undo. The kernel's registers stand at its return.

So the supervisor holds no entry behind the check. It handles events as the
platform delivers them, whatever call it is, from whichever process and in any
number, and several such checks can be in the kernel at once. Other waits stay:
the platform accepts a read published in the shared page only when no call is
between its entry and its return, and the rules for sibling threads are as
before. A lease renewal, an idle poll
and the end of the checking process need no special case, because nothing is
kept for the check. When calls overlap, the order of their answers is not
promised, as natively. A poll error, a lost provider, a passed deadline or a
failed renewal still ends the run; the checking process then has no answer.

A call Umbra answers itself keeps its transaction from its entry to its return,
and that return is the next event, except as above (#622). If a backend delivered
another entry in between, the overlay's pending-operation refusal would stop
the run. In this mode the refusal names the pending call (with its directory
argument and flags for a stat or an access check), the new entry's call and
whether they come from different processes (#520). Other overlay refusals keep
the plain message. Other run modes keep the transaction for every rewritten
call.

`Supervisor::new` and `with_namespace` take `Option<Box<dyn Agent>>`; a raw
command run has no adapter. Construction still performs no I/O and starts in
`RunLifecycle::Created`.
<!-- /memoria:section -->

<!-- memoria:section id="routed-runs" files="src/run.rs src/directory.rs" -->
## Routed runs

A run whose storage exposes no kernel-visible path cannot have its tracee's file
operations serviced by rewriting a syscall's path operand, because there is no
path to rewrite it to. `run` detects that from the binding -- `root.physical_path
is None` -- and cross-checks it against the storage descriptor's declared
`experimental-userspace-routing-v1`, refusing rather than choosing a side when
the two disagree. `validate` requires `experimental-userspace-interpose-v1` from
the platform for such a run and `experimental-open-rewrite-v1` from storage for
every other.

Four things change for a routed run and nothing else does:

1. **The launch** sets `LaunchPolicy::interpose` and `descriptor_limit`, so the
   platform loads umbra's interposer into the target image and fences the
   kernel's own descriptor range below umbra's. `RunBudget::descriptor_floor`
   carries the same value to the event loop, which binds `RoutedRequest` per
   operation and maintains `ProcessContext::fds` on observed success. With
   `None`, descriptor routing stays disabled and native file-entry admission
   applies.
2. **The journal** lives at `<state_root>/<run-id>/journal`, not in the store.
3. **The enforcement profile's ordinary-volume write allowance** names
   `<state_root>/<run-id>/host`, an empty per-run quarantine directory rather
   than the store, which is not on this host. It is strictly narrower than the
   store-root grant a kernel-path run receives, and anything appearing under it
   is an operation that escaped routing -- which the fixture suite asserts
   against.
4. **Local copies of mapped files** live in `<state_root>/<run-id>/mapped`.

**A routed run is single-host, and the refusal that keeps that honest is not
optional.** A writer `journal.open` against an existing-but-empty directory
establishes a *fresh* log; a fresh log has nothing pending, so `Overlay::bind`
does not poison and `requires_recovery()` would answer `false` for a run that may
have crashed mid-transaction. `run` therefore mints a journal-instance nonce into
the store *and* the log's first `Started` record. `resume` compares them through a
read-only journal session before opening the journal as a writer.
Missing or mismatched is a structured refusal naming the missing
evidence -- a third outcome beside `recovery_required: true` and `false`, and the
reason `false` means "classified, and no reconciliation is required" for an
intact log. The identity check does not detect a log truncated to a shorter valid
prefix; that still needs a persisted sequence watermark.

Reopening on another host is therefore refused rather than attempted: it needs
the store *and* the log, and the log is on the host that created the run. Moving
it into the store needs `JournalControlBinding` to carry something other than a
`PhysicalPath`.
<!-- /memoria:section -->

<!-- memoria:section id="sandbox" files="src/sandbox.rs" -->
## Sandbox

`sandbox::render` embeds `experiments/seatbelt/umbra.sb` with `include_str!` and
substitutes exactly one `{{UMBRA_RUN_ROOT}}` token with a complete quoted Seatbelt
literal naming the opened run's root. It rejects a relative root, `/`, trailing
separators, control characters and non-UTF-8 bytes, and escapes quotes and
backslashes. The module is pure: it validates representation only. Preparation
resolves the run root first, because Seatbelt matches `subpath` against resolved
paths. Installation belongs to the platform backend.

In every mode the program and its children can read, create and write one
POSIX shared memory object, `com.apple.AppleDatabaseChanged`. The certificate
framework checks it to avoid rereading an unchanged database. The counter is
system-wide, outside the store, and can outlast a run. The profile grants no
removal right and no access to other shared memory names.
<!-- /memoria:section -->

<!-- memoria:section id="base" files="src/base.rs" -->
## Base

`base::WorkspaceInventory` walks the approved workspace with bounded, safe
filesystem operations, refusing symlinks and non-regular entries. It is captured
before the run opens and re-verified immediately before launch, so a workspace
that moved underneath preparation fails the run. It detects change; it does not
preserve pre-run bytes, and a content-addressed snapshot under `control/base`
is not implemented.

`base::HostReadOnlyBase` serves the overlay's base layer as a read-only view of
the host filesystem, mapping logical paths back to host paths. Directory pages
skip unrepresentable special entries and advance past them. For a
spawn's starting directory, `start_entry` identifies special entries as
non-directories without opening them. `can_search` asks the kernel to
traverse the selected directory with the caller's permissions.

In routed and local runs, the platform's question about a file can end at a special
entry. If the host's own name leads to the same entry, the answer is that the name is
unchanged and is no file. If it leads to something else, the run changed the name or
the answer is uncertain. Nothing is opened. In a mounted run such a question ends the
run.

While a host file that was mapped shared, or is lent for that, has not been moved, `stage_copy` checks the open
file's type, device, inode and size against the resolved source. It reads
that handle into an anonymous temporary file so the overlay can recheck
the names before changing the store. A file that programs map is copied from its view.
Otherwise copies use `read_at` for each chunk.

On macOS, for a component over 255 bytes, `start_name_too_long` uses
`rustix::fs::open` with `libc::O_SEARCH` to open the selected directory
for search. If that open fails, the run stops. `rustix::fs::statat` then
checks the bare name relative to the directory without following a final
symlink. Only `ENAMETOOLONG` from that lookup gives the caller errno 63.
A store prefix that makes the full path too long cannot supply that answer.

In local mode,
resolved devfs operations go to the program's kernel before namespace preparation:
no operation ID, shadow mutation or journal record is created. The sandbox grants
writes to the run root and devfs objects by filesystem name, without a `/dev`
path grant. Ordinary mounts nested under devfs remain ordinary. Selected routed opens of a
single resolved devfs character device use a kernel descriptor below the fence.
This handoff excludes relative paths from a directory descriptor.
A public open delegates once to the matching native stub on the same thread.
The supervisor compares the path and flags and uses the resolved operand.
For literal `/dev/fd/N`, the overlay checks the caller's table. The supervisor
checks again at the matching stub after the interposer resumes. A high routed
binding or low alias stops the run. A direct `openat(AT_FDCWD, ...)` reaches
the handoff in the same event as the overlay check.
The device needs no virtual descriptor or journal operation. This does not
provide general access to other special files or guarantee shell support.

For routed regular files, successful seeks publish the absolute position to
all views of the same open description, including those inherited by fork.
Independent opens keep their own positions. A positional read never advances
the cursor. If copying the bytes fails, the supervisor observes the error and
aborts the prepared read before the next request.

The platform captures one mount table before binding a fresh run and captures
another on local resume. Topology and devfs contents are assumed stable during a run;
root-level changes are outside this contract. A rename or link crossing the
special-mount boundary answers `EXDEV` after ordinary-operand validation; special
operand errors do not override those ordinary errors. Terminal descriptor aliases
stay native; aliases with traversal suffixes use the existing resolver. See the local development cwd rules below (Refs #133). Special-directory-fd relative operations remain outside
this support when no recorded open vouches for the directory. Only the installed syscall interception surface is covered;
bare rename/link/access/unlink entry points are not newly intercepted.

Only local development mode tracks native directory opens and cwd changes.
Mounted NFS retains native cwd passthrough and the unknown dirfd stop.
Local directory opens carry logical provenance from namespace preparation. After
successful native return, the supervisor records the directory's device, inode,
birth time and type through a path-free provider query. At a relative use, all
records matching the live identity must agree on one logical path, including any
record under the same descriptor number. Copies can use that agreement without
copy-call decoding. Observed close prunes a record; fork and spawn copy records,
exec retains them, and process exit drops them. These records are transient and
are not restored from the journal on resume.

Closed and non-directory descriptors resume unchanged for the kernel's answer.
An unverified directory ends the run with a diagnostic naming its descriptor.
This includes conflicting logical aliases and a copy whose last provenance
record was pruned. Failed directory identity capture records nothing and leaves
the successful open's answer intact. Ordinary file opens add no identity query.

Cwd calls keep the native answer. Success publishes a verified logical
directory or marks cwd unverified; failure retains the prior state. For
`fchdir`, the overlay checks that the descriptor still names the recorded
directory. Materializing that directory in the store preserves its identity;
removing and recreating it leaves cwd unverified on success. Later
cwd-relative calls from an unverified cwd stop. Store-only chdir keeps the kernel's ENOENT;
per-thread cwd changes are outside this process-wide model.

A non-mutating local path or descriptor call resolved to NotFound retains the
existing native fallback. Storage-origin NotFound is not distinguished from
namespace absence. A live descriptor may name a host or store directory whose
contents differ from the overlay view, so this fallback is not an equivalence
claim. Whiteout-hidden targets resolve to Deny and do not enter the fallback.
<!-- /memoria:section -->

```sh
cargo check -p umbra-supervisor
cargo test -p umbra-supervisor
```

## Filesystem metadata dispatch

Routed descriptor filesystem queries retain a full filesystem binding and output buffer
in `FilesystemQueries`. Native descriptors (including negative descriptors)
and rewrite-backed runs resume the original syscall. Owned but closed
descriptors return EBADF before output validation. Namespace errors precede
copyout, and absent metadata capability returns ENOTSUP.

The supervisor checks request/task/thread/image identity, the full
binding and every v1 metadata field before encoding or copying bytes. Exec,
thread/process exit, provider failure and teardown cancel retained queries.
Provider errors or malformed replies poison the run; they cannot become
zero-filled successful metadata. The current namespace call is synchronous,
so the event loop cannot process another trace event during that call;
pending-state tests exercise invalidation and late replies explicitly.
There is no independent stop-generation check; the request identity prevents
a prior request from completing a newer one.

Pathname `statfs` retains the native host view. It may disagree with synthetic
descriptor metadata or fail for an overlay-only path. The descriptor capability
does not hide host mounts.

## Packed spawn authorization

The experimental macOS packed-spawn path prepares a single-use token bound to
the run, parent, thread, exec generation, request sequence and immutable plan.
The supervisor checks actions in caller order: the first unsupported opcode or
refused routed operand supplies the refusal. A copy that `F_DUPFD` made is an
accepted operand. Structural and
attribute validation still precede these checks in the platform.
Routed NFS and local development without interposition accept CHDIR. The supervisor
looks up the actions in order using a private copy of the parent's directory.
It sends replacements before authorization and saves the final logical directory
with the pending spawn. Before publishing the child it checks that the binding
still matches. In a routed run, the first relative action uses the parent's
verified directory. Later relative actions use the preceding result. The
supervisor installs the checked directory and its ancestors in the stopped
child in place of the inherited directory. An absolute start can establish a verified directory even if the
parent's is uncertain. An abort discards the candidate; a plain child inherits
both the parent's directory and its verification state.

Before Ready it applies the child's logical inheritance policy, retaining
shared open file descriptions. It drops close-on-fork descriptors, applies the
actions, then drops close-on-exec ones; with CLOEXEC_DEFAULT it keeps only the
numbers that an action named. A kernel error consumes the pending
request without publishing a child. Platform completion still owns caller PID
delivery, remote allocation release and the stopped execution barrier; see the
[platform qualification limits](../umbra-platform-macos/README.md).

Quiet traced programs use bounded platform polls. Each step services writer
renewal before polling and again on an idle reply, without creating a journal
record or resuming a thread. Transport failures and renewal failures still poison
the run and use the existing teardown path. The platform session watchdog remains
absolute; idle replies never extend it. This adds no cancellation API or new run
limit. The `probe-idle-renewal` test feature emits `umbra-probe: writer-renewed`
only after a successful namespace renewal, so integration tests can observe it.
