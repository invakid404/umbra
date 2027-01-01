//! Synchronous, platform-independent tracing and syscall ABI contracts.
//!
//! Shared value types belong to [`umbra_core`]. Native bindings, enforcement,
//! descendant capture, and instruction repair belong to backend crates. None of
//! these traits requires `Send`: construct thread-affine backends on the dedicated
//! debug-control thread, and require `+ Send` only at actual thread boundaries.
//!
//! A provider factory supplies [`PlatformSession`] with control and ABI objects
//! negotiated for the same session and architecture. Constructors are outside the
//! runtime trait surface. Consumers of control should use `T: TraceControl + ?Sized`
//! when they also need tracing methods, without relying on trait-object upcasting.
//!
//! All runtime contracts are dyn-compatible:
//!
//! ```
//! use umbra_platform::{SyscallAbi, TraceBackend, TraceControl, TraceMemory};
//!
//! fn accept_contracts(
//!     _: &mut dyn TraceBackend,
//!     _: &mut dyn TraceControl,
//!     _: &dyn SyscallAbi,
//!     _: &mut dyn TraceMemory,
//! ) {}
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod admission;
pub mod dirents;

/// Darwin interposer trap number shared by the ABI and the supervisor.
pub const INTERPOSE_TRAP: u64 = 0x554d_4252;
/// Shared-lock operation handled on the supervisor open description.
pub const INTERPOSE_FLOCK: u64 = 8;
/// Routed seek: descriptor, signed displacement, signed origin.
pub const INTERPOSE_SEEK: u64 = 9;
/// Routed positional read: descriptor, buffer, length, signed offset.
pub const INTERPOSE_PREAD: u64 = 10;
/// Darwin F_GETPATH: descriptor and caller's MAXPATHLEN buffer.
pub const INTERPOSE_GETPATH: u64 = 11;
/// Map a routed file for a program with no free descriptor: x1 descriptor, x2 the
/// address of `mmap`'s other five arguments, as 64-bit words.
pub const INTERPOSE_PLACE_MAP: u64 = 12;
/// Duplicate a routed descriptor onto the lowest free virtual number.
pub const INTERPOSE_DUP: u64 = 13;
/// Replace a descriptor with another reference to a routed open description.
pub const INTERPOSE_DUP2: u64 = 14;
/// Change a routed low alias close-on-exec flag.
pub const INTERPOSE_SETFD: u64 = 16;
/// `pwrite`: x1 descriptor, x2 buffer, x3 count, x4 offset.
pub const INTERPOSE_PWRITE: u64 = 17;
/// `writev`: x1 descriptor, x2 part list, x3 part count.
pub const INTERPOSE_WRITEV: u64 = 18;
/// `ftruncate`: x1 descriptor, x2 length.
pub const INTERPOSE_FTRUNCATE: u64 = 19;
/// `fcntl(F_GETFL)`: x1 descriptor.
pub const INTERPOSE_GETFL: u64 = 20;
/// `fcntl(F_SETFL)`: x1 descriptor, x2 flags.
pub const INTERPOSE_SETFL: u64 = 21;
/// `fcntl(F_DUPFD)` and `F_DUPFD_CLOEXEC`: x1 descriptor, x2 the low number that
/// the library has reserved for the copy, x3 whether it closes on exec.
pub const INTERPOSE_DUPFD: u64 = 22;
/// `fsync`, `fdatasync` and `fcntl(F_FULLFSYNC)`: x1 descriptor, x2 whether only
/// the data is asked for.
pub const INTERPOSE_SYNC: u64 = 23;
/// `futimes`, `futimens` and `fsetattrlist` with times: x1 descriptor, x2 the other
/// four arguments of `fsetattrlist`, as 64-bit words.
pub const INTERPOSE_SETTIMES: u64 = 24;
/// Fill the table of low numbers that a new image starts with: x1 buffer, x2 size.
pub const INTERPOSE_ALIASES: u64 = 25;
/// `pwritev`: as [`INTERPOSE_WRITEV`], with the offset in x4.
pub const INTERPOSE_PWRITEV: u64 = 26;
/// `readv`: x1 descriptor, x2 part list, x3 part count.
pub const INTERPOSE_READV: u64 = 27;
/// `preadv`: as [`INTERPOSE_READV`], with the offset in x4.
pub const INTERPOSE_PREADV: u64 = 28;
/// Lend the caller a routed file to map: x1 and x2 as in [`INTERPOSE_PLACE_MAP`].
/// x3 is 1 for the second loan of one `mmap`. Answers the name of a send right for the
/// file, or 0 to ask for a private copy.
pub const INTERPOSE_LEND_MAP: u64 = 29;
/// The `mmap` (x3 is 1) or the `msync` (x3 is 0) of a loan is over: x1 a routed descriptor
/// number, x2 whether it worked. Answers 1 if the caller must drop the mapping and lend
/// again, because the run has changed the file since the loan.
pub const INTERPOSE_END_MAP: u64 = 30;
/// An `msync` starts: x1 a routed descriptor number, x2 address, x3 length.
pub const INTERPOSE_SYNC_MAP: u64 = 31;
pub mod shutdown;

pub use umbra_core::{
    BytePath, EmulatedResult, FsOp, IoBuffer, LaunchSpec, MappedFile, PlatformCapabilities,
    PreparedRewrite, ProcessHandle, QuiescedTree, RegisterSet, Result, ResumeCommand, TaskId,
    TerminationPolicy, ThreadId, TraceEvent,
};

/// What the mapping of a routed file asks from the platform.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum MapRequest {
    /// Give the stopped thread a send right for the file. Until `End`, only that
    /// thread runs the program's code in its process. Answers the right's name.
    Lend {
        /// The thread that will map it.
        thread: ThreadId,
        /// The file.
        file: MappedFile,
    },
    /// Which of these files does the range show? Until `End` no other thread runs the
    /// program's code in its process.
    /// Answers three words for each range found: the file's position in the list, and
    /// the first and last-plus-one byte of the file.
    Shown {
        /// The thread in its `msync`.
        thread: ThreadId,
        /// The files asked about.
        files: Vec<BytePath>,
        /// Start of the range.
        address: u64,
        /// Its length.
        length: u64,
    },
    /// The thread reported. Its process runs freely again.
    End,
    /// Would the kernel take these arguments? Answers an errno or 0.
    Check {
        /// The file. `None`: only what is not valid for any file.
        file: Option<MappedFile>,
        /// As in `Place`.
        form: [u64; 5],
    },
    /// Map the file here and share the range into the program, which has no free
    /// descriptor. Answers an errno, or 0 and the address.
    Place {
        /// The file.
        file: MappedFile,
        /// Address, length, protection, flags and offset, as in `mmap`.
        form: [u64; 5],
    },
    /// Replace every shared mapping of `host`, in every process of the run, by `view`, which
    /// this creates with the bytes `host` has while all of them are held.
    Move {
        /// The unchanged base file.
        host: MappedFile,
        /// Absolute name of the view to create.
        view: BytePath,
    },
}

/// Where the copy of a routed sequential read's bytes ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ReadCopy {
    /// Every byte was written.
    Complete,
    /// A page refused the write after `copied` bytes. Nothing was written at or
    /// past that page.
    Fault {
        /// Bytes written before the page.
        copied: u64,
    },
    /// The destination already had an unmapped page. Nothing was written.
    Unmapped,
    /// The task or its image has gone, so no answer can reach the call.
    Exited,
}

/// A bounded wait distinguishes a real trace event from a quiet interval.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum EventPoll {
    /// A real event, retaining its original ordering and identity.
    Event(TraceEvent),
    /// No event arrived during the requested interval.
    Idle,
}

/// Owns the tracing transport and process-tree interception boundary.
///
/// Implementations capture descendants before their first mutation, re-arm tracing
/// after exec, and own sandbox installation, signal forwarding, and instruction
/// repair. Failure must never permit an uncontrolled host-filesystem mutation.
pub trait TraceBackend {
    /// Adopt stdio for the next root launch. Unsupported backends reject it
    /// before any tracee is spawned; ownership is dropped on rejection.
    #[cfg(unix)]
    fn adopt_stdio(&mut self, _stdio: umbra_core::launch_stdio::LaunchStdio) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.stdio",
            "launch-scoped stdio is unsupported",
        ))
    }
    /// Launch under tracing, with enforcement and inherited-fd sanitation installed
    /// before unrestricted execution. Apply the policy in `spec` before resuming.
    fn launch(&mut self, spec: LaunchSpec) -> Result<ProcessHandle>;

    /// Report normalized syscall entry/exit and child/fork/exec/exit notifications.
    ///
    /// Platform-specific return registers must become normalized syscall outcomes.
    /// This legacy wait may block until an event arrives. Supervisors use
    /// `poll_event` to service maintenance during quiet intervals.
    fn next_event(&mut self) -> Result<TraceEvent>;

    /// Bound event waiting by the requested interval, preserving queued state.
    /// Scheduling and backend timer granularity can exceed the requested interval;
    /// the provider request deadline remains the fail-closed outer bound.
    fn poll_event(&mut self, max_wait: std::time::Duration) -> Result<EventPoll>;

    /// Serve one step of mapping a routed file in a stopped task; see
    /// [`MapRequest`] for each answer. An error leaves the task stopped for teardown.
    fn map_host(&mut self, _task: TaskId, _request: MapRequest) -> Result<Vec<u64>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "mmap",
            "platform cannot share a host mapping",
        ))
    }

    /// Read exactly `out.len()` bytes from a stopped task, or return an error.
    /// Check address/length bounds and preserve bytes without UTF-8 conversion.
    fn read_memory(&mut self, task: TaskId, address: u64, out: &mut [u8]) -> Result<()>;

    /// Write bytes to a stopped task after validating address/length bounds.
    /// An error must leave the task stopped; it need not imply an atomic write.
    fn write_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()>;
    /// Copy a syscall result respecting target memory protections.
    /// Inaccessible output is EFAULT; transport or task failures remain fatal.
    fn copyout_memory(&mut self, _task: TaskId, _address: u64, _bytes: &[u8]) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "trace.copyout_memory",
            "this backend has no protection-respecting syscall copyout",
        ))
    }

    /// Copy a routed sequential read's bytes, respecting target memory
    /// protections, and say where the copy ended. Each page is written at most
    /// once. Transport failures remain fatal.
    fn copyout_read(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<ReadCopy> {
        self.copyout_memory(task, address, bytes)
            .map(|()| ReadCopy::Complete)
    }

    /// Read bounded, architecture-tagged registers from a stopped thread.
    fn registers(&mut self, thread: ThreadId) -> Result<RegisterSet>;

    /// Set registers on a stopped thread, rejecting unsupported architectures.
    fn set_registers(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<()>;

    /// Resume according to the requested disposition and signal policy.
    fn resume(&mut self, command: ResumeCommand) -> Result<()>;

    /// Stage spawn starting directories while the issuing thread stays stopped.
    /// Supports local development without interposition and routed NFS runs.
    fn prepare_spawn_directories(&mut self, _: umbra_core::SpawnDirectories) -> Result<()> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.spawn",
            "spawn unsupported action CHDIR",
        ))
    }
}

/// Read-only memory access bound by an adapter to the stopped task being decoded.
///
/// The ABI does not need the task identity or tracing implementation. The adapter
/// must not outlive the stop that makes its memory reads valid. Over IPC, owned
/// reply bytes are copied into `out`; no Rust references or OS pointers cross it.
pub trait TraceMemory {
    /// Fill `out` with exactly the requested bytes, or return an error.
    /// Validate pointer arithmetic and length bounds, preserving non-UTF-8 paths.
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()>;
}

/// Decode and modify the negotiated syscall ABI without owning tracing transport.
pub trait SyscallAbi {
    /// Decode an entry, using task-bound memory for bounded pointer reads.
    ///
    /// `None` means a positively classified non-filesystem operation, never an
    /// unknown syscall. Unclassified potential mutations and unsupported
    /// architectures must return a structured unsupported or denied error.
    fn decode_entry(
        &self,
        regs: &RegisterSet,
        memory: &mut dyn TraceMemory,
    ) -> Result<Option<FsOp>>;

    /// Report the tracee memory buffer this entry's data transfer names, if any.
    ///
    /// `None` is the answer for every operation that transfers no bytes through a
    /// caller-supplied buffer. For [`FsOp::Read`] and [`FsOp::Write`], the binding
    /// must agree with the decoded byte count. Metadata and directory operations
    /// also use this seam for their output buffers, whose bounds follow the
    /// negotiated ABI and request. A disagreement can write past the binding.
    ///
    /// This is a second method rather than a field on [`FsOp`] because `FsOp` is
    /// deliberately ABI-independent -- it says how *many* bytes move, never
    /// *where* -- and only the ABI can read an address out of a register set. It
    /// takes no [`TraceMemory`]: the address is in the registers, so answering
    /// costs no round trip to the stopped task.
    ///
    /// The default refuses nothing and reports nothing, so a backend that
    /// services no data transfers needs no implementation and cannot be mistaken
    /// for one that does: a consumer that needs a buffer and gets `None` fails
    /// with its own diagnosis rather than reading address zero.
    fn io_buffer(&self, _regs: &RegisterSet) -> Result<Option<IoBuffer>> {
        Ok(None)
    }

    /// Encode logical metadata as this ABI's native `stat` image.
    ///
    /// The namespace resolves *what* the answer is and only the ABI knows what
    /// it looks like in memory, so the two halves meet here. It is a pure
    /// function of the metadata -- no registers, no tracee memory, no stop --
    /// which is what lets the caller hold it until after the namespace has
    /// resolved the operation.
    ///
    /// The encoding must describe the **logical** object: a logical symlink is
    /// reported as a symlink with its target's length, never as the placeholder
    /// file a shadow stores for it. A kind or mode this ABI's layout cannot
    /// represent must fail rather than be approximated.
    ///
    /// The default refuses, so a backend with no native stat layout cannot be
    /// mistaken for one that has it -- a consumer that needs an image and gets
    /// this refusal fails with its own diagnosis instead of writing zeroes into
    /// a tracee's buffer.
    fn encode_stat(&self, _stat: &umbra_core::BlobStat) -> Result<Vec<u8>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "abi.encode_stat",
            "this ABI has no native stat layout",
        ))
    }

    /// Encode filesystem metadata with checked numeric and string bounds.
    fn encode_filesystem_metadata(
        &self,
        _metadata: &umbra_core::FilesystemMetadata,
    ) -> Result<Vec<u8>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "abi.encode_filesystem_metadata",
            "this ABI has no filesystem metadata layout",
        ))
    }

    /// Where the stopped syscall's *attribute request* block lives, for a call
    /// whose reply layout the caller declares rather than the kernel fixing.
    ///
    /// **This exists so the refusal it feeds can happen after the descriptor
    /// fence, and that ordering was bought with a measured regression.**
    /// `getattrlistbulk` carries a `struct attrlist` whose bitmap *is* the
    /// layout of the reply, so a set the ABI cannot encode has to be refused --
    /// but refusing it inside [`SyscallAbi::decode_entry`] refuses it for every
    /// descriptor in the process, including ones umbra does not own, on runs
    /// that have no virtual descriptors at all. Reporting the block's location
    /// instead lets the caller apply its own descriptor test first and read the
    /// block only for a descriptor it owns.
    ///
    /// Like [`SyscallAbi::io_buffer`] this takes no [`TraceMemory`]: the address
    /// is in the registers, so answering costs no round trip to the stopped
    /// task. The caller reads and interprets the block itself.
    ///
    /// **The default refuses, and it used to report nothing.** That mattered,
    /// because this is a validation path: the caller maps "no block" to "nothing
    /// to check" and serves the request, so an ABI that decoded a directory read
    /// and did not implement this would hand the tracee umbra's own record
    /// layout for whatever bitmap it actually asked for -- a silently wrong
    /// buffer, arrived at by omission.
    ///
    /// The permissive default was justified as "the honest answer for an ABI
    /// whose intercepted calls all have kernel-fixed reply layouts". An ABI that
    /// produces `FsOp::ReadDir` is by construction not such an ABI, so the
    /// justification did not cover the one case that could reach it.
    ///
    /// This is [`SyscallAbi::encode_stat`]'s reasoning applied to the same
    /// shape: a backend with no attribute-request model cannot be mistaken for
    /// one that has it, and a consumer that needs the block and gets this
    /// refusal fails with its own diagnosis instead of encoding a layout nobody
    /// asked for. It costs an ABI that services no directory reads nothing --
    /// the caller only asks for a `ReadDir`, which such an ABI never produces.
    fn directory_request(&self, _regs: &RegisterSet) -> Result<Option<IoBuffer>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "abi.directory_request",
            "this ABI has no attribute-request block, so it cannot service a directory read",
        ))
    }

    /// Apply an already prepared rewrite to registers for this ABI.
    fn apply_rewrite(&self, regs: &mut RegisterSet, rewrite: &PreparedRewrite) -> Result<()>;

    /// Encode the normalized emulated result using this ABI's return conventions.
    fn emulate_result(&self, regs: &mut RegisterSet, result: &EmulatedResult) -> Result<()>;
}

/// Process-tree lifecycle operations required for checkpointing and safe shutdown.
pub trait TraceControl: TraceBackend {
    /// Kernel descriptor numbers in the stopped image.
    fn kernel_descriptors(&mut self, _task: TaskId) -> Result<Vec<i32>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.kernel_descriptors",
            "backend cannot list kernel descriptors",
        ))
    }

    /// Inspect a descriptor while its owning thread and siblings remain stopped.
    /// The provider verifies ownership of the stop; no pathname is returned.
    fn inspect_descriptor(
        &mut self,
        _thread: ThreadId,
        _descriptor: umbra_core::TracedFd,
    ) -> Result<umbra_core::DescriptorInspection> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.inspect_descriptor",
            "backend cannot inspect native descriptors",
        ))
    }

    /// Prepare local host operands in task-owned scratch without namespace work.
    fn prepare_local_host(
        &mut self,
        _thread: ThreadId,
        _operation: umbra_core::PhysicalOperation,
    ) -> Result<PreparedRewrite> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.prepare_local_host",
            "backend cannot prepare local host operands",
        ))
    }
    /// Copy the current mount table before namespace binding.
    fn mount_table(&mut self) -> Result<Vec<umbra_core::special_mount::Mount>> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.mount_table",
            "backend does not expose a mount table",
        ))
    }
    /// Freeze acquisitions and begin terminal provider closure. Default refusal
    /// prevents legacy controls from silently manufacturing an empty proof.
    fn begin_shutdown(&mut self, _nonce: umbra_core::shutdown::Nonce) -> Result<shutdown::Start> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.shutdown",
            "backend does not implement shutdown ledger",
        ))
    }

    /// Report only capabilities qualified on the actual OS/architecture setup.
    fn capabilities(&self) -> PlatformCapabilities;

    /// Reject new children/mutations and stop the entire tree at known transaction
    /// boundaries. Return only once that quiescence has been established.
    fn quiesce(&mut self, process: ProcessHandle) -> Result<QuiescedTree>;

    /// Terminate the supervised tree according to policy while retaining enforcement.
    /// Controller loss must keep tracees stopped or terminate them safely.
    fn terminate(&mut self, process: ProcessHandle, policy: TerminationPolicy) -> Result<()>;

    /// Prepare an executable path rewrite for a stopped thread's current syscall.
    ///
    /// The namespace has already journaled preparation and, where required, has
    /// created or copied up the target; `operation` is therefore the *prepared*
    /// operation, whose flags may differ from the ones the tracee issued. The
    /// backend allocates bounded scratch memory in the tracee, validates the path
    /// operand slots for this ABI, and returns the argument and memory writes that
    /// would redirect the call. It performs none of those writes and resumes
    /// nothing: this is a plan, not an applied rewrite.
    ///
    /// Reject multi-path operations and operand slots the backend cannot address.
    /// The default refuses, so a backend without a qualified scratch mechanism
    /// cannot be mistaken for one that has it.
    fn prepare_rewrite(
        &mut self,
        _thread: ThreadId,
        _path: &BytePath,
        _operation: FsOp,
    ) -> Result<PreparedRewrite> {
        Err(umbra_core::UmbraError::new(
            umbra_core::ErrorKind::UnsupportedCapability,
            "platform.prepare_rewrite",
            "backend cannot prepare syscall path rewrites",
        ))
    }
}

/// Paired objects returned by a platform factory after session/ABI negotiation.
///
/// The factory must bind both objects to the same provider session; this container
/// alone cannot validate that relationship. Native constructors and provider
/// connection establishment live outside the runtime traits.
pub struct PlatformSession {
    /// Control.
    pub control: Box<dyn TraceControl>,
    /// Abi.
    pub abi: Box<dyn SyscallAbi>,
}

const _: Option<&dyn TraceBackend> = None;
const _: Option<&dyn TraceControl> = None;
const _: Option<&dyn SyscallAbi> = None;
const _: Option<&dyn TraceMemory> = None;

/// Versioned provider protocol, server harness and trait proxies.
#[cfg(unix)]
pub mod provider;

#[cfg(test)]
mod copyout_tests {
    use super::*;

    #[derive(Default)]
    struct DebuggerOnly {
        writes: usize,
    }

    impl TraceBackend for DebuggerOnly {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            unreachable!()
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            unreachable!()
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<crate::EventPoll> {
            unreachable!()
        }
        fn read_memory(&mut self, _: TaskId, _: u64, _: &mut [u8]) -> Result<()> {
            unreachable!()
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            self.writes += 1;
            Ok(())
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            unreachable!()
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            unreachable!()
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            unreachable!()
        }
    }

    #[test]
    fn default_copyout_refuses_without_debugger_write() {
        let mut backend = DebuggerOnly::default();
        let task = TaskId(umbra_core::TaskIdentity {
            native_id: 1,
            generation: 1,
        });
        // Establish that debugger writes work, but cannot confer copyout support.
        backend.write_memory(task, 0x1000, &[7]).unwrap();
        assert_eq!(backend.writes, 1);
        let error = backend.copyout_memory(task, 0x1000, &[9]).unwrap_err();
        assert_eq!(error.kind, umbra_core::ErrorKind::UnsupportedCapability);
        assert_eq!(error.operation, "trace.copyout_memory");
        assert_eq!(backend.writes, 1);
    }
}
