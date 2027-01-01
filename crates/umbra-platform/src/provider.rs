//! Paired platform proxy with a multiplexed ABI memory callback lane.
//! While decode waits for memory, the server services nested read-only control
//! requests. The client releases its RefCell borrow before invoking TraceMemory,
//! so a callback may read through the paired control proxy without deadlocking.
use super::*;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, rc::Rc};
use umbra_core::{
    provider::{self as wire, protocol_error, Client, Connection, Frame, ProviderDescriptor},
    ErrorKind, SandboxRequirement, UmbraError, MAX_IO_BYTES,
};

#[path = "shutdown_transport.rs"]
mod closing;

thread_local! {
    static LAUNCH_REQUEST_DEADLINE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// The original deadline while this thread synchronously dispatches Launch.
/// Backends must not retain this context for later requests or other threads.
pub fn launch_request_deadline() -> Option<std::time::Instant> {
    LAUNCH_REQUEST_DEADLINE.with(std::cell::Cell::get)
}

struct LaunchRequestDeadline {
    previous: Option<std::time::Instant>,
    _thread: std::marker::PhantomData<Rc<()>>,
}
impl LaunchRequestDeadline {
    fn enter(deadline: std::time::Instant) -> Self {
        Self {
            previous: LAUNCH_REQUEST_DEADLINE.with(|slot| slot.replace(Some(deadline))),
            _thread: std::marker::PhantomData,
        }
    }
}
impl Drop for LaunchRequestDeadline {
    fn drop(&mut self) {
        LAUNCH_REQUEST_DEADLINE.with(|slot| slot.set(self.previous));
    }
}

/// Platform control and ABI methods in protocol version 4.
/// Bounded polling is negotiated by capability; legacy messages remain supported.
#[derive(Serialize, Deserialize)]
pub enum Request {
    /// Prepare operands for a local host operation.
    PrepareLocalHost {
        /// Stopped program thread.
        thread: ThreadId,
        /// Original operation and resolved operands.
        operation: umbra_core::PhysicalOperation,
    },
    /// Capture the current platform mount table.
    MountTable,
    /// One-shot ancillary descriptor adoption; its ordered response is the ACK.
    AdoptStdio,
    /// Freeze the provider's complete resource inventory.
    BeginShutdown {
        /// Fresh client request identity.
        nonce: umbra_core::shutdown::Nonce,
    },
    /// Retrieve progress or the final ledger after owner destruction.
    PollShutdown {
        /// Accepted request identity.
        nonce: umbra_core::shutdown::Nonce,
        /// Frozen inventory generation.
        generation: u64,
        /// Bounded poll duration, at most the existing event-poll ceiling.
        max_wait_ms: u64,
    },
    /// Capabilities.
    Capabilities,
    /// Launch.
    Launch(LaunchSpec),
    /// Next event.
    NextEvent,
    /// Bounded event wait, in microseconds.
    PollEvent {
        /// Maximum wait in microseconds, from 1 through 100000.
        max_wait_us: u64,
    },
    /// Read memory.
    ReadMemory {
        /// Task.
        task: TaskId,
        /// Address.
        address: u64,
        /// Length in bytes.
        len: u32,
    },
    /// Write memory.
    WriteMemory {
        /// Task.
        task: TaskId,
        /// Address.
        address: u64,
        /// Owned bytes; no UTF-8 conversion is implied.
        bytes: Vec<u8>,
    },
    /// Registers.
    Registers(ThreadId),
    /// Syscall result copyout, respecting memory protection.
    CopyoutMemory {
        /// Stopped task.
        task: TaskId,
        /// Output address.
        address: u64,
        /// Result bytes.
        bytes: Vec<u8>,
    },
    /// Set registers.
    SetRegisters {
        /// Thread.
        thread: ThreadId,
        /// Regs.
        regs: RegisterSet,
    },
    /// Resume.
    Resume(ResumeCommand),
    /// Quiesce.
    Quiesce(ProcessHandle),
    /// Terminate.
    Terminate {
        /// Process.
        process: ProcessHandle,
        /// Policy.
        policy: TerminationPolicy,
    },
    /// Decode.
    Decode(RegisterSet),
    /// Rewrite.
    Rewrite {
        /// Regs.
        regs: RegisterSet,
        /// Rewrite.
        rewrite: PreparedRewrite,
    },
    /// Emulate.
    Emulate {
        /// Regs.
        regs: RegisterSet,
        /// Result.
        result: EmulatedResult,
    },
    /// Prepare rewrite.
    PrepareRewrite {
        /// Thread.
        thread: ThreadId,
        /// Path interpreted according to the enclosing operation and path type.
        path: BytePath,
        /// Operation.
        operation: FsOp,
    },
    /// Io buffer.
    IoBuffer(RegisterSet),
    /// Directory request block.
    DirectoryRequest(RegisterSet),
    /// Encode stat.
    EncodeStat(umbra_core::BlobStat),
    /// Encode logical filesystem metadata.
    EncodeFilesystemMetadata(umbra_core::FilesystemMetadata),
    /// List kernel descriptor numbers in the stopped image.
    KernelDescriptors(TaskId),
    /// Path-free identity inspection in the current stopped owner.
    InspectDescriptor {
        /// Current stopped thread.
        thread: ThreadId,
        /// Native descriptor number.
        descriptor: umbra_core::TracedFd,
    },
    /// Stage starting directories for local development without interposition
    /// or routed NFS runs. The caller stays stopped.
    PrepareSpawnDirectories(umbra_core::SpawnDirectories),
    /// One step of a routed file's `mmap`, `msync` or move.
    MapHost(TaskId, super::MapRequest),
    /// A routed sequential read's bytes, respecting memory protection.
    CopyoutRead {
        /// Task.
        task: TaskId,
        /// Output address.
        address: u64,
        /// Result bytes.
        bytes: Vec<u8>,
    },
}
/// Owned method results, including buffers copied only after response validation.
#[derive(Serialize, Deserialize)]
pub enum Response {
    /// Copied platform mount table.
    MountTable(Vec<umbra_core::special_mount::Mount>),
    /// Frozen inventory, not a completion acknowledgment.
    ShutdownAccepted(umbra_core::shutdown::Accepted),
    /// Terminal closure progress.
    ShutdownPoll(umbra_core::shutdown::Poll),
    /// Capabilities.
    Capabilities(PlatformCapabilities),
    /// Process.
    Process(ProcessHandle),
    /// Event.
    Event(TraceEvent),
    /// Bounded event outcome.
    EventPoll(EventPoll),
    /// Bytes.
    Bytes(Vec<u8>),
    /// Registers.
    Registers(RegisterSet),
    /// Unit.
    Unit,
    /// Quiesced.
    Quiesced(QuiescedTree),
    /// Decoded.
    Decoded(Option<FsOp>),
    /// Io buffer.
    IoBuffer(Option<umbra_core::IoBuffer>),
    /// Directory request block.
    DirectoryRequest(Option<umbra_core::IoBuffer>),
    /// Encoded stat.
    ///
    /// Distinct from [`Response::Bytes`], which is a memory read's reply: these
    /// bytes are an ABI encoding of metadata and were never in the tracee, and
    /// a shared variant would let one answer the other's request.
    EncodedStat(Vec<u8>),
    /// Encoded filesystem metadata, distinct from file-stat and memory replies.
    EncodedFilesystemMetadata(Vec<u8>),
    /// Prepared.
    Prepared(PreparedRewrite),
    /// Path-free descriptor observation.
    DescriptorInspection(umbra_core::DescriptorInspection),
    /// Kernel descriptor numbers.
    KernelDescriptors(Vec<i32>),
    /// The words that answer a `MapHost`: a right's name, an errno, an address or ranges.
    HostMap(Vec<u64>),
    /// Where a routed read's copy ended.
    ReadCopy(super::ReadCopy),
}
/// Callback bound to the stopped task by the caller's TraceMemory adapter.
#[derive(Serialize, Deserialize)]
pub struct MemoryRead {
    /// Address.
    pub address: u64,
    /// Length in bytes.
    pub len: u32,
}
struct Control {
    client: Rc<RefCell<Client>>,
    capabilities: PlatformCapabilities,
    timeout_ms: u64,
    managed: Option<Box<dyn ManagedCleanup>>,
}

/// Independent cleanup-owner control; implementations retain the original
/// cross-process ticket and validate actual provider-parent collection receipts.
pub trait ManagedCleanup {
    /// Exact successful parent-wait receipt, absent until collection is proven.
    fn provider_receipt(&self) -> Option<umbra_core::managed::ProviderReceipt> {
        None
    }
    /// Publish Start on every required route before any cleanup operation.
    /// Return the local representation of the committed absolute deadline.
    fn start(&mut self) -> Result<std::time::Instant>;
    /// Record a sticky protocol failure without renewing the original ticket.
    fn failed(&mut self, error: &umbra_core::UmbraError);
    /// Obtain the cleanup owner's actual parent wait receipt under that ticket.
    fn collect_provider(&mut self) -> Result<std::time::Duration>;
    /// Publish failed Start on drop or unwind using only independent routes.
    fn abandon(&mut self);
}

impl Drop for Control {
    fn drop(&mut self) {
        if let Some(owner) = self.managed.as_mut() {
            owner.abandon();
        }
    }
}

/// Attach the worker to a handshaken provider whose child belongs to the
/// cleanup-owner process. Registration and capability agreement are validated
/// before this function; unsupported ownership is refused before launch.
pub fn attach_managed(
    mut client: Client,
    timeout_ms: u64,
    mut managed: Box<dyn ManagedCleanup>,
) -> Result<PlatformSession> {
    let negotiation = (|| {
        if client.owns_provider()
            || client.welcome.role != "platform"
            || !client
                .welcome
                .capabilities
                .contains(umbra_core::shutdown::CAPABILITY)
        {
            return Err(protocol_error("invalid managed platform handoff"));
        }
        match client.call(&Request::Capabilities)? {
            Response::Capabilities(value) => Ok(value),
            _ => Err(protocol_error("platform.capabilities response")),
        }
    })();
    let capabilities = match negotiation {
        Ok(capabilities) => capabilities,
        Err(error) => {
            managed.failed(&error);
            return Err(error);
        }
    };
    let client = Rc::new(RefCell::new(client));
    Ok(PlatformSession {
        control: Box::new(Control {
            client: client.clone(),
            capabilities,
            timeout_ms,
            managed: Some(managed),
        }),
        abi: Box::new(Abi { client }),
    })
}

/// Adopt worker stdio on the already handed-off managed provider connection.
pub fn attach_managed_with_stdio(
    mut client: Client,
    timeout_ms: u64,
    mut managed: Box<dyn ManagedCleanup>,
    stdio: umbra_core::launch_stdio::LaunchStdio,
) -> Result<PlatformSession> {
    if client.owns_provider()
        || client.welcome.role != "platform"
        || !client
            .welcome
            .capabilities
            .contains(umbra_core::launch_stdio::CAPABILITY)
        || !client
            .welcome
            .capabilities
            .contains(umbra_core::shutdown::CAPABILITY)
    {
        let error = protocol_error("managed stdio handoff lacks ownership or capabilities");
        managed.failed(&error);
        return Err(error);
    }
    let result = client
        .call_with_stdio(&Request::AdoptStdio, stdio)
        .and_then(unit);
    if let Err(error) = result {
        managed.failed(&error);
        return Err(error);
    }
    attach_managed(client, timeout_ms, managed)
}
struct Abi {
    client: Rc<RefCell<Client>>,
}

/// Negotiate both proxies on one provider session; no architecture-based backend selection.
pub fn connect(descriptor: &ProviderDescriptor, timeout_ms: u64) -> Result<PlatformSession> {
    connect_inner(descriptor, timeout_ms, None)
}

/// Connect with owned root stdio; only the platform role receives these handles.
pub fn connect_with_stdio(
    descriptor: &ProviderDescriptor,
    timeout_ms: u64,
    stdio: umbra_core::launch_stdio::LaunchStdio,
) -> Result<PlatformSession> {
    connect_inner(descriptor, timeout_ms, Some(stdio))
}

fn connect_inner(
    descriptor: &ProviderDescriptor,
    timeout_ms: u64,
    stdio: Option<umbra_core::launch_stdio::LaunchStdio>,
) -> Result<PlatformSession> {
    descriptor.validate("platform")?;
    let mut descriptor = descriptor.clone();
    descriptor
        .capabilities
        .insert(umbra_core::shutdown::CAPABILITY.into());
    if stdio.is_some() {
        descriptor
            .capabilities
            .insert(umbra_core::launch_stdio::CAPABILITY.into());
    }
    let mut client = Client::connect(&descriptor, timeout_ms)?;
    if let Some(stdio) = stdio {
        unit(client.call_with_stdio(&Request::AdoptStdio, stdio)?)?;
    }
    let capabilities = match client.call(&Request::Capabilities)? {
        Response::Capabilities(v) => v,
        _ => return Err(protocol_error("platform.capabilities response")),
    };
    let client = Rc::new(RefCell::new(client));
    Ok(PlatformSession {
        control: Box::new(Control {
            client: client.clone(),
            capabilities,
            timeout_ms,
            managed: None,
        }),
        abi: Box::new(Abi { client }),
    })
}
fn call(client: &RefCell<Client>, request: &Request) -> Result<Response> {
    #[cfg(feature = "spec-trace")]
    let _trace = trace_request(request);
    client
        .try_borrow_mut()
        .map_err(|_| protocol_error("concurrent platform request"))?
        .call(request)
}
#[cfg(feature = "spec-trace")]
fn trace_request(request: &Request) -> umbra_spec_trace::context::Guard {
    let class = match request {
        Request::Decode(_) => "Decode",
        Request::ReadMemory { .. } => "ReadMemory",
        Request::Launch(_) => "Launch",
        Request::NextEvent | Request::PollEvent { .. } => "Poll",
        Request::Registers(_) => "Registers",
        Request::Capabilities => "Capabilities",
        _ => "Other",
    };
    let peer = if umbra_spec_trace::context::get("peer") == "PlatformServerThread" {
        "PlatformServerThread"
    } else if class == "Decode" {
        "ABIClient"
    } else {
        "ControlClient"
    };
    umbra_spec_trace::context::enter(
        umbra_spec_trace::json!({"class": class, "operation": class, "peer": peer})
            .as_object()
            .unwrap()
            .clone(),
    )
}
fn bounds(address: u64, len: usize) -> Result<()> {
    if len > MAX_IO_BYTES || address.checked_add(len as u64).is_none() {
        return Err(protocol_error("platform memory bounds"));
    }
    Ok(())
}
fn unit(response: Response) -> Result<()> {
    match response {
        Response::Unit => Ok(()),
        _ => Err(protocol_error("platform unit response")),
    }
}
impl TraceBackend for Control {
    fn launch(&mut self, spec: LaunchSpec) -> Result<ProcessHandle> {
        require_bounded_poll(&self.capabilities)?;
        match call(&self.client, &Request::Launch(spec))? {
            Response::Process(v) => Ok(v),
            _ => Err(protocol_error("platform.launch response")),
        }
    }
    fn poll_event(&mut self, max_wait: std::time::Duration) -> Result<EventPoll> {
        if !self
            .capabilities
            .capabilities
            .contains(umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1)
        {
            return Err(protocol_error("platform lacks bounded-event-poll-v1"));
        }
        let transport_us = self
            .timeout_ms
            .checked_mul(1000)
            .ok_or_else(|| protocol_error("poll timeout overflow"))?
            / 4;
        let micros = max_wait
            .as_micros()
            .min(100_000)
            .min(u128::from(transport_us));
        let max_wait_us =
            u64::try_from(micros).map_err(|_| protocol_error("poll timeout overflow"))?;
        validate_poll_wait(max_wait_us)?;
        match call(&self.client, &Request::PollEvent { max_wait_us })? {
            Response::EventPoll(outcome) => Ok(outcome),
            _ => Err(protocol_error("platform.poll_event response")),
        }
    }
    fn next_event(&mut self) -> Result<TraceEvent> {
        match call(&self.client, &Request::NextEvent)? {
            Response::Event(v) => Ok(v),
            _ => Err(protocol_error("platform.event response")),
        }
    }
    fn read_memory(&mut self, task: TaskId, address: u64, out: &mut [u8]) -> Result<()> {
        #[cfg(feature = "spec-trace")]
        let _memory_context = umbra_spec_trace::context::enter(
            umbra_spec_trace::json!({"peer": "ControlClient"})
                .as_object()
                .unwrap()
                .clone(),
        );
        #[cfg(feature = "spec-trace")]
        let memory_id = self
            .client
            .try_borrow()
            .ok()
            .map(|client| client.trace_next_id());
        umbra_core::spec_event!("routed-request.MemorySend", {
            "connection": umbra_spec_trace::context::get("connection"),
            "memory_id": memory_id,
            "outer_id": umbra_spec_trace::context::get("outer_id"),
            "token": umbra_spec_trace::context::get("callback_token"),
            "task": task, "address": address, "bytes": out.len()
        });
        #[cfg(feature = "spec-trace")]
        let mut validation_failure = true;
        #[cfg(feature = "spec-trace")]
        let mut actual_length = None;
        let result = (|| {
            bounds(address, out.len())?;
            #[cfg(feature = "spec-trace")]
            {
                validation_failure = false;
            }
            let response = call(
                &self.client,
                &Request::ReadMemory {
                    task,
                    address,
                    len: out.len() as u32,
                },
            )?;
            #[cfg(feature = "spec-trace")]
            {
                validation_failure = true;
                actual_length = if let Response::Bytes(bytes) = &response {
                    Some(bytes.len())
                } else {
                    None
                };
            }
            match response {
                Response::Bytes(bytes) if bytes.len() == out.len() => {
                    out.copy_from_slice(&bytes);
                    umbra_core::spec_event!("routed-request.MemoryReceive", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "memory_id": memory_id,
                        "outer_id": umbra_spec_trace::context::get("outer_id"),
                        "token": umbra_spec_trace::context::get("callback_token"),
                        "bytes": bytes.len(), "result_kind": "ok"
                    });
                    Ok(())
                }
                _ => Err(protocol_error("platform.read_memory response")),
            }
        })();
        #[cfg(feature = "spec-trace")]
        if validation_failure {
            if let Err(error) = &result {
                umbra_core::spec_event!("routed-request.MemoryReject", {
                    "connection": umbra_spec_trace::context::get("connection"),
                    "memory_id": memory_id,
                    "token": umbra_spec_trace::context::get("callback_token"),
                    "expected_length": out.len(), "actual_length": actual_length,
                    "reason": error.to_string()
                });
            }
        }
        result
    }
    fn map_host(&mut self, task: TaskId, request: super::MapRequest) -> Result<Vec<u64>> {
        match call(&self.client, &Request::MapHost(task, request))? {
            Response::HostMap(answer) => Ok(answer),
            _ => Err(protocol_error("map host response")),
        }
    }
    fn write_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()> {
        bounds(address, bytes.len())?;
        unit(call(
            &self.client,
            &Request::WriteMemory {
                task,
                address,
                bytes: bytes.to_vec(),
            },
        )?)
    }
    fn registers(&mut self, thread: ThreadId) -> Result<RegisterSet> {
        match call(&self.client, &Request::Registers(thread))? {
            Response::Registers(v) => Ok(v),
            _ => Err(protocol_error("platform.registers response")),
        }
    }
    fn copyout_memory(&mut self, task: TaskId, address: u64, bytes: &[u8]) -> Result<()> {
        bounds(address, bytes.len())?;
        unit(call(
            &self.client,
            &Request::CopyoutMemory {
                task,
                address,
                bytes: bytes.to_vec(),
            },
        )?)
    }
    fn copyout_read(
        &mut self,
        task: TaskId,
        address: u64,
        bytes: &[u8],
    ) -> Result<super::ReadCopy> {
        bounds(address, bytes.len())?;
        match call(
            &self.client,
            &Request::CopyoutRead {
                task,
                address,
                bytes: bytes.to_vec(),
            },
        )? {
            Response::ReadCopy(copy) => Ok(copy),
            _ => Err(protocol_error("platform.copyout_read response")),
        }
    }
    fn set_registers(&mut self, thread: ThreadId, regs: &RegisterSet) -> Result<()> {
        unit(call(
            &self.client,
            &Request::SetRegisters {
                thread,
                regs: regs.clone(),
            },
        )?)
    }
    fn resume(&mut self, command: ResumeCommand) -> Result<()> {
        unit(call(&self.client, &Request::Resume(command))?)
    }
    fn prepare_spawn_directories(
        &mut self,
        directories: umbra_core::SpawnDirectories,
    ) -> Result<()> {
        unit(call(
            &self.client,
            &Request::PrepareSpawnDirectories(directories),
        )?)
    }
}
impl TraceControl for Control {
    fn kernel_descriptors(&mut self, task: TaskId) -> Result<Vec<i32>> {
        match call(&self.client, &Request::KernelDescriptors(task))? {
            Response::KernelDescriptors(list) => Ok(list),
            _ => Err(protocol_error("platform.kernel_descriptors response")),
        }
    }

    fn inspect_descriptor(
        &mut self,
        thread: ThreadId,
        descriptor: umbra_core::TracedFd,
    ) -> Result<umbra_core::DescriptorInspection> {
        match call(
            &self.client,
            &Request::InspectDescriptor { thread, descriptor },
        )? {
            Response::DescriptorInspection(inspection) => Ok(inspection),
            _ => Err(protocol_error("platform.inspect_descriptor response")),
        }
    }

    fn prepare_local_host(
        &mut self,
        thread: ThreadId,
        operation: umbra_core::PhysicalOperation,
    ) -> Result<PreparedRewrite> {
        match call(
            &self.client,
            &Request::PrepareLocalHost {
                thread,
                operation: operation.clone(),
            },
        )? {
            Response::Prepared(plan) if plan.operation == operation => Ok(plan),
            _ => Err(protocol_error("platform.prepare_local_host response")),
        }
    }
    fn mount_table(&mut self) -> Result<Vec<umbra_core::special_mount::Mount>> {
        match call(&self.client, &Request::MountTable)? {
            Response::MountTable(mounts) => Ok(mounts),
            _ => Err(protocol_error("platform.mount_table response")),
        }
    }
    fn begin_shutdown(&mut self, nonce: umbra_core::shutdown::Nonce) -> Result<shutdown::Start> {
        if Rc::strong_count(&self.client) != 1 {
            return Err(protocol_error(
                "shutdown requires exclusive platform ownership",
            ));
        }
        let mut client = self.client.borrow_mut();
        let closure = match self.managed.as_mut() {
            Some(owner) => closing::close_managed_client(&mut client, nonce, owner.as_mut()),
            None => closing::close_client(&mut client, nonce),
        };
        self.managed.take();
        Ok(shutdown::Start::Remote(closure))
    }
    fn capabilities(&self) -> PlatformCapabilities {
        self.capabilities.clone()
    }
    fn quiesce(&mut self, process: ProcessHandle) -> Result<QuiescedTree> {
        match call(&self.client, &Request::Quiesce(process))? {
            Response::Quiesced(v) => Ok(v),
            _ => Err(protocol_error("platform.quiesce response")),
        }
    }
    fn terminate(&mut self, process: ProcessHandle, policy: TerminationPolicy) -> Result<()> {
        unit(call(&self.client, &Request::Terminate { process, policy })?)
    }
    fn prepare_rewrite(
        &mut self,
        thread: ThreadId,
        path: &BytePath,
        operation: FsOp,
    ) -> Result<PreparedRewrite> {
        match call(
            &self.client,
            &Request::PrepareRewrite {
                thread,
                path: path.clone(),
                operation: operation.clone(),
            },
        )? {
            Response::Prepared(v)
                if v.operation.operation == operation
                    && v.operation.paths.as_slice()
                        == [umbra_core::PathRewrite {
                            operand: umbra_core::PathOperand::Path,
                            path: umbra_core::PhysicalPath(path.clone()),
                        }] =>
            {
                Ok(v)
            }
            _ => Err(protocol_error("platform.prepare_rewrite response")),
        }
    }
}
impl SyscallAbi for Abi {
    fn decode_entry(
        &self,
        regs: &RegisterSet,
        memory: &mut dyn TraceMemory,
    ) -> Result<Option<FsOp>> {
        #[cfg(feature = "spec-trace")]
        let _trace = trace_request(&Request::Decode(regs.clone()));
        umbra_core::spec_event!("routed-request.DecodeStart", {
            "connection": umbra_spec_trace::context::get("connection"),
            "id": self.client.borrow().trace_next_id(),
            "task": umbra_spec_trace::context::get("task"),
            "thread": umbra_spec_trace::context::get("thread"), "abi_class": "Decode"
        });
        let id = self
            .client
            .borrow_mut()
            .start(&Request::Decode(regs.clone()))?;
        let deadline = self.client.borrow().connection.deadline();
        let mut expected_token = 1;
        loop {
            self.client.borrow_mut().connection.set_deadline(deadline);
            let frame = { self.client.borrow_mut().connection.receive()? };
            #[cfg(feature = "spec-trace")]
            if let Frame::Callback {
                id: got,
                token,
                payload,
            } = &frame
            {
                umbra_core::spec_event!("routed-request.ReceiveCallbackFrame", {
                    "connection": umbra_spec_trace::context::get("connection"),
                    "outer_id": got, "token": token,
                    "requested_bytes": wire::decode::<MemoryRead>(payload).ok().map(|read| read.len)
                });
            }
            #[cfg(feature = "spec-trace")]
            let incoming = match &frame {
                Frame::Response { id, .. } => (Some(*id), None),
                Frame::Callback { id, token, .. } => (Some(*id), Some(*token)),
                _ => (None, None),
            };
            match frame {
                Frame::Response { id: got, result } if got == id => {
                    #[cfg(feature = "spec-trace")]
                    let mut rejection_reason = if result.is_err() {
                        "application error"
                    } else {
                        "malformed decoded payload"
                    };
                    umbra_core::spec_event!("routed-request.ReceiveDecoded", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "outer_id": id, "result_kind": if result.is_ok() { "ok" } else { "error" }
                    });
                    let decoded = (|| match wire::decode(&result?)? {
                        Response::Decoded(v) => {
                            umbra_core::spec_event!("routed-request.ValidateDecoded", {
                                "connection": umbra_spec_trace::context::get("connection"),
                                "outer_id": id, "operation": v, "error": null
                            });
                            Ok(v)
                        }
                        _ => {
                            #[cfg(feature = "spec-trace")]
                            {
                                rejection_reason = "platform.decode response";
                            }
                            Err(protocol_error("platform.decode response"))
                        }
                    })();
                    #[cfg(feature = "spec-trace")]
                    if decoded.is_err() {
                        umbra_core::spec_event!("routed-request.DecodeReject", {
                            "connection": umbra_spec_trace::context::get("connection"),
                            "outer_id": id, "reason": rejection_reason,
                            "connection_failed": false
                        });
                    }
                    return decoded;
                }
                Frame::Callback {
                    id: got,
                    token,
                    payload,
                } if got == id && token == expected_token && token <= 256 => {
                    expected_token += 1;
                    #[cfg(feature = "spec-trace")]
                    let _callback = umbra_spec_trace::context::enter(
                        umbra_spec_trace::json!({"outer_id": id, "callback_token": token})
                            .as_object()
                            .unwrap()
                            .clone(),
                    );
                    let result = (|| {
                        let read: MemoryRead = wire::decode(&payload)?;
                        bounds(read.address, read.len as usize)?;
                        umbra_core::spec_event!("routed-request.ValidateCallback", {
                            "connection": umbra_spec_trace::context::get("connection"),
                            "outer_id": id, "token": token, "requested_bytes": read.len
                        });
                        let mut out = vec![0; read.len as usize];
                        // No connection borrow or mutex is held during user memory access.
                        umbra_core::spec_event!("routed-request.ReleaseBorrow", {
                            "connection": umbra_spec_trace::context::get("connection"),
                            "outer_id": id, "token": token, "borrow_held": false
                        });
                        memory.read(read.address, &mut out)?;
                        Ok(out)
                    })();
                    umbra_core::spec_event!("routed-request.CallbackResult", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "outer_id": id, "token": token,
                        "result_kind": if result.is_ok() { "ok" } else { "error" },
                        "bytes": result.as_ref().map(|bytes| bytes.len()).unwrap_or(0)
                    });
                    self.client
                        .borrow_mut()
                        .connection
                        .send(&Frame::CallbackResult { id, token, result })?;
                }
                _ => {
                    self.client.borrow_mut().connection.invalidate();
                    umbra_core::spec_event!("routed-request.CallbackReject", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "outer_id": id, "received_id": incoming.0, "token": incoming.1,
                        "reason": "invalid ABI callback frame"
                    });
                    return Err(protocol_error("invalid ABI callback frame"));
                }
            }
        }
    }
    fn io_buffer(&self, regs: &RegisterSet) -> Result<Option<umbra_core::IoBuffer>> {
        // A plain call, not `decode_entry`'s callback loop: the buffer address is
        // in the registers the caller already holds, so answering needs no read
        // of the stopped task's memory.
        match call(&self.client, &Request::IoBuffer(regs.clone()))? {
            Response::IoBuffer(binding) => Ok(binding),
            _ => Err(protocol_error("platform.io_buffer response")),
        }
    }
    fn directory_request(&self, regs: &RegisterSet) -> Result<Option<umbra_core::IoBuffer>> {
        // A plain call for `io_buffer`'s reason: the block's address is in the
        // registers, so reporting where it is needs no read of the stopped task.
        // The *contents* are read by the caller, after its own descriptor test.
        match call(&self.client, &Request::DirectoryRequest(regs.clone()))? {
            Response::DirectoryRequest(binding) => Ok(binding),
            _ => Err(protocol_error("platform.directory_request response")),
        }
    }
    fn encode_stat(&self, stat: &umbra_core::BlobStat) -> Result<Vec<u8>> {
        // A plain call for the same reason `io_buffer` is one: the encoding is a
        // pure function of the metadata and touches no stopped task.
        match call(&self.client, &Request::EncodeStat(stat.clone()))? {
            Response::EncodedStat(bytes) if !bytes.is_empty() && bytes.len() <= MAX_IO_BYTES => {
                Ok(bytes)
            }
            Response::EncodedStat(_) => Err(protocol_error("platform.encode_stat length")),
            _ => Err(protocol_error("platform.encode_stat response")),
        }
    }
    fn encode_filesystem_metadata(
        &self,
        metadata: &umbra_core::FilesystemMetadata,
    ) -> Result<Vec<u8>> {
        match call(
            &self.client,
            &Request::EncodeFilesystemMetadata(metadata.clone()),
        )? {
            Response::EncodedFilesystemMetadata(bytes) if bytes.len() == 2168 => Ok(bytes),
            _ => Err(protocol_error(
                "platform.encode_filesystem_metadata response",
            )),
        }
    }
    fn apply_rewrite(&self, regs: &mut RegisterSet, rewrite: &PreparedRewrite) -> Result<()> {
        match call(
            &self.client,
            &Request::Rewrite {
                regs: regs.clone(),
                rewrite: rewrite.clone(),
            },
        )? {
            Response::Registers(updated) if updated.architecture() == regs.architecture() => {
                *regs = updated;
                Ok(())
            }
            _ => Err(protocol_error("platform.rewrite response")),
        }
    }
    fn emulate_result(&self, regs: &mut RegisterSet, result: &EmulatedResult) -> Result<()> {
        match call(
            &self.client,
            &Request::Emulate {
                regs: regs.clone(),
                result: result.clone(),
            },
        )? {
            Response::Registers(updated) if updated.architecture() == regs.architecture() => {
                *regs = updated;
                Ok(())
            }
            _ => Err(protocol_error("platform.emulate response")),
        }
    }
}
fn control_request(control: &mut dyn TraceControl, request: Request) -> Result<Response> {
    match request {
        Request::Capabilities => Ok(Response::Capabilities(control.capabilities())),
        Request::Launch(spec) => {
            if matches!(spec.sandbox, SandboxRequirement::UnsandboxedExperiment) {
                umbra_core::spec_event!("routed-request.LaunchCapabilityReject", {
                    "connection": umbra_spec_trace::context::get("connection"),
                    "id": umbra_spec_trace::context::get("envelope_id"),
                    "operation": "Launch", "sandbox": "UnsandboxedExperiment",
                    "result_kind": "error"
                });
                return Err(UmbraError::new(
                    ErrorKind::UnsupportedCapability,
                    "platform.launch",
                    "supervised launch requires an installed sandbox",
                ));
            }
            control.launch(spec).map(Response::Process)
        }
        Request::NextEvent => control.next_event().map(Response::Event),
        Request::PollEvent { max_wait_us } => control
            .poll_event(validate_poll_wait(max_wait_us)?)
            .map(Response::EventPoll),
        Request::MapHost(task, request) => control.map_host(task, request).map(Response::HostMap),
        Request::ReadMemory { task, address, len } => {
            bounds(address, len as usize)?;
            let mut bytes = vec![0; len as usize];
            control.read_memory(task, address, &mut bytes)?;
            Ok(Response::Bytes(bytes))
        }
        Request::WriteMemory {
            task,
            address,
            bytes,
        } => {
            bounds(address, bytes.len())?;
            control
                .write_memory(task, address, &bytes)
                .map(|()| Response::Unit)
        }
        Request::CopyoutMemory {
            task,
            address,
            bytes,
        } => {
            bounds(address, bytes.len())?;
            control
                .copyout_memory(task, address, &bytes)
                .map(|()| Response::Unit)
        }
        Request::CopyoutRead {
            task,
            address,
            bytes,
        } => {
            bounds(address, bytes.len())?;
            control
                .copyout_read(task, address, &bytes)
                .map(Response::ReadCopy)
        }
        Request::Registers(thread) => control.registers(thread).map(Response::Registers),
        Request::SetRegisters { thread, regs } => control
            .set_registers(thread, &regs)
            .map(|()| Response::Unit),
        Request::PrepareLocalHost { thread, operation } => control
            .prepare_local_host(thread, operation)
            .map(Response::Prepared),
        Request::KernelDescriptors(task) => control
            .kernel_descriptors(task)
            .map(Response::KernelDescriptors),
        Request::InspectDescriptor { thread, descriptor } => control
            .inspect_descriptor(thread, descriptor)
            .map(Response::DescriptorInspection),
        Request::MountTable => control.mount_table().map(Response::MountTable),
        Request::Resume(command) => control.resume(command).map(|()| Response::Unit),
        Request::PrepareSpawnDirectories(directories) => control
            .prepare_spawn_directories(directories)
            .map(|()| Response::Unit),
        Request::Quiesce(process) => control.quiesce(process).map(Response::Quiesced),
        Request::Terminate { process, policy } => {
            control.terminate(process, policy).map(|()| Response::Unit)
        }
        Request::PrepareRewrite {
            thread,
            path,
            operation,
        } => control
            .prepare_rewrite(thread, &path, operation)
            .map(Response::Prepared),
        _ => Err(protocol_error("ABI request in control lane")),
    }
}
struct Memory<'a> {
    connection: &'a mut Connection,
    control: &'a mut dyn TraceControl,
    previous: &'a mut u64,
    id: u64,
    token: u64,
}
#[cfg(feature = "spec-trace")]
impl Memory<'_> {
    fn trace_result<T>(
        &self,
        result: Result<T>,
        incoming_kind: Option<&str>,
        incoming_id: Option<u64>,
        reason: &str,
    ) -> Result<T> {
        if result.is_err() {
            self.reject_callback(incoming_kind, incoming_id, reason);
        }
        result
    }

    fn reject_callback(&self, incoming_kind: Option<&str>, incoming_id: Option<u64>, reason: &str) {
        umbra_core::spec_event!("routed-request.CallbackReplyReject", {
            "connection": umbra_spec_trace::context::get("connection"),
            "outer_id": self.id, "token": self.token,
            "incoming_kind": incoming_kind, "incoming_id": incoming_id, "reason": reason
        });
    }
}
impl TraceMemory for Memory<'_> {
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
        #[cfg(feature = "spec-trace")]
        self.trace_result(bounds(address, out.len()), None, None, "memory bounds")?;
        #[cfg(not(feature = "spec-trace"))]
        bounds(address, out.len())?;
        self.token += 1;
        if self.token > 256 {
            #[cfg(feature = "spec-trace")]
            self.reject_callback(None, None, "callback budget exceeded");
            return Err(protocol_error("ABI callback budget exceeded"));
        }
        umbra_core::spec_event!("routed-request.QueueCallback", {
            "connection": umbra_spec_trace::context::get("connection"),
            "outer_id": self.id, "token": self.token, "requested_bytes": out.len(),
            "address": address
        });
        self.connection.send(&Frame::Callback {
            id: self.id,
            token: self.token,
            payload: wire::encode(&MemoryRead {
                address,
                len: out.len() as u32,
            })?,
        })?;
        loop {
            match self.connection.receive()? {
                Frame::CallbackResult { id, token, result }
                    if id == self.id && token == self.token =>
                {
                    #[cfg(feature = "spec-trace")]
                    let result = self.trace_result(
                        result,
                        Some("CallbackResult"),
                        Some(id),
                        "callback result error",
                    );
                    let bytes = result?;
                    if bytes.len() != out.len() {
                        #[cfg(feature = "spec-trace")]
                        self.reject_callback(Some("CallbackResult"), Some(id), "length mismatch");
                        return Err(protocol_error("callback read length mismatch"));
                    }
                    umbra_core::spec_event!("routed-request.ReceiveCallbackResult", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "outer_id": self.id, "token": self.token, "bytes": bytes.len(),
                        "result_kind": "ok"
                    });
                    out.copy_from_slice(&bytes);
                    return Ok(());
                }
                Frame::Request { id, payload } if id > *self.previous => {
                    *self.previous = id;
                    #[cfg(feature = "spec-trace")]
                    let request = self.trace_result(
                        wire::decode(&payload),
                        Some("Request"),
                        Some(id),
                        "nested request decode",
                    )?;
                    #[cfg(not(feature = "spec-trace"))]
                    let request = wire::decode(&payload)?;
                    // Only reads may interleave with decoding a stopped task.
                    if !matches!(
                        request,
                        Request::ReadMemory { .. } | Request::Registers(_) | Request::Capabilities
                    ) {
                        #[cfg(feature = "spec-trace")]
                        self.reject_callback(Some("Request"), Some(id), "mutating request");
                        return Err(protocol_error("mutating request during ABI callback"));
                    }
                    #[cfg(feature = "spec-trace")]
                    let _trace = trace_request(&request);
                    #[cfg(feature = "spec-trace")]
                    let _envelope = umbra_spec_trace::context::enter(
                        umbra_spec_trace::json!({"envelope_id": id})
                            .as_object()
                            .unwrap()
                            .clone(),
                    );
                    umbra_core::spec_event!("routed-request.MemoryTake", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "memory_id": id, "outer_id": self.id, "token": self.token,
                        "class": umbra_spec_trace::context::get("class")
                    });
                    #[cfg(feature = "spec-trace")]
                    let response_bytes = std::cell::Cell::new(None);
                    let result = control_request(self.control, request).and_then(|r| {
                        #[cfg(feature = "spec-trace")]
                        if let Response::Bytes(bytes) = &r {
                            response_bytes.set(Some(bytes.len()));
                        }
                        wire::encode(&r)
                    });
                    umbra_core::spec_event!("routed-request.MemoryReply", {
                        "connection": umbra_spec_trace::context::get("connection"),
                        "memory_id": id, "outer_id": self.id, "token": self.token,
                        "bytes": response_bytes.get(),
                        "result_kind": if result.is_ok() { "ok" } else { "error" }
                    });
                    self.connection.send(&Frame::Response { id, result })?;
                }
                _ => {
                    #[cfg(feature = "spec-trace")]
                    self.reject_callback(None, None, "invalid callback reply");
                    return Err(protocol_error("invalid callback reply"));
                }
            }
        }
    }
}
/// Own tracing and ABI on this thread. On connection loss, request immediate tree termination.
/// Backends must independently qualify enforcement on controller/provider death.
pub fn serve_provider(
    id: &str,
    factory: impl FnOnce(&[u8]) -> Result<PlatformSession>,
) -> Result<()> {
    let (connection, platform) = wire::accept(id, "platform", |options| {
        let platform = factory(options)?;
        let capabilities = platform.control.capabilities().capabilities;
        Ok((platform, capabilities))
    })?;
    serve_session(connection, platform)
}

/// Run the provider handshake and dispatcher on an injected private connection.
/// This is the socketpair equivalent of `serve_provider`'s process-argument transport.
pub fn serve_provider_on(
    connection: Connection,
    id: &str,
    factory: impl FnOnce(&[u8]) -> Result<PlatformSession>,
) -> Result<()> {
    let (connection, platform) = wire::accept_connection(connection, id, "platform", |options| {
        let platform = factory(options)?;
        let capabilities = platform.control.capabilities().capabilities;
        Ok((platform, capabilities))
    })?;
    serve_session(connection, platform)
}

/// Dispatch an already negotiated platform connection, retaining teardown diagnostics.
pub fn serve_session(mut connection: Connection, mut platform: PlatformSession) -> Result<()> {
    let mut roots = Vec::new();
    let mut stdio_adopted = false;
    let result = (|| {
        let mut previous = 0;
        loop {
            connection.begin();
            let Frame::Request { id, payload } = connection.receive_request()? else {
                return Err(protocol_error("expected platform request"));
            };
            if id <= previous {
                return Err(protocol_error("unordered platform request"));
            }
            previous = id;
            #[cfg(feature = "spec-trace")]
            let request: Request = wire::decode(&payload)?;
            #[cfg(feature = "spec-trace")]
            let _trace = trace_request(&request);
            #[cfg(feature = "spec-trace")]
            let _envelope = umbra_spec_trace::context::enter(
                umbra_spec_trace::json!({"envelope_id": id})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            umbra_core::spec_event!("routed-request.ServerTake", {
                "connection": umbra_spec_trace::context::get("connection"),
                "id": id, "class": umbra_spec_trace::context::get("class"),
                "operation": umbra_spec_trace::context::get("operation")
            });
            #[cfg(not(feature = "spec-trace"))]
            let request = wire::decode(&payload)?;
            let _launch_deadline = matches!(&request, Request::Launch(_))
                .then(|| LaunchRequestDeadline::enter(connection.deadline()));
            let result = match request {
                Request::AdoptStdio => connection
                    .receive_launch_stdio()
                    .and_then(|stdio| platform.control.adopt_stdio(stdio))
                    .map(|()| {
                        stdio_adopted = true;
                        Response::Unit
                    }),
                // The owning backend must consume the one-shot transfer even
                // when it rejects the launch's sandbox requirement.
                Request::Launch(spec) if stdio_adopted => {
                    platform.control.launch(spec).map(Response::Process)
                }
                Request::BeginShutdown { nonce } => return Ok(Some((id, nonce))),
                Request::Decode(regs) => {
                    let mut memory = Memory {
                        connection: &mut connection,
                        control: &mut *platform.control,
                        previous: &mut previous,
                        id,
                        token: 0,
                    };
                    platform
                        .abi
                        .decode_entry(&regs, &mut memory)
                        .map(Response::Decoded)
                }
                Request::IoBuffer(regs) => platform.abi.io_buffer(&regs).map(Response::IoBuffer),
                Request::DirectoryRequest(regs) => platform
                    .abi
                    .directory_request(&regs)
                    .map(Response::DirectoryRequest),
                Request::EncodeStat(stat) => {
                    platform.abi.encode_stat(&stat).map(Response::EncodedStat)
                }
                Request::EncodeFilesystemMetadata(metadata) => platform
                    .abi
                    .encode_filesystem_metadata(&metadata)
                    .map(Response::EncodedFilesystemMetadata),
                Request::Rewrite { mut regs, rewrite } => platform
                    .abi
                    .apply_rewrite(&mut regs, &rewrite)
                    .map(|()| Response::Registers(regs)),
                Request::Emulate { mut regs, result } => platform
                    .abi
                    .emulate_result(&mut regs, &result)
                    .map(|()| Response::Registers(regs)),
                Request::Terminate { process, policy } => {
                    let result = platform.control.terminate(process, policy);
                    if result.is_ok() {
                        roots.retain(|root| *root != process);
                    }
                    #[cfg(feature = "mutation-probe-spawn-lifecycle")]
                    let result = if std::env::var_os("UMBRA_FIX_271_MISSING_FINAL").is_some() {
                        Err(UmbraError::new(
                            ErrorKind::Io,
                            "shutdown.probe",
                            "injected unconfirmed provider closure",
                        ))
                    } else {
                        result
                    };
                    result.map(|()| Response::Unit)
                }
                request => control_request(&mut *platform.control, request),
            };
            if let Ok(Response::Process(process)) = &result {
                roots.push(*process);
            }
            umbra_core::spec_event!("routed-request.ServerReply", {
                "connection": umbra_spec_trace::context::get("connection"),
                "id": id, "class": umbra_spec_trace::context::get("class"),
                "result_kind": if result.is_ok() { "ok" } else { "error" }
            });
            connection.send(&Frame::Response {
                id,
                result: result.and_then(|r| wire::encode(&r)),
            })?;
        }
    })();
    if let Ok(Some((id, nonce))) = result {
        return closing::serve_shutdown(connection, platform, id, nonce);
    }
    for process in roots {
        if let Err(error) = platform
            .control
            .terminate(process, TerminationPolicy::Immediate)
        {
            eprintln!("platform provider termination unconfirmed: {error}");
        }
    }
    result.map(|_| ())
}

/// Serve the single read-only mount request needed before managed namespace
/// binding. No launch, memory access, or mutation is admitted before Go.
pub fn serve_preparation_mount_table(
    connection: &mut Connection,
    control: &mut dyn TraceControl,
) -> Result<()> {
    connection.begin();
    let Frame::Request { id, payload } = connection.receive_request()? else {
        return Err(protocol_error("expected preparation mount request"));
    };
    if !matches!(wire::decode::<Request>(&payload)?, Request::MountTable) {
        return Err(protocol_error("only mount capture is allowed before Go"));
    }
    let result = control.mount_table().map(Response::MountTable);
    connection.send(&Frame::Response {
        id,
        result: result.and_then(|response| wire::encode(&response)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_deadline_context_restores_after_error() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        assert_eq!(launch_request_deadline(), None);
        let launch = || -> Result<()> {
            let _outer = LaunchRequestDeadline::enter(deadline);
            assert_eq!(launch_request_deadline(), Some(deadline));
            {
                let shorter = deadline - std::time::Duration::from_secs(1);
                let _inner = LaunchRequestDeadline::enter(shorter);
                assert_eq!(launch_request_deadline(), Some(shorter));
            }
            assert_eq!(launch_request_deadline(), Some(deadline));
            Err(protocol_error("test launch failure"))
        };
        assert!(launch().is_err());
        assert_eq!(launch_request_deadline(), None);
    }

    use std::{os::unix::net::UnixStream, time::Duration};
    use umbra_core::{Architecture, TaskIdentity};

    #[test]
    fn prepared_response_must_match_the_requested_operation_and_single_path() {
        use umbra_core::{PathOperand, PathRewrite, PhysicalOperation, PhysicalPath};
        for mismatch in 0..6 {
            let path = BytePath::new(b"/shadow/file".to_vec()).unwrap();
            let operation = FsOp::GetCwd;
            let requested_path = path.clone();
            let requested_operation = operation.clone();
            let (left, right) = UnixStream::pair().unwrap();
            let worker = std::thread::spawn(move || {
                let mut connection = Connection::new(right, Duration::from_secs(2));
                connection.begin();
                let Frame::Request { id, payload } = connection.receive_request().unwrap() else {
                    panic!("request");
                };
                let Request::PrepareRewrite {
                    path, operation, ..
                } = wire::decode(&payload).unwrap()
                else {
                    panic!("prepare");
                };
                assert_eq!(path, requested_path);
                assert_eq!(operation, requested_operation);
                let mut plan = PreparedRewrite {
                    operation: PhysicalOperation {
                        operation,
                        paths: vec![PathRewrite {
                            operand: PathOperand::Path,
                            path: PhysicalPath(path),
                        }],
                    },
                    arguments: vec![],
                    memory_writes: vec![],
                };
                match mismatch {
                    0 => {}
                    1 => {
                        plan.operation.operation = FsOp::Close {
                            fd: umbra_core::TracedFd(9),
                        }
                    }
                    2 => {
                        plan.operation.paths[0].path =
                            PhysicalPath(BytePath::new(b"/wrong".to_vec()).unwrap())
                    }
                    3 => plan.operation.paths.clear(),
                    4 => plan.operation.paths.push(plan.operation.paths[0].clone()),
                    5 => plan.operation.paths[0].operand = PathOperand::Source,
                    _ => unreachable!(),
                }
                connection
                    .send(&Frame::Response {
                        id,
                        result: wire::encode(&Response::Prepared(plan)),
                    })
                    .unwrap();
            });
            let client = Rc::new(RefCell::new(Client::from_connection(
                Connection::new(left, Duration::from_secs(2)),
                wire::Welcome {
                    id: "fake".into(),
                    role: "platform".into(),
                    version: wire::PROTOCOL_VERSION,
                    capabilities: Default::default(),
                },
            )));
            let mut control = Control {
                managed: None,
                timeout_ms: 5000,
                client,
                capabilities: Default::default(),
            };
            let result = control.prepare_rewrite(
                ThreadId(TaskIdentity {
                    native_id: 1,
                    generation: 1,
                }),
                &path,
                operation,
            );
            if mismatch == 0 {
                assert!(result.is_ok());
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ProtocolMismatch);
            }
            worker.join().unwrap();
        }
    }
    struct FakeControl;
    #[test]
    fn preparation_exchange_rejects_non_mount_requests() {
        let (left, right) = UnixStream::pair().unwrap();
        let mut peer = Connection::new(left, Duration::from_secs(2));
        peer.begin();
        peer.send(&Frame::Request {
            id: 1,
            payload: wire::encode(&Request::NextEvent).unwrap(),
        })
        .unwrap();
        let mut connection = Connection::new(right, Duration::from_secs(2));
        let error = serve_preparation_mount_table(&mut connection, &mut FakeControl).unwrap_err();
        assert!(error.context.contains("only mount capture"));
    }

    impl TraceBackend for FakeControl {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            Err(UmbraError::not_implemented("fake.launch"))
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            Err(UmbraError::not_implemented("fake.event"))
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<crate::EventPoll> {
            Err(umbra_core::UmbraError::not_implemented("poll_event"))
        }
        fn read_memory(&mut self, _: TaskId, address: u64, out: &mut [u8]) -> Result<()> {
            assert_eq!(address, 100);
            out.copy_from_slice(b"test");
            Ok(())
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("callback must not mutate")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            Err(UmbraError::not_implemented("fake.registers"))
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            panic!("callback must not mutate")
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            panic!("callback must not resume")
        }
    }
    impl TraceControl for FakeControl {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            Err(UmbraError::not_implemented("fake.quiesce"))
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    struct FakeAbi;
    impl SyscallAbi for FakeAbi {
        fn decode_entry(
            &self,
            _: &RegisterSet,
            memory: &mut dyn TraceMemory,
        ) -> Result<Option<FsOp>> {
            let mut bytes = [0; 4];
            memory.read(100, &mut bytes)?;
            assert_eq!(&bytes, b"test");
            // Exercise multiple callbacks and nested request ID ordering.
            memory.read(100, &mut bytes)?;
            Ok(Some(FsOp::GetCwd))
        }
        fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
            Err(UmbraError::not_implemented("fake.rewrite"))
        }
        fn emulate_result(&self, _: &mut RegisterSet, _: &EmulatedResult) -> Result<()> {
            Err(UmbraError::not_implemented("fake.emulate"))
        }
    }
    struct ReadThrough<'a>(&'a mut dyn TraceControl);
    impl TraceMemory for ReadThrough<'_> {
        fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
            self.0.read_memory(
                TaskId(TaskIdentity {
                    native_id: 1,
                    generation: 1,
                }),
                address,
                out,
            )
        }
    }
    #[test]
    fn abi_callbacks_can_use_the_paired_control_proxy_without_deadlock() {
        let callback_started = std::time::Instant::now();
        #[cfg(feature = "spec-trace")]
        let capture = umbra_spec_trace::harness::Capture::start(
            "provider::tests::abi_callbacks_can_use_the_paired_control_proxy_without_deadlock",
        );
        #[cfg(feature = "spec-trace")]
        let _trace = umbra_spec_trace::context::enter(
            umbra_spec_trace::json!({"connection": "platform-1", "peer": "ABIClient",
                                   "task": 1, "thread": 1})
            .as_object()
            .unwrap()
            .clone(),
        );
        let (left, right) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            #[cfg(feature = "spec-trace")]
            let _trace = umbra_spec_trace::context::enter(
                umbra_spec_trace::json!({"connection": "platform-1", "peer": "PlatformServerThread",
                                       "task": 1, "thread": 1})
                    .as_object().unwrap().clone()
            );
            serve_session(
                Connection::new(right, Duration::from_secs(2)),
                PlatformSession {
                    control: Box::new(FakeControl),
                    abi: Box::new(FakeAbi),
                },
            )
        });
        let client = Rc::new(RefCell::new(Client::from_connection(
            Connection::new(left, Duration::from_secs(2)),
            wire::Welcome {
                id: "fake".into(),
                role: "platform".into(),
                version: wire::PROTOCOL_VERSION,
                capabilities: Default::default(),
            },
        )));
        let mut control = Control {
            managed: None,
            timeout_ms: 5000,
            client: client.clone(),
            capabilities: PlatformCapabilities {
                capabilities: [umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1.into()]
                    .into(),
                ..Default::default()
            },
        };
        let abi = Abi {
            client: client.clone(),
        };
        let regs = RegisterSet::new(Architecture::Aarch64, vec![]).unwrap();
        let decoded = abi
            .decode_entry(&regs, &mut ReadThrough(&mut control))
            .unwrap();
        assert!(matches!(decoded, Some(FsOp::GetCwd)));
        let refused = control
            .launch(LaunchSpec {
                executable: umbra_core::BytePath::new(b"/bin/true".to_vec()).unwrap(),
                argv: vec![b"/bin/true".to_vec()],
                environment: vec![],
                cwd: umbra_core::BytePath::new(b"/".to_vec()).unwrap(),
                policy: umbra_core::LaunchPolicy {
                    persistence: umbra_core::PersistencePolicy::LocalDevelopment,
                    inherited_fds: vec![],
                    // Not a routed launch: no interposer, no descriptor fence.
                    interpose: false,
                    descriptor_limit: None,
                },
                sandbox: SandboxRequirement::UnsandboxedExperiment,
            })
            .unwrap_err();
        // FakeControl would return NotImplemented if dispatch reached it.
        assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
        assert!(control.next_event().is_err()); // A structured backend error does not poison the stream.
        drop(abi);
        drop(control);
        drop(client);
        assert!(worker.join().unwrap().is_err());
        umbra_core::spec_event!("routed-request.TestComplete", {
            "test": "provider::tests::abi_callbacks_can_use_the_paired_control_proxy_without_deadlock",
            "scenario": "callback", "expected_peer_ids": ["ABIClient", "ControlClient", "PlatformServerThread"],
            "assertions_complete": true
        });
        #[cfg(feature = "spec-trace")]
        capture.finish();
        eprintln!("callback_wall_ns={}", callback_started.elapsed().as_nanos());
    }
}

fn require_bounded_poll(capabilities: &PlatformCapabilities) -> Result<()> {
    if capabilities
        .capabilities
        .contains(umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1)
    {
        Ok(())
    } else {
        Err(protocol_error("platform lacks bounded-event-poll-v1"))
    }
}

fn validate_poll_wait(micros: u64) -> Result<std::time::Duration> {
    if !(1..=100_000).contains(&micros) {
        return Err(protocol_error(
            "poll wait must be in 1..=100000 microseconds",
        ));
    }
    Ok(std::time::Duration::from_micros(micros))
}

#[cfg(test)]
mod poll_tests {
    use super::*;
    use std::{os::unix::net::UnixStream, time::Duration};

    struct PollControl(bool);
    impl TraceBackend for PollControl {
        fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
            Err(UmbraError::not_implemented("fake.launch"))
        }
        fn next_event(&mut self) -> Result<TraceEvent> {
            Ok(TraceEvent::Exit {
                task: TaskId(umbra_core::TaskIdentity {
                    native_id: 7,
                    generation: 2,
                }),
                status: umbra_core::ExitStatus::Code(0),
            })
        }
        fn poll_event(&mut self, _: std::time::Duration) -> Result<crate::EventPoll> {
            Ok(if self.0 {
                self.0 = false;
                EventPoll::Idle
            } else {
                EventPoll::Event(self.next_event()?)
            })
        }
        fn read_memory(&mut self, _: TaskId, address: u64, out: &mut [u8]) -> Result<()> {
            assert_eq!(address, 100);
            out.copy_from_slice(b"test");
            Ok(())
        }
        fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
            panic!("callback must not mutate")
        }
        fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
            Err(UmbraError::not_implemented("fake.registers"))
        }
        fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
            panic!("callback must not mutate")
        }
        fn resume(&mut self, _: ResumeCommand) -> Result<()> {
            panic!("callback must not resume")
        }
    }
    impl TraceControl for PollControl {
        fn capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::default()
        }
        fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
            Err(UmbraError::not_implemented("fake.quiesce"))
        }
        fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
            Ok(())
        }
    }
    #[test]
    fn dispatch_preserves_legacy_event_and_new_idle_then_event() {
        let mut control = PollControl(true);
        let legacy: Request = wire::decode(br#""NextEvent""#).unwrap();
        let response = control_request(&mut control, legacy).unwrap();
        assert!(matches!(response, Response::Event(TraceEvent::Exit { .. })));
        assert!(String::from_utf8(wire::encode(&response).unwrap())
            .unwrap()
            .starts_with("{\"Event\":"));
        assert!(matches!(
            control_request(&mut control, Request::PollEvent { max_wait_us: 1 }).unwrap(),
            Response::EventPoll(EventPoll::Idle)
        ));
        assert!(matches!(
            control_request(&mut control, Request::PollEvent { max_wait_us: 1 }).unwrap(),
            Response::EventPoll(EventPoll::Event(TraceEvent::Exit { .. }))
        ));
        assert!(control_request(&mut control, Request::PollEvent { max_wait_us: 0 }).is_err());
    }

    fn proxy(stream: UnixStream, supported: bool, timeout_ms: u64) -> Control {
        let capabilities = if supported {
            [umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1.to_owned()].into()
        } else {
            Default::default()
        };
        Control {
            managed: None,
            client: Rc::new(RefCell::new(Client::from_connection(
                Connection::new(stream, Duration::from_millis(timeout_ms)),
                wire::Welcome {
                    id: "test".into(),
                    role: "platform".into(),
                    version: wire::PROTOCOL_VERSION,
                    capabilities: Default::default(),
                },
            ))),
            capabilities: PlatformCapabilities {
                capabilities,
                ..Default::default()
            },
            timeout_ms,
        }
    }

    #[test]
    fn launch_refuses_missing_runtime_support_even_if_handshake_advertised_it() {
        use std::io::Read;
        for advertised in [false, true] {
            let (left, mut right) = UnixStream::pair().unwrap();
            let mut control = proxy(left, false, 1000);
            if advertised {
                control
                    .client
                    .borrow_mut()
                    .welcome
                    .capabilities
                    .insert(umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1.into());
            }
            let spec = LaunchSpec {
                executable: BytePath::new(b"/usr/bin/true".to_vec()).unwrap(),
                argv: vec![],
                environment: vec![],
                cwd: BytePath::new(b"/".to_vec()).unwrap(),
                policy: umbra_core::LaunchPolicy {
                    persistence: umbra_core::PersistencePolicy::LocalDevelopment,
                    inherited_fds: vec![],
                    interpose: false,
                    descriptor_limit: None,
                },
                sandbox: umbra_core::SandboxRequirement::UnsandboxedExperiment,
            };
            assert!(control
                .launch(spec)
                .unwrap_err()
                .to_string()
                .contains("bounded-event-poll-v1"));
            right.set_nonblocking(true).unwrap();
            assert_eq!(
                right.read(&mut [0u8]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn poll_wire_preserves_legacy_and_rejects_invalid_budgets() {
        assert_eq!(
            wire::encode(&Request::NextEvent).unwrap(),
            br#""NextEvent""#
        );
        for invalid in [0, 100001, u64::MAX] {
            assert!(validate_poll_wait(invalid).is_err());
        }
        for valid in [1, 250, 100000] {
            assert_eq!(
                validate_poll_wait(valid).unwrap(),
                Duration::from_micros(valid)
            );
        }
        assert!(wire::decode::<Response>(br#"{"EventPoll":"unknown"}"#).is_err());
    }

    #[test]
    fn memory_concurrent_access_returns_error_without_sending() {
        use umbra_core::TaskIdentity;
        let (left, mut right) = UnixStream::pair().unwrap();
        let mut control = proxy(left, false, 1000);
        let shared = control.client.clone();
        let _borrow = shared.borrow_mut();
        let error = control
            .read_memory(
                TaskId(TaskIdentity {
                    native_id: 1,
                    generation: 1,
                }),
                100,
                &mut [0u8; 4],
            )
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
        assert!(error.to_string().contains("concurrent platform request"));
        right.set_nonblocking(true).unwrap();
        use std::io::Read;
        assert_eq!(
            right.read(&mut [0u8]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn poll_capability_and_concurrent_access_fail_without_sending() {
        let (left, mut right) = UnixStream::pair().unwrap();
        let mut control = proxy(left, false, 1000);
        assert_eq!(
            control
                .poll_event(Duration::from_millis(1))
                .unwrap_err()
                .kind,
            ErrorKind::ProtocolMismatch
        );
        control
            .capabilities
            .capabilities
            .insert(umbra_core::capabilities::PLATFORM_BOUNDED_EVENT_POLL_V1.into());
        let shared = control.client.clone();
        let _borrow = shared.borrow_mut();
        assert_eq!(
            control
                .poll_event(Duration::from_millis(1))
                .unwrap_err()
                .kind,
            ErrorKind::ProtocolMismatch
        );
        right.set_nonblocking(true).unwrap();
        use std::io::Read;
        assert_eq!(
            right.read(&mut [0u8]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn poll_proxy_bounds_wait_and_receives_idle() {
        let (left, right) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let mut connection = Connection::new(right, Duration::from_secs(2));
            let Frame::Request { id, payload } = connection.receive_request().unwrap() else {
                panic!("request")
            };
            assert!(matches!(
                wire::decode::<Request>(&payload).unwrap(),
                Request::PollEvent { max_wait_us: 50000 }
            ));
            connection
                .send(&Frame::Response {
                    id,
                    result: wire::encode(&Response::EventPoll(EventPoll::Idle)),
                })
                .unwrap();
        });
        assert!(matches!(
            proxy(left, true, 200)
                .poll_event(Duration::from_secs(1))
                .unwrap(),
            EventPoll::Idle
        ));
        worker.join().unwrap();
    }

    #[test]
    fn silent_and_disconnecting_poll_peers_fail_closed() {
        for disconnect in [false, true] {
            let (left, right) = UnixStream::pair().unwrap();
            let (received_tx, received_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let mut connection = Connection::new(right, Duration::from_secs(2));
                assert!(matches!(
                    connection.receive_request().unwrap(),
                    Frame::Request { .. }
                ));
                received_tx.send(()).unwrap();
                if !disconnect {
                    release_rx.recv().unwrap();
                }
            });
            let mut control = proxy(left, true, 100);
            let error = control.poll_event(Duration::from_millis(5)).unwrap_err();
            received_rx.recv().unwrap();
            assert_eq!(error.kind, ErrorKind::StorageUnavailable);
            if !disconnect {
                assert!(error.to_string().contains("request deadline exceeded"));
                release_tx.send(()).unwrap();
            }
            worker.join().unwrap();
            assert!(control.poll_event(Duration::from_millis(5)).is_err());
        }
    }
}

#[cfg(test)]
mod managed_drop_tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    struct Notify(Arc<AtomicBool>);
    impl ManagedCleanup for Notify {
        fn start(&mut self) -> Result<std::time::Instant> {
            unreachable!()
        }
        fn failed(&mut self, _: &umbra_core::UmbraError) {
            unreachable!()
        }
        fn collect_provider(&mut self) -> Result<std::time::Duration> {
            unreachable!()
        }
        fn abandon(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn managed_drop_notifies_while_main_client_is_borrowed() {
        let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let client = Rc::new(RefCell::new(Client::from_connection(
            Connection::new(socket, std::time::Duration::from_secs(1)),
            wire::Welcome {
                id: "managed".into(),
                role: "platform".into(),
                version: wire::PROTOCOL_VERSION,
                capabilities: Default::default(),
            },
        )));
        let notified = Arc::new(AtomicBool::new(false));
        let control = Control {
            client: client.clone(),
            capabilities: PlatformCapabilities::default(),
            timeout_ms: 100,
            managed: Some(Box::new(Notify(notified.clone()))),
        };
        let borrowed = client.borrow_mut();
        drop(control);
        assert!(notified.load(Ordering::SeqCst));
        drop(borrowed);
    }
}
