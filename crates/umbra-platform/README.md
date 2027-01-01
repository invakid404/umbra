# umbra-platform

Synchronous tracing contracts, provider transport, admission grants, and shutdown
ledger support. This document covers those modules, directory encodings, and their
tests. Runtime dependencies are `umbra-core` and `serde`, with optional
`serde_json` for shutdown evidence and `umbra-spec-trace` for opt-in protocol
observations. The `spec-trace` feature forwards tracing to core and enables
harness capture for the exact paired-control ABI callback test. Its
[model profile](../../spec/routed-request/README.md) documents the source
inventory and capture limits. Ordinary builds erase observation arguments.
The crate has no native bindings or backend
selection; tracing traits have no mandatory `Send` bound. Shared DTOs are defined
in core and re-exported here.

The public contracts preserve the spec's signatures:

```rust,ignore
pub trait TraceBackend {
    fn launch(&mut self, spec: LaunchSpec) -> Result<ProcessHandle>;
    fn next_event(&mut self) -> Result<TraceEvent>;
    fn poll_event(&mut self, max_wait: Duration) -> Result<EventPoll>;
    fn read_memory(&mut self, task: TaskId, address: u64, out: &mut [u8]) -> Result<()>;
    fn write_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()>;
    fn copyout_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()>;
    fn copyout_read(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<ReadCopy>;
    fn registers(&mut self, thread: ThreadId) -> Result<RegisterSet>;
    fn set_registers(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<()>;
    fn resume(&mut self, command: ResumeCommand) -> Result<()>;
    fn prepare_spawn_directories(&mut self, directories: SpawnDirectories) -> Result<()>;
}

pub trait TraceMemory {
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()>;
}

pub trait SyscallAbi {
    fn decode_entry(
        &self,
        regs: &RegisterSet,
        memory: &mut dyn TraceMemory,
    ) -> Result<Option<FsOp>>;
    fn io_buffer(&self, regs: &RegisterSet) -> Result<Option<IoBuffer>>;
    fn directory_request(&self, regs: &RegisterSet) -> Result<Option<IoBuffer>>;
    fn encode_stat(&self, stat: &BlobStat) -> Result<Vec<u8>>;
    fn encode_filesystem_metadata(&self, metadata: &FilesystemMetadata) -> Result<Vec<u8>>;
    fn apply_rewrite(&self, regs: &mut RegisterSet, rewrite: &PreparedRewrite) -> Result<()>;
    fn emulate_result(&self, regs: &mut RegisterSet, result: &EmulatedResult) -> Result<()>;
}

pub trait TraceControl: TraceBackend {
    fn mount_table(&mut self) -> Result<Vec<umbra_core::special_mount::Mount>>;
    fn prepare_local_host(
        &mut self,
        thread: ThreadId,
        operation: PhysicalOperation,
    ) -> Result<PreparedRewrite>;
    fn capabilities(&self) -> PlatformCapabilities;
    fn quiesce(&mut self, process: ProcessHandle) -> Result<QuiescedTree>;
    fn terminate(&mut self, process: ProcessHandle, policy: TerminationPolicy) -> Result<()>;
    fn prepare_rewrite(
        &mut self,
        thread: ThreadId,
        path: &BytePath,
        operation: FsOp,
    ) -> Result<PreparedRewrite>;
}
```

`prepare_rewrite` plans a path redirection for a stopped thread's current syscall:
the backend allocates bounded scratch memory in the tracee, validates the operand
slots for its ABI, and returns the argument and memory writes that would perform
the rewrite. The client proxy requires the returned operation and single path
operand to match the request before exposing the plan. It writes nothing and resumes nothing. `operation` is the *prepared*
operation, whose flags may differ from the ones the tracee issued, because the
namespace may already have created the target. Its default
implementation refuses, so a backend without a qualified scratch
mechanism cannot be mistaken for one that has it.

`mount_table` returns copied platform mount facts for namespace preparation and
resume. The managed provider's preparation exchange accepts only this read-only
request before `Go`; ordinary dispatch remains behind startup authorization.
`prepare_local_host` plans all resolved operands for a local host operation in
task-owned scratch. Its proxy validates the returned operation and operands
against the request. Both methods default to refusal for unsupported backends.
The host operation retains the program's flags and is never a prepared namespace
transaction.

Every `LaunchSpec` carries a `SandboxRequirement`. A backend that accepts
`Required(profile)` must apply that profile and return only once the target is
stopped before its first instruction; if it cannot prove that boundary it must
fail the launch, and it must not advertise `sandboxed-stopped-launch-v1`.

On Unix, direct supervised composition uses `provider::connect_with_stdio` to require
`launch-stdio-v1` and transfer an owned `LaunchStdio` before root launch.
`TraceBackend::adopt_stdio` defaults to refusal. Implementations that advertise
support must consume the descriptors once, duplicate them into root slots 0/1/2,
and release their copies on launch success, failure or owner loss. The adoption
response acknowledges ownership, allowing the CLI to release its stdin/stdout.
Provider process streams retain their own null stdin/stdout and diagnostic stderr.
The payload is ancillary descriptor state, not serialized launch metadata.
Managed workers use `attach_managed_with_stdio` on the handed-off connection;
the cleanup owner retains the provider child and its parent-wait obligation.

Every `Result` is `umbra_core::Result`; errors retain category, operation/context,
and optional platform errno. `decode_entry` returns `None` only for a positively
classified non-filesystem syscall. Unknown potential mutations and unsupported
architectures return structured unsupported/denied errors. Memory adapters bind
reads to the stopped task, check pointer/length bounds, and preserve path bytes.
Normalized syscall exits include outcomes; events also carry child/fork/exec/exit
notifications. Backends own capture, instruction repair, sandboxing, and signals.

`PlatformSession` pairs `Box<dyn TraceControl>` with `Box<dyn SyscallAbi>`; its
factory must negotiate the same session and architecture for both. Constructors
stay outside the traits. Use `T: TraceControl + ?Sized` for consumers that need
both tracing and lifecycle methods, avoiding trait-object upcasting. Construct
thread-affine objects on the dedicated debug-control thread and destroy them on
that same thread.

During synchronous provider Launch dispatch, `provider::launch_request_deadline`
exposes the connection's original absolute deadline on the dispatch thread.
A scope guard restores the previous context on return or error; later requests
and direct library calls do not inherit it. Backends may use it for an aggregate
launch operation while retaining live cancellation and narrower phase bounds.
`provider::tests::launch_deadline_context_restores_after_error` checks nested
restoration and error return, and is listed in native CI.

`PlatformSession::shutdown` consumes the session. A supervised remote provider
must advertise `platform.shutdown-ledger.v1` before launch. `BeginShutdown`
freezes a complete inventory; each subsequent `PollShutdown` receives one
correlated Pending or Final response. Accepted and EOF are never proof. The
client validates identities, generations, slot relationships and every final
disposition. A direct client then collects its owned provider process. A managed
worker instead obtains an identity-bound parent-wait receipt through
`ManagedCleanup` under the original cleanup ticket. An attached connection alone
cannot establish closure.

Shutdown test evidence records the managed provider's actual parent-wait receipt
separately from cleanup success. A zero exit status can coexist with a retained
cleanup failure; neither that exit nor the receipt clears the failure. The exact
shutdown test matches worker and provider identities before using the receipt
to establish process exit.

Managed cleanup starts through independent control routes before ordinary
provider cleanup. Drop or unwind notifies those routes even while the main
provider connection is borrowed. This notification requests cleanup; it does not
prove collection. Admission grants reserve capacity before creation, require an
acknowledged entry, and retain the charge until all associated resources have
terminal proof. Dropping a grant never releases capacity.

Only the private connection, channels and immutable snapshots cross to the
shutdown transport thread. The original owner destroys the ABI, backend,
monitors and native resources before publishing Final. Polling carries the
existing cleanup schedule without renewing it; exhausted owner progress fails
closure. Backends implement `TraceControl::begin_shutdown` and reserve ledger
slots before resource creation. The default refuses unsupported closure.

## Adding a new platform backend

1. Create `crates/umbra-platform-<x>` (for example,
   `crates/umbra-platform-freebsd`) with `src/lib.rs`, a README, and this manifest:

   ```toml
   [package]
   name = "umbra-platform-freebsd"
   version.workspace = true
   authors.workspace = true
   license.workspace = true
   edition.workspace = true

   [dependencies]
   umbra-platform = { path = "../umbra-platform" }
   umbra-core = { path = "../umbra-core" }
   ```

   Add `"crates/umbra-platform-freebsd"` to the root `[workspace].members`.
   These are its only direct Umbra dependencies. Native bindings and
   target-specific build settings belong in the new backend crate.

2. Implement all methods of `TraceBackend` and `TraceControl` for the tracing
   transport, and `SyscallAbi` for each supported ABI. Implement `TraceMemory`
   on an adapter holding the stopped task and access to its transport. For
   example, its `read` delegates to `backend.read_memory(task, address, out)`;
   do not resume the task while decoding. Return a `PlatformSession` from a
   constructor outside the traits, with both objects bound to the same session.
   Negotiate architecture/ABI pairs inside the provider. Preserve normalized
   entry/exit, structured errors, and byte-preserving memory semantics above.

3. Implement stopped launch, descendant capture before the first mutation,
   exec re-arming, memory/register access, signal/wait behavior, inherited-fd
   sanitation, and independent sandbox installation before unrestricted
   execution. Quiescence rejects new children/mutations and stops the whole
   tree at known transaction boundaries. Controller loss keeps tracees stopped
   or terminates them safely. Bound event polling so lease renewal remains
   timely. Advertise only capabilities qualified on the actual target.

4. Supply a provider binary in the same package, plus a versioned descriptor
   with an open provider ID (such as `freebsd`), platform role, executable path,
   protocol version, and capabilities. Install it explicitly and select its
   executable and opaque options in runtime role configuration. The specified
   integration uses a shared platform server harness and paired control/ABI
   proxy: use `provider::serve_provider` and `provider::connect`. Both are
   implemented, including nested read-only control calls during ABI memory callbacks.
   `provider::serve_provider_on` runs the same handshake and dispatcher on an
   injected private connection, allowing in-process socketpair integration tests.
   Adding a backend requires no factory match arm, supervisor dependency, CLI
   feature, or changes to existing backend crates.

   The shared protocol must use private control resources never inherited by
   tracees, framed/versioned/bounded messages, request IDs, explicit errors,
   owned bytes, and opaque resource tokens. Validate role/version/capabilities
   before launch; enforce timeouts, backpressure, and fail-closed disconnects.
   During `decode_entry`, a separate or multiplexed callback lane must let the
   server's `TraceMemory` request reads serviced by the client. Keep transport
   available and never hold a connection lock across a callback. Define this
   once in `umbra-platform`, not separately in each backend.

5. Run `cargo check -p umbra-platform-freebsd` and platform conformance cases
   covering raw/libc syscalls, immediate child and grandchild writes, exec,
   denied unsupported operations, and provider disconnects. A shared runtime
   conformance harness is not included in this trait-only crate; it remains
   required for backend qualification. Run an independent leakage oracle and
   record OS, architecture, signing, and enforcement prerequisites. Extend the
   qualification matrix for newly supported cases. Fixtures do not prove
   untested multithreaded, JIT, or vfork behavior. Gate 2's macOS six-case evidence
   is not production completeness or proof of real NFS durability.

Check this contract crate with `cargo check -p umbra-platform`, and compile its
trait-object smoke example with `cargo test -p umbra-platform --doc`.

Without adopted stdio, the provider dispatcher rejects `UnsandboxedExperiment`
before calling a backend. After adoption it delegates launch validation to the
owning backend, which must consume the capability even when refusing a launch.
IPC launch remains exclusively the supervised contract path. ABI capability identities
use `<platform>-<arch>-abi-v<decimal version>`; run composition requires exactly
one for its negotiated architecture. Protocol version 4 rejects stale providers
before decoding the required sandbox policy and rewrite messages.

<!-- memoria:section id="data-transfers-and-the-iobuffer-seam" files="src/provider.rs src/dirents.rs src/lib.rs" -->
## Data transfers and the `IoBuffer` seam

`FsOp` is ABI-independent: `FsOp::Read` and `FsOp::Write` say how *many* bytes
move and never *where*. Only the ABI can read an address out of a register set,
so `SyscallAbi::io_buffer` reports it beside the decoded operation rather than
inside it, and the two must agree about the byte count -- a disagreement would
write past the binding. It takes no `TraceMemory`, because the address is in the
registers the caller already holds. Writes through the interposer and vector calls are
the exception: the supervisor reads their address or part list from the reserved
call's registers.

Its default answers `None`, which is correct for every path operation and for a
backend that services no data transfer. A consumer needing a buffer and getting
`None` fails with its own diagnosis rather than reading address zero.

`fstat` has a fixed-layout *output* buffer rather than a byte transfer, and
it is reported through the same seam: its length is not a caller-supplied count
but the fixed width of the layout the kernel would have written, so a partial
write would leave the tail of the tracee's `struct stat` stale. A null or
overflowing address is refused there with `EFAULT` carried **inside** the error,
for the caller to bind as a tracee-visible refusal rather than raise --
`fstat(fd, NULL)` is an ordinary program bug and must not stop a run.

`getattrlistbulk` is the one call with **two** caller-supplied blocks -- an
output buffer *and* an input attribute list -- so it needs a second accessor.
`SyscallAbi::directory_request` reports where the `attrlist` block is, in the
same shape and for the same reason as `io_buffer`: it takes no `TraceMemory`, so
it adds no callback loop, and the block's contents are read and judged by the
caller **after** the descriptor fence rather than during decode. That ordering is
the point of the seam existing at all. Validating the attribute set inside
`decode_entry` put the refusal *before* the fence, where it fired for descriptors
umbra does not own on registries umbra does not route, and stopped runs that
worked before. Its default **refuses** rather than answering `None`, following
`encode_stat`: an ABI that decodes a directory read without modelling its request
cannot silently skip the check.

`SyscallAbi::encode_stat` is the other half of answering it. The namespace
resolves *what* the metadata is and only the ABI knows what it looks like in
memory, so the two meet at the caller: a pure function of the metadata, no
registers and no stopped task, which is what lets the caller hold it until after
resolution. It must describe the **logical** object -- a logical symlink is a
symlink with its target's length, never the placeholder a shadow stores for it
-- and must fail rather than approximate a kind or mode its layout cannot
represent. Its default refuses, so a backend with no native stat layout cannot
be mistaken for one that has it.

`LaunchPolicy` carries two fields a backend must honour together or refuse:
`interpose`, which loads umbra's userspace-routing library into the target image
before its first instruction, and `descriptor_limit`, which fences
`RLIMIT_NOFILE` -- soft *and* hard -- before the final exec so the kernel's
descriptor range and the interposer's virtual one cannot overlap for the
lifetime of the tracee or any descendant. A backend that cannot do both must
refuse the launch: an interposed tracee whose descriptors are not fenced can be
handed a kernel descriptor number that already names something else, which is a
wrong-object read rather than a refusal.
<!-- /memoria:section -->

## Filesystem metadata ABI boundary

`SyscallAbi::encode_filesystem_metadata` encodes namespace metadata for the
target ABI. The provider proxy carries this typed request and bounds its
response. `TraceBackend::copyout_memory` is the syscall-result write path:
an inaccessible output produces EFAULT, while provider or task failures remain
fatal. It is distinct from debugger memory writes used to install code or
rewrite a stopped call. The default refuses with `UnsupportedCapability`;
backends serving filesystem metadata must explicitly supply protection-respecting
copyout. The Darwin backend uses Mach
writes so read-only pages are not made writable by debugger behavior.

`TraceBackend::copyout_read` carries a routed sequential read's bytes. It
respects protections in the same way, and its typed `ReadCopy` answer says where
the copy ended: complete, refused by a page after a known number of bytes, already
unmapped with nothing written, or the task has gone. The supervisor needs that count
for the file position, so it is never read out of an error's text. The default does
one `copyout_memory`.
Routed positional reads use the same checked copy. The reserved seek and
pread requests use opcodes 9 and 10. Only pread has an output buffer; its
fourth argument is the explicit signed file offset. The supervisor handles
logical descriptor paths, mappings placed by Umbra, `dup` and
`dup2` with opcodes 11 through 14. A routed `dup2` targeting a number below
the fence reserves that kernel slot and adds a process-local binding. Opcodes 17
through 28 carry the other descriptor calls: positional and vector transfers,
`ftruncate`, status flags, `F_DUPFD`, syncs, times and the table of low numbers
that a new image asks for. A vector call names its part list, and the
supervisor reads the list and the parts. Opcodes 29 through 31 lend a file to map,
report the end of a mapping or a sync, and begin a sync of a mapped range.
`TraceBackend::map_host` takes the stopped task and a `MapRequest`. `Lend` gives the
task a port for a local file, and from then on only the calling thread of that process may run the program's code until
`End`. `Shown` does the same for a sync and answers which parts of the named files the
range shows. `Check` takes the kernel's answer for a form on an empty file, a fixed address in that task included; without a file it gives only what is not valid for any file. `Place`
maps for a program that has no descriptor number free. `Move` puts a local copy into
every shared mapping of an unchanged host file, in all live tasks, or fails; private
mappings stay. A child that has not run yet, or a program inside a loan, follows later. The default refuses.

Bounded event polling uses the `bounded-event-poll-v1` platform capability.
`EventPoll::Idle` is a quiet interval, not a trace event or a process exit. The
provider accepts 1 through 100000 microseconds per poll; the proxy also caps the
wait at a quarter of the registry request timeout. Legacy `NextEvent`/`Event`
messages keep their encoding and behavior. The supervisor requires the new
capability before launch. Unsupported providers fail explicitly.

## Native descriptor inspection

`TraceControl::inspect_descriptor` queries a descriptor while its syscall owner
and sibling threads remain stopped. Providers return `DescriptorInspection`
without a path; unsupported controls return `UnsupportedCapability`. The RPC
forwards this typed result and rejects an unexpected response variant. Logical
provenance and agreement between records remain supervisor responsibilities.

`TraceControl::kernel_descriptors` lists the kernel descriptor numbers in a
stopped image. The supervisor uses the list to check that low `dup2` aliases
closed at exec or spawn, and to drop an `F_DUPFD` copy whose number the new image does
not have. A failed query stops the run.
