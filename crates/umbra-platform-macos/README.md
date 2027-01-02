# umbra-platform-macos

Darwin arm64 tracing backend. Direct Umbra dependencies are `umbra-core`,
`umbra-platform`, and, on macOS, `umbra-isolation` for managed process custody.
`mach2` and `libc` are also gated to `cfg(target_os = "macos")`.

For Darwin calls 5, 398, 463 and 464, a local rewritten open clears the program's
exclusive bit only when target preparation cleared it. Every other bit,
including create, stays as the program passed it. This lets the program open
the prepared target without repeating exclusive creation. All other opens
leave only the path argument rewrite.

The launch profile permits `com.apple.system.opendirectoryd.libinfo` for user
and group lookups. Loaded preference sources can therefore synchronize with the
native answer. The membership and preferences services remain unavailable, and
ordinary file writes remain confined to the run's store. In an earlier reading,
preference writes reached the known two-path rename limit (#381) and ended
with a pending-transaction overlay error. Resume of that store is unmeasured.
Non-arm64-macOS builds still compile (through `src/unsupported.rs`) — this
covers non-macOS targets and macOS on x86_64. Fallible tracing/control calls
report `UnsupportedCapability`, and capabilities are empty. The pure arm64 ABI
module remains available on those hosts.

This document covers the crate's ABI decoder, native tracer, spawn protocol,
interposer, provider executable and integration tests.

The managed provider path is active. The local performance series at `80e8b9c9`
passed owner option A: whole-invocation and admission criteria, with zero guard,
protocol and deadline failures. Earlier stage-budget misses remain recorded as
follow-up costs in the [performance report](../../experiments/fixtures/umbra-fix-299b-performance/checkpoint12-acceptance.md).
Readiness and startup descriptor counts meet their revised accepted ceilings,
at that measured revision, subject to the census limitations documented there.
The series was not retaken after `ca11b82a`, which adds untimed `getpid`/`getsid`
calls before provider spawn; it is not a performance claim for the current head.
This does not qualify the
unresolved provider-loss cases, hosted endpoint socket provenance, or the
self-hosted SID-1 checkpoint failures. Those CI findings require verification
on the corrected head; passing local tests does not settle them.

The crate implements the v2 experimental tracer described in
`experiments/tracer/umbra_tracer.py` and `experiments/tracer/REPORT-v2.md`
using a hybrid debugger interface: **Apple's `debugserver` over GDB Remote
Serial Protocol** for stop-and-control, and **`mach2` (`task_for_pid` +
`mach_vm_read_overwrite`) for victim-side memory reads**. Rationale: the
signed Apple debugserver provides the attach model used by Python v2;
runtime behavior still requires qualification on each supported OS release.
Direct Mach for memory keeps the decode callback out of the RSP round-trip.
The RSP client (`src/rsp.rs`) is a
small, bounded reverse-connect implementation with framed `$…#CC` packets,
RLE decode, and a per-request deadline.

Register reads: the platform's helper process does not implement the full
register read, so a `g` request gets an empty reply and the client then reads
the 34 registers with one `p` request each. A routed call's stop packet already
carries every register value. In routed groups the backend keeps those values
(`Session::regs_at_stop`) only from a complete stop (a `T` packet naming the
stopping thread, every register number once, in hex digits, at its width), and
never from a stop that was interrupted. They answer the stop handler's own read
of any such stop, including a signal stop and a call the backend answers
directly, such as a wait poll. After that read they are set aside, and only a
plain call entry queued for the supervisor gets them back: for the register
write's read of the old values, and for resume's entry check after a write that
changed only x0, the carry bit and PC + 4. Only such a queued answer saves all
three reads and needs just its register writes and the continue (#545). Every
other path, including a direct wait answer, signal delivery and an
unchanged-PC resume, reads the helper for each later read, as does every read
after an incomplete or interrupted stop. Every stop, every write to the helper
that is not a read, and every explicit register read drops the values.
Positive fractional-millisecond readiness waits round up to a whole millisecond,
with the existing managed and integer caps. Readiness at or beyond the absolute
deadline expires; rounding does not extend the caller's deadline.

## Confirmed shutdown

The platform advertises `launch-stdio-v1` for one-shot adoption of the caller's
validated standard-stream descriptions. Root spawn duplicates the owned handles
into 0/1/2 under `POSIX_SPAWN_CLOEXEC_DEFAULT`, then closes the platform's copies.
Launch failures release them too. Provider and debugserver process streams
remain separate; extra launch handles never reach the tracee or debugserver.
The IPC adoption acknowledgement precedes root launch.

The first launch attempt consumes adoption before validation. A rejected launch
releases the descriptions and subsequent launches return `platform.stdio` /
`launch stdio already consumed`; they cannot fall back to ambient streams.
The explicit legacy path applies only to a backend that never adopted streams.
`tests/launch_stdio.rs` covers direct and IPC retries, rollback, and a
provider-owned high descriptor absent from a successfully executed tracee.

Safe stopped tasks can receive SIGPIPE, SIGTERM, SIGUSR1, SIGUSR2 and SIGALRM
through `vCont C`, whose availability is checked before attach. A caught one that
interrupts a parked wait goes as `vCont S`, one step on its thread. So does one for another
thread of a routed process while a `SIGCHLD` call is owed and the program has not run since
the loss, or while a held waiting thread
still has to be asked for its signals. One that comes while another thread maps a lent file has
no token: the platform keeps it and gives it as `vCont S` after the last report. The stop cause
is classified before entry-PC dispatch. A `SignalToken` binds the task, thread,
exec generation, signal and stop sequence; the supervisor returns it in
`ResumeMode::Signal`. `signals::Delivery` consumes authority before transport
send and closes normal admission on an ambiguous send. Exec invalidates tokens
without changing the kernel pending set; shutdown closes admission. Tokens are
session state and are never journaled or replayed. Root spawn resets only
SIGPIPE via `POSIX_SPAWN_SETSIGDEF`; caller masks and other dispositions remain
untouched.

The kernel applies default, ignored or handler behavior. Handlers retain normal
syscall/filesystem mediation. A confirmed signal exit follows normal ordered
shutdown and completion; a refused or lost tracee cannot complete. The backend
refuses signals during exposed return windows (including another thread's), at armed
entry PCs, during bootstrap/internal operations or exec, and when stop identity or
interrupt context is ambiguous. Diagnostics retain the stop packet. The window of a
question about `SIGCHLD` to a routed wait's thread is an exception: the signal is
delivered first (see **Wait decisions**). So is a signal that a thread parked in a
routed wait takes: the backend delivers it itself, without a token. Ordinary sibling
resumes leave parked threads stopped. A routed waiter can run to deliver another
child's caught `SIGCHLD` before wake. In other cases a signal can surface only after
a fully stopped parent resumes, possibly at an unsafe return window. With a local or
routed wait that permits sibling progress,
the backend can deliver a signal to a running sibling without releasing any parked
thread.

SIGINT remains unchanged, including the internal interrupted-stop absorption;
foreground Ctrl-C role protection is a later slice of #284. Background terminal
reads retain fatal `T15`, and foreground fd 2 reads remain supported. The CLI's
README describes the launchd relay/guardian retention limitation. SIGKILL and
SIGSEGV retain their existing fail-closed crash classifications.

`signal-witness` is test-only instrumentation. It records owned stop state before
injecting SIGUSR1 at entry, return-window, exec, bootstrap and Park boundaries.
Identity/interrupt tests fault-inject dispatch metadata after capturing a genuine
SIGUSR1 packet; they do not claim a live interrupt race. Production builds do
not contain these hooks. The userspace `signals284` cases cover native controls,
handler shadow writes, thread ownership, concurrency, fork/exec pending state,
completed-run reopen without launching a program, and the exact refusal outcomes. The
rate test is a separate ignored measurement explicitly invoked by CI, with no
accepted refusal-rate threshold.

The provider advertises `platform.shutdown-ledger.v1`. Its ledger reserves slots
before preparation-helper, root and child creation, tracer launch and task-right
acquisition, and keeps retired history through quiesce, resume and preliminary
termination. Exec records
replacement-right relationships without discarding the old right's release
obligation. Captured process birth identities remain attached to their slots.
Completed-child retirement releases its admission charge only after releasing
the debugger and task rights and confirming the tracee's terminal evidence.
The retained session tombstone does not keep that charge. Root collection
remains an owned-child obligation.
Exact owned-child collection is distinct from descendant exit accounting:
`ECHILD`, EOF and sending a signal are never collection receipts.

Shutdown freezes admissions and destroys the backend on its original thread.
A separate transport thread serves bounded polls from snapshots and emits Final
only after all owner destruction. Existing session teardown, tracer/root reap
and retirement windows determine the owner envelope, plus the unenrolled
fork-child sweep (100 ms + 1 s, added once) when any fork window is open at the
freeze and nothing otherwise; no reservation is admitted after the freeze, so no
window opens later. Polling never restarts them. Synchronous kernel calls and
cooperative watchdog cancellation/join assume kernel-call completion. An
envelope overrun fails closure rather than claiming successful cleanup.
Managed cancellation clamps these windows to the original cleanup ticket;
neither polling nor teardown starts a replacement ticket. Sessions that have
completed ordered teardown but still retain resources remain in the owner
allowance. This correction has a deterministic regression test. The live
region-cap case subsequently passed with writer authority reopened after
admission and owner waits changed to readiness events.
No session-age or inactivity policy is added.

The shared monitor stores a typed terminal cause. Genuine explicit deadline
expiry reports operation `watchdog`; owner loss, monitor failure and panic
report `owner-observation`, regardless of which monitor reads the shared latch.
The `shutdown-witness` test feature records acquisition identities, owner/thread
ordering and Final-to-owned-exit duration to `UMBRA_FIX_271_EVIDENCE_FILE`.
It adds no default production logging. Provider-loss limitations in #198 and
#205 remain unqualified.

## Packed spawn descriptors (experimental)

The bounded packed-descriptor path admits kernel-only CLOSE, DUP2 and INHERIT
file actions, plus initialized default attributes, SETSIGDEF, SETSIGMASK and
CLOEXEC_DEFAULT. The supervisor authorizes each immutable plan against the
parent's logical descriptor table. CLOSE, INHERIT and DUP2 may name a low copy
that `F_DUPFD` made; the child's table then follows the kernel's order. Actions
touching any other routed descriptor (a high number or a `dup2` alias), OPEN, FCHDIR, FILEPORT_DUP2, RESETIDS and other unadmitted extensions fail closed.

In routed runs and local development without interposition, SETPGROUP passes the requested
process group to the kernel at spawn. Zero starts a group led by the child;
an existing group in the same session can take the child. The caller gets the
kernel's error if the request fails. Umbra follows and retires the child by
process identity even if its parent exits first. Mounted runs still refuse SETPGROUP.

Immediately after attaching to a routed child started with this flag, Umbra
checks its PID and start time while stopped, before resolving its image.
A missing session observation or a disagreement
with the task observation stops the run. A task observation alone can confirm
cleanup, never release. Without a trusted identity the writer stays fenced.
Cancellation before debugger attach can briefly leave a child under PID 1,
with or without the flag. In that case shutdown was unconfirmed in the tests.
This does not grant the parent permission to signal the child (see #403).

Routed runs and local development without interposition pass the new-session
flag (0x0400) to the kernel. The child leads its own session and group. With SETPGROUP too, the
kernel returned EPERM for group zero and an unavailable group, and succeeded
for the caller's own group in the measured cases. The run's checks follow the
child and debugger by PID and start time through retirement or forced teardown.
Mounted runs and interposed local launches refuse the flag. Routed runs refuse
its combination with 0x4000 before the group and file actions (#482). The E8
request uses that combination. A starting directory and three pipe copies with
0x0404, as in the shell launch, do not require 0x4000.

A routed child in its own session and its descendants cannot rely on the
run’s session sweep. While attaching, Umbra holds only that child out of the
watchdog sweep. If attach fails, Umbra keeps the child’s reservation and any
connection through teardown. A connection alone does not tell the debugger
which child to end. Until the full attach request is written, Umbra can
check the PID against the acquired task right if the process lookup fails.
If the write completes but no stop arrives, Umbra retains debugger teardown.
After collecting the debugger it can still use the right to identify and
end a child the debugger never took on, within the same cleanup bound.
Umbra checks the two start observations before accepting exit evidence.
If both are missing or they disagree, exit stays unconfirmed and the writer
stays fenced. Even then, Umbra can signal the unattached child by PID
while the creator is stopped and the held task right still names that PID.
The creator cannot collect the child and free its PID until it resumes.

There is one earlier gap for these routed children. If Umbra cannot reserve
or acquire the task right after the child starts stopped, no one owns cleanup.
The run reports the obligation as unconfirmed and keeps the writer fenced.

CHDIR is admitted in routed NFS runs and in local development without
interposition. Mounted NFS and interposed local runs refuse it. The provider
and supervisor must agree. In a routed run the kernel gets `/` and the
provider checks its device and inode while the child is stopped. The child
uses the checked logical directory for `getcwd` and routed relative calls,
even when the directory exists only in the run's store. Bare `unlink` and `rmdir`
are not routed (#158). Relative names in those calls resolve from the
kernel directory `/`.

In local development, `getcwd` or `pwd` may show a physical store path for a directory
the run created. After a write, `getcwd` can also show the store copy of an
existing directory, even in a plain child whose kernel directory is still
on the host. Relative file calls use the logical directory.

The provider keeps the captured path through its terminator and builds a
private action list from the supervisor's ordered replacements. A failed
lookup occupies its original slot so an earlier bad descriptor can win.
At the root, `..` stays there. Each directory requires search access even
before `..` (`EACCES` on denial). Missing names return `ENOENT` and
non-directories, including devices, return `ENOTDIR`. For a component over
255 bytes under a host directory, the host checks the name relative to the selected directory
before the store lookup. Only `ENAMETOOLONG` from that component check
goes back to the caller. A path made too long by a store prefix still
stops the run.
Routed lookups refuse an uncertain long component or unverified search access.
A long local replacement splits at component boundaries. If the result exceeds
`MAX_ACTIONS` (64) or the backing capacity, execution stops before launch.
The run also stops on a relative start from an unverified directory, a
binding replaced before release, or an unavailable namespace (including a
pending local operation). There is no retry or fallback to the caller's path.

After structural and attribute validation, unsupported opcodes retain their
positions in the captured plan. The supervisor selects the first unsupported
opcode or refused routed operand (any but an `F_DUPFD` copy) in caller order; the platform independently rejects
unsupported actions before allocation or kernel execution.

Admission is an exact layout contract, not a version range. The current row
is macOS 27.2.1 / 26B131 / Darwin 27.2.0 / xnu-13432.41.4~25,
RELEASE_ARM64_T8132. Both libsystem_kernel and libsystem_c UUIDs, 67 bounded
instruction windows, ten fresh attribute observations, file-action fields and
counts, and port-action fields must match. Unreadable observations and unknown
identities refuse with `spawn ABI profile mismatch`. Runtime selection is cached
per provider; each snapshot retains its immutable layout through digest,
backing construction and completion. Advertised attribute length never substitutes
for readable kernel-prefix backing.

| Row | Attribute allocation / kernel prefix | Qualification |
|---|---|---|
| 26B131 | 256 / 200 bytes | Full two-library structural witness and current-host qualification |
| 25F80 (macOS 26.5.1) | 248 / 192 bytes | legacy: live-qualified in #243; layout re-derived from the exact published source; not live re-certified since; admitted by the pre-#247 witness, weaker than the current two-library contract |

The current layout is derived from the nearest published XNU tag,
`xnu-12377.121.6`, and installed-image disassembly; source for
`xnu-13432` was unavailable. In the matching installed kernel image, the
descriptor copy is at `0xfffffe000790d680..0xfffffe000790d684` and the
200-byte attribute copy is at `0xfffffe000790d6a0..0xfffffe000790d6b8`.
The installed `posix_spawn` wrapper sets allocation length 256 at offset
`+0x98` and packs extension pointers at `+0xa0`, `+0xe4`, `+0x120`,
`+0x130`, `+0x140`, `+0x150` and `+0x160`. The raw boundary test independently
checks the running kernel's prefix; installed-image disassembly alone is
not a live-kernel observation.

The legacy row deliberately keeps its original single-library admission rule;
missing C-library evidence is not a wildcard in the current row. The shared decoder
reject nondefault conclave memory limits. Current-profile alignment gaps remain
zero-required; only source-established legacy padding is normalized. CLOSE,
DUP2 and INHERIT are common to both modes. CHDIR needs a terminator
inside the path field, before the final record padding.

Requalification after an update starts with refusal. Record the full host tuple,
both library UUIDs, named published XNU tag (or explicitly state its absence),
installed wrapper and setter instructions, all defaults, semantic fields,
extensions, action operands/counts and kernel-selected prefix. Update reviewed
layout and witness fixtures, then run hosted synthetic decoder/profile and
backing tests. On each provisioned profile, require the raw-syscall boundary
control, native/routed success and exact-refusal leaves, inheritance/lifecycle
cases, and wrong-offset, ignored-extension and short-backing mutations. The
boundary control compares valid 256-readable and 200-readable attributes with
199-readable EFAULT, independently of the advertised nonzero length. Commit the
supported matrix and this procedure with the evidence. Never widen by version
string, zero defaults or a harmless-looking byte difference alone. Fresh legacy
live qualification and broader evidence remain
[#247](https://github.com/invakid404/umbra/issues/247); this change does not close it.
When a 25F80 host becomes available, run this full procedure and either upgrade
that row to the two-library witness or propose retirement to the owner.
Retirement requires the owner's decision.

Parent and child remain stopped through supervisor Ready, caller PID delivery,
release of the dedicated remote region and final register commit. New fallible
completion work follows child Session insertion. The inherited interval between
spawn success and Task acquisition remains outside held-Mach-task cleanup in
non-isolated runs. A ledger reservation retains the obligation but supplies no
Mach handle to the owner monitor; see
[#248](https://github.com/invakid404/umbra/issues/248). Provider loss also removes
the in-process watchdog. The historical unarmed terminal/library comparison had
no outer guardian sweep; its no-spawn, null-spawn and packed-spawn runs left
root/debugger survivors requiring test recovery. A live-process census does not prove reap.
An earlier qualification restored 51 of the original 54 packed-spawn arms. The three
guardian provider-loss arms remain unchanged and out of CI pending
[#303](https://github.com/invakid404/umbra/issues/303). The no-spawn and null-spawn
provider-loss comparison readings also exposed that defect: Cargo reported
success while their own evidence said `NOT QUALIFIED` and the serial census
found a new zombie. These readings do not qualify provider-loss cleanup and
must not be repeated before #303 is fixed.
Guardian-isolated entry retains its existing session sweep and zombie caveat.
Later child-initiated group/session changes remain outside this guarantee.

Spawning from a secondary thread is supported. The routed thread-association
fixtures reap after joining the spawning threads. A routed `wait4` can also
park while siblings run (see **Wait decisions**).

Lifecycle probes are compiled only with `mutation-probe-spawn-lifecycle`.
Fault tests cover the selected ownership, completion and cleanup boundaries;
semantic readings alone do not certify them. Normal provider builds exclude
the probes.

Probe controls are listed under [Provider binary](#provider-binary).

<!-- memoria:section id="public-api" files="src/lib.rs" -->
## Public API

- `MacosTraceBackend` implements `umbra_platform::TraceBackend` and
  `umbra_platform::TraceControl`.
- `DarwinArm64Abi` implements `umbra_platform::SyscallAbi`; ABI decode and
  path rewrite live in `src/abi.rs` as a pure module (no debugger I/O),
  matching the spec's testable-core requirement.
- `Options { debugserver, twin_cache, timeout_ms }` — runtime configuration.
  `debugserver` overrides the `xcode-select -p` discovery; `twin_cache`
  overrides the `$HOME/Library/Caches/umbra/twins` default. No user-specific
  paths are baked into the code. When `debugserver` is unset, the
  `UMBRA_DEBUGSERVER` environment variable overrides discovery before
  `xcode-select -p` is consulted; it exists so the test suites can run on
  hosts whose selected Xcode keeps debugserver under `SharedFrameworks`
  rather than the `Library/PrivateFrameworks` path probed below.
- `TeardownReport`, `TeardownStep`, `BarrierReading`, `BarrierEvidence` and
  `ReportedExitLookup` and `FinishOutcome` describe each session's ordered teardown (item 13
  below). `MacosTraceBackend::teardown_reports()` returns every report so far
  and `tracer_pids()` the live sessions' debugserver pids. Both are read-only,
  `#[doc(hidden)]` seams for the acceptance tests; the backend never consults
  them.
- `keep_lifetime_with_owner()` installs the provider's no-op handler for
  SIGHUP, SIGINT, SIGQUIT and SIGTERM, only where the process inherited their
  default action (#205; "Signals" under the provider binary). The provider
  binary calls it before its handshake.
- `spawn_profile_qualified()` answers whether this host's packed-spawn ABI is
  the qualified profile, by the exact predicate packed-spawn capture refuses
  on. It is a read-only, `#[doc(hidden)]` seam that nothing in the workspace
  calls now. The positive userspace cases no longer turn profile refusal into
  a passing alternate arm; the backend never calls this public seam.
<!-- /memoria:section -->

<!-- memoria:section id="shipped-mechanisms" files="src/interpose.rs src/channel.rs src/rsp.rs src/native.rs src/native/script.rs src/abi.rs src/cache.rs" guidance="../../docs/guides/reviewing-syscall-coverage.md" -->
## Shipped mechanisms

The M1 mechanisms named in the tracker spec are all present:

1. **Resign twin cache** at `$HOME/Library/Caches/umbra/twins/trace-v2-<sha256>/<basename>`
   via `codesign -f -s - --entitlements … --preserve-metadata=identifier --options 0`.
   New twins omit the quarantine attribute. Even when it is absent, macOS
   checks write permission before removal. If needed, Umbra adds owner write
   permission to the fresh staged copy through signing, then restores its
   mode before verification and publication. The original executable is
   unchanged. Other extended attributes survive the copy; ACLs and file
   flags such as compression need not survive copying and signing.
   Removal errors other than
   an absent attribute fail launch with the attribute name and twin path.
   Re-signing preserves the identifier and resets original signing options,
   including hardened runtime. Cache metadata carries the policy version;
   both ordinary lookup and a cached executable passed directly are checked
   against the current policy. Older twins are rebuilt, and their old cache
   folders are retained. The cache key does not distinguish files with the
   same name and bytes but different modes or attributes.
   A program may be running from a published twin, so Umbra never replaces
   one. A twin's record is kept apart, in `trace-v2-<sha256>.records/`. A twin
   without a record is checked and used if its bytes are the ones signing
   gives. If other bytes have its name, the new twin goes to
   `trace-v2-<sha256>-<sha256 of the twin>/`. If that name is taken by other
   bytes too, the launch is refused with the original's path.
   What a program is told about its own location is described in
   [A program's own location](#a-programs-own-location).

   For an absolute descendant `execve` or `posix_spawn`, Umbra reads up to
   512 bytes before signing. An executable script uses a twin of the
   interpreter, never a signed copy of the script. Umbra checks execute
   access on both script and interpreter, including on a cache hit.
   Before choosing a twin for a supervised descendant, Umbra asks whether
   the run still sees the host file. If the run edits, redirects, hides or
   replaces a host executable, Umbra stops the run and
   names the requested path. This includes replacing a binary with a script
   or with another binary. A program that only the run has is refused by
   name too, and not reported as missing (#523).
   For an unchanged script, Umbra also checks the named interpreter in
   the run before choosing its twin. If the lookup reports a changed,
   run-only or unverified interpreter, the refusal names both paths.
   If the lookup itself fails, the error names only the path it checked.
   Both checks share the
   original ten-second launch budget, including local admission waits.
   Neither locks the path against later changes. The interpreter opens the original spelling
   through the run. The first program and sandbox bootstrap still need
   executable images.

   For an ordinary routed exec, the same deadline covers the twin lookup
   and installation of a missing loader setting. Umbra uses the published
   interposer even on a twin cache hit. It leaves one exact entry alone,
   and refuses conflicts and duplicates. It leaves an unreadable environment
   to the kernel. With a missing entry, even a nearly full environment passes
   through unchanged if the original arguments already push the call over
   `ARG_MAX`. Umbra refuses the call if adding the entry alone crosses that
   limit. A failed exec restores the saved
   argument registers and releases the repair's scratch blocks.

   The `#!` line ends at LF or `#` in that window. Spaces and tabs split
   the interpreter and arguments. Umbra passes those words, the requested
   path (even through a link), then the caller's arguments after `argv[0]`.
   It returns `EACCES` on denied execute access and `ENOEXEC` for executable
   plain text or a script naming another executable script. An unavailable
   interpreter stops the run with both paths. In routed runs Umbra adds
   its published interposer to a fresh interpreter environment if absent.
   A conflicting insert variable stops the run.

   When a child launch names an absolute path missing on the host and
   lookup in the run's view confirms unchanged absence, `posix_spawn`
   returns `ENOENT` and `execve` returns -1 with `errno` set to `ENOENT`.
   This lets `posix_spawnp` and `execvp` continue a PATH search past
   missing parents and unchanged dangling links. Local development passes
   an empty path to the kernel. Routed runs answer before building a twin,
   including when lookup finds no program under a searchable directory
   created in the run. If NFS denies lookup, the run ends.

   If a path exists only in the run, Umbra
   follows links to check for `#!`. A script stops the run by name. So does
   any other run-only path: `only the run has this path, and Umbra can start
   only a program the host has`. This also applies to a run-only directory and a
   path that uses a run-only file as a directory. Both modes do the same.
   Other lookup errors and failures building a twin still
   end the run. The first program and bootstrap require a host image.
   Entitlements match `experiments/gate-1/ent.plist`; a copy is shipped as
   `ent.plist` alongside `src/`.
   Both the cache root and each digest folder are created with mode `0700`,
   and that mode is enforced on existing directories. A cache directory owned
   by another user causes a hard error when permissions cannot be enforced;
   the cache is not silently trusted.
2. **Arm64 `svc #0x80` breakpoints** verified byte-for-byte in
   `libsystem_kernel` for `__open`, `__open_nocancel`, `__openat`,
   `__openat_nocancel`, `__execve`, `__posix_spawn`, `__fork`,
   `__wait4`, `__wait4_nocancel`, and the dirfd-relative family below.
   Main-image and interposer code sections are scanned in instruction-aligned
   chunks of at most `MAX_IO_BYTES`, with one reused buffer per image and
   overflow-checked section ends. There is no 16 MiB section refusal. One
   launch request deadline spans the sections, reads and breakpoint installs.
   The provider supplies its original connection deadline during synchronous
   Launch dispatch; the scan does not freeze the rolling admission window as
   its total budget. Owner cancellation and current admission, setup and
   lifetime cutoffs are rechecked around reads and stop installs, so they can
   end the scan earlier. Transport operation bounds remain in force. Direct
   library calls and later fork/exec scans use the session/setup fallback,
   without freezing the rolling admission cutoff. The scan adds no session-age or inactivity limit.
3. **Bounded 4 KiB path decode** from `x0`/`x1` with page-boundary-aware
   chunked reads (`abi::read_path`).
4. **Rewrite** via scratch allocation on the tracee task plus register
   update (`Session::allocate` + `abi::prepare_path`).
5. **`svc+4 → b .` fork gate**: the parent's return site is patched to an
   infinite branch-to-self before executing fork; the child's COW-inherited
   copy spins there until we `task_for_pid` + attach a fresh debug session,
   restore bytes at the gate and at each inherited breakpoint site in the
   child, then reinstall the child's own breakpoints. See
   `native.rs::ReturnKind::Fork`.
6. **`__wait4` / `__wait4_nocancel` deferred wait**: debugger attach
   temporarily reparents children. To avoid a premature `ECHILD`, the tracer
   holds a blocking caller at the armed entry until a matching child exits.
   The kernel answers the wait; the return breakpoint tracks a successful reap.
   A routed poll requesting stop and continue reports can also reap one
   child after a proven normal exit or signal end. See `native.rs::ReturnKind::Wait`
   and **Wait decisions** below.
7. **SIGHUP suppression** on newly attached children.
8. **Owner monitor and opt-in watchdog**: a kqueue worker terminates held Mach
   tasks on authenticated supervisor exit or transport EOF. A lifetime deadline
   exists only with an explicit `Options::timeout_ms` (`native.rs::Watchdog`).
9. **Userspace-routing interposer**: `interpose/umbra_interpose.c`, compiled
   universal (arm64 + arm64e) by `build.rs`, embedded in this binary and
   published at launch under `$HOME/Library/Caches/umbra/interpose`, or under
   `interpose` in `twin_cache` when that is set. `LaunchPolicy::interpose` loads it
   into the target image through `DYLD_INSERT_LIBRARIES`. After a reset,
   ordinary routed exec makes this setting visible again. A packed spawn of a
   program that is not a script does the same on the 26B131 layout: the child's
   list and its pointers go in the free tail of the spawn region, after the
   actions. The call is left as it was if the environment list is null or
   unreadable, has an entry of that name, or does not fit with the setting
   added. The same holds if the argument list is null, empty or unreadable at
   its start, or if the lookup deadline is spent before both are read. Entries
   that are not `name=value` are passed on unchanged. On return the caller gets back
   only the argument registers the spawn replaced. Plain spawn (no descriptor) of
   a program that is not a script still relies on the caller passing the setting
   (#586). A missing mapping stops the run.
   `LaunchPolicy::descriptor_limit` fences `RLIMIT_NOFILE` soft *and* hard before
   the exec. The library ships **inert** and is switched on by
   `Session::arm_interposer`, which writes its 40-byte `__DATA,__umbra_arm` control
   block (magic, floor, slot page, bell page, process id; the slot page stays zero
   without a read channel) after `install_image` has breakpointed its traps — it has no constructor and
   reads no environment. Its public `fcntl` shim serves descriptor and status flags,
   `F_DUPFD`, `F_DUPFD_CLOEXEC`, `F_FULLFSYNC`, `F_BARRIERFSYNC`, `F_GETPATH` and
   `F_GETLK` on armed routed descriptors. `F_SETFD` takes close-on-exec and
   close-on-fork. Where the running kernel keeps close-on-fork, setting it on a
   `dup2` alias stops the run by name; elsewhere the bit is dropped, as natively.
   On low numbers this call and `FIOCLEX` and `FIONCLEX` update both the reservation
   and the table, on high numbers the table only. At exec or spawn, the platform lists the stopped image's kernel
   descriptor numbers so the supervisor can check for survivors. Other commands
   and ordinary kernel descriptors tail-branch to libc. Public `dup2` can bind
   a routed alias below the floor; a pipe read end reserves that kernel number.
   Close releases the alias and its slot, also when the system library calls
   `__close_nocancel`. A traced close stub that is reached without the interposer
   stops the run on that alias because it cannot clear the routing bit.
   `F_DUPFD` reserves its number with a marked, unconnected socket. The kernel
   picks the number, and the mark shows at the next use whether the number was
   closed or taken by a host file. `tests/stand_in_cleanup.rs` makes each step of
   that reservation fail and counts the sockets left. A new image has no table of
   its copies yet. The library settles a number without the mark by itself, and asks
   the supervisor for the table at the first marked number only. The answer settles
   every number at once, and a fork child has what its parent knew. That question is
   a traced call. A `SIGCHLD` handler on the thread that owns the held call may not
   make it, so there the first such check of a copy ends the run with `handler call
   outside the served set` (#681). A call that this library does not check, such as
   `fstat`, settles nothing before it, and a copy made by the image itself needs no
   question. A host number asks nothing, with one exception: a host socket whose
   receive timeout equals the mark (0x554d4252 seconds and 0x4d31 microseconds)
   looks like a copy until the table has come. Both limits are from the source, not
   measured.
   The library also replaces `pwrite`, `ftruncate`, the vector calls, the sync
   calls, `futimes`, `futimens` and `fsetattrlist`. An `fsetattrlist` that asks for
   anything but one or both times, or has another option or a wrong buffer size, ends
   the run and names the call, its descriptor and the reason. An attribute list or a
   time buffer that cannot be read answers `EFAULT`.
   Public `mmap` of a routed file makes the kernel's own `mmap`: Umbra lends a local
   file as a file port, the library makes a descriptor of it, maps it, closes it and
   reports. The port gets the first free slot of the program's port table from slot 0x7a
   on; a slot in use, under any generation, is passed over. Between the loan and the
   last report only that thread runs the program's code and it takes no signal, so no
   other thread sees the number. Signals of the others wait for the report. A thread in a
   parked wait that took an ordinary signal gets one step beside the loan, to the start of
   its handler, and the handler goes on after the report. On any other thread a caught
   `SIGCHLD` is owed, and `SIGPIPE`, `SIGTERM`, `SIGUSR1`, `SIGUSR2` and `SIGALRM` are kept.
   After the last report each kept signal is sent to its thread again, in the order of the
   stops. That thread runs alone to the start of its handler, or the signal ends the
   process, before any thread runs on. If no number is free the library raises
   its soft limit for that one call. At the hard limit the provider maps the file and
   places the range with `mach_vm_remap`; an executable form is refused there, naming its
   protection, its flags and the descriptor limit, except one that the kernel answers with
   `EINVAL` or `EACCES` whatever code the program may run. Umbra learns that from the same
   form with read for execute and without the flags 0x20000 and 0x80000. This was compared
   with the kernel for every set of three other flags, each with none, one and both of these
   two, and for program files without a signature. Other forms are refused by name, whatever the
   kernel's answer: `EPERM` there, and with a signed program file also `EACCES`, `ENOMEM`,
   `EINVAL` or a mapping. The report can ask for the mapping once more: if the run changed
   the file after the host file was lent for a private mapping, the library drops that
   mapping and maps the run's copy before the call returns.
   If the local volume has no room for the copy of a changed file, or for a new entry, a
   plain private read gets anonymous memory filled by positional reads, and any other valid
   form ends the run. With no room for the empty file of the kernel's check either, only a
   zero length and an unaligned offset or fixed address still get their `EINVAL`.
   After a shared mapping of a routed file in the process, or in one that it was forked
   from, public `msync` holds the process's other threads, makes the kernel's call and, if that
   worked, has Umbra send what the range stored.
   Neither `__fcntl` nor `__fcntl_nocancel` is a traced stub. The library
   replaces the names that the system library uses for its own reads, writes,
   closes, syncs and `fcntl` (`__write_nocancel` and the like), so a stdio flush is
   routed. See **What interception does not cover** below.
   The armed library routes public `fchmod` on virtual descriptors and low
   aliases through its own trap. Both the main image and the interposer are
   scanned for `svc` instructions. For `fchmod`, dispatch requires routing
   and a breakpoint in the current session's armed interposer. At other
   sites the reserved operation still stops the run as unknown.
   `routed_fchmod_dispatch` checks that boundary with routing off and on.
   `routed_descriptor_entry_modes` checks the
   descriptor and mode decode and the refusal to decode raw syscall 124.
   The overlay ignores the file type field (`0170000`) in the decoded mode.
   Kernel descriptors go to libc. The separate `fchmodat` limits are below.
   The armed library also routes public `getcwd` and public `flock` on routed
   descriptors, including low aliases. Shared and exclusive locks belong to
   the open description within one run. A direct kernel call skips this wrapper. A null cwd buffer asks for the verified allocation
   size first. Inactive calls delegate to libc.
10. **Inherited arming across `fork`**: a forked child of a routed tracee starts
    with the interposer already mapped *and* already armed, because `fork` copies
    `__DATA,__umbra_arm` with the rest of the address space. So `install` finds
    the load address in the child's own image list instead of letting it run to
    `main` — a forked child is past `main` and never reaches it again — and
    skips `arm_interposer`, whose zero-block precondition stays strict rather
    than being relaxed for this path. The copied block still names the parent's
    slot page, which the child does not have: the interposer compares the process
    id there and sends the child's reads to the stop path. Both halves are required and the first is
    the safety-critical one: running the child to an entry point it cannot reach
    resumed it with nothing breakpointed, so it executed **unmediated** until its
    first routed call became an `svc` the kernel does not know and took `SIGSYS`.
    A child forked *before* its parent armed carries zeroes and is armed here
    like any other image. See `Session::interposer_armed` and
    `userspace_run.rs::a_forked_child_of_a_routed_tracee_is_mediated_and_the_run_finishes`.
    A routed descriptor survives the fork as well, offsets included, because the
    inherited-descriptor rule below is not limited to kernel descriptors —
    measured, a child's write through its parent's routed descriptor continues
    the parent's write in the store
    (`a_routed_descriptor_survives_a_fork_and_the_child_s_write_reaches_the_store`).
    One with close-on-fork set is the exception: the child does not have it.
    **"Offsets included" means shared, as POSIX requires: parent and child
    refer to one open file description** (#172). With `seed` written before the
    fork, `child` written by the child through the inherited descriptor and
    `parent` written by the parent afterwards through the same descriptor, the
    object holds `seedchildparent`. Until #172 was fixed the supervisor's
    `track_process` cloned the parent's `ProcessContext` by value, so the fork
    handed out two copies of the offset and the object held `seedparent`. The
    position now lives in the supervisor's open-file-description table
    (`umbra-supervisor/src/ofd.rs`), and
    `a_forked_child_s_write_and_its_parent_s_next_write_share_one_offset`
    asserts the POSIX bytes in place of the characterization that pinned the
    copy.
11. **Transient signals at a return gate**: a stop whose PC equals a pending
    return gate is a syscall return only when a breakpoint trap produced it.
    Before the shared `TRANSIENT_SIGNALS` check, a routed run can forward
    the original `SIGCHLD` on its thread. During a pending return it protects
    the entry, gate, PC and stack pointer and holds siblings until the matching
    continuation. A wrong continuation or a different handler context during
    protection stops the run. Parked wait delivery is handled separately.

    Before #507, Umbra swallowed the child-exit notice at the return gate, so
    the handler never ran and a shell could wait indefinitely (#499). Umbra
    now delivers the notice.

    Only an interrupted passthrough `close` (the direct-resume close of an
    unowned, unaliased descriptor) lends its window to the handler (#508).
    A handler call counts as the handler's own only while the handler
    runs: on the interrupted thread, below its stack position, with a
    return chain (x30, then frame records) that reaches the kernel's signal
    trampoline below that position. Umbra then sets the interrupted call's
    window aside, answers the handler's call, restores the window and
    resumes only that thread. Answered this way: native `close`; a `wait4`
    that reaps an exited child, a `WNOHANG` wait on a live child (0) and a
    wait with no children (`ECHILD`); an interposed `write` on a run file
    or its low alias; and an interposed `lseek` on the run file. Every
    other traced call from the handler ends the run before it is
    answered: opens, dups, process creation, other interposed calls and a
    wait that would park. A traced
    call while the interrupted call is a protected `wait4` or a creation
    also ends the run, and so does a signal stop while the handler's call
    is set aside: the tests measure another `SIGCHLD` during the handler's
    call and a `SIGUSR1` at the step off the interrupted call's gate.
    Untraced calls, such as a `write` to a host pipe, are not seen
    and get their native answer. A traced call that fails the frame check
    and does not match the saved continuation (the interrupted call's pc,
    stack pointer, x0-x7 and x16) ends the run with the #507 refusal. The
    tests measure this for a call after a long jump out of the handler and
    for a call from a helper of the interrupted frame.

    The measured cases are the `routed_park_nest_*` tests. Not measured
    (Class B): handler calls on an alternate signal stack (`sigaltstack`)
    or through code without frame records, and the notice orderings no
    test forces.

    The fallback still absorbs `SIGCHLD`, so notifications can be lost during
    ambiguous interrupts, internal work, unresolved entries, exec, teardown,
    pending signals, incomplete thread or return information and device work.
    In a routed run with a handler, one absorbed at a return gate or at an
    ordinary stop is owed to the handler (see **Wait decisions**, #609).
    A successful delegated open marks a device handoff on its thread until
    the next namespace entry or exec. A seek to 4 GiB does not.
    Absorbing `SIGSYS` here is the exact defect the gate exists to refuse;
    failing on `SIGCHLD` took `fork`/`wait4` runs out over an ordinary event.

12. **Interposer retargeting across `exec`**: the routed image is the one this
    session is *currently running*, not the one named at launch, and
    `Session::retarget_interposer` is what moves it — called at the exec stop and
    from `attach_child`, which covers the `posix_spawn` half. `exec` swaps the
    image and zeroes `__DATA,__umbra_arm`, so unlike the forked child of item 10
    the new image is mapped **inert** and is armed from scratch; `install` takes
    its fresh-image branch and `arm_interposer`'s zero-block precondition holds
    by construction. Before this, the requirement was pinned to the launch
    target, so a child that exec'd any other binary was **half**-mediated: its
    `open` was still routed through the breakpointed stubs and returned a virtual
    descriptor, while `write` — interposed only, never breakpointed — reached
    libc with a number the kernel does not own and answered `EBADF`. It is
    deliberately **not** called for a freshly attached root, which is what keeps
    the sandbox installer's inserted copy dormant. See
    `userspace_run.rs::a_forked_child_that_execs_a_different_binary_is_mediated_in_the_new_image`
    and, for the failed-`execve` case that must not leave a later `fork` pointed
    at an image the tracee never ran,
    `a_failed_exec_does_not_leave_a_later_fork_pointed_at_an_image_the_tracee_never_ran`.

13. **Ordered session teardown** (#186): `Session::ordered_teardown`, run for
    live resource-bearing session (children first) by `terminate`, by the
    sandboxed-handoff launch failure and by drop. Completed child slots reuse
    their recorded retirement evidence. Failed retirement owners remain held
    through termination and receive explicit bounded emergency finalization
    on drop, with its results merged into their original failure reports.
    - It consumes buffered replies without blocking. A stop of any signal
      answers the outstanding resume; an already stopped session needs no
      interrupt before `k`, unless the step below gets no stop back. When teardown sends its own interrupt, it can drain
      one extra stop after `k` even if the first reply was `T11`. When it
      inherits an interrupt across a queued stop, it can drain one extra stop
      only if the interrupt is still outstanding. A buffered `T11` before `k`
      spends that allowance, as does a repeat consumed during a register read.
      Unsolicited and duplicate buffered stops still fail before `k`.
    - Before `k` it tries to take off the signals that wait for the stopped thread (#633).
      In a program with several threads, `k` alone then left the program held, and it
      became a zombie under launchd. A parent gets such a `SIGCHLD` when its children are
      ended first. The thread's PC goes to one of the session's own breakpoints, and only
      that thread continues: it reports one waiting signal at a time and runs no
      instruction of the program. After its own `T05`, `k` follows.
      The step is skipped:
      - if an interrupt was outstanding when teardown began, also if its `T11` is read
        later, and when teardown has to interrupt the program itself;
      - while an attach is pending, or if the stop names no thread;
      - without a register list, or without a breakpoint of the session that the
        program's memory holds at that moment;
      - at a stop for `exec`, and until the handling of one has cleared the old image's
        breakpoints;
      - when a request that went out earlier has not got its own answer. It could be taken
        for the answer to the register write, and the thread would go on at its old place.

      A refused register write, another thread's stop or the limit cuts it short. The
      limit is 125 ms, or less if the stop phase ends earlier. Before a complete resume, a
      refused or late register answer or a deadline before sending a request leaves the
      program stopped. So does a refused resume, or a stop whose text cannot be read. `k`
      then follows if the connection is usable: a closed one can prevent it, and a request
      that went out in part prevents it. Any other packet is no answer to the resume. If the
      resume gets no answer, teardown interrupts the program, and a refusal that comes only
      then also leads to `k`. A signal that
      waits when the step is skipped or cut short, or that comes after it, can still hold
      the program.
    - It waits on a fail-closed barrier until the tracee has passed its exit
      accounting.
    - It kills and reaps debugserver (`Rsp::kill_tracer`, `Rsp::reap_tracer`)
      after confirmation or, if confirmation fails, with the warning below.

    The barrier accepts only these:
    - a zombie with the tracee's attach-time start identity, unless launchd is
      its parent;
    - a reap by this process, or by its traced parent;
    - a lookup finding no process at the pid, or a different process
      (`ReapedProven`, or `TracerReportedExit` when debugserver also reported
      the exit). The pid stays hashed until the process is reaped, so either
      means the tracee is past its accounting, whatever the session's state.

    `barrier_decision` documents the kernel source behind each. Before this, a
    refusal's teardown killed debugserver while it held the tracee, and in
    launchd's session the kernel's orphaned-process-group SIGHUP killed the
    supervisor. The bounds, the timeout warning and the residuals are under
    `Request::Terminate` in [Provider binary](#provider-binary) below.

    Completed children now retire resources while their parent remains alive
    (#274). A stable slot keeps identity, parent/wait indices, exit status and
    barrier/report evidence; its detachable body owns Task, RSP and working
    maps. After confirmed exit, nonblocking service reaps the tracer, removes
    the exact registry Arc under the owner-monitor lock, and drops resources
    outside that lock. There is no session-age, idle or child-count limit.
    The original 1750ms obligation contains a 250ms tracer phase. A killed
    tracer still awaiting reap remains owned and is serviced without another
    kill. Root Exit can be held only to that original deadline; other events
    and live siblings continue. Unconfirmed barriers and kill/wait errors are
    recorded once and remain visible at final termination. Success outcomes
    retain the owned wait status; failures retain OS error kind/code, elapsed
    time and the last observation. Drop explicitly finalizes failed owners,
    preserving the original failure and merging typed emergency kill/wait
    evidence into the retained report. Unconfirmed owners keep ordered barrier
    and warning handling; confirmed tracer finalization has one bounded window.
    The `retirement-witness` qualification feature observes actual Task Arcs
    and owning body/map lifetimes; ordinary builds do not collect that history.

14. **Kill, never detach, on a lost connection, verified** (#193):
    `Rsp::connect` sends `QSetDetachOnError:0` at the end of its handshake,
    before any `vAttach`, in every mode, and fails the connection unless
    debugserver answers exactly `OK`. debugserver detaches by default
    (`g_detach_on_error = true`, `debugserver.cpp:67`); the packet clears that
    setting at runtime (`RNBRemote.cpp:2429-2447`), so when the RSP connection
    is lost a running inferior is killed, not detached
    (`debugserver.cpp:589-606`; swift-6.3.2 source, and the shipped
    `lldb-2100.0.17.108` carries the same handler). umbra has sent the packet
    since M1; #193 added the check of its reply. This is what kills a tracee
    that left an isolated run's session with its own `setsid()` or started in
    a new session with the new-session flag (0x0400), which the
    guardian's session sweep cannot reach
    ([umbra-isolation](../umbra-isolation/README.md)); if instead its tracer
    dies, the kernel kills it. debugserver's own `--kill-on-error` flag would
    only set the same value at startup, before any inferior exists, so umbra
    does not pass it. Losing the provider connection while a spawned child is
    alive in its new session remains untested. No test injects a rejected handshake reply;
    every real connection exercises the `OK` path. Other detach
    routes inside debugserver are unaudited (#200).

### Routed sequential reads

A sequential `read` of a routed descriptor does not stop the program (#564). When
`Session::arm_interposer` arms a fresh image of a routed group, it first shares two
pages with it (`channel.rs`): a slot page of that image and one bell page for the
run. The interposer's `read` claims one of 64 slots, publishes its request, changes
the bell and sleeps on the slot's word. One service thread turns the bell into a byte
on a pipe, which the event thread polls beside its helper connections. The event
thread accepts the request and queues an ordinary call entry, so the supervisor and
the overlay handle it as before. `copyout_read` writes the bytes through the task
port, one write per page, and the call's second resume answers the slot.
The images that have a page keep the bell, its pipe and its thread. A setup step
that fails is undone at once, and the service goes too if no other image uses it.
The image is then armed as before, without a page. If the platform cannot show that
the control block names no slot page after a failed setup, arming fails and the image
never runs. That is so when the address was written and could not be cleared, and when
one of those writes ended without debugserver's answer. Such an answer may still come
and pass for the next one, so nothing more is sent. Only a write that debugserver
refused counts as not made.

The stop path stays for everything else. A read also uses it when:

- there is no page: a forked child, or an image whose setup failed;
- the page is closed, or all 64 slots are taken;
- its thread runs inside a return window or a child handler, which must not wait
  for the window it holds open;
- a child handler of another process runs in a window that process holds open. The
  handler may be waiting for this read, and the stop path works in that window;
- part of its destination is already unmapped, so that the answer of #126 stands.

A stopped read's bytes also take the task port. Its register writes and the continue
are then the only packets, where the bytes and their register reads took 74
exchanges. If its destination already has an unmapped part, nothing is copied first,
and the helper's one write gives the answer of #126.

These rules keep the order the supervisor relies on:

- **No request is accepted while a call of any process in the run is between its
  entry and its return.** It stays published, and `LiveSession::go` or an exit has
  the pages looked at again. While a child handler runs in such a window,
  `release_requests` sends the other processes' requests to the stop path instead:
  their slots go from published to retired and are never accepted.
  Requests of the handler's own process stay, as its other threads are held (#242).
- **`LiveSession::go` sends every packet that lets a process run once its image is
  set up.** It sets first whether the image's readers may publish. While a fresh
  image is set up, `run_to_dyld_notification` and `finish_start` send their own
  continue; that image has no slot page yet.
- **Publication and retirement use compare-and-swap.** Close marks the page, then
  changes each waiting slot's word before waking that reader. A live reader whose
  read took effect gets one answer.
- An accepted read belongs to one task, image, thread and slot. The copy checks the
  task and the image, the register change and the resume check the thread, and the
  answer checks the image. The rest holds by construction: only one read is
  accepted at a time, and once a read is handed to the supervisor, its slot leaves
  the accepted state only with its answer.

At a protected page the read fails with errno 14 and nothing is written at or past
that page. Native can leave up to 15 bytes fewer just before it, because of its own
copy steps; the routed read leaves the whole prefix. If the program removes the
destination after its read was accepted, the read also fails with errno 14. If the
copy fails because the process has ended, no answer is sent. That takes proof: a
dead task right, an exiting, collected or reused process id. A lookup that fails
proves nothing, and the reader then gets errno 14. A process that ends after the
copy, or during a read of no bytes, is answered in a page that nobody reads.

Signals wait from the claim to the answer. A handler runs when the read returns, as
for a native read of a regular file. The pages use no descriptor of the program, so
the numbers it sees do not change.
<!-- /memoria:section -->

<!-- memoria:section id="what-interception-does-not-cover" files="src/abi.rs src/interpose.rs src/native.rs" guidance="../../docs/guides/reviewing-syscall-coverage.md" -->
## What interception does not cover

Stated here rather than implied, because two of these are architectural and a
future reader should not have to rediscover them.

**A syscall the tracee issues from memory it wrote itself is not intercepted.**
`install_image` scans the main image's executable sections and, for a routed run,
the interposer's; an `svc #0x80` at neither site has no address to breakpoint.
Measured on this host: a process allocates memory, writes `movz x16,#20; svc
#0x80; ret` into it, flips the page to `r-x` with no entitlement, and executes
it — the syscall runs unmediated. This is inherent to intercepting syscalls at
*known* code sites and is identical for library interposition and for
stub-breakpoint tracing; injection does not help, because injected code has the
same property.

What this bounds is the *claim*: "filesystem operations issued through libc, or
through the umbra interposer, are mediated" — not "all syscalls are mediated".
What fail-closes host file writes is the **kernel-enforced Seatbelt profile** this
backend installs before the target's first instruction, never the interception.
Closing the gap needs kernel-assisted whole-process syscall filtering, which is
outside the accepted setup (Command Line Tools plus developer debugging
authorization, and nothing else).

The profile lets the program and its children read, create and write the
system-wide certificate change counter `com.apple.AppleDatabaseChanged` in
every mode. This shared memory object lives outside the run store. Changes
are visible to other users of that object and can outlast the run.

**Stores to a shared file mapping are not observed as they happen.** A store to a
resident page is not a call of any kind. Umbra compares the mapped local copy with a
second one, of the bytes the store has, at `msync`, at a sync of the file and at the end of the run, so until then
another run or a reader of the store sees older bytes. Programs of the same run do not:
they map and read one copy.

**The first change of a host file that is mapped shared moves those mappings.** `native/mapping.rs`
copies the file while the other programs run, holds every task, corrects the copy to the file's
bytes at that moment, takes all access from every shared range of the host file, and
only then replaces the ranges one by one. A program that ends meanwhile, also while it is
held, is left out. Any other failure or refusal ends the run; a failed kernel call is named
with its reason. After the block a program can meet a fault, but never two different files. A private mapping keeps its
own moment and is not moved. After the copy the size is checked again, and whether
the pages are in memory, so a file over 4 GiB, or whose pages do not stay in memory, is refused before any
task is held, also if it grew meanwhile. The size that passed is kept. What the file grows by
after that is checked in the same way right before the hold and again under it, before any of it
is read there. Of a moved file Umbra keeps the local copy's name, one small
mapping of the host file and the kernel's number for it, no descriptor. Once the copy is made the move has five seconds. The limit is checked
between its steps, so one long step can hold the programs for longer before the run ends.
A child that attaches after a move is moved before it runs.

**A memory fault ends the run.** A load past the last page of a mapped file, or without
rights, raises `SIGBUS` or `SIGSEGV` natively. Umbra does not hand a memory fault to
the program (#684), so a handler does not run. In a routed run the stop text
names the issue.

**Library initializers run before the syscall sites are planted, on a routed
launch, and the interposer is inert until they have.** Finding the interposer's
load address requires letting dyld map it, which means letting the tracee run to its
`LC_MAIN` entry point — see `Session::finish_start` for the two ways of
watching dyld that were tried and do not work. Two kinds of call are stopped
before that: questions about a process, and the loader's own look at a library
(`Session::watch_loader`). So the window exists, and what
makes it survivable is the arming order: `Session::arm_interposer` writes the
library's `__DATA,__umbra_arm` control block *after* `install_image` has
breakpointed its traps, and before that write every interposed call passes
straight through to libc.

**That window is strictly larger than a rewrite-backed run's, and saying they
are the same was wrong.** A rewrite-backed run plants its breakpoints at the
dyld image-notifier stop, which *precedes* every initializer — so an
initializer's `open` is intercepted and rewritten into the store. A routed run
cannot: the tracee has to reach `LC_MAIN` first, so initializers execute with no
breakpoints on file calls and the interposer inert.

What happens in that window, measured with the same program on both backends —
a constructor doing `open(<workspace>/from-ctor.txt, O_CREAT|O_WRONLY)`:

| | routed | `local` |
| --- | --- | --- |
| result | exit **41** (`EPERM`) | exit **0** |
| file | nowhere — the Seatbelt profile refused the write | in the store at `<run>/root/<abs path>` |

So a program that writes from an initializer works on every other backend and
fails on a routed run. It fails *closed* — reads in the window reach the host
unrouted, writes are refused by the kernel-enforced profile — but it is a real
behavioural difference, not an equivalence.

This is not a preference. An earlier version let the library arm itself from its
own constructor, which put it live and un-breakpointed for that whole window:
measured, a program whose `__attribute__((constructor))` opened a file turned
that `open` into an `svc` the kernel does not know, took `SIGSYS`, and killed the
launch before `main` with an undecoded debugger stop-reply for a diagnosis and a
recovery-required run behind it. Any dynamically linked program with a
file-touching initializer, an ObjC `+load`, or its own inserted dylib was
affected. Do not move the arming earlier, and do not give the library a way to
arm itself: umbra owns that instant because only umbra knows when the traps
exist.

Unarmed is therefore a *passthrough*, not a refusal, which is why `install`
fails the launch outright when it cannot find or arm the library rather than
continuing with an inert one.

<!-- /memoria:section -->

<!-- memoria:section id="covered-syscall-details" files="src/abi.rs src/interpose.rs src/native.rs" guidance="../../docs/guides/reviewing-syscall-coverage.md" -->
## Covered syscall behavior

### Dirfd-relative filesystem calls

`src/abi.rs` classifies these numbers, resolved from the selected SDK's
`sys/syscall.h`, and decodes each operand layout. Slot N is register xN.

| Syscall | Number | Installed stub | Operands | Decoded as |
|---|---:|---|---|---|
| `renameat` | 465 | `__renameat` | x0/x1 source, x2/x3 destination | `FsOp::Rename` |
| `renameatx_np` | 488 | `__renameatx_np` | renameat plus flags in x4 | `FsOp::Rename` when flags are zero |
| `linkat` | 471 | `linkat` | renameat plus flags in x4 | `FsOp::Link` |
| `unlinkat` | 472 | `__unlinkat`, `unlinkat` | x0 dirfd, x1 path, x2 flags | `FsOp::Unlink` |
| `symlinkat` | 474 | `symlinkat` | x0 target, x1 dirfd, x2 name | `FsOp::Symlink` |
| `mkdirat` | 475 | `mkdirat` | x0 dirfd, x1 path, x2 mode | `FsOp::Mkdir` |
| `faccessat` | 466 | `faccessat` | x0 dirfd, x1 path, x2 mode, x3 flags | `FsOp::Access` |
| `fchmodat` | 467 | `fchmodat`, `__fchmodat` (each that holds the verified `svc`) | x0 dirfd, x1 path, x2 mode, x3 flags | `FsOp::Chmod` |
| `fchownat` | 468 | `fchownat` | x0 dirfd, x1 path, x2 uid, x3 gid, x4 flags | `FsOp::Fchownat` |
| `fstatat` | 469 | `__fstatat` | x0 dirfd, x1 path, x2 buffer, x3 flags | `FsOp::Stat` |
| `fstatat64` | 470 | `fstatat` | same layout | `FsOp::Stat` |
| `readlinkat` | 473 | `readlinkat` | x0 dirfd, x1 path, x2 buffer, x3 length | `FsOp::ReadLink` |
| `symlink` | 57 | `symlink` | x0 target, x1 link name | `FsOp::Symlink` |
| `readlink` | 58 | `readlink` | x0 path, x1 buffer, x2 length | `FsOp::ReadLink` |
| `mkdir` | 136 | `mkdir` | x0 path, x1 mode | `FsOp::Mkdir`, anchored at the cwd |
| `chdir` | 12 | `chdir` | x0 path | `FsOp::Chdir`, anchored at the cwd |
| `fstat` | 339 | `fstat` | x0 descriptor, x1 buffer | `FsOp::Fstat` |
| `fstat` | 189 | `__fstat` | same layout | `FsOp::Fstat` |
| `fstatfs` | 346 | `fstatfs` | x0 descriptor, x1 buffer | `FsOp::FstatFs`, using the captured filesystem binding |
| `setattrlistat` | 524 | `setattrlistat` | x0 dirfd, x1 path, x2 attrlist, x3 buffer, x4 size, x5 options | `FsOp::SetTimes` |
| `getattrlistbulk` | 461 | `getattrlistbulk` | x0 descriptor, x1 attrlist, x2 buffer, x3 size, x4 options | `FsOp::ReadDir` |
| `getdirentries64` | 344 | `__getdirentries64` | x0 descriptor, x1 buffer, x2 size, x3 position | `FsOp::ReadDir` (routed only) |
| `fchdir` | 13 | `fchdir` | x0 descriptor | `FsOp::Fchdir` |
| `close` | 6 | `close` | x0 descriptor | `FsOp::Close` |
| `close_nocancel` | 399 | `__close_nocancel` | same layout | `FsOp::Close` |

The bare forms are there for the reason `symlink` and `readlink` are: they are
what the utility actually issues. `/bin/mkdir` issues `mkdir`(136) and nothing
else, and `utimensat` carries no `svc` at all — it builds an `attrlist` and
tail-calls `setattrlistat`, which is why that row exists and no `utimensat` row
does. `fstat` is the first **descriptor-relative** call here: it names no path,
so it is absent from `abi::path_operands` by design, and the supervisor applies
the descriptor fence to it before resolving so libSystem's own `fstat` on a
kernel descriptor passes through.

For a successful routed NFS sequential read, `darwin-arm64-abi-v1` can receive
the count alone after the buffer writes. `emulate_result` sets the return
registers from the outcome. A directory refill instead returns whole records;
a later bulk call can use the same listed identities and file link counts.
Routed opens and listings still trap on every call. The overlay can skip
repeated checks for absent store names and clear whiteout markers without
skipping device selection or the directory binding check.
Every sequential read still reaches the supervisor and binds its own buffer,
through a slot or a trap. Only the overlay
can reuse the previous negative store lookup; a read never gives the process a
host descriptor for a base file. Only `mmap` does, for the length of that one call.

The last five rows are descriptor-relative and use the descriptor fence.
`readdir` refills through `__getdirentries64`. The other four form a set for
`/bin/ls`, which imports **no** directory
symbol at all, so every one of them comes from `fts` inside `libsystem_c`, under
names that the interposer does not replace or, for a high number, passes on. `fts`
saves its working directory with a bare `open(".")`, `fchdir`s to it, reads with
`getattrlistbulk`, and releases the descriptor through `__close_nocancel` — so
routing three of the four leaves `ls` failing on the fourth. `close`(6) is both
interposed *and* breakpointed, which is not a duplication: the interposer catches
the calls by that name, and the stub row catches the ones that it passes on. Its
`__close_nocancel` serves low numbers only and leaves high ones to the stub.

`setattrlistat` accepts exactly the attrlist shape libc's `utimensat` emits —
`bitmapcount` 5, `commonattr` limited to `ATTR_CMN_MODTIME|ATTR_CMN_ACCTIME`,
one `timespec` per set bit in **ascending bitmap order** so modtime precedes
acctime, `options` limited to `FSOPT_NOFOLLOW|FSOPT_UTIMES_NULL` — and refuses
every other shape whole, because the bitmap dictates the buffer's layout and an
unmodelled bit is a different buffer rather than a flag that could be dropped.

**This table and the tracer read one source.** `abi::TRACED_STUBS` carries every
stub name with the syscall its `svc` issues and what `intercept()` must do with
it; `install()` plants the breakpoints from it and `intercept()` matches
exhaustively on its `Delivery`. There were two lists once, and they drifted:
four stub rows were added to one and not the other, so every breakpoint they
planted fell through to the interceptor's refusal and stopped the run. Stub
names are the ones that actually carry the `svc`, and the number beside each is
**verified against the resolved symbol on every launch** rather than trusted —
`install()` reads the `movz x16, #imm` preceding the `svc` and refuses to plant
a breakpoint if it disagrees. A row may also name raw-stub aliases
(`abi::TRACED_STUB_ALIASES`): on macOS 27.2.1 `fchmodat` is a wrapper that calls
`__fchmodat`, up to three times with progressively masked flags, and carries no
`svc` of its own. Every candidate whose scan verifies the row's number gets a
breakpoint, so a host where both names are separate stubs loses neither, and the
row fails the launch only if no candidate verifies. Breaking on `__fchmodat` also
catches libsystem-internal callers of the raw call, which older hosts reached only
through the public name; each retry the wrapper makes is routed as its own call,
so a modelled call must preserve the host's errno for the wrapper to behave as it
does natively. An unsupported flag instead refuses at decoding; it does not
promise a syscall errno or a wrapper retry. A successful native libc call does
not establish the result of a single raw call with the original flags. Several
have no `__`-prefixed form; `unlinkat`'s public wrapper
carries its own `svc` instead of tail-calling `__unlinkat`, so both are
installed. `fstatat` and `fstatat64` are **one symbol reaching 470**, while
`__fstatat` is a separate stub reaching 469 — libc's `fstatat()` does not reach
469, so both numbers are decoded.

- **Dirfds are signed 32-bit.** `abi::dir_ref` reads the low word, maps
  `AT_FDCWD` (-2) to `DirRef::Cwd` and every other value to `DirRef::Fd`, and
  keeps relative path bytes as they are. Anchors are resolved by the namespace
  against the tracee's own root, cwd and tracked descriptor identity — never
  the tracer's cwd, `/dev/fd`, or an `F_GETPATH` host path, which would make a
  physical path stand in for a logical one. An invalid descriptor is decoded
  rather than rejected: an absolute path ignores its anchor. Local validation
  uses a typed, path-free descriptor query only to confirm or select among
  the supervisor's own records; it never supplies logical identity. Routed runs use
  the same query to check the reserved number of an `F_DUPFD` copy.
- **Unmodelled flags are refused, not dropped.** `abi::at_flags` truncates the
  flag register to its `int` and rejects any bit outside the ones the decode
  represents. `renameatx_np` with `RENAME_SWAP`, `RENAME_EXCL` or
  `RENAME_NOFOLLOW_ANY` is refused rather than downgraded to an ordinary
  rename; flags zero is an ordinary rename.
- **`symlink`/`symlinkat` x0 is not a pathname operand.** It holds the literal
  target bytes the tracee reads back, so it is never physicalized. `symlink`
  has no dirfd, so its link name anchors at the process cwd.
- **`faccessat` and `fchownat` decode into typed operations.** `faccessat`
  becomes `FsOp::Access`: `AccessMode` carries the `R_OK`/`W_OK`/`X_OK` intent,
  all-false being the bare `F_OK` existence probe, and `AccessFlags` carries
  `AT_EACCESS` alongside the usual `follow`. A mode bit outside
  `R_OK|W_OK|X_OK` is refused rather than narrowed to the ones it models.
  `fchownat` becomes `FsOp::Fchownat`. Its `uid`/`gid` operands are unsigned,
  so the caller spells "leave this one alone" as -1 and it arrives as
  `0xffffffff`; each decodes independently to `None`, never to a literal ID
  4294967295. When the store has a kernel path, the namespace can rewrite
  paths for both calls and let the kernel perform them. A routed run has no
  kernel path for a stored file or directory. The namespace answers `F_OK`
  there with 0 and refuses permission checks and ownership changes that need
  a rewrite with `ENOTSUP`. Access checks on host-only files and directories
  still go to the kernel. Routed ownership changes never use the host path.
  An access check on a logical link itself succeeds even with permission bits.
- **Only the `*at` forms are mediated.** `access` (33), `chown` (16), `lchown`
  (364) and `fchown` (123) are absent from the breakpoint list above and from
  `decode_entry`, so a tracee calling them runs natively against its own host
  path, outside the namespace. On Darwin `access()` is its own syscall rather
  than a `faccessat` wrapper, and it is the more common libc entry point, so
  decoding 466 and 468 narrows the unmediated surface without closing it.
- **Ordinary-volume `linkat` and `fchmodat` decode but do not execute.** The overlay MVP
  answers `FsOp::Link` and `FsOp::Chmod` with
  `operation requires descriptor or metadata support beyond MVP`. This
  refusal covers the pathname operations. `fchownat` does execute. Public
  `fchmod` on a routed regular file sets ordinary permission bits in the
  run's store when the owner matches the supervisor's effective uid.
  Both `0100600` and `040600` set `0600`. Special bits stop the run before
  the owner check; the refusal names them in octal.

  `fchmodat` also refuses `AT_SYMLINK_NOFOLLOW_ANY` (0x800) before reading the
  path or constructing `Chmod`, including on paths without symlinks. Its flag
  matrix is:

  | Flags | Decoder result |
  | --- | --- |
  | 0 | `Chmod`, follow symlinks |
  | 0x20 | `Chmod`, do not follow the final symlink |
  | 0x800, 0x820, 0x4800, 0x4820, 0x4000 | `UnsupportedCapability`, operation `macos`, context `*at flags 0x...` with the complete flag value |

  Here 0x4000 is an unknown-bit control. Accepted decoding still encounters the
  overlay limitation above. This documented refusal is a compatibility gap,
  not an `ELOOP` result or modelled support for 0x800.

`abi::path_operands` gives each syscall's operand-to-slot map, and
`abi::prepare_paths` (with `MacosTraceBackend::prepare_physical`) allocates one
bounded, separately NUL-terminated scratch buffer per operand. Every declared
operand must appear exactly once, so a missing, duplicated or unexpected
operand is an error rather than a half-applied rewrite. An open's exclusive
bit is cleared only when target preparation cleared it; other non-path arguments keep their
original registers. This includes dirfds: a qualified physical path is absolute
and the kernel ignores the anchor for an absolute path.
`abi::prepare_path` and `prepare_rewrite` remain the single-path wrappers.

### Logical symlinks

The overlay stores a symlink as a placeholder object plus its target bytes in
control metadata, never as a filesystem symlink, so creation resolves to an
emulated result: the tracer steps the PC past the `svc` and the syscall never
runs. Reads are answered from that metadata. Three ABI pieces make that work:

- **Readlink output buffer.** `abi::readlink_buffer` reads the tracee's buffer
  and length — x1/x2 for `readlink`, x2/x3 for `readlinkat` — and the caller
  binds them with `NamespaceSession::set_readlink_buffer` before resolution.
  The ABI reads the full 64-bit `size_t` length and clamps values to
  `MAX_IO_BYTES` before narrowing to the buffer contract.
  The overlay then truncates the target to that length, appends no NUL, and
  returns the number of bytes copied.
- **No-follow stat.** `abi::encode_stat` writes Darwin's `struct stat` (the
  144-byte `__DARWIN_INODE64` layout; offsets read from the host's `sys/stat.h`
  through `offsetof`) at the buffer `abi::stat_buffer` reads — from x2 for the
  `fstatat` family, x1 for `fstat`/`__fstat`, which differ only by the leading
  dirfd/path pair the at-form carries. A logical
  symlink is reported as `S_IFLNK` with its target length, so a no-follow stat
  never exposes the empty placeholder as a regular file. Object kinds and modes
  the layout cannot represent fail explicitly rather than guessing.
- **Link loops.** `umbra_core::ErrorKind::SymlinkLoop` is a distinct kind, so a
  caller can tell loop exhaustion from a containment failure without reading an
  error message, and containment failures stay `InvalidPath`. The overlay's
  overflow (in `Overlay::walk`) attaches `Errno(62)` to that kind and
  `Overlay::hidden_or` translates the pair into
  `Ok(ResolvedAction::Deny(Errno(62)))`. **Which paths that reaches is the
  whole of it.** A tracee whose operand resolves through `hidden_or` —
  `chdir`'s own resolver in `resolve_routed_chdir`, the main operand
  resolution in `resolve_operation`, which is the ordinary `open`/`stat`
  route, and a `rename`'s *destination* operand in the same function, which
  [#180](https://github.com/invakid404/umbra/issues/180) rewired from a bare
  `?` to that same translator — is answered `ELOOP` and continues:
  [#177](https://github.com/invakid404/umbra/issues/177) item (a). #180 stays
  open for the second site it names, `Overlay::routed_binding`, whose own
  resolve failure is gated to `NotFound` alone and so still ends the run on a
  link loop. The kind is still not itself a wired errno path: nothing in
  production maps it to a number, and the translation is gated on the kind while
  the errno supplies the value. Tracee errnos are produced by
  `Ok(ResolvedAction::Deny(Errno(N)))` at the refusal site, as in
  `resolve_seek` and `resolve_routed_chdir`. The overlay's 40-expansion bound is
  unchanged. There is no fallback to native symlink traversal when logical
  resolution fails. Local native cwd calls are separate: lookup supplies only a
  candidate, and the kernel supplies their answer.

  **This crate's own harness hid that defect for the life of it.** The tree's
  only `ErrorKind::SymlinkLoop => Errno(62)` mapping is in
  `tests/fixtures.rs`'s `denial`, and because that helper reads
  `error.errno.unwrap_or_else(..)` with a kind map behind it, `symlink_cycle`
  emulated the answered-`ELOOP` outcome while production still raised and ended
  the run. The case was re-run with both halves of the fix reverted and still
  passed. A harness oracle that can supply an errno production does not have is
  not an oracle for that errno, however loud its remaining `_ => panic!` arms
  are; the kind map now duplicates a translation the engine performs, rather
  than standing in for a missing one.

### Wait decisions

`native.rs::wait_plan` classifies `wait4` (7) and `wait4_nocancel` (400)
before the backend checks thread admission. It is separate from session I/O
so it has a truth table for a test. That test —
`native.rs::tests::wait_plan_decides_from_the_callee_visible_arguments` —
needs no debugger, fixture or environment variable.

Before answering zero or parking in a routed run, the platform checks for
an available exit report from a matching child. If it finds one, the kernel
answers the wait. This lets a handler reap on its first poll even when the
parent stopped before the platform processed the child’s exit. The check
does not wait for a report that has yet to arrive.

- `Poll` — `WNOHANG` over children that are live but unfinished. The tracer
  writes `x0 = 0`, clears the CPSR carry bit, steps past the `svc` and resumes.
  The syscall never runs, `status`/`rusage` are not touched, and no child is
  marked reaped.
- `Park` — a blocking wait in the same state: the thread parks until a child
  finishes, then takes the return breakpoint.
- `Native` — nothing tracked matches, or a match has already finished. The
  kernel answers, so `ECHILD` and the real `status`/`rusage` writes survive.
- `Unsupported` — with tracked matches, process-group selectors (`pid` 0 or
  negative other than -1) and option bits outside `WNOHANG` are refused
  unless the routed poll below has already been reduced to `WNOHANG`. A routed
  refusal names the kind of pid, the options and the reason.

A routed `WNOHANG` poll for one child or any child is held when a named child
has ended in the kernel and its exit report is still to come. The poll is
answered once the report is in, so it does not read zero for that child.

For either wait stub, a routed `wait4(-1, status, WNOHANG | WUNTRACED |
WCONTINUED, usage)` can reap exactly one unreaped direct child. Before
`wait_plan`, the platform rules out a saved handler call, delivery guard,
wake deadline, waiting or parked caller and pending calls in the parent
session. It requires default or caught `SIGCHLD` and proof that the child
exited normally or ended by a signal. The report must already be recorded
or available in a single nonblocking check on a running child. Umbra's
own stops and wakes never supply a report.

The kernel receives `WNOHANG` with the original selector and pointers.
Before recording a reap, the platform checks the PID and, if requested,
that the status matches the proven kind of end. It keeps the kernel's
full status word, including the signal number and core flag.
Zero, another PID, `ECHILD` or a mismatched report ends
the run; other errors pass through. With no new child, a repeat goes
straight to the kernel and can return `ECHILD`. This assumes null or
stable, valid, non-overlapping buffers and readable status. A concurrent
birth can change the answer: the PID check catches a different child,
but a stop or continuation of that new child in this window is not reported.

**Which waits let siblings run?** In local development without interposition,
only `Park` on syscall 7 for one unfinished direct child, with a positive PID
and zero low 32 option bits. A routed run (`NfsClientFsync` with interposition)
also admits pid -1 and syscall 400. A routed first packet with one valid ID keeps the
session wait: child exit clears `waiting` and the session thread runs the
kernel wait. With multiple IDs the backend must first read the complete list
and find the caller and a sibling.
All other `Park` calls and every `fork` still require one thread. The refusal
reports the caller, syscall and first thread packet's count or an unexpected
shape. The count need not cover every thread. When registers are available it
also gives the requested PID and options for a wait, or `options=n/a` for fork.
Otherwise it says `diagnostic unavailable`.

`src/native/park.rs` saves the thread, child, image generation, PC and arguments.
While the entry stays armed, the backend reads the thread list through its final
packet and sends one `vCont` naming only runnable siblings. It refuses missing
waiters, invalid or duplicate IDs, more than 64 data pages, or an action list larger
than the connection's `PacketSize`. This counts command data only, excluding framing
and checksum. The platform's helper process reported 131,072 bytes
(`PacketSize=20000` in hex). Umbra keeps the 1,024-byte limit unless the reply gives
exactly one unsigned hexadecimal size that fits and is at least 1,024. With no runnable
sibling a local parent stays stopped. A routed one runs with every thread held, so that
a signal can still stop it, except for the single calls described below.

Child exit makes matching waiters ready. If needed, the backend interrupts the
running parent and handles the actual stop first. The interrupt has one
five-second stop budget, subject to earlier cutoffs. Short polls, console
output and a handoff to quiesce do not restart it. On expiry the backend
reports `park wait4: wake stop deadline expired` and cleanup inherits the
outstanding interrupt or the stop or exit already read, without dispatch or
resume. This budget does not limit how long the child can run.

The backend waits for open return
windows and outstanding replies, checks the saved call, then runs just that
waiter to its return gate. The entry is armed again before another caller runs.
In local development two waiters for the same child can receive one PID and
one `ECHILD` from the kernel. A routed process can have any number of parked
waits, also for the same child. Each is ready when a child it names has ended
or none is left, and the kernel answers them one at a time. Successful exec and exit discard the old waits.

In a routed run, `SIGCHLD` or the `SIGSTOP` of the backend's own interrupt on a
parked caller can leave it at the armed entry. That `SIGSTOP` can also come as a
separate stop, after another stop was read as the interrupt's answer. Any other
`SIGSTOP` there ends the run. Before continuing, the backend checks the
thread and image generation, PC, syscall and all four arguments against the
saved wait. It checks again at wake. An unexpected owner stop or stale call
ends the run. A pending return still runs only its own thread, and beside it each thread that
runs an owed `SIGCHLD` handler (see "An owed call beside another thread's open call" below).

A caught `SIGCHLD` that stops a thread which is not parked runs the handler on
that thread, beside its running siblings and parked waits. The kernel chose it,
so it can take the signal; a parked thread may block it. This is also done when
a wait is ready to be answered. Two stops are the exception: one inside a return
window whose call no handler can run beside (see below), and one while the backend's interrupt is on its way, for a ready wait or
for a call that a parked thread is owed. The helper
would then give the signal twice. When the kernel shows that a thread has already
taken `SIGCHLD`, no such interrupt is sent, because that stop serves as well.
A thread that stops with a signal inside another thread's window can stand at an
armed entry. That is not a call of its own: only the window's thread goes on, and a
handler's call stays owed, unless it is a `SIGCHLD` handler that can run beside the call.
While another thread maps a lent file it stays owed too, also with no return pending, until
after the last report and after the ordinary signals that were kept until then.

Before a named child finishes, a `SIGCHLD` on a parked thread or at a return gate
can report another child. For a caught action the backend finishes any open
return window first, then uses the delivery sequence below on a parked thread
that does not block the signal. It arms the entry again before running the
handler and checks the stack pointer and saved call on return. The wait stays
parked. A thread that blocks the signal passes the call to the next parked thread,
until one can run it or every one was asked.
If all threads are parked, the recorded exit of an unnamed child starts
this delivery without waiting for a signal stop, also when the last thread began
its wait after the exit was read. During the queries only one
thread resumes. A traced call from the handler still ends the run, unless a long
jump has left the handler (see below). The default
action needs no handler.

When a saved owner wakes or a sibling waits first for the completed child,
the backend reads the parent's `KERN_PROC_PID` record.
Darwin marks even default
`SIGCHLD` as ignored. `P_NOCLDWAIT` distinguishes explicit ignore or
no-child-wait; either setting, an ambiguous action or an unavailable record
stops the run before the answer. Default needs no delivery.

For a caught action the backend queries `sigaction` in the waiting thread's
return window while siblings remain stopped. Without `SA_RESTART` it refuses
before answering: a native wait can return `EINTR` in this case. With
restart it also delivers to an `SA_SIGINFO` handler. The helper hands an ended
child back to its parent, which the kernel records as `CLD_CONTINUED` (6). When
the handler call begins, the backend writes the child's real details into its
`siginfo_t`: `CLD_EXITED`, `CLD_KILLED` or `CLD_DUMPED`, the PID, the user and
the status. A call that covers several ends names one child: the last one, unless
the kernel's own record of the signal names another. The kernel gives the details of an
end to the next handler call, also to that of an ordinary signal. If only this platform's
hold put the ordinary signal first, its call took them, and the `SIGCHLD` call has none.
The backend knows its own hold by one of four facts: the end came between the first look at
the ordinary signal's stop and the resume that gives the signal; the signal came to a held
waiting thread whose saved mask does not block `SIGCHLD`; the call comes in a wait that was
already held then; or it comes at the first instruction of another handler. Then the backend
fills in the one end that is not reported yet, from its own record. If that end came after
the ordinary signal was given, or if several are not reported, the run ends, and the reason
names the children. A second ordinary signal's call can take the details too. If only the
earlier signal shows one of the first two facts, nothing tells whether the later call came before or
after the end natively, and the run ends as well. A fact holds until a `SIGCHLD` call or
`sigwait` takes the signal. An `exec` ends the facts about threads, but the kernel keeps a
blocked signal and its details for the new program, so an end during the hold still counts.
The collection of the child does not end a fact: the kernel keeps the details of the last end
for the next handler call, also for a `SIGCHLD` that the program sends itself (measured).
With none of the four facts the call stays as the kernel made it too, with one exception:
details that belong to another thread's lost `SIGCHLD` are cleared here and kept for that
call. From source, an end
between the kernel stop for an ordinary signal and the backend's first look counts as earlier.
Without another indication of a hold, a later `SIGCHLD` call can have no details and the
program gets no warning. The backend has no timestamp to tell the orders apart. A handler without `SA_SIGINFO` gets no details, so none of
this applies to it. Programs must tolerate extra notifications and coalescing. The backend reads the thread's signal mask. If the thread blocks `SIGCHLD`, the wait is
answered and the call is left to a thread that can take it. A call sent again after
a loss can then come after the wait's answer. It goes only to the thread that lost the
signal (see below), also when that thread is about to run an ordinary signal's handler. If
the handler blocks `SIGCHLD`, the signal is pending until it returns, as natively.
If the waiting thread does not block `SIGCHLD`, the backend
asks the waiting thread for its own Mach port and uses `__pthread_kill` to
send `SIGCHLD` to that thread. A process signal can land on a held sibling.
At the signal stop the backend releases the port reference, restores the
wait registers and forwards the requested signal. If the signal stop is missing,
the run stops before giving the program an answer. If the handler hits
a syscall entry breakpoint while the wait is pending, the platform
refuses before dispatch, unless a long jump has left the handler. This includes a
nested call to the same `wait4` stub. Only a trap at the saved entry with the original stack pointer
lets the outer wait proceed to its return gate.
A second `SIGCHLD` on the handler's own thread nests, as natively. One on a running
sibling begins that thread's own call beside the open one. One on a thread that is held
at a wait, or during a return window, is answered with no signal, and its call follows. A
handler that can run beside the window's call begins there and then.

An ordinary signal can stop a waiting thread while the backend asks it about its
action, its mask or its port. The thread then gets its own
registers back and takes that signal first. A wait that was not parked yet then
starts. One that was parked has begun, also if it was already woken for its answer,
so the signal's handler decides, as natively. This holds for that one kernel call
only. A wait that starts again after its handler has not begun yet, and neither has
a new wait of a thread whose handler left the first one with `siglongjmp`.
The thread runs one step alone, to the start of the handler. There the backend asks the
kernel for the handler's flags. Natively the flags at the interruption decide. So if another
thread's ordinary call is open, the backend sets that call's window aside and asks before
the call's thread or any thread beside it runs on: they could install another handler. If it
cannot ask then, the run ends with the reason. Without `SA_RESTART` it writes `EINTR` into
the registers that the kernel saved for the handler's return, so the wait ends with it. With
`SA_RESTART`, or with no handler, the wait starts again and parks again if no answer is
there. If one is there, a `SIGCHLD` call that is owed still comes first when that thread can
take it. The run ends with its reason if another signal stops the thread before the handler
starts, if an ordinary one comes to it before the flags are known, or if the saved registers
do not name the wait.

**A signal for a parked thread.** A thread that the helper holds takes a signal by
itself, unless its own last stop is not answered yet. This was measured with
siblings asleep, busy and ended. Every resume answers all stops. So the backend
waits for no report and asks no thread. It handles this way `SIGPIPE`,
`SIGTERM`, `SIGUSR1`, `SIGUSR2`, `SIGALRM`, `SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGABRT`,
`SIGURG`, `SIGTSTP`, `SIGCONT`, `SIGTTIN`, `SIGTTOU`, `SIGIO`, `SIGXCPU`, `SIGXFSZ`,
`SIGVTALRM`, `SIGPROF`, `SIGWINCH` and `SIGINFO`. One that would stop the program ends
the run with its number:

- **While the process runs**, the thread's own stop comes, and the signal is
  delivered as above. An ignored signal ends no wait.
- **When every thread is parked** and no call is owed, the backend resumes the
  process with a thread ID that no process has (1). No thread runs, but the last stop
  is answered, so a signal such as an alarm whose handler lets a child end gives its
  own stop. When every parked thread blocks `SIGCHLD`, no call is owed: the kernel
  holds the signal, and nothing is sent, unless a stop discarded it (see below).
- **While another thread's return window is open**, the thread takes its one step to
  the start of its handler and is held there. Only the owner of the window runs, and each
  thread with a `SIGCHLD` handler beside its call. The
  question about the handler follows when the window has closed.
- **While another waiting thread runs its `SIGCHLD` handler**, both handlers run, as
  natively: one can wait for the other. The backend works out at each decision who runs.
  With a return window open, the same rule as above holds. Otherwise the threads run that have a
  handler of their own open, whichever handler began first, and also after a nested call.
  Their traced calls are made at once. A wait that such a handler makes is answered when
  its child has ended, also while the other handler is open. The siblings in no handler
  stay held until the `SIGCHLD` handler returns (#242). The `SIGCHLD` that the backend
  sends to a second waiting thread starts that thread's handler also while the first
  one's is open.
- **With no other unfinished wait**, the thread in its `SIGCHLD` handler runs alone. An
  unfinished wait is one that is parked, or one that a handler of its own thread has
  interrupted. After that handler it counts only while its thread stands at the wait's
  entry, about to start again, and it counts there until the thread makes the call. A wait
  that was answered, or whose thread has ended, does
  not count. One that the handler ends with `EINTR` counts only while the handler is seen
  to be open. Only the present state counts, not an earlier wait, signal or program in
  the process. A thread in another handler could take something that the `SIGCHLD` handler
  needs, or make a call whose return window holds that handler. So it stays held, and its
  call waits at the armed entry. One exception, from source: an ordinary signal that stops
  a held thread which does not wait goes to it with the next resume. That thread then runs
  too until the next stop, and the limit below starts again.
- **The limit for that.** A `SIGCHLD` handler that itself needs a held thread cannot
  return (#242). When it has run alone for five seconds, the backend looks at the threads,
  and then again about every second while it runs alone. It holds the program still for a
  look, reads all registers and frames under that one hold, and lets it go before it acts.
  The stack walks share a 100 ms budget, checked when moving to a new page. Unread frames
  are uncertain.
  The time between two looks is at least 100 times as long as the last look took. If the
  handler is open, was left for an enclosing one or its frames do not tell, and a held
  thread has stood at a traced call for the limit, or is inside a handler of its own, or its
  frames do not tell, the run ends. A thread that the handler created can come to a call
  later; its limit starts then. The reason names both threads, where the held one
  stands and the limit. It also says whether the `SIGCHLD` handler did not return, was
  left for an outer handler, or may have returned because the thread's frames do not tell.
  A handler that is only slow ends the run in the same way beside such a thread. If every
  held thread is elsewhere, nothing ends the run, and a handler that needs one of them
  hangs. If the waiting thread left its handler by a long jump, there is no such end (see
  below).
- **Whether a handler is open.** Only threads that the backend sent to a handler are
  checked, from their registers and frames. An open handler has the signal trampoline's
  frame record, or the trampoline itself, in its chain, on whatever stack. It is over when
  the thread stands at the stack position again where the signal came, or when its chain
  has no such record and still ends at the same first frame record. Anything else is not
  known: a chain that ends earlier, a record that is not valid, or frames on more than
  1024 memory pages, now or when the signal came. With another unfinished wait the run
  then ends and names the thread and the cause. This
  can end a run although the handler has returned, if the program moves the thread to a
  stack with a first function of its own, as coroutines do.
- **A long jump out of the `SIGCHLD` handler** leaves the wait for good. The backend sees
  that at the thread's next different traced call, which then runs as any other. If the
  handler ran alone, a look after the five seconds also shows it: the backend interrupts
  the process, and if the stop confirms the jump, drops the wait and lets every thread run.
  Until then the siblings stay held. With another unfinished wait there are no looks and
  only the call shows it, so the siblings can stay held indefinitely without a warning
  (#242). If the thread is still inside an enclosing handler, or its frames do not tell,
  that call ends the run.
- **A ready wait during a handler.** A wait
  that was ready before its thread went to the `SIGCHLD` handler is parked again for that
  time and keeps no return window. After the handler only a call that is known to be lost
  comes before the answer: for any other the kernel can still hold the signal. A handler
  that has begun runs before a ready wait is answered, because the wait's thread can still
  take a signal that the handler sends.
- **During another thread's stop**, the kernel's process record shows the signal. The
  backend reads it before each resume and gives the parked thread its step first. While
  another thread maps a routed file or is in its `msync`, that step, which ends at the
  start of the handler, is the only thing that runs beside it. The helper names the thread, but a little later than it can answer the signal. Until
  then the thread is the one whose CPU time rose since the last resume, because a held
  thread uses none. Right after a wait has parked, no such time is known. The process
  stays stopped, and the helper sends nothing by itself then. So the backend asks it
  about every thread again until it names one. One limit holds for the whole search,
  with every request in it: five seconds, or less if the run or an interrupt of
  another process is due earlier. An answer after the limit does not count, and the
  run ends with that reason.

One order remains. A thread can take the signal after the backend has read the record
and before the resume, which then answers it with nothing. The answer also clears the
signal's number in the kernel's record, so the backend cannot send it again. A rise in
CPU time can reveal the loss. If the rise cannot be explained and the check completes,
the run ends with that reason, even for an ignored signal. The four matches below can
hide a loss: the program can continue without warning or wait forever for its handler.

Only a resume can lose a signal. So the backend looks for a rise at each stop, before it
resumes anything, and also while the process runs. A thread with an unexplained rise does
not leave its wait before it was asked which signals are pending on it. It is asked in its
parked wait's place, and the backend interrupts the process for that if no stop comes.
While the kernel still shows a signal, a further rise of such a thread is left to the next
resume, which looks for the signal's thread. A child's end or this platform's interrupt that
explained a rise at such a look counts only until that thread is found. If the thread took
another signal, that one is given to it, and the first explanation is open again. Without a
`SIGCHLD` handler a child's end explains nothing by itself; its signal does, when a stop
shows it.
The kernel also wakes a held thread for a signal that it blocks, and keeps the signal
pending. That is the process's first thread for a signal that every thread blocks, and any
thread for one that is sent to it alone (both measured, also when the signal is pending
already). The kernel shows nobody which signals are pending on a thread. So each thread is
also asked once each time it is held at its wait, before the process runs: when it is
parked, and again when a handler of its own has returned to the wait, because signals can
become pending while the handler runs. It is asked again after another thread's stop with a
signal if its CPU time was not known then. A newly pending signal explains the rise, and the
program goes on. Another loss in that time can then go unreported. If none is pending, a
signal is lost, and the run ends with the reason. If only old ones are pending, the run
ends too: the reason names the thread and the numbers and says that a repeated send of a
still-pending signal and a lost one look the same. If another signal ends the
wait first, the thread is asked at the start of that signal's handler. The kernel lets one
thread at a time take a signal. A thread that waited for its turn shows its own signal when
it runs for the question, before the answer.

A time that the kernel does not give is unknown. It is neither a rise nor a new start: the
last known time stays. The backend reads again until the time is known and the thread is at
rest, because a thread that still acts on its last answer uses time too. No event shows
that moment. The search's limit holds here as well: five seconds, or less if the run or an
interrupt of another process is due earlier. It is one limit for all threads of a look, and
a reading that ends after it does not count. Then the run ends, and the reason names the
thread, the limit and the last failure.

All this is about a wait that goes on. From the source: if the process ends or replaces its
image before the next check, the old wait can go away with no report of a loss.

Four matches are weaker for a signal that is taken after the last look, because one rise can
stand for two events:

- With a `SIGCHLD` handler, the end of a child explains one rise of one thread, unless that
  thread is known to block `SIGCHLD` and is not the first one. Another signal that the thread took in the
  same moment is then not seen (#632).
- The kernel gives this platform's interrupt to the process's first thread (measured),
  so the interrupt explains one rise of that thread.
- A signal that became pending on the thread since it was last asked explains its rise. A
  second signal that it lost meanwhile is then not seen.
- If one thread loses a signal and then takes another before the next check, its one rise
  is matched to the second, and nothing reports the first.

All this relies on undocumented resume behaviour of Apple's debugserver, measured on
one Apple silicon Mac (macOS 27.2.1): a resume answers all stops, an action's signal
goes only to its thread, and a thread ID that does not exist starts the process with
every thread held. `routed_waits_idle_helper_other_usr1` checks that a resume naming no
existing thread starts the process with both waiters held, and that a later SIGUSR1
reaches its handler. The `beside_*` and
`single_*` cases fail if a held thread no longer takes a signal by itself.

**A `SIGCHLD` that a stop discards (#609).** A thread that waits in the kernel can
take the signal while another thread's stop is handled. The resume then answers it
with no signal. The backend looks for this right before each resume of a routed
process, in its `KERN_PROC_PID` record. It counts the signal only if a handler was
already installed at the last resume, or at this stop before any `SIGCHLD` was
taken. It asks the debug helper which thread has the signal. If the helper names none by the
limit, the run ends with that reason. A thread in `sigwait` returns with the signal
whatever answers the stop, so nothing is owed then. The kernel copies the signal set
when that call begins and shows it nowhere, so the backend does not read the set.
For any other running thread the resume itself gives the signal: that thread goes up to
its handler first, as for a stop of its own, and nothing is lost.

Beside an open return window, another delivery or an interrupt that is not possible. The
signal is then lost, and the backend remembers each thread that lost one. A `SIGCHLD` stop
that the backend itself answers with no signal counts too, unless the stopped thread is in
`sigwait`. The kernel had chosen that thread, so the call is for it and for no other. A
parked one that does not block the signal is asked, as before a ready wait, and sends it to
itself. To every other one the backend sends a `SIGCHLD` with
`__pthread_kill` on the thread's own port, before the next resume with no window open, or
after 20 ms beside another thread's open call (see below). The
thread is held until then and runs none of its own code. If it blocks the signal, the signal
is pending on that thread, and a later unblock delivers it. A signal for the process would
go to the first thread when every thread blocks it, and stay there (measured).
If the resume that lost the signal lets the same thread run on, which takes an interrupt
already on its way or another delivery, the look at the running process sends it a moment
later. A resume clears the number of the signal that it answers, also a new one, so it
cannot be sent before.

A signal that was sent again can be lost again, when its thread takes it between the last
look and the resume. So before a resume the backend waits until that thread is at rest, and
at each stop it sends the signal once more if the thread has used CPU time since. The kernel
merges it with one that is still pending. If no stop comes, the backend checks the running
process (from source: only for a thread that is not parked, has used CPU time since and is not
already on its way to the handler). When that is safe, it suspends the process from outside for
a moment and sends the signal once more. The first check comes after 20 ms, the next ones at
growing intervals up to one second. A thread that runs alone is checked as soon as it comes to
rest. That is no signal to the program, and a waiting thread keeps its wait.

**The handler call can come later than natively.** Natively the handler runs before anything
else on the thread that got the signal. After a lost `SIGCHLD` that thread can have run on, or
its next call can have returned, before the handler begins. The call then comes exactly once,
on the thread that lost the signal, or the run ends with the reason. Nobody else gets the
signal, except a `sigwait` that takes it when the backend's child and parent checks allow it
(#663, #664, #665; see below).

If the thread keeps `SIGCHLD` blocked indefinitely, the call can stay pending even while the
thread runs. In this example neither happens (#667; from the source and the model, no run has
shown it). The resume that lost the signal lets the thread run on, the thread learns that the
child is collected, blocks `SIGCHLD`, and then sleeps without an end. Any such sleep has this
effect, not only a `sigwait` for another signal. The signal that is sent again stays pending. The handler call does not come while the program
sleeps, and no message says so. If the program ends, the run ends with the reason.

The backend keeps a known loss until its handler call begins, a `sigwait` takes the signal, or
the run ends with the reason. There is one exception, named after the list below. Two losses on one thread
that ran on in between are paid with two calls, and each gets the details of the end that
belongs to it. If the first signal was already sent again at the second loss, one call covers both,
as for a thread that takes its signal late. An `exec` waits at its entry until the owed call
has begun and its handler, if it runs on another thread, is over. The limit is five seconds:
if only the handler is still open then, the `exec` goes on and cuts it off, as natively. If the
thread's frames do not tell whether that handler is over, the `exec` waits too, and at the limit
the run ends with that reason (`routed_park_exec_late_handler`).
In these cases the run ends with the reason:

- A child whose end the lost signal can stand for is already collected, and a `sigwait` could
  take the signal. The program knows then that the signal had come before. This is so if the
  owed thread itself begins a `sigwait` whose set has `SIGCHLD`, or is already in a `sigwait`,
  whatever its set, when the signal is to be sent. For another thread's `sigwait` it is so if
  the owed call cannot begin or has not begun in time (see below).
- The thread has ended before the signal could be sent again, or the program has ended.
- An `exec` has waited for five seconds and the call has still not begun, for instance
  because the thread blocks the signal.
- An `exec` has waited for five seconds beside a late handler on another thread, and that
  thread's frames do not tell whether the handler is over.
- The program has removed the handler or installed another one, or the backend could not
  learn which one was installed (see below).
- The thread has run on since the loss, and nothing tells which end the call is for: several
  children ended before the loss in no known order, or the thread is the process's first one
  and another child ended after the signal was sent again. A handler without `SA_SIGINFO` is
  no exception.

One case has no reason: the signal was sent again, its thread has not run on since the loss,
and the program ends or removes the handler before the next stop. Natively such a signal can
also still be on its way then.

Before the backend makes a call for a ready or an open wait,
it asks the thread. If the signal is not there, the kernel still has it for another thread,
and no call is made. Two cases differ. A signal that was sent again and is not there any more
was dropped by the kernel when a wait collected the last child: the call is still made. And
the thread's rise can have been explained by the child's end,
and the thread does not block the signal and does not have it. Then it is used up, and the
call is made. If the thread blocks it, the rise was only a wake, and the signal can still be
pending. A thread that blocks any signal is asked which ones are pending on it. If another
one became pending since the last question, the rise has two possible causes, and the run
ends with that reason. The number of ended children is no sign of a loss: one call can cover
several ends, as natively, and nothing is owed after it. This covers `SIGCHLD` with a
handler in a routed run only. A run that is not routed is as before (#642).
Another signal that a running thread takes during another thread's stop is still
lost, as in a run without parked waits. For a parked thread see above.

**`sigwait` while a call is owed.** The kernel can give `sigwait` a pending signal of its set,
also one that is pending on another thread alone, and it stops nobody for that. So `sigwait`
could take the signal that was sent again without the backend knowing. Therefore the backend
sets a check point on the system call itself (`svc`) in each of the library's `sigwait` stubs
before the first resume after a loss, which is before any send. It removes it when no call is
owed any more. Every way to that instruction meets it, also the return of a signal handler that
interrupted the stub. In `routed_waits_lost_taken_inside` the test sets the handler's saved PC
and argument and syscall registers to model a return to the stub's `svc`. The check point is
off during a `fork`, because the child copies the memory. If the backend cannot find the stubs,
or does not recognize the instructions of one, the run ends when the check point is to be set,
even before any `sigwait`.

A call that may go on begins alone. Its thread makes one step from its own place, with its own
registers and its own set, and every other thread is held until the kernel has copied the set.
So no other thread of the program can change the set between the backend's look and the
kernel's copy, and a handler or another thread finds the native values in the registers
(`routed_waits_lost_taken_set`, `_unreadable`, `_kept`, `_early`, `_waits_seen`, `_asleep`). A
call that sleeps is interrupted once, so that the other threads can go on, and it sleeps on.
If a signal comes first, the call has not begun, and its thread comes to the check point again.

What happens at the check point (the rules without a test named here are from source):

- A `sigwait` without `SIGCHLD` in its set goes on, as natively
  (`routed_waits_lost_taken_usr1`). So does one whose set cannot be read: the kernel gives the
  answer.
- If no child whose end the lost signal can stand for is collected, `sigwait` may take the
  signal. The check uses zombie and parent identity, not observations made by the program. Then no handler call is owed for it any more. This holds
  for the owed thread's own `sigwait` (`routed_waits_lost_taken_own`) and for another one
  (`routed_waits_lost_taken_blocked`). The signal has to be pending first. Then the backend
  normally gives the owed thread first chance until one second from the first waiting stop
  without a window. This is a scheduling preference, not a deadline for delivery.
- If one of these children is collected, `sigwait` must not take the signal: natively the
  handler had its call before. The owed thread's own `sigwait` ends the run
  (`routed_waits_lost_taken_own_collected`). Another thread waits at the check point until the
  handler has its call (`routed_waits_lost_taken_waits`). Another child that has ended and is
  still there makes no difference (`routed_waits_lost_taken_collected_more`).
- The run ends while such a thread waits if a stop with no return window open shows that an
  owed thread blocks `SIGCHLD` (`routed_waits_lost_taken_collected`), or after five seconds.
  For an owed thread that sleeps in another call its mask does not show. Only stops with no
  window open start and check that time, so another thread's open call can delay that end
  (#650).
- If the waiting thread owns the open return window, the run ends at once.
- If several threads are owed a call, the reason can name another one than the thread that
  blocks the signal. It can also say that the signal was sent again before it was (#651).

A lost self-sent `SIGCHLD` with no newly recorded child end cannot settle. The source of a
signal is not tracked separately (#664). If a call with a mixed set takes a signal and the
backend cannot tell which one, the run ends with that reason.

**A cancel request.** A native cancellable `sigwait` (330, unlike 422) checks cancellation
before the set. So before the backend ends the run for such a call, or lets it wait for an open
window, it asks the kernel: the thread makes the call with a null pointer, for one step and
with every
other thread held. With a request the answer is `EINTR` and the thread ends as natively
(`routed_waits_lost_taken_cancel_*`). Without one the kernel refuses the null pointer, and the
thread gets its own registers back before anything else of the program runs. Register 0
holds 0 for that one step, and a reader outside the process can see it. A held call can see a request late even if already pending on entry: up
to five seconds, or longer beside an open call (#659, #650).

A thread that sleeps in `sigwait` under a trace can get success with 0 in place of a signal
number, also under the debug helper alone (#655). `routed_waits_lost_taken_asleep` checks the
registers after a stop, not that number. `routed_waits_sigwait_late_changed` does not tell
which set is used after the check point is gone (#652).

A program that makes the system call itself (330 or 422), without the library's stub, can pass
the check and take a pending signal that was sent again, without a stop. This is from source.
The backend can then send the signal once more, and the handler can run too, without a message.
Natively the handler had its call and `sigwait` did not get that signal
(#646). `routed_waits_lost_sent_sigwait` ends the program before the handler begins, and checks
the reason that the run gives then.

A [bounded model](../../spec/park-signals/README.md) compares selected orders with modelled
kernel rules; it does not check implementation traces. It also names what it leaves out.

**Which handler gets the call.** The call belongs to the handler that was installed at the
loss. If the loss is found at its own stop, the stopped thread asks for the handler before
the program's code runs, where that is possible. If it is found only at a later stop, the
program has run since and can have installed another one. So the backend also asks what is
installed for `SIGCHLD` (address, flags and mask) after a wait is parked and before the
process runs on, and again when it finds the loss. If the two are the same, it makes the
call. If they differ, or one is missing, the run ends with the reason. The first
answer is kept for each child's end that a waiting thread took. So a later end, after the
program has installed another handler, does not replace the answer of an earlier one
(`routed_park_handler_at_rise`). For a handler with
`SA_RESETHAND` only the address is compared at the start of the call, because the kernel has
just removed it. Except for `SA_RESETHAND`, if the program has run since the loss, the flags and mask are asked for once
more at the start of the handler. That question works also when the handler begins at the entry
of a wait of its own thread (`routed_waits_lost_inside_wait`): the open wait is set aside for
it, and gives its answer after the handler. One order stays unseen (#645, from source): the program installs another
handler, the signal is lost, and the program puts the first handler back before the second
question. The first handler then gets the call that natively went to the other one, and no
message says so.

**An owed call beside another thread's open call.** While one thread's traced call is in the
kernel, the other threads stay held (#242). If one of them is owed a `SIGCHLD` call, the
backend wakes that thread after 20 ms, and its handler runs beside the open call, as
natively. The thread then runs on until its next traced call. Several threads can run this
way at once. In these situations the handler call waits until the other thread's call
returns (#646):

- the owed thread has run since it lost the signal, and can block it by now;
- the owed thread is in a wait for a child;
- the open call starts, replaces or waits for a program;
- the thread of the open call runs a signal handler during it;
- the open call opens a device, and the program has a descriptor of the backend meanwhile;
- a held thread took the signal during the call and the debug helper reported no stop for it,
  also if several threads used CPU time and nothing tells which one took it (a thread in
  `sigwait` is owed nothing);
- the signal was sent again, and the thread was held before it took it;
- another held thread has taken a signal in this way, which comes first.

While a thread maps a routed file or is in its `msync`, no other thread of that process
runs the program's code. An owed handler call comes after the report, also for a thread
without a parked wait, and no notice is written for that time. A parked wait's ordinary
signal is given at once, in one step up to the start of its handler. The handler, and the
question whether it has `SA_RESTART`, wait for the last report. On another thread an ordinary
signal that would be delivered is kept and sent to that thread again after the last report. If
that thread has ended by then, the signal ends with it. If it is still there but cannot be
read, the run ends by name. A pending call still has its usual refusal.

Each recorded loss that waits behind another thread's call gets its own notice on the run's
error output after one second of such waiting. A parked thread that is known to block the
signal or is already in its handler does not count, nor does a call that already begins beside
the open one. The notice names the waiting thread, the open call and its thread, and the
situation. If the number of the call is not available, the name can be `file`. If several threads could have
taken the signal, each one gets a notice that says it may be owed the call. If no more
specific reason is known, the notice says that the thread could not be woken. The run goes
on, and nothing more is written when the handler has run. If the other call returns only
after the handler has run, the program waits for ever. While a handler runs beside an open
call, a traced call of its own waits for that one too, with a notice of the same kind.

Two orders beside an open call end the run with a reason (from source). A signal interrupts
the open call, and the kernel begins it again while another thread runs beside it: the
backend would take that for a second call. And a thread that lost its signal as the call went
on is still owed its own when another thread's handler runs beside the call: the backend did
not learn in time which handler was installed.

**A pending `SIGCHLD` that the kernel drops.** When a wait collects the last
child that the kernel counts, it also clears that thread's blocked, pending
`SIGCHLD`. It does not count a child that still runs under its helper. The backend
repairs this when the signal has a handler, exactly one child has ended and another still
runs, also when the wait is made inside a handler.
It asks the waiting thread for its pending signals before the
wait. If `SIGCHLD` was pending and the wait collected a child, it sends the signal to that
thread again while the process is stopped. With two ended children the kernel still counts
one after the wait and drops nothing. A signal that was sent again for a lost one is
restored after each wait of that same thread that collects a child.

During a caught `SIGCHLD` handler on a routed parked wait, the platform
holds the other threads, except those with an open handler of their own while
another wait is unfinished (see above). If the handler waits for a sibling’s acknowledgment
before reaping, the acknowledgment cannot arrive in time. In the bounded
test the outer wait reaps the child. A handler that waits without a bound
can hang the run, or end it at the limit above (see #242).

`WNOHANG` is mask value 1 — the least significant bit, not `1 << 1`. The
option register `x2` is truncated to 32 bits before it is read: arm64 leaves
the upper half of a register holding an `int` argument unspecified and the
kernel's argument munger drops it, so reading all 64 bits turned legal
`WNOHANG` callers into refused option masks. The `wnohang-wait` fixture case
exposed that; the raw-`svc` leg with high bits set in `x2` guards it.
<!-- /memoria:section -->

<!-- memoria:section id="provider-binary" files="src/main.rs" guidance="../../docs/guides/reviewing-provider-binary.md" -->
## Provider binary

In `shutdown-witness` builds only, setting `UMBRA_SESSION_WATCH` adds held
child and root exit records to `UMBRA_FIX_271_EVIDENCE_FILE`. Setting
`UMBRA_SESSION_OBSERVER` starts the test group observer before the provider
serves requests, with `UMBRA_SESSION_GROUP_LOG` as its required output path.
Both probes are off by default.

With `shutdown-witness`, `UMBRA_GROUP_DIR` selects a fresh directory for
stopped child receipts. Before release the observer must acknowledge the
PID and start time within two seconds and the existing run deadline.
`UMBRA_GROUP_PHASE=drop` withholds the group child's receipt. With
`mutation-probe-spawn-lifecycle`, `missing`, `lost` and `conflict` exercise
birth checks. With both features, `setup-conflict` forces conflicting starts
and an image resolution error. `unregistered`, `acquired` and `inserted` select the group
tests' cleanup path at the matching spawn probe. These are test controls.

`src/main.rs` is the shipped `umbra-platform-macos` provider binary. It first
validates any managed re-entry as a Provider parented by CleanupOwner. It calls
`keep_lifetime_with_owner()` (below, "Signals"), captures its parent identity,
accepts the `macos` handshake, installs the owner watch, and calls
`umbra_platform::provider::serve_session` with a
`PlatformSession { control: MacosTraceBackend, abi: DarwinArm64Abi }`.
Managed entry publishes readiness, serves one mount-table request, and waits
for Go before installing admission plus independent cancellation and serving
ordinary worker requests; a direct provider uses the ordinary
owner connection. It decodes JSON `Options` from opaque provider options (empty
falls back to `Options::default()`). Register it via `umbra providers --registry <path>
--role platform`.

`UMBRA_MANAGED_ROLE` is private launch metadata supplied by the registered
parent. It is consumed on entry; an absent value selects ordinary provider
entry, and invalid metadata fails before backend setup.

**Environment.** `UMBRA_DEBUGSERVER` overrides discovery when the JSON
`debugserver` option is absent; if both are unset, `xcode-select -p` supplies the
Xcode path. With no `twin_cache` option, `HOME` selects
`$HOME/Library/Caches/umbra/twins`; an unset `HOME` refuses that default.
`UMBRA_SPAWN_LOG` is off when unset; any value enables spawn-capture and
spawn-policy diagnostics on stderr. `UMBRA_RSP_LOG` and `UMBRA_TEARDOWN_LOG` are off when unset. Any set value enables,
respectively, protocol traffic or per-session teardown reports on stderr.

The `mutation-probe-spawn-lifecycle` feature exposes these test controls; normal
builds do not read them. Unset controls do not inject faults or add logging; the
phase selector defaults as listed when a probe socket is supplied:

| Variable | Effect |
|---|---|
| `UMBRA_FIX_243_PROBE_SOCKET` | Unix socket for a phase record and one-byte acknowledgment; replies time out after 15 seconds. |
| `UMBRA_SESSION_POINT` | Unset by default. Selects a routed session test at registration, attach, or a descendant start. `end-success` closes a test owner connection during a successful attach. The other cases force an error and check exit confirmation or loss of writer authority. |
| `UMBRA_FIX_243_PROBE_PHASE` | Selects the rendezvous, defaulting to `task-acquired`. Completion phases include `inserted`, `policy-ready`, `caller-copyout`, `remote-free`, and `register-commit`; `unregistered` observes the earlier PID-read boundary. |
| `UMBRA_FIX_243_PROBE_AFTER_FAILURE` | Also reports the selected phase's `-failed` observation before teardown. |
| `UMBRA_FIX_243_PROBE_ROOT` | Enables the acquired-task rendezvous for the attached root comparison. |
| `UMBRA_FIX_243_PROBE_TRIGGER` | Selects `deadline`, `session-drop`, `backend-drop`, `terminate`, or `watchdog` at the supported test boundary. |
| `UMBRA_FIX_243_REGION_TRACE` | Reports allocation/release and queries whether the released mapping is absent. |
| `UMBRA_FIX_243_REGION_FAULT` | `allocate` uses a null task port; `write` attempts the backing write at address zero while retaining allocation ownership. |
| `UMBRA_FIX_243_OVERLAP_PARENTS` | Holds 2–17 distinct parents before kernel execution and verifies their backing before release; the production cap refuses the seventeenth token. |
| `UMBRA_FIX_243_OWNER_TRACE` | Reports retained Session identities at teardown entry. |
| `UMBRA_FIX_271_MISSING_FINAL` | Any set value reports preliminary termination failure and withholds Final after owner destruction. |
| `UMBRA_FIX_205_FORK_WINDOW_HOLD` | Any set value stops polling a session that opens a fork while another session exists, for at most 10 s, so that fork's child stays unenrolled in its return window across a sibling's teardown; reports `fork-window-hold parent=<pid>`. |

The socket acknowledgment continues (`C`), injects the selected failure (`E`),
or exits the provider without Drop (`P`). These controls belong to the fixture
harness and change scheduling or failure behavior only in feature builds.
The backend-drop probe retains the provider ledger across its replacement
backend, so disposal cannot erase earlier acquisition obligations.

With `shutdown-witness`, `UMBRA_FIX_271_EVIDENCE_FILE` selects an append-only
JSONL file for acquisition, thread-order and closure timing observations. Unset
means no witness output; builds without the feature do not read the variable.

The `test-native-cleanup-order` feature also enables `shutdown-witness`.
`UMBRA_NATIVE_CLEANUP_ORDER` selects a fresh directory containing the controller's
run identity and release files. The provider records sequential barrier,
debugger-collection and task-right receipts, holding selected boundaries for
the controller. A hold exceeding two seconds invalidates the observation and
releases cleanup. Unset means no ordering records or holds; normal builds
contain none of these controls.
A per-process `withhold-terminal-<pid>` file in that directory makes terminal
lookup return its existing error outcome. It does not change the operation
directed at the program, cached confirmation, parent collection, or deadlines.

The same feature includes startup and cleanup timing observations.
`UMBRA_F299_PERF_EVENTS` selects their output directory; unset produces no
records. When selected, the harness must also supply
`UMBRA_F299_PERF_MANIFEST_DIGEST`, `UMBRA_F299_PERF_RUN_NONCE`,
`UMBRA_F299_PERF_PAIR_INDEX`, `UMBRA_F299_PERF_ORDER`, and
`UMBRA_F299_PERF_WORKLOAD`. Missing identity fields fail the measurement.
The observations bracket provider acceptance and retain per-producer sequences
and process birth identities. They do not change deadlines.

The separate `umbra-core/cost-witness` feature uses `UMBRA_COST_OBSERVER` and
`UMBRA_COST_DIRECTORY` for explicit resource inventories. Unset observer means
no output. Startup allocation hooks do not invoke that observer; managed
snapshots run after worker readiness. Cost builds must not supply latency samples.

The `managed-endpoint-probe` feature observes inherited socket identities just
before the debugger's exec. It also lets tests inspect the sockets of the
debugger, the held root and its children from outside. It has no environment
switch.
`managed-watch-probe` exposes test barriers around native process-watch
registration. These support the `managed_cleanup` integration target, whose
live cases require `UMBRA_INTEGRATION_REQUIRED=1` and debugger permission.

With `managed-cancel-probe`, `UMBRA_NATIVE_SETUP_PROBE` names a directory for
`setup.json` and `observed.json`. The probe stops the owned debugger at the first
`vCont?` request, before session acceptance, records cancellation against the
original ticket, and resumes that debugger when the probe guard drops. An
existing `setup.json` suppresses another hold. The integration test also needs
`UMBRA_NATIVE_MANAGED_CALLER`, the supervisor's separately built
`managed_library` executable with `probe-native-setup-cancel` enabled. These
controls do not exist in normal providers.

With `signal-witness`, `UMBRA_FIX284_PHASE` selects `entry`, `return-window`,
`exec`, `internal`, `park`, `identity` or `ambiguous`. Unset means no probe.
`UMBRA_FIX284_RECORD` must name a fresh witness file when a phase is selected.
Identity and ambiguity probes also write a `.stop.json` companion with the
original packet and injected dispatch metadata. Normal builds read neither
variable.

With `signal-witness`, `UMBRA_FIX284_SEND_ERROR=completed` makes the first
signal-delivery packet on each debugger connection report an error after the
socket accepts it. It is a controlled uncertain-send seam for cleanup tests;
normal builds do not read it. With `shutdown-witness`, the existing evidence
file also receives ordered `teardown-report` records with tracee/tracer IDs,
confirmation status and teardown steps.

**Launch and enforcement.** `TraceBackend::launch` and `launch_experimental`
share `native.rs::MacosTraceBackend::launch_traced`: both launch suspended,
sanitize inherited descriptors, and install the same syscall interception loop
before returning. Launch requires explicit `LocalDevelopment` or
`NfsClientFsync` persistence, stdio descriptors only, absolute executable/cwd,
and non-empty argv. A backend accepts one run, including after termination.
The caller must rewrite ordinary-volume write-intent opens before resuming.
Routed regular files support `lseek`, `pread` and the other descriptor calls
through the armed interposer. The ABI reads the signed displacement or explicit
offset, checks the descriptor and output range, and leaves kernel descriptors to
libc. This adds no breakpoints for direct system calls.

Local operations selected for native devfs handling retain the kernel result.
In routed runs, a selected character device or literal `/dev/fd/N` opens through
a temporary directory descriptor. For an unrouted N the provider pins `/dev/fd`;
only the caller's kernel open interprets N. The provider checks the directory's
device and inode and moves the pin to free the lowest descriptor. If that move
took a closed N, it frees N instead so the kernel can return `EBADF`. It opens
one leaf without following a final link and closes the directory before
returning the kernel result. Sibling threads remain stopped, also one that is owed a
`SIGCHLD` call.
The directory needs a spare descriptor; failure to verify or release it stops
the run. The profile does not grant writes by path prefix.

`mounts.rs` captures the mount table with `getmntinfo(MNT_NOWAIT)` and copies
the filesystem names, flags and mount-point bytes immediately. Local preparation
and resume each capture a fresh snapshot. The shared matcher selects the longest
component-boundary mount, with only devfs enabled; ordinary nested mounts return
to overlay handling. Native preparation rewrites each pathname operand into
scratch memory and retains a transient completion frame, without creating an
overlay transaction. Mount capture itself adds no interception coverage. Local
descriptor-relative paths use the supervisor provenance validation described
above; bare syscall entries remain limited to the installed table.

The `SandboxRequirement` on the spec decides enforcement, and there is no
default. `Required(profile)` launches an explicitly addressed
`/usr/bin/sandbox-exec` — resigned as a twin, never reached through a shell —
with the rendered profile as bounded argv and the target's own twin as the
command. The backend then drives that trusted bootstrap internally, consuming
its startup events rather than exposing them as workspace syscalls, and returns
only at the target's exec stop, verified with `proc_pidpath` to be the intended
image. That exec stop is the handoff boundary: the policy is in force and the
target has not run an instruction. An installer that exits, forks, execs
something else, or does not reach the exec within its event budget fails the
launch, and the tree is killed rather than returned without a handle.
`UnsandboxedExperiment` is the only way to run unenforced, it is a named
selection rather than an omission, and `launch_experimental` accepts nothing
else. `TraceBackend::launch` and the provider IPC dispatcher reject that selection.

For `UnsandboxedExperiment`, initial launch normalizes `argv[0]` to the
absolute vendor executable path, after validating the caller's value for NULs.
Under a required profile `sandbox-exec` sets `argv[0]` to the path it starts. In a
routed or local run Umbra puts the requested path back before the target runs. In
a mounted run it stays the twin's path.
The executed image remains the resigned twin. Nested `execve` and `posix_spawn`
keep the caller's arguments for binary images. For scripts the execution
copy uses the interpreter arguments described above. On a returning call
Umbra restores the argument pointers while preserving the kernel result.

### A program's own location

A program runs from its twin, but the twin folder lacks the files beside the
original executable. So Umbra tells the program the original's location (#687),
for the first program and every descendant that starts from a twin. This holds
in routed and in local runs. A run with a mounted store is as it was before: its
programs are told the twin's path, the loader is not checked, and the refusals keep
their earlier words, because CI starts no program in a mounted run.

| Question | Answer |
| --- | --- |
| `_NSGetExecutablePath`, `KERN_PROCARGS2`, the main bundle | the path as it was given to exec, links included |
| Image 0 in the loader's list, `dladdr`, `@executable_path`, `@loader_path`, `@rpath` | the original file |
| `proc_pidpath`, and the path of a mapped region of the program | the original file's present path, also after a rename |

The first two come from the startup data that the kernel writes for the loader.
Umbra corrects it before the loader runs. The third is a system call. The kernel
checks it first, so a bad question fails as it does without Umbra. Umbra then
writes the original's path into the caller's buffer. These answers hold from the
first instruction, in library initializers too. A forked child keeps them, and a
later exec replaces them. Umbra keeps the original file open for each running
program, and closes it when the last process that runs it ends.

After the original is removed, `proc_pidpath` answers `ENOENT`, as the kernel
does, and leaves the caller's buffer alone. That also holds when only the run has
removed it. Once any other file has the original's last name, the answer is that
name again, as it is without Umbra.

A process can ask about another one that has just started a new program. Umbra
then answers for the new program, as the kernel does.

Libraries beside the program are loaded from the host. Before the loader opens
one, Umbra asks whether the run still sees the host's file. Libraries of the
system are skipped: the name must be in a folder of the system, and so must the
file it leads to. A link elsewhere is asked about, whatever it leads to. A
library that the run removed is missing for the loader. A name that leads to a
folder or to no file is left to the loader, which refuses it and goes on.
The root folder and the host's own names in `/dev` are not asked about. A name that
leads to a device, a pipe or a socket of the host is left to the loader too, if the
run did not change it. Umbra opens nothing to find that out. For a pipe the loader
itself waits until another process opens it, as it does without Umbra.

Umbra finds the loader's looks at a library by the instructions of its `stat` and
`open` calls. The loader follows links with `open` alone, so without that stop a
link that the run removed would still lead to the host's library. This is what the
search covers:

- In a loader that has both usual forms, the call number set by the instruction
  just before the call, Umbra stops at every call in one of these two forms. This
  host's loader has both. Another call in such a loader is not looked for, so a
  loader that also opened libraries in another way would not be seen.
- In a loader without one of the two forms, Umbra stops at each call whose number,
  set in the eight instructions before it, is that of `open`, `openat`, `stat`,
  `lstat`, `fstatat` or one of their variants, and at each call whose number is not
  set there. A number that reaches the call in another way can be missed.
- If the loader has no such call at all, the launch ends by name.

The loader looks for a plain name, such as `lib.dylib`, in the working folder first. In
a routed run only the supervisor knows that folder. It finds the folder by its identity,
so a folder that was moved is found under its new name. It looks the library up there, and
if the run has not changed the file, it puts the full name into the loader's call. The
loader then finds the host's file, or finds none and goes on with the program's own
search path. If the run removed the file, or the folder itself, the loader is told that
the file is missing and goes on too.

The data volume shows most files a second time, under `/System/Volumes/Data`. The run
keeps its changes by name, so a change that it made under one of the two names is not
seen under the other. For a library, a program to start and a program's own file, the
supervisor therefore asks about both names. It compares the entries and not the text:
`/usr` and `/System/Volumes/Data/usr` are two folders. A file that the run removed under
one of the names, and did not change under the other, is missing under both. If the run
has a file of its own under the other name, a library or a program to start ends the run
by name. A running program that asks for its own path still gets that path, as it does
without Umbra, because the answer does not depend on the file's bytes.

A name that begins at an open folder is looked up in that folder. If the system
does not say which folder it is, the run ends by name. The second and third cases
were tested on this host's loader with the first one switched off, and not with
another loader.

These cases end the run by name, with the path and the reason:

- a library that the run changed or added, or has a folder in the place of;
- a library name that the run made lead to a device, a pipe or a socket of the host;
- in a routed run, a relative library name that contains a slash, such as
  `./lib.dylib`. The kernel's working folder is `/` there, so the loader would miss the
  file and take one with the same last name beside the program;
- in a routed run, a library's plain name, such as `lib.dylib`, if the run added
  or changed that file in its working folder, or if Umbra cannot tell. The
  message says which. It also ends if Umbra does not know the folder, or if the full
  name is too long;
- a library or a program that the run changed or added under its other name on the data
  volume, also after it removed the first one. The message gives both names;
- an answer of the run about a file that comes after 10 seconds. The platform checks
  this when the supervisor calls it again. The supervisor looks the file up in the
  same call, so this limit does not end a storage request that is still outstanding.
  Only the storage provider's own limits and the session's apply to that;
- in a routed run, a program whose library initializers do not finish within
  the 10 seconds for its setup. A local run has no such limit;
- a program whose file is gone, and whose process ended or started another
  program while it was asked about;
- a startup entry of the kernel that is missing or has another form;
- a sandbox helper that starts something other than the prepared program;
- a program that is not a regular file.

Differences from a run without Umbra:

- In a routed run, an initializer that runs before the program's entry point
  reads the host's text of a file that the run changed. Routed opens start at the
  entry point. A local run gives it the run's text.
- In a routed run, `realpath` of a relative name that is missing fails with errno
  34 instead of 2 (#423).
- After the run has removed a program's file, `access` of its old name can still
  succeed (#695). In a routed run, making a new file under that name can end the
  run (#696).
- If the run replaces a link by a folder of its own, a library name that goes
  through it and then up with `..` is still followed through the host's link. So an
  unchanged library in the folder above is missed, and the host's file beside the
  link's target is loaded. A library that the run added there ends the run by name.
  An ordinary `open` of such a name reads the right file.
- `proc_pidpath` with a bad buffer fails with `EFAULT` after the original is
  removed. Without Umbra it fails with `ENOENT`.
- Each `proc_pidpath` call about a program under Umbra takes two stops.

`spec/twin-identity/` models these answers, and `tests/own_path.rs` and
`tests/own_path_routed.rs` compare them with runs without Umbra.

The backend advertises `sandboxed-stopped-launch-v1` and
`experimental-syscall-rewrite-v1`. `tests/sandbox_launch.rs` qualifies the first
in both directions on this host: with interception rewriting the open, the
payload lands in the shadow and the host destination stays absent; with the
identical fixture and destination but no rewrite, the open fails `EPERM` and
neither file appears, which is the only way to show the policy is real rather
than that a launch merely failed.

Invoke the shipped binary through a platform `ProviderDescriptor` and
`umbra_core::provider::Client::connect`, then send `Request::Capabilities`,
`Request::Launch(spec)`, and the `NextEvent` / memory / register / `Resume`
requests. The binary's `umbra_core::provider::accept` and `serve_session` handle
that handshake and dispatch. For an in-process socketpair, use
`serve_provider_on(connection, "macos", …)`, which shares the same handshake and
dispatcher. `Request::Quiesce(process)` interrupts running sessions, sharing any
pending wake interrupt, and waits for stopped acknowledgements. It returns the root
and live task IDs with stops queued for `NextEvent`. Consume them before resuming
the thread. When a transient stop is dispatched before child exit, the backend
resumes eligible siblings and keeps parked threads stopped, except during delivery
of a signal to a parked thread and for the single calls that ask a thread about its
signals, as described above. If the first interrupted `T05` repeats byte for byte
during the next `g;thread:` request, the connection consumes that repeat once and reads the
register reply under the original deadline. An interrupted stop keeps no register
values, so that read always reaches the helper. The same rule applies to `T14`
(SIGCHLD) only for a parked wait's wake interrupt. If a syscall return is in flight,
quiesce leaves the tree stopped and reports an error: drain events to a transaction
boundary before retrying. Interrupted transport failures terminate held tasks.
Preliminary termination uses `Request::Terminate` with
`TerminationPolicy::Immediate`. Supervised closure then uses `BeginShutdown` and
bounded `PollShutdown` replies, validates Final, and collects the provider process
before recording completion.

Termination first ends every fork child the platform has not enrolled yet
(#205). A fork entry opens a return window: the platform reserves
the child's ledger slot, writes a branch-to-self at the return gate and resumes
the parent, and the child spins at that gate, running and untraced, until the
parent's fork return is processed and enrolls it. A termination that comes
first (another session's refused spawn) used to leave that child running after
umbra, and its slot reserved, so the run ended unconfirmed and
recovery-required. Now, before any root is ended, each open window's child is
found by parentage (a live child of the session that no enrolled session
matches by pid and birth, after one settle of up to 100 ms, shared by every
parent, for a fork still in the kernel). Its pid and birth go on the
reservation from one read taken right before the signal, which must still show
the parent's child with the birth the census read; otherwise it is not
signalled and its slot is unconfirmed. (The parent cannot reap it meanwhile: a
fork needs a single-threaded parent, and that thread is held in the fork or at
its return gate.) Every untraced child is SIGKILLed, and then all of them share
one wait, bounded at 1 s: each is confirmed once a lookup shows no process at
its pid, another birth there, or a zombie of its birth; a failed lookup is
never taken as its end. The sweep's worst case is therefore 1.1 s whatever the
number of open windows, which is what the owner envelope adds for it. A traced
one is left to its debugger, debugger-last. Whatever cannot be confirmed is
marked unconfirmed with a diagnostic naming the child, its parent and its
state, and `terminate` then fails with that diagnostic beside any session
failure (its callers read `Ok` as confirmed termination); a drop, which has no
result, settles it through its reservation. Each outcome is also logged on
stderr (`unenrolled fork child ended: pid=… of pid=… birth=…`, or `unconfirmed
…`). The sweep covers fork windows only. A spawn's window (its child created
suspended and untraced until the parent's return enrols it) is not swept yet;
such a child would stay suspended after umbra, and its slot names itself as
unconfirmed (#205 follow-up).

Termination then tears each session down in order, children first (#186):
- continue its debugserver (SIGCONT, unconditionally while it is unreaped: a
  stopped debugserver never answers `k`, and a reaped one's pid may already
  name another process), recording `TracerContinued` when it was stopped
  (#205);
- if it stands at a stop, take off the signals that wait for the stopped thread
  (#633; item 13 above);
- send RSP `k` to its debugserver;
- wait for a barrier proving the tracee has passed its exit accounting:
  - a zombie with its attach-time start identity, under any parent but
    launchd (#205: a zombie under launchd, still there after a 50 ms settle,
    is never evidence);
  - a reap by this process, or by its traced parent;
  - no process at the pid, or a different process at it (a reused pid). The
    pid stays hashed until the process is reaped, so either proves the tracee
    is past its accounting, with or without a debugserver exit report
    (`ReapedProven` / `TracerReportedExit`);
- kill and reap debugserver after confirmation, or use the failure path below.

**Killing debugserver while it holds its tracee hands the tracee to launchd as a
zombie nobody collects (#205).** A held tracee (at an intercepted call, or with a
kill or exit pending) does not start exiting while it is held; on macOS 27.2.1
`task_terminate` returns `KERN_FAILURE` for it. Debugserver's death releases the
hold before debugserver's own exit walks its children. If the tracee starts
exiting in that gap, the walk finds it no longer traced and hands it to launchd
with its original parent still recorded (xnu-12377.121.6 `kern_exit.c:2278`,
`:2610-2614`). Its exit then notifies launchd (`:2748`, `:2779`) rather than
being reaped by the kernel (`:2784-2817`). launchd never waits for it, and its
original parent's `waitpid` gets ECHILD, so it stays until a reboot and counts
against the user's `kern.maxprocperuid`. The same exit does no job-control
accounting, which orphaned the run's process group with SIGHUP in launchd's
session (#186); since #193 an `umbra run` there moves the whole run into a
session of its own ([umbra-isolation](../umbra-isolation/README.md)).

So only debugserver ends a held tracee, through `k`. On the normal path the
barrier confirms exit before debugserver ends. Every umbra-owned sweep is debugger-last
([umbra-isolation](../umbra-isolation/README.md#cleanup-and-ownership)): it ends
the supervisor first, drains until no debugserver and no traced member is live
(capped at 3 s + 4 s per debugserver, recorded as `drain_exceeded` when
reached), and only then sweeps.

**Signals.** In a terminal the provider and debugserver are members of the
run's job, so a hangup, ^C, ^\ or `kill -pgid` reaches both.
- The provider installs a no-op `SA_RESTART` handler for SIGHUP, SIGINT, SIGQUIT
  and SIGTERM where it inherited their default action. It ends with its owner,
  not the terminal: when the supervisor ends, the drop runs this ordered
  teardown. An inherited ignore (`nohup`, a background command of a
  non-interactive shell) is kept. A caught handler resets at `execve`, so the
  program starts with the dispositions it would have natively.
- debugserver ends on SIGINT, SIGQUIT and SIGTERM (it handles only SIGPIPE and
  SIGHUP), so it is started with those three ignored. The program is spawned by
  the provider, not by debugserver, and never inherits them. SIGTSTP stops
  debugserver with the job, and the teardown's SIGCONT continues it.

Ordered teardown obtains a stop before sending `k`. It reuses any outstanding
interrupt. The stop phase has 250 ms. If the step of item 13 continued a thread and got no
answer, and only then, it lasts up to 1 s from the start of teardown: that step made the
interrupt necessary, and `k` alone would have gone out at once. Termination and native
identity/reap confirmation have at most 1250 ms, within the original absolute
1.5 s deadline. Taking off waiting signals (item 13) has at most 125 ms of the stop phase. Each of the two reaps retains its 250 ms limit (at most 2 s per
session). A buffered stop answering the outstanding resume, of any signal,
or an already consumed stop with no subsequent resume, skips the interrupt. It is still
sent if taking off the waiting signals gets no stop back in its time.
Both internal resume methods retain this stopped state when their current request
consumed a validated stop frame but acknowledgement or body decoding then failed.
The original error still propagates. Stop evidence requires an extended stop
header with two literal hexadecimal signal digits, or a short stop reply with
exactly those two digits and no suffix. Checksum validation precedes consumption;
no-ack mode retains debugserver's placeholder-checksum convention. Evidence resets
before every request write and is consumed by each resume caller, so an unrelated
error, partial frame, failed continue write or prior request cannot supply it.
The scripted-peer method matrices cover both acknowledgement modes and verify
teardown protocol as well as stopped state. For decoded replies, both internal
resume methods confirm stopped state only for an extended stop header with two
ASCII hexadecimal signal digits or a short stop reply with exactly two such
digits and no suffix. A valid short reply retains the original method error, and
teardown needs no interrupt. Other decoded replies leave stopped state false. A malformed
extended header returns a bounded I/O error and teardown confirms a stop by
interrupting before kill. A valid header preserves the stopped state even when
its field list is invalid. The four stop-header regressions run by exact name in
the hosted macOS CI step, including both resume methods and stale-evidence
sequences.
A resume becomes outstanding before its packet is sent: a transport error can
still mean the debugger received the full packet. Teardown accepts the one
answering stop in that case. Signal delivery remains closed after an ambiguous
send, so it cannot be retried. The scripted-peer test
`completed_resume_error_accepts_answering_stop` checks full packet receipt,
an injected send error, and confirmation after the answering T05.
If a routed attach request was fully written but its stop is still pending,
teardown accepts one answering stop before or after `k`. Unsolicited and
duplicate stops fail closed, except for one ignored interrupt race reply
after kill authorization. At most one interrupt and one `k` packet
are permitted. Ordinary-work
cancellation wakes a separate fd and hands the same RSP stream and incremental
decoder to teardown; an incomplete outgoing frame fails closed.

The provider drain remains `3 + 4D` seconds, with its existing fork-sweep
allowance unchanged; the whole-run worst case at D=1 remains 11.1 s. These are teardown
bounds, not session age or inactivity limits.

On a missing stop, missing confirmation, or protocol failure the provider writes
`tracee termination unconfirmed; tracer killed` to stderr, kills debugserver,
and runs one post-kill barrier inside the 250 ms tracer reap:
- **Confirmed:** a second line, `tracee exit confirmed after tracer kill`,
  follows the warning. The failed ordered attempt remains unconfirmed and
  `Terminate` fails even if this fallback collected the program.
- **Still unconfirmed:** `Terminate` returns the warning as its error. If final
  shutdown cannot confirm every obligation, the run is left recovery-required.
- **Handed to launchd:** a root the provider did not collect once its
  debugserver was gone, or a tracee found as a zombie under launchd, is
  unconfirmed and named in the error (#205). The tracer kill on this path is the
  last resort for a debugserver that is hung rather than stopped (#205 R3); it
  can leave such a zombie, and `Terminate` fails rather than reporting success.

Set `UMBRA_TEARDOWN_LOG` to log every session's teardown report (and any
`task_terminate` result other than success), or
`UMBRA_RSP_LOG` to log sent requests and received bytes to stderr. The second
omits interrupts, acknowledgements and the requests that teardown sends. Both are off
when unset and enabled by any value. Ordered teardown always writes
`tracee exit confirmed` to stderr when its barrier confirms. `UMBRA_DEBUGSERVER` overrides debugger
discovery when `Options.debugserver` is absent; `HOME` supplies the default
twin and interposer cache roots when `Options.twin_cache` is absent.

The timeout path is still reachable, by a debugserver that is hung (not just
stopped, which the SIGCONT handles) or already dead. It is also reached now and then
when a breakpoint answers before teardown's own interrupt does: `k` then does not end
the program in time. A signal that waits when the step in item 13 is skipped, or comes
after it, can have the same result. The tests pin these cases:
- a live child whose root has exited now confirms without a warning;
- a stopped debugserver is continued and confirms before the tracer kill;
- a dead debugserver takes the timeout path, and the post-kill result must
  match the tracee's end state: past its exit means `ConfirmedAfterTracerKill`
  with the original failure retained, a tracee still live means `Err`, and an end state the test cannot
  read (a lookup error other than ESRCH) fails the test.

**Residuals (#205), each tracked in #205.** These can still leave a tracee to
launchd as a zombie nobody collects:
- **R1:** debugserver ended by SIGKILL (or a signal whose disposition umbra
  cannot set) while its tracee is held. This is kernel behaviour with no
  software fix: the kernel decides inside debugserver's own exit. It includes a
  tracer crash while its tracee is held, and the attach/connect failure
  fallback's tracer kill.
- **R2:** the provider ended by a fatal signal (SIGKILL, or one it does not
  handle) while its tracee is held. Measured once on macOS 27.2.1 (#205):
  debugserver, having lost its connection, ends the tracee by itself
  (`QSetDetachOnError:0`) and exits about 2 s later, but finishes exiting
  while the tracee is still mid-exit, so the tracee is left to launchd. #198's
  1 s observation of a debugserver still holding the tracee is the start of
  that window. One trigger on the direct, unarmed path is the platform client,
  when dropped, closes the connection and SIGKILLs the provider at once
  (`umbra-core`'s `Client::drop`). Its normal end does not reach that drop
  while anything is held: it waits for the provider's `Final`. A shutdown
  error before `Final` (the envelope deadline, a transport error) or a panic
  while a session is live does, and is R2. Managed workers hold no provider child
  handle: they notify the cleanup owner, which retains cancellation and actual
  parent-wait authority. This removes that immediate worker-Drop kill; it does
  not qualify externally killed providers or every fallback outcome.
- **R3 (#300):** stop-before-`k` repairs the observed running-program dispatch
  path without increasing the bound. The local watchdog case confirmed before
  tracer disposal in 20.57 ms. The SID-1 stopped-tracer case still requires CI
  qualification; its earlier timeout was not proved to have the same cause.
  The earlier predicate discarded answering buffered stops and left two
  launchd-parented zombies. Resume-accounted stops repair that path: the local
  live-child reading now passes, with its root confirming in 13.66 ms. The
  earlier orphan reading confirmed termination in 18.94 ms, but failed an
  obsolete test assertion expecting a repeated kill. After that assertion was
  corrected, the authorized fresh reading passed the full orphan test and
  confirmed termination in 22.67 ms. These readings reported no new zombie.
  A hung peer, or a stop/exit not observed within its phase, still takes the
  loud timeout path and can leave a zombie.

The mechanism evidence uses host debugserver lldb-2100.0.17.108
(SHA-256 prefix `162db59f`, suffix `1a0a`) and its arm64 dispatch table,
corroborated against LLVM revision `37d519eb`. This is not exact-build source.
The repair does not depend on `k` being dropped while running: stopping first
also avoids the running-program SIGSTOP wait before `PT_KILL` and its reap
of up to 1 s. R2 (#299), externally killed providers/helpers, and R1 remain
outside this repair.

`SIGKILL` or other cancellation that bypasses `Terminate` and drop reaches R1 or
R2. In launchd's session none of these reaches a group there: #193 runs the
whole run in a session of its own, with session 1 regression tests
(`umbra-cli`'s `tests/isolation.rs`). The remote platform provider detects
supervisor death independently through its owner monitor; a monitor inside the
provider cannot survive that provider's death.

`tests/provider_ipc.rs` exercises the socketpair handshake and real `open-libc`
capture through these requests, including stopped and running quiescence.
It uses the fixture env vars and prints `SKIP` if either is missing:

```
UMBRA_TEST_FIXTURE_PATH=<abs> UMBRA_TEST_REDIRECT_ROOT=<abs> \
  cargo test -p umbra-platform-macos --test provider_ipc -- --nocapture
```
<!-- /memoria:section -->

<!-- memoria:section id="test-coverage" files="tests/**" guidance="../../docs/guides/reviewing-test-sections.md" -->
## Test coverage

The live cases in `tests/session_spawn.rs` require macOS arm64, debugger permission and
`UMBRA_INTEGRATION_REQUIRED=1`. Build the workspace binaries with
`umbra-platform-macos/retirement-witness,umbra-platform-macos/shutdown-witness`
and set `UMBRA_SESSION_CLI` to the absolute path of the built `umbra`.
Run `cargo test -p umbra-platform-macos --features retirement-witness,shutdown-witness --test session_spawn -- --nocapture --test-threads=1`.
The tests compare local and native answers, check private file readback
after parent exit, and require confirmed child exit and debugger collection.
The terminal and SID 1 cases check for HUP and CONT with stopped peers.
The latter requires launchd's session; `UMBRA_REQUIRE_SID1=1` makes a
different session a failure instead of skipping that case.
The isolated `session_observer_timeout` control needs only macOS arm64 and
Clang. It substitutes a simulated peer and requires the owner to continue
and collect it after the observer's alarm.
With the same prerequisites, `session_observer_error` simulates queue
registration and read failures. It requires the observer to collect the
simulated CLI, close the lifetime writer and collect the simulated owner
in order, then exit 58 without reporting good samples.

`tests/spawn_chdir.rs` runs on macOS ARM64 with debugger permission.
The `Qualify local starting directory` step sets `UMBRA_INTEGRATION_REQUIRED=1`,
points `UMBRA_CHDIR_BIN` at the directory containing the CLI and providers,
and sets `UMBRA_CHDIR_FIXTURE` to the compiled `experiments/fixtures/umbra-chdir.c`.
Without the integration gate the tests return early. Each run prints `chdir:`
lines before checking the kernel directory, relative file reads and writes,
the parent's directory and a later plain child. Error cases check the spawn
answer and continuation. The descriptor form must still stop with
`spawn unsupported action FCHDIR`.

`tests/sandbox_launch.rs` requires macOS arm64, debugger permission and
`UMBRA_INTEGRATION_REQUIRED=1`. Its image regressions build small programs
with runtime signing, synthetic download-origin metadata, an executable
section above 16 MiB, and a prior-policy cached executable. They require a
stopped handle; the large-code case also requires interception of a marked
syscall beyond the first chunk. Metadata checks require the original attribute
and unrelated twin metadata to survive, and the old-cache case requires a
newly signed twin. Each test uses a fresh cache. Run these cases with
`cargo test -p umbra-platform-macos --test sandbox_launch program_returns_stopped_handle -- --nocapture --test-threads=1`.

`native::mapping::tests::mapped_move_program_ends` changes the bootstrap port of
its process for a moment, so it runs in a process of its own. Signing commands
of other tests timed out when they ran beside it in one process.

The CI steps `Local own path answers` and `Qualify routed own path answers` run
`--test own_path` and `--test own_path_routed`. They build their installs with
`experiments/fixtures/umbra-own-path.sh`, run the same program without Umbra and
with it, and compare the lines it prints. A case that changes the program's file
waits for the program's own line first. The routed suite needs
`UMBRA_NFS_RAW_FIXTURE`, which must be on the same machine. `UMBRA_OWN_PATH_BIN`
selects another folder of Umbra binaries. The same steps run
`--test own_path_order` with the feature `read-path-witness`, built in the target
folder `target/own-path-order`. In such a build
`UMBRA_OWN_PATH_ORDER` forces an order that a program cannot bring about: a
rename between the two looks at the original, an answer of the run that comes
late, a loader without the usual calls, a loader without any known call, a
question during an exec, and a process that ends right after the kernel answered
a question about it. The tests whose names end in `own_call_goes_on` and
`ended_first` use a program that makes the call itself. It counts the instructions
after the call, because a call of the system library does not show a missed one. In
`tests/sandbox_launch.rs` the tests that begin with
`a_mounted_` hold the behavior of mounted runs. They use the launch policy of such a
run and mount nothing.

The native CI step `Local twin launch answers` runs `--test twin_launch`
with `UMBRA_INTEGRATION_REQUIRED=1` and `UMBRA_TWIN_FIXTURE` pointing to the
compiled `umbra-twin.c`. Without the required gate the tests return early.
Each run uses a fresh cache. Both shells must print their marker and exit 0.
Missing and dangling programs must return 2, a non-executable must return
13, and the next launch must print `twin: next launch`. PATH search must
reach the second directory. The step also checks read-only and writable
copies with and without quarantine, a fatal cache publication error and
the distinction between local and nonlocal source lookup.

The library test `rsp::tests::scan_selects_request_deadline_beyond_admission_window`
selects a 25-second request over a five-second managed admission window, then
shortens the live managed cutoff and requires the scan check to stop.
`rsp::tests::scan_checks_live_phase_cutoff_and_cancellation` separately checks
setup expiry and owner cancellation.
`rsp::tests::scan_without_launch_context_uses_setup_bound_beyond_admission_window`
checks that later fork/exec scans retain the setup bound past the initial
five-second admission window and expire at that setup bound. All three are
explicitly listed in native CI.

The `test-native-cleanup-order` feature adds
`code_scan_deadline_expires_across_chunk_boundary`. Its scoped probe expires
the scan deadline after a multi-chunk section's first chunk; the test requires
the probe receipt and the scan-deadline error. Run it with
`cargo test -p umbra-platform-macos --features test-native-cleanup-order --test sandbox_launch code_scan_deadline_expires_across_chunk_boundary -- --exact --nocapture`.
The probe is absent from production builds. `cache::policy_tests` checks
attribute preservation/error reporting and normal/direct reuse of current
policy twins without supervised execution. The self-hosted native job lists
these cases explicitly after fixture builds.

The tracing cases in `tests/launch_stdio.rs` require macOS arm64 and
`UMBRA_INTEGRATION_REQUIRED=1`; otherwise they report an explicit skip.
Its overlapping-standard-source case runs without debugger permission in an
isolated subprocess, checking normalization above fd 2 and exact byte destinations.
Build the tracing sentinel with
`clang -arch arm64 -O1 -Wall -Wextra -Werror experiments/fixtures/umbra-fix-201-stdio.c -o target/debug/umbra-fix-201-stdio`
from the repository root, set `UMBRA_STDIO_FIXTURE` to that binary's absolute
path, then run `cargo test -p umbra-platform-macos --test launch_stdio --
--nocapture --test-threads=1`. It requires debugger permission. The sentinel
must execute and exit zero with the provider-held descriptor absent; retry
controls require the exact consumed-capability error, and rollback requires
writer EOF while the backend remains alive.

The root sentinel deliberately clears CLOEXEC on its provider-held copy to
isolate the root's default-close spawn fence. Removing that spawn flag makes
the sentinel exit 29 instead of zero. The separate helper identity control
requires `/usr/sbin/lsof`: it compares descriptor device/inode identities in
suspended, execed `shasum` and `codesign` images against the adopted endpoint.
These signing helpers run before the adopted copies are dropped and rely on
their per-handle CLOEXEC flags. Removing those flags exposes the identity in
both helper images. The control uses a test-only suspended spawn with the same
absence of a default-close fence; it does not invoke the signing workflow.
Debugserver discovery/launch and dyld symbol helpers run after those copies
are dropped. The core transfer unit test separately checks received CLOEXEC
flags. Both production fences remain enabled.

The `twinsign_` cases in `tests/fixtures.rs` and `tests/twinsign_routed.rs`
compare direct calls with supervised launches. Both self-hosted jobs install
`twinsign` (built from `experiments/fixtures/twinsign.c`) and executable
`twinsign.sh` next to the provider binaries and set `UMBRA_INTEGRATION_REQUIRED=1`.
The local cases check child exit 37, native errors and named refusals.
A run-only binary, or a link to a binary or a script, must stop the run by name.
The routed cases also require `UMBRA_NFS_RAW_FIXTURE`. The four script
cases check native output and exit status: direct and linked exec exit 37;
spawn with or without file actions waits for 37 and exits zero.
The routed missing program cases check direct errors, PATH continuation
and process exit counts. Under a directory created in the run, they
distinguish a missing name from a lookup refused by the NFS fixture.
The run-only binary or directory must end the run
by name. Both suites check that an unchanged
host binary runs and a replacement is refused. With the same script,
the unchanged `true` interpreter exits zero; replacing it or creating it
only in the run must produce a named refusal before any interpreter twin.
With the workspace binaries built in the debug profile, run the local cases
from the workspace root:

```sh
clang -arch arm64 experiments/fixtures/twinsign.c -o target/debug/twinsign
install -m 755 experiments/fixtures/twinsign.sh target/debug/twinsign.sh
UMBRA_INTEGRATION_REQUIRED=1 cargo test -p umbra-platform-macos --test fixtures twinsign_ -- --nocapture --test-threads=1
```

For routed cases, build the userspace provider with `transport-raw`, set
the fixture endpoint, and use `--test twinsign_routed` in the same command.

`tests/fixtures.rs` drives Track D's C fixtures through the Rust tracer.
It reads `UMBRA_TEST_FIXTURE_PATH` (path to `umbra-test-child`) and
`UMBRA_TEST_REDIRECT_ROOT` (shadow root); when either env var is unset,
each test body skips via `eprintln` — the binary still reports the cases as
passed, so qualification requires the `CAPTURED <case>` stderr verdict.
These are direct tracer tests: they exercise interception without enforcement,
and are lower-level than the integrated `umbra run` matrix, which drives the
original seven cases through storage, journal, namespace and an installed sandbox.
All thirteen original direct tracer cases are enabled. The two multithreaded cases were
`#[ignore]`d measurements that failed on purpose until the window they measured
was closed (below). Fixture cases:

| Case | State |
|---|---|
| `open-libc`         | **CAPTURED** — the M1 minimum acceptance bar |
| `open-svc`          | **CAPTURED** |
| `fork-write`        | **CAPTURED** |
| `posix-spawn-write` | **CAPTURED** |
| `exec-write`        | **CAPTURED** — see the closed M2 gap below |
| `grandchild-write`  | **CAPTURED** |
| `dup-inherit-write` | **CAPTURED** |
| `argv0-check`       | **CAPTURED** — the unsandboxed `argv[0]` contract above |
| `wnohang-wait`      | **CAPTURED** — the wait decisions above |
| `dirfd-rename`      | **CAPTURED** — the dirfd family above |
| `symlink-cycle`     | **CAPTURED** — the logical symlinks above |
| `mt-write`          | **CAPTURED** — the closed multithreaded window below |
| `mt-spawn`          | **CAPTURED** — the closed multithreaded window below |

### Shutdown ledger and attribution (#271, #273)

`tests/shutdown_ledger.rs` requires macOS arm64, debugger permission,
`UMBRA_INTEGRATION_REQUIRED=1`, and a writable `UMBRA_FIX_271_EVIDENCE_FILE`.
Run `cargo test -p umbra-platform-macos --features shutdown-witness --test
shutdown_ledger -- --nocapture`; the same invocation builds the measured provider.
The case checks its executable hash and witness marker before launch. A native
owned-child wait control precedes the sandboxed provider run. Independent
acquisition records must match the complete ledger, retain birth/replacement
identities, and show same-owner destruction before transport Final.
Final-to-owned-exit must be at most 50 ms.

The `r2_native_da_order_across_roles` selector adds held barriers with
`--features test-native-cleanup-order`. Supply a fresh
`UMBRA_NATIVE_CLEANUP_ORDER` directory path and the witness file above, then select
that test with `--exact --nocapture --test-threads=1`. Its controller checks a
confirmed terminal barrier before debugger cleanup, successful debugger
collection, and task-right deallocation before each matching final slot confirms.
For the normal selector, the native controller also observes the debug helper
while the barrier is held;
moving the actual cleanup request before that barrier is rejected even when
later collection completes. After a successful end request the helper can exit by
itself before the controller looks. That absence passes only if the barrier event says
that the program was confirmed gone, and the later `debugger-cleanup` event says that this
helper exited normally with status 0. Any other absence, or a failed look, fails the case.
The test checks this rule with made-up events first.

`r2_native_da_order_emergency` uses a fork descendant and the terminal-observation
hook to exercise deadline expiry, Unconfirmed before the cleanup request, and
a retained failed result after collection. The emergency oracle permits the helper
to end normally before the cleanup request. Its actual parent observes that
boundary with nonblocking, non-consuming `waitid` and records the raw wait
status after collection. A signal-ended helper before the request, an unavailable
observation, or missing parent status fails the case. The request record must
show the original allocation expired. The normal case has its own rule, above.
The scoped emergency reading and the subsequent normal/emergency selector pair
passed; both emergency readings recorded normal helper exit status 0 before the
request and raw collected status 0. The earlier shared-observer failure remains
retained; it required liveness where the emergency contract permits normal exit.
The ordinary-child causal-order and emergency controls are in `umbra-isolation`.
Neither fixture qualifies the unresolved provider-loss or SID-1 cases.

Deterministic unit tests cover shared terminal-cause attribution, late reserved
results, old tracer collection and Drop during a channel-held latch. Platform
protocol tests separately cover exhausted owner progress and unchanged poll
deadlines. These tests establish ordering and failure verdicts; they do not
bound kernel-call latency.

### Completed-child retirement (#274)

`retirement_` unit controls exercise typed cleanup outcomes and the actual
backend polling/termination interfaces. `retirement_controls.rs` supplies
loopback RSP peers and owned ordinary children to exercise quiesce/resume with
retired slots and a registered live sibling. It checks pending service at both
entry points and quiesce exit, unchanged compact exit/barrier/wait facts, the
exact resume packet and the surviving registry owner. Backend controls also
cover late reap versus exhausted final drain, actual failed-owner Drop with
confirmed and unconfirmed barriers, a live root across a slow child gap,
simultaneous exits and root-exit delivery after a pending child. These controls
run in the one
self-hosted `native-qualification` job as well as ordinary unit testing.
`retirement_release_owns_all_resources` populates each working map/buffer,
then requires every ownership witness to expire, both Task owners to release,
the registry to empty and the RSP peer to observe EOF. A dedicated unwind
control verifies that test-owned self Tasks leave the watchdog registry before
backend Drop, including when an assertion panics.
Checkpoint publication/recovery is not implemented at the base; this coverage
is quiesce/resume only. Existing checkpoint-recovery refusal remains unchanged.
The CLI's `child_retention` live census and the userspace suite's paired
lifecycle cases provide the real-debugger and file-byte measurements.

### Ordered teardown (#186)

Every case that runs through `fixture_argv` (all but `dirfd-rename` and
`symlink-cycle`, which use the overlay harness) also asserts, after its
`terminate(…).unwrap()`, that no session's teardown timed out:
`teardown_reports()` holds no report with `timed_out`, so no false
`tracee termination unconfirmed` warning was written. `mt-spawn`, whose root
exits before its traced child, must additionally record a
`TracerReportedExit` barrier outcome for that orphaned child.

Seven tests drive the teardown's paths directly. They are gated on
`UMBRA_TEST_FIXTURE_PATH` alone, and print `SKIP` without it unless
`UMBRA_INTEGRATION_REQUIRED` is set. Each re-runs itself in a child process
that leads a fresh session, which keeps the abnormal paths out of launchd's
session even on the self-hosted runner. Every test also asserts that the
tracer was reaped and that no child of the test process remains.

| Test | Pass bar |
|---|---|
| `teardown_confirms_exit_before_killing_tracer` | `terminate` returns `Ok`; steps `KillSent`, a confirmed barrier, then `TracerKilled`; no warning; tracer and tracee both reaped |
| `teardown_times_out_on_unresponsive_tracer` | debugserver stopped with `SIGSTOP` (#205 re-pin): `TracerContinued`, then a confirmed barrier, then `TracerKilled`; no warning, no timeout, under 1.5 s; `terminate` returns `Ok`; tracer and tracee both reaped; no launchd-parented zombie |
| `teardown_reports_dead_tracer_without_waiting` | the root first proved running (`--spin`: `p_stat` SRUN and CPU time advancing), then debugserver killed (#205 reshape: a held root would be handed to launchd, R1); the timeout path runs in under 1 s, after a `KillSendFailed` or `ConnectionClosed` step; the warning precedes `TracerKilled`; exactly one post-kill step, `ConfirmedAfterTracerKill` or `UnconfirmedAfterTracerKill`, with `Err` in both cases, matching the tracee's end state as `terminate` returns; the root handed back and reaped (`TraceeReaped(true)`); no launchd-parented zombie |
| `teardown_confirms_a_live_orphaned_child_without_warning` | `--mt-spawn` stopped at the root's `Exit`, with the traced child live; `terminate` returns `Ok`; no report timed out or remained unconfirmed; the child's barrier is confirmed before `TracerKilled` (`ReapedProven`, or `Zombie`); any recorded stop reply is followed directly by `KillSent` |
| `teardown_takes_a_waiting_sigchld_first`, `teardown_takes_two_waiting_signals_first` | `--signal-threads` stopped at the second thread's file call, then `SIGCHLD`, or `SIGCHLD` and `SIGUSR1`, sent to it (#633); `terminate` returns `Ok`; one recorded stop reply for each signal; no timeout; tracer and tracee both reaped; no launchd-parented zombie |
| `teardown_confirms_a_live_child_while_its_root_is_alive` | `--mt-spawn` stopped at the `Child` event; `terminate` returns `Ok`; both reports confirm with no warning |

Each of the seven also counts launchd-parented zombies of `umbra-test-child`
started in its window, or at its recorded pids, and fails on any (#205). The
count is the shared `tests/zombies/mod.rs`, which `tests/lifetime_signals.rs`
uses too. A `ps` that fails is reported as an entry (no reading), so the case
fails rather than reading as no zombies.

Further #205 coverage:
- `native::tests::a_tracee_handed_to_launchd_is_never_confirmed` and
  `native::tests::the_teardown_opens_by_continuing_its_tracer` are pure units.
  `native::tests::a_reaped_tracer_is_never_continued` pins that the
  prologue never signals a reaped tracer's pid (a stopped process standing in
  for its reuse stays stopped) and still continues an unreaped stopped one.
  `native::tests::an_unreadable_fork_child_is_never_confirmed_gone` and
  `native::tests::a_retired_sessions_pid_never_hides_a_fork_child` pin the
  fork-child sweep's end and identity rules;
  `native::tests::the_fork_sweep_waits_once_for_every_child` pins its one
  shared wait (17 children, one bound, on a scripted clock), and
  `native::tests::an_open_fork_window_is_budgeted_in_the_shutdown_allowance`
  pins that the frozen envelope adds that worst case once with any window open
  and nothing with none; `native::tests::an_unconfirmed_fork_child_fails_termination`
  pins that such a child fails `terminate`, and
  `native::tests::a_fork_child_is_signalled_only_while_it_is_still_the_census_child`
  pins the parentage and birth check before the signal.
- `rsp::tests::debugserver_ignores_terminal_signals` reads a live
  debugserver's ignored signals (no program attached) and sends each.
- `tests/lifetime_signals.rs` sends the provider SIGHUP, SIGINT, SIGQUIT and
  SIGTERM with a live owner, then during a teardown, and pins that a launched
  program keeps the caller's ignored dispositions (each case sets SIGHUP and
  SIGINT explicitly, ignored or default, so neither inherits the test's own).
- `native_debugger_last_hands_the_program_back` is the native control
  (`experiments/fixtures/umbra-fix-205-exitwin.c`, the orderings that leave
  nothing behind only). It requires `UMBRA_FIX205_EXITWIN` to name the signed
  native-control executable; without it the test skips, or fails when
  `UMBRA_INTEGRATION_REQUIRED` is set. From the repository root, build with
  `clang -arch arm64 -O1 -Wall -Wextra -Werror experiments/fixtures/umbra-fix-205-exitwin.c -o target/debug/umbra-fix-205-exitwin`,
  then sign with `codesign --force --sign - --entitlements experiments/fixtures/umbra-fix-205-exitwin.entitlements target/debug/umbra-fix-205-exitwin`.
  Set `UMBRA_FIX205_EXITWIN` to that executable's absolute path and run
  `cargo test -p umbra-platform-macos --test fixtures native_debugger_last_hands_the_program_back -- --nocapture`.
  Each selected mode must exit successfully and report collection by the
  original parent; the test also requires no attributable launchd zombie.
- `fchmodat_traced_matches_native` runs the libc `fchmodat` wrapper traced and
  natively. Its pass-through fixture permits the underlying call after a decoder
  refusal; both runs can change mode. Its oracle is native equivalence, not
  enforced refusal or overlay support. `abi::tests::f302_fchmodat_flag_matrix`
  separately pins the decoder result and absence of path reads on refusal.

`native::tests::the_teardown_barrier_decides_from_report_identity_and_lookup`
is the barrier's decision table. It is a pure unit test that needs no
debugger, fixture or environment variable.

### Routed read qualification

**Qualify routed call floor counts** runs the library cases of the read channel
(#564) against a scripted helper and the real interposer library. Proof 1 runs the
CLI's `routed_channel_*` cases on a platform built with `read-path-witness`. That
feature is for tests only: it counts reads by the path that answered them, prints
one `routed: reads` line for each image, and forces the order or the failed setup
step named by `UMBRA_READ_PATH_CASE`.

### Parked wait qualification

For routed runs use **Qualify routed parked waits** in the self-hosted
`native-userspace-routing` job. It pairs the `test-park-order` platform with
`transport-raw,test-routed-park` and the NFS fixture. The `routed-park.c`
helper waits for the platform to save each owner before releasing a sibling.
The exec case inserts a stop during the sibling's pipe close. The peer tests
check the resume packets, queued stops and shutdown. Each named case must run
once. Each except the `native::tests` cases and `expired_wake_after_drain`
must also emit its `routed:` verification line. A page read stops nothing, so this
platform prints one line when it is accepted and one when it is answered, each with
the number of held waits. The single-thread control uses
`SIGUSR2` to release the child after the session wait is set.

The same step runs the `routed_stat_order*` cases (#520, #597, #601). For all but the `root_third` cases the
`test-park-order` platform holds the parent's entry (a stat, a descriptor
path query, a direct `close`, a `__close_nocancel` that the interposer passes on to its
stub, an `fstatfs`, a direct directory read,
a stopped read through the interposer, or a working-directory query or a close
through the interposer) until the child's entry (`fstatat64`, or `faccessat` for the
access cases) is delivered, then holds the child's return until the
parent's entry is delivered. A read that waits in its slot page has no entry yet:
its published request counts as the parent's step, and it is accepted after the
child's return. An answer Umbra gives itself is always delivered next, wherever
it is in the queue. The platform prints a `routed: check point` line for each
step and for each release the supervisor asks for: the child from its return
stop, the parent from its entry. The fault cases replace that return or the
poll that would deliver it, or make later register reads fail (`lost`). The
events they make up do not happen in the kernel; they check how the run ends.

The five `routed_stat_order_root_third_*` cases (#601) use three processes: the
root's existence check, one child's close through the interposer and another
child's `fstat64` of the run's file or of a pipe. The platform holds all three
entries back from their first arrival, runs the check in the kernel, and then
delivers the close, the `fstat64` and the check's return in that order, starting
at a poll with the full wait. An answer Umbra gives to one of these calls is
delivered before the next step. The two `reverse` cases deliver the `fstat64` before
the close. A signal case replaces that return with a signal
stop. The test requires each delivery and release once and in order, except that
the kernel's answer for a pipe may come after the check's return.

The `routed_entries_*` cases (#608) use the `routed-entries.c` fixture and the
order control in `native/entry_order.rs`. Each process announces its next call
with an existence check of an absent `entries-*` name, and every process but the
checking one acknowledges its printed answer the same way. The control delivers
the pending check once every process waits at its announced call, or, for an
unrelated return, once that call is already in the kernel. It delivers the other
calls in the asked order after the kernel has run the check, and the check's
return only when every other answer is acknowledged. An answer Umbra gives itself
is delivered first, wherever it is in the queue, so these cases do not show which
event production picks when an older one is queued (#622). The control compares the check's call number, directory, name, flags and
mask with the announced ones. A call other than the announced one is reported as
"precondition not met", apart from a wrong answer. The control prints a
`routed: entry order` line for each step. The test requires the exact list of
calls and answers and the number of acknowledgements. One case,
`routed_entries_last_call`, is a single process whose check is the run's last
file call, and needs no order.

On macOS ARM64 with debugger permission, use the self-hosted **Qualify
multithreaded parked waits** step in `.github/workflows/ci.yml` for the exact
case list. For example, from the repository root:

```sh
fixture_dir=$(mktemp -d)
mkdir "$fixture_dir/shadow"
clang -arch arm64 -pthread -Wall -Wextra -Werror experiments/fixtures/parked-wait.c -o "$fixture_dir/parked-wait"
export UMBRA_TEST_FIXTURE_PATH="$fixture_dir/parked-wait"
export UMBRA_TEST_REDIRECT_ROOT="$fixture_dir/shadow"
export UMBRA_INTEGRATION_REQUIRED=1
cargo test -p umbra-platform-macos --features test-park-order --test fixtures mt_park_sibling_reply -- --exact --nocapture --test-threads=1
```

These are direct tracer cases. The driver holds the child until it observes the
saved waiter. The sibling must answer before wake; the caller checks the PID,
raw status 9472, usage and subsequent `ECHILD`. The forced quiesce case holds
both processes outside blocking reads until the same sibling alone resumes.
The child-first and spawn cases require the child's write to reach only the
shadow. The refusal controls require the named caller and first packet count.

The same feature enables the wrong-owner, signal, owner-loss and explicit
expiry controls. The outer test checks the expected refusal, delivery or
termination; require one passing outer test per exact filter. `mt_write` uses
**the original `umbra-test-child`** and `UMBRA_FORCE_DUPLICATE=1` to require
an exact repeat followed by the register reply. The `--lib` controls check
admission, thread replies, resume bytes and ordinary-child collection. The
fixture driver sets `UMBRA_PARK_HELPER` and `UMBRA_PARK_TEST` internally. Some cases
also set `UMBRA_PARK_ORDER`, for the order in which the platform reads a child's end and
the parent's stop for its `SIGCHLD`: `child_first` or `signal_first`. For `child_first`
the stop waits unread until the child's end is handled. If one of the two does not come
within 10 seconds of the child's end in the kernel, the run ends and names it. The endings
`_no_end` and `_no_record` keep the child's end or its kernel record back, to test that.
`UMBRA_PARK_CACHE` optionally selects a private test cache root. Leave these
unset for ordinary runs. Production builds omit the test hooks.

For the scripted peers, run `cargo test -p umbra-platform-macos --features
test-park-order --lib -- --test-threads=1 --exact
native::teardown_tests::parked_sigchld_register_reply
native::teardown_tests::expired_wake_after_drain
native::teardown_tests::teardown_interrupt_drains_late_stop
native::teardown_tests::inherited_interrupt_before_k`. The first requires the
register value after a repeated SIGCHLD. The second expires the wake after
poll or quiesce drains a reply. Cleanup must send only `k` after a stop,
send nothing after exit and reap both processes. The third lets teardown send
its own interrupt. After `T11` and `k`, one more stop must still allow independent
exit confirmation before tracer termination and both processes must be reaped.
The fourth buffers `T11` after a trap, with the trap already read or still
buffered. Both cases require one `k`, independent exit confirmation and both
processes reaped without emergency cleanup.

### The original multithreaded cases: what they measured

`mt-write` and `mt-spawn` are the measurement that sized the multithreaded-tracee
arc. They run on two paths without the one-thread check:
`Delivery::Namespace` and `Delivery::Exec`. They were `#[ignore]`d while they
failed on purpose; **both now pass**, and the rest of this section is kept because
the defect they measured is the reason the current design looks the way it does.

**What closed them: `return_stop` resumes the trapping thread alone.** The window
below is not narrowed, it is emptied of anyone who could walk into it —
`vCont;c:<tid>` resumes exactly one thread and leaves every sibling stopped, so
for the whole of the interval in which the entry stub is un-armed there is no
other thread running to reach it. (Since then a thread that is owed a `SIGCHLD` handler can
run beside the call. The entry is armed again before it runs.) **The `z0`/`Z0` sequence is untouched by that**:
not one line of the release, the gate plant or the re-arm changed, which matters
because debugserver's `Z0` registrations are reference counted and this crate has
already been bitten once by that (the closed M2 gap below). Only *which threads
run* changed.

Alongside it, `Session::pending` and `Session::entry` are keyed by `ThreadId`,
and the return window carries the thread that opened it so `finish_return`
attributes its `SyscallExit` from the window rather than from `Session::thread` —
a slot every stop overwrites. That last part is not cosmetic: the caller removes
its in-flight operation by thread and treats a miss as a call it never
intercepted, letting the kernel result stand, so attributing a return to the
wrong thread would have abandoned the rewrite **silently**. Closing a loud escape
is not worth opening a quiet one.

**Which mechanism closes which case, measured rather than assumed.** Reverting
only the per-thread resume to a bare `c`, with the per-thread slots kept, fails
`mt-write` again and leaves `mt-spawn` passing. Keying every window back onto one
shared slot, with the per-thread resume kept, leaves **both** passing. So the
resume is what closes `mt-write`, and it closes `mt-spawn` too — the per-thread
`pending` is not what keeps that case green, because a thread inside a window is
the only thread running and no sibling is left to collide with it. (Today a thread with an
owed `SIGCHLD` handler can run beside it, and is held at its next traced call.) The slots
remain what makes the invariant expressible and what `thread_index` resolves
from. What was measured is the `pending` half; `entry` was not separately
reverted, so no claim is made about it either way.

**A native syscall resumed through a return gate holds its siblings stopped
until it returns.** If that call blocks, sibling progress cannot release it, except through
a `SIGCHLD` handler that runs beside it (#646 names when it cannot).
Owner loss or an explicit lifetime expiry can terminate the held task; there is
no default lifetime bound. Emulated routed operations
skip the native syscall. Public `fcntl` passthrough adds no return gate: its
shim tail-branches to libc and neither fcntl kernel stub is breakpointed.
`tests/fcntl_passthrough.rs` guards that structural property. The userspace
sibling-progress test is a behaviour check and does not prove a kernel lock wait.

`native.rs::tests::fork_and_unqualified_park_still_refuse` pins the unconditional
fork check and the fallback check for `Park`. A qualified `Park` records a
waiter without opening a return window (see **Wait decisions**). These other
arms never require the one-thread check:

| ungated arm | `Session::entry` | `Session::pending` |
|---|---|---|
| `Delivery::Namespace` | set at the entry | one hop later, when the caller resumes the thread |
| `Delivery::Exec` | — | `return_stop` for kernel calls; script lookup can also refuse or return a native error before the call |
| `WaitPlan::Native` | — | `return_stop` |
| `WaitPlan::Poll` | — | — (**neither**: it rewrites `x0`/`CPSR`/`PC` and continues) |

`Delivery::Namespace` does not call `return_stop` itself — it records the entry
PC and emits the event; `resume()` takes that PC and plants the return gate
(`return_stop(ReturnKind::Syscall)`). A multithreaded tracee doing ordinary file
I/O or a `posix_spawn` was therefore **not refused; it was unmediated** — it ran
through an ungated arm into a window no sibling was held out of. **That is what
the per-thread resume closed**, and it is why these two arms are ungated *and*
mediated today rather than ungated and unmediated.

`WaitPlan::Native` also opens a return window. The parked-wait fixture checks
this path with another wait after the successful reap: the kernel must return
`ECHILD`.

`mt-spawn` fired the `debug_assert!` in `return_stop` that was planted as this
arc's tripwire: a second intercepted syscall enters while one is still in flight.
That assertion was **converted, not deleted** — it is now per thread, and a second
assertion beside it covers the different property the absorbed-stop resume leans
on: that at most one window is open *process-wide*. Neither assertion establishes
that property. **The freeze does** — while a window is open only its owner runs, so
no sibling is left to reach `return_stop` and open a second. A thread that runs its `SIGCHLD`
handler beside the call is the exception: it is held at its next traced call until the window
has closed. The assertions
are tripwires over that reasoning. A delivered `SIGCHLD` handler's own call
(#508) keeps the property: the owner's window is set aside in `handler_call`
before that call opens its own, and comes back only after the call returns. An earlier revision of this section credited the
per-thread assertion with pinning the process-wide property; it does not, because
two windows on two different threads pass it untouched.
A release build compiles that assertion out, so on the tree that measurement was
taken against the *backend* took the overwrite silently — but the run did not end
silently. For **this** case what ended it was the path decode refusing the
overwritten operand: `Io during path: null or overflowing pointer` (`EFAULT`),
measured in 5 of 5 enforced release runs, each exiting non-zero. The overwrite is
not reachable now, in either profile.
The measurements above establish the per-thread resume's effect. They do not
establish an independent failure from collapsing the pending slots.

(The supervisor also holds an independent per-`ThreadId` guard in
`umbra-supervisor/src/events.rs` that returns a real `Err(InvalidState)` in release
when a second entry arrives for a thread whose operation is still awaiting its exit.
It is worth knowing about — it is why that layer is not single-slot — but it is a
contention-dependent race, and on `mt-spawn` it fired in **0 of 10** runs. It is not
what makes this case non-silent, and the paragraph above used to say it was.)

`mt-write` was a second, distinct defect, and per-thread slots do **not** close it
— measured, by reverting the resume and keeping the slots. To let the stopped
thread execute the `svc` it is sitting on, `return_stop`
releases the entry breakpoint (`z0`), plants the return gate at `pc + 4`, and
resumes; `finish_return` puts the entry breakpoint back. A debugserver `Z0` is
per-process, so for the whole of that window the stub carries no breakpoint for
anyone — and the resume used to be a bare `c`, which put every sibling back on the
road while it was open. Measured on that shape, three runs of three: the sibling
thread's `open`, `write` and `close` produced no `SyscallEntry` at all, the rewrite
never happened, and the tracee's own path reached the kernel. The resume is now
per thread, so the siblings are not running for any of it.

The two cases failed differently for one reason: `mt-write`'s threads share **one
stub at one address**, so the `z0` window un-armed it for the sibling; `mt-spawn`'s
threads use **different** stubs, so the collision landed on the shared slot
instead. Both capture now, and measured, it is the per-thread resume that closes
both; the slot-collapse mutation did not independently fail either case.

**What that costs depends on the harness, and the difference is measured.** In
this crate's direct-tracer harness the escaped write lands **on the host**,
because `fixture_argv` launches `UnsandboxedExperiment` with `interpose: false`
and no descriptor fence — it measures interception, not the boundary. Under a
real enforced `umbra run` it does not: 20 enforced runs, 10 of them release,
exited 1 every time with no host file ever created, because the rendered Seatbelt
profile grants ordinary-volume `file-write*` to exactly one subpath (the run's own root inside the
store) and the escaped write is denied `EPERM`. So on the shipped path this is an
**availability and correctness** defect, not a namespace escape.

Closing it needs no sibling to be able to reach the entry site while it is
un-armed. Three shapes were costed: single-step the trapping thread over the
`svc`; hold the siblings stopped over the Mach task port this backend already
holds (`task_threads` + `thread_suspend`); or per-thread RSP resume (`vCont`).
**The third was taken.** The first is not available in the form it was recorded —
a planted `Z0` occupies the `svc`'s bytes, so a step re-executes the `BRK` and the
syscall never runs. The second works but needs a Mach-port-to-thread-id bridge
`mach2` does not expose, so it is not the dependency-free option it was recorded
as, and it manipulates the `Z0` refcount. The third needs one packet this crate
already speaks per-thread three times over (`g`, `p`, `P` under
`QThreadSuffixSupported`) and touches the refcount not at all.

These cases assert tracee-visible entry names and bytes, in two destinations
that differ in both. The journal cannot serve as the oracle: `JournalRecord`
carries no task or thread field, so cross-thread corruption still journals
`Prepare`/`ObservedResult`/`Commit` triples that pair correctly by
`OperationId`.

`wnohang-wait` polls through the public `wait4`, both stubs resolved with
`dlsym(RTLD_DEFAULT, …)`, and raw `svc #0x80` naming numbers 7 and 400, because
one public call does not reach both stubs: on this host `wait4` routes through
`__wait4_nocancel`, and removing `__wait4` from the installed list above leaves
that case failing only on its explicit `__wait4` leg. Its child is held on a
pipe, so a poll that wrongly blocks fails against the session deadline instead
of passing on timing.

`dirfd-rename` and `symlink-cycle` do not use the redirect harness above. It binds a real
`umbra-storage-local` shadow run, an approved empty immutable base and a
recording journal, and drives each operation the case performs through the
overlay transaction flow: `resolve`, then, for an action that plans one,
`prepare` → apply the rewrite or the emulated result → `observe_result` →
`commit` or `abort`. Directory opens that succeed are tracked into
`ProcessContext.fds` with the logical path and the object identity the overlay
reports, which is what lets a later `DirRef::Fd` resolve. The case deliberately
looks up a name the rename removed: that path is whiteouted, so the overlay
resolves it to `Deny(ENOENT)`, which mints no operation. Like the supervisor,
the harness emulates that errno and resumes without preparing. A resolution that
instead fails with an error is handled by shape, mirroring the supervisor: a
non-mutating `NotFound` is resumed unrewritten (with the host as base the kernel
yields the same ENOENT), while a mutating `NotFound` or any other refusal is
translated to its errno and emulated. Gating the passthrough on `!mutation`
matters — resuming a mutating call unrewritten would touch the host.
dyld and library
startup reads are left pointing at the host, unrewritten — the bound base is
empty, so the tracee could not otherwise start; that carve-out is by logical
root and tracked descriptor, and is a property of the test harness, not of the
tracer. The overlay dev-dependencies are test-only: the crate itself still
depends on no namespace or storage backend.

`argv0-check`, `wnohang-wait`, `dirfd-rename` and `symlink-cycle` are the cases
whose `CAPTURED` line the C fixture prints rather than the harness: only the
tracee can observe its own `argv[0]`, a poll that did not block, or its own
view of a renamed name or a followed link. The harness hands
the launcher a decoy `argv[0]`, and the fixture captures only when `argv[0]`
equals the vendor path passed as its operand. The shadow bytes the harness then
asserts are written only after that check passes, so a redirect failure still
fails the test. The program is told the vendor path as its own too, so
`tests/own_path.rs` checks from outside the run that a twin is running.

`mt-write` and `mt-spawn` also opt out of the harness verdict, for a different
reason: their second destination is checked after `fixture_argv` returns, so the
`CAPTURED` line is printed by the test function once *both* destinations agree.
**Both reach it on every run.** While the multithreaded window was open neither
did, and this sentence said so; it is the verdict, not the harness, that changed.

Software breakpoint ownership is per debugserver connection: successful
`Z0` installs populate that session's registry, and successful `z0`
removals remove entries. Fork children receive only inherited instruction
repairs before installing their own breakpoints. Temporary return and dyld
breakpoints use the same registry; the parent's fork gate uses `Z1`/`z1`.

Debugserver's own registrations are reference counted and **survive
`execve` on that connection**, so this crate's registry must be released
rather than discarded across an exec — see the closed M2 gap below. A
duplicate `Z0` at one address makes the matching `z0` decrement without
restoring the instruction, and debugserver answers `OK` either way.

The null-descriptor `posix_spawn` path needs no per-release layout knowledge.
The packed-descriptor path above instead validates an exact ABI profile. `struct
_posix_spawnattr` is private and moves between releases — `sizeof` 248 with
`psa_ports` at 192 on macOS 26, 256 and 200 on 27.0.
For the null path, `spawn_attributes` has the host's own libc build the block
(`posix_spawnattr_init` plus `posix_spawnattr_setflags`), takes its length
from `malloc_size` rather than a constant, and copies the bytes without
interpreting them.

The kernel copies `offsetof(_posix_spawnattr, psa_ports)` from the attribute
block and `sizeof(struct _posix_spawn_args_desc)` from the descriptor, both
its own constants, and tests `attr_size` only against zero
(`bsd/kern/kern_exec.c`). Neither length is reported to userspace, so both
buffers are padded to `SPAWN_BUFFER_BYTES` and zero-filled beyond the bytes
written: every trailing field is a pointer or a size/pointer pair, so
anything the kernel reads past the snapshot reads as absent rather than as
neighbouring scratch. The one retained assumption is `psa_flags` leading the
struct, checked before use so a future move refuses instead of misbehaving.

`native.rs::tests::live_kernel_accepts_the_spawn_buffers` is the drift
detector for that arrangement. The attribute side is sound by construction —
libc ships with the kernel, so a `malloc_size` snapshot always covers the
prefix the kernel reads — but the descriptor's length is not measurable from
userspace and is only assumed to fit `SPAWN_BUFFER_BYTES`. Rather than assert
remembered offsets, the test builds both buffers through the helpers the
tracer uses and invokes `posix_spawn` directly, so the live kernel judges
them. It needs no debugger, fixture or environment variable and runs on
any macOS arm64 host. Mutation-checked in both directions: shrinking the
descriptor below the kernel's struct fails with `EINVAL`, and clearing the
suspend flag fails on the marker the child then leaves behind. The marker
command is exec'd directly rather than through a shell, so a temporary
directory containing whitespace cannot split the path and turn a regression
into a silent pass; both mutations were re-confirmed under such a `TMPDIR`.
<!-- /memoria:section -->


## Closed M2 gap: `exec-write` post-exec breakpoint loop

`exec-write` used to live-lock after `execve`: the first post-exec
`SyscallEntry` landed on an `__openat`-family stub, the tracer sent
`z0,<entry>,4` (`OK`) + `Z0,<entry+4>,4` (`OK`) + `c`, and the very next
stop reported the ENTRY address again rather than the gate. It repeated
thousands of times until the 25 s session watchdog fired. Both packets
were ACK'd, so the tracee behaved as if `z0` had not cleared the trap.

**Cause.** Debugserver's breakpoint registrations survive `execve` on the
same connection, and its `Z0` handler is reference counted. The exec reset
dropped this crate's own `breaks` registry without releasing those
registrations, then called `install()`, which re-registered the same
shared-cache addresses. Debugserver's count for each reached two, so the
single `z0` that retires an entry site decremented to one and left the
`BRK` in place — while still answering `OK`, because the request itself
succeeded.

The mismatch was invisible to the obvious probe: debugserver masks its own
breakpoints in `m` reads, so `m<entry>,4` returned the original
`svc #0x80` bytes both before and after the `z0`. A `mach_vm_read` of the
same address returned `BRK` in both cases, and `vCont;s` did not advance
the PC. That pairing is what identified the leak.

**Fix.** The `reason:exec` handler now sends `z0` for every address the
session still owns before clearing `breaks` and re-resolving the new
image. A refused release is not fatal — the new image need not map an
address the old one did, and a refusal means the registration is already
gone. See the `reason:exec` branch in `src/native.rs`.

`src/rsp.rs::tests::debugserver_reverse_connect_no_ack_handshake` spawns a
real debugserver and asserts the negotiated `qHostInfo.ostype` is
`macosx`, guarding the reverse-connect nonblocking-inheritance fix from
regressing. It resolves the binary through the same
`discover_debugserver_owned` helper `connect` uses — `UMBRA_DEBUGSERVER` first, then the path below
`xcode-select -p` — and checks that the resolved path is a file before
connecting; missing tools print `SKIP` and return. Sharing that helper is
what stops the test from skipping on a host where only the environment
override names a usable binary.
That guard is implemented. A present debugger still requires socket and
debugging permissions.

## Verification

```
cargo check -p umbra-platform-macos
UMBRA_TEST_FIXTURE_PATH=<abs> UMBRA_TEST_REDIRECT_ROOT=<abs> \
  cargo test -p umbra-platform-macos
```

Successful compilation does not qualify tracing on any target — the M1
minimum bar is what `open-libc` CAPTURED demonstrates.

The fixture, IPC, and sandbox-launch harnesses resolve `UMBRA_TEST_REDIRECT_ROOT`
through `tests/support/mod.rs` and require an existing directory. They reuse that
resolved root for rewrite destinations and, where enforcement is installed, both
the profile source and its declared write root. This matches production preparation:
Seatbelt matches resolved paths, so a raw `/var/...` rule does not grant the
corresponding `/private/var/...` write. The sandbox-launch suite also qualifies a
root reached through an explicit symlink, asserting the rewritten write succeeds
and the host destination remains absent.

Set `UMBRA_INTEGRATION_REQUIRED=1` to make missing fixture inputs fail the sandbox,
IPC and direct tracer suites. CI's `native-qualification` job runs these and the
CLI's local matrix on a runner labelled `umbra-integration`; that runner
requires debugger permission. The separate mounted-NFS matrix uses
`UMBRA_TEST_NFS_ROOT`; the current native job disables that matrix, so it is not
qualified by this change. Agent sessions must not set that variable or mount NFS.
No test provisions a mount or prompts.

Sandbox handoff compares canonical target paths with `proc_pidpath`. The twin
cache root is also canonicalized so a symlinked cache recognizes already-resigned
executables instead of creating a second twin during bootstrap. Installed
sandbox qualification tests exercise a symlinked cache root.

Failed attach and sandbox-handoff paths set `launch_tree_terminated` on the returned
error only when `waitpid` confirms reaping every created tracee. Missing evidence
remains false. The supervisor decides writer release from the complete shutdown
ledger and provider collection, rather than this flag alone.

## Routed filesystem metadata

The arm64 `fstatfs` stub decodes syscall number 346; its 64-bit
libc alias shares that entry point. Path `statfs` retains native behavior.
Legacy numbers 157/158 are not encoded
using this layout. The SDK structure is 2168 bytes. The encoder zeroes reserved
bytes, reports type `umbra`, logical mount `/`, and source `umbra:<RunId>`.
The fsid contains the first eight SHA-256 bytes of `umbra-overlay-v1:<RunId>`
as two little-endian words. This compact ID is presentation, not authority.

Block size, optimal I/O size, block/inode counts, owner, numeric VFS type and
subtype use all-ones undefined values. Flags and extended flags are zero;
no local mount, read-only mount or durability property is claimed. Numeric
conversion overflow returns EOVERFLOW; names must fit without truncation.
Output addresses are retained without probing until lookup and provider
validation complete. Invalid output then returns EFAULT.
Copyout uses Mach writes that respect the destination's protection, separately
from debugger writes used for instrumentation. The macOS-only unit test
`f214_encoding_bounds` checks undefined fields, reserved bytes, numeric overflow,
oversized names and invalid binding versions; live descriptor controls are in
the userspace storage integration suite.

Descriptor `fstatfs` reports synthetic run identity, including on routed directory
descriptors. Path `statfs` reports the host view and can fail for an overlay-only
path even when descriptor metadata succeeds. Host mounts are not hidden.
The first fsid word is only 32 bits and can coincidentally equal a native mount
word. C17-02 characterizes only the CarbonCore path it exercises; it does not
establish compatibility for all directory-descriptor volume queries.

The `bounded-event-poll-v1` capability preserves queued stops, partial debugger
packets, and process identities across idle replies. One absolute poll budget is
shared across sessions, with a rotating cursor. Watchdog errors and queued events
precede an idle outcome; no-live-process state remains an error. Debugger reads
retain their 1 ms minimum timeout, so very small registry deadlines can still fail
closed. Polling never silently increases the transport deadline or resets the
opt-in absolute session watchdog.

`tests/idle_poll.rs` runs on macOS arm64 with `UMBRA_INTEGRATION_REQUIRED` set;
otherwise it prints `SKIP`. It
compiles the quiet-tree fixture, runs its native control, and requires Idle
across fork/wait/exec phases and successful exits. Quiet four-child polls also
check the shared wait budget, and a stopped-tree test bounds polling thread CPU
time. A separate test requires an
8-second absolute watchdog to expire despite repeated Idle replies. These need
a C compiler and debugger permission. The socketpair/socket tests additionally
pin a partial RSP packet surviving Idle, the 1ms read floor, queued-event
precedence and watchdog precedence.

## Session lifetime and supervisor loss

There is no default session-age or inactivity limit. Omitted/null `timeout_ms`
means no lifetime cap; numeric milliseconds opt in, with 1..=3,600,000 accepted.
This option is independent of the registry's per-request IPC timeout. All timing
uses awake uptime: laptop sleep does not expire a budget, and early timeout
wakeups retain partial transport/RSP progress. A new provider launch gets a fresh
opt-in budget; fork/exec do not renew the current session's budget. CLI `resume`
currently captures a fresh local mount table through the provider and classifies
recovery without launching a program.

The executable binds its actual parent's process generation to the Unix socket
peer, registers NOTE_EXIT and EOF observation, then revalidates before launch.
Observation failure refuses launch. No protocol bytes are consumed by the monitor.
Owner exit still triggers when another process retains the socket, including
before launch, after launch failure, and after termination. Observation runs
from owner binding until backend disposal, independently of the per-launch
deadline watchdog; both share the task registry. Exec registers a replacement
Task before retiring the superseded entry, releasing its old Mach right once
the session replaces its reference. Confirmed completed children release their live
bodies and registry entries after tracer reaping; compact identity, wait and exit
facts remain until tree cleanup. Unconfirmed or failed cleanup retains ownership
and reports its failure at termination. The monitor
kills registered tasks; late registrations are killed immediately. The provider
thread performs existing ordered teardown and retains unconfirmed diagnostics.
Normal disarm does not kill tasks. No heartbeat or inactivity-based "stuck"
classification exists: a busy supervisor is never treated as stuck. Killing a hung
supervisor supplies the definitive gone signal.

A passthrough call blocked while sibling threads are held, such as a pipe read
whose only writer is a frozen sibling, waits until it returns, supervising umbra
goes away (including when the user stops umbra), or an opt-in lifetime expires;
there is no default bound for this known residual ([#242](https://github.com/invakid404/umbra/issues/242)).

Signing/publication and attach/setup have 10-second per-operation budgets;
quiesce has a five-second aggregate budget, clipped by any opt-in lifetime.
RSP retains connect/request/poll caps. These bound individual operations, not a
healthy session's lifetime. Owner loss during work not released by task termination
(such as a signing subprocess or connect) can wait for that operation's budget.
A direct in-process backend has no external owner watch; its containing process's
SIGKILL cannot run Rust cleanup. The provider survives SIGHUP, SIGINT, SIGQUIT and
SIGTERM from a terminal or a process-group kill and ends with its owner (#205).
Provider loss to SIGKILL (#205 R2), and the guardian-loss residuals in #199 and
#202, remain; this does not implement #268's public cancellation API.

CI runs the provider cases in `owner_loss` with `UMBRA_INTEGRATION_REQUIRED` on
self-hosted native-qualification, including forced long and short temporary and
evidence roots. Their socket uses a separately owned short directory under
`/private/tmp`, removed after helper reaping. The normal/unwind directory cleanup
cases bind ordinary sockets and run on hosted macOS without tracing permission. The default-options 35-second native/routed control is
`fix_264_default_idle_survives` in the self-hosted userspace suite. Scripted clocks,
partial-progress adapters and task-registration policy tests execute on hosted Rust.

## Local descriptor inspection limits

The provider inspects native descriptors only while the owning syscall entry or
return is stopped. It returns device, inode, birth time and type for directories,
or classifies a descriptor as closed, as a non-directory, or as the marked socket
that reserves a routed `F_DUPFD` copy. Query failure is distinct from a closed
number. The supervisor decides provenance; the provider returns no pathname.

Library calls remain the supported interception boundary. Raw `__vfork` child
enrollment and `__mac_execve` new-image mediation are existing limits; validating
a descriptor does not enroll a child or prepare an executable twin. Per-thread
cwd calls are not handled by the process-wide cwd model. Spawn FCHDIR stays
refused. Spawn CHDIR is admitted in routed NFS runs (subject to the bare removal limit)
and local development without interposition.
