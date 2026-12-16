//! Typed namespace provider protocol over private local IPC.
use super::*;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use umbra_core::provider::{self as wire, protocol_error, Client, Connection, ProviderDescriptor};

/// Owned requests for protocol version 1.
#[derive(Serialize, Deserialize)]
pub enum Request {
    /// Inspect the exact generation after a lost acknowledgement.
    QueryCustody {
        /// Stable run identity.
        run: umbra_core::RunId,
        /// Expected custody generation.
        generation: uuid::Uuid,
    },
    /// Persist Armed before GO.
    ArmCustody {
        /// Exact transition input.
        record: umbra_core::CustodyRecord,
    },
    /// Persist an attributable managed failure.
    FailCustody {
        /// Exact transition input.
        record: umbra_core::CustodyRecord,
    },
    /// Prepare an exact terminal certificate while retaining authority.
    PrepareFinish {
        /// Exact transition input.
        proof: umbra_core::CustodyFinishProof,
    },
    /// Commit the prepared certificate before releasing authority.
    CommitCustody {
        /// Exact transition input.
        proof: umbra_core::CustodyFinishProof,
    },

    /// Read logical bytes without a native syscall buffer layout.
    ReadAt {
        /// Logical path beneath the tracee root anchor.
        path: StoragePath,
        /// Absolute byte offset.
        offset: u64,
        /// Bounded output size.
        len: u32,
    },
    /// Enumerate a merged directory snapshot.
    List {
        /// Logical directory beneath the tracee root anchor.
        path: StoragePath,
        /// Session-bound continuation.
        cursor: Option<umbra_core::ListCursor>,
        /// Maximum number of entries.
        limit: u32,
    },
    /// Resolve.
    Resolve {
        /// Context associated with this value or operation.
        context: ProcessContext,
        /// Operation.
        operation: FsOp,
    },
    /// Prepare.
    Prepare {
        /// Operation.
        operation: OperationId,
        /// Action.
        action: ResolvedAction,
    },
    /// Observe result.
    ObserveResult {
        /// Operation.
        operation: OperationId,
        /// Result.
        result: OperationOutcome,
    },
    /// Commit.
    Commit {
        /// Operation.
        operation: OperationId,
    },
    /// Abort.
    Abort {
        /// Operation.
        operation: OperationId,
        /// Reason.
        reason: AbortReason,
    },
    /// Checkpoint.
    Checkpoint {
        /// Request.
        request: CheckpointRequest,
    },
    /// Read the logical symlink target verbatim.
    ReadLink {
        /// Logical path beneath the root anchor.
        path: StoragePath,
    },
    /// Read logical metadata.
    Stat {
        /// Logical path beneath the root anchor.
        path: StoragePath,
        /// Follow the final symlink.
        follow: bool,
    },
    /// Bind the next native readlink or readlinkat buffer.
    SetReadLinkBuffer {
        /// Tracee virtual address.
        address: u64,
        /// Output capacity, without a NUL terminator.
        len: u32,
    },
    /// Renew the writer lease through the provider's own storage session.
    RenewWriter,
    /// Durably complete a fresh run and release its authority.
    FinishRun {
        /// Request.
        request: FinishRunRequest,
    },
    /// Leave the run explicitly failed, preserving evidence.
    FailRun {
        /// Request.
        request: FailedRunRequest,
    },
    /// Read-only lookup for a spawn starting directory.
    StartingDirectory(ProcessContext, BytePath),
    /// Read-only script lookup.
    BaseScript(ProcessContext, BytePath),
}
/// Method-tagged successful responses; errors travel in the transport envelope.
#[derive(Serialize, Deserialize)]
pub enum Response {
    /// Exact durable custody state.
    QueryCustody(umbra_core::CustodyState),
    /// Persist Armed before GO.
    ArmCustody(umbra_core::Sequence),
    /// Persist an attributable managed failure.
    FailCustody(umbra_core::Sequence),
    /// Prepare an exact terminal certificate while retaining authority.
    PrepareFinish(umbra_core::Sequence),
    /// Commit the prepared certificate before releasing authority.
    CommitCustody(umbra_core::FinishRunReceipt),

    /// Read bytes.
    ReadAt(Vec<u8>),
    /// Merged directory page.
    List(umbra_core::DirectoryPage),
    /// Resolve.
    Resolve(ResolvedAction),
    /// Prepare.
    Prepare(PreparedAction),
    /// Observe result.
    ObserveResult(()),
    /// Commit.
    Commit(CommitReceipt),
    /// Abort.
    Abort(()),
    /// Checkpoint.
    Checkpoint(Box<Checkpoint>),
    /// Logical target bytes.
    ReadLink(BytePath),
    /// Logical object metadata.
    Stat(umbra_core::BlobStat),
    /// Readlink buffer bound.
    SetReadLinkBuffer(()),
    /// Renewed writer lease.
    RenewWriter(WriterLease),
    /// Evidence that the run reached its durable end state.
    FinishRun(FinishRunReceipt),
    /// Fail run.
    FailRun(()),
    /// Checked directory binding or native failure.
    StartingDirectory(crate::StartLookup),
    /// Classification of one launch path.
    BaseScript(umbra_core::ScriptView),
}
/// Synchronous proxy owning its provider process and connection.
pub struct Proxy {
    client: Mutex<Client>,
}
impl Proxy {
    /// Validate provider registration and establish a private protocol session.
    pub fn connect(descriptor: &ProviderDescriptor, timeout_ms: u64) -> Result<Self> {
        descriptor.validate("namespace")?;
        let client = Client::connect(descriptor, timeout_ms)?;
        Ok(Self {
            client: Mutex::new(client),
        })
    }
    fn call(&self, request: &Request) -> Result<Response> {
        self.client
            .lock()
            .map_err(|_| protocol_error("poisoned provider connection"))?
            .call(request)
    }
}
impl NamespaceResolver for Proxy {
    fn base_script(
        &mut self,
        context: &ProcessContext,
        path: &BytePath,
    ) -> Result<umbra_core::ScriptView> {
        match self.call(&Request::BaseScript(context.clone(), path.clone()))? {
            Response::BaseScript(value) => Ok(value),
            _ => Err(protocol_error("namespace.base_script response mismatch")),
        }
    }

    fn starting_directory(
        &mut self,
        context: &ProcessContext,
        path: &BytePath,
        previous: Option<&crate::StartingDirectory>,
    ) -> Result<crate::StartLookup> {
        // The wire carries cwd but not the routed directory identities. A relative
        // lookup without them would use the parent's pin instead of the prior CHDIR.
        if !path.is_absolute() && previous.is_some_and(|start| start.ancestors.is_some()) {
            return Err(umbra_core::UmbraError::new(
                umbra_core::ErrorKind::UnsupportedCapability,
                "namespace.spawn",
                "namespace proxy cannot resolve relative CHDIR after a routed CHDIR",
            ));
        }
        match self.call(&Request::StartingDirectory(context.clone(), path.clone()))? {
            Response::StartingDirectory(value) => Ok(value),
            _ => Err(protocol_error(
                "namespace.starting_directory response mismatch",
            )),
        }
    }

    fn resolve(&mut self, context: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        match self.call(&Request::Resolve {
            context: context.clone(),
            operation: operation.clone(),
        })? {
            Response::Resolve(value) => Ok(value),
            _ => Err(protocol_error("namespace.resolve response mismatch")),
        }
    }
}
impl NamespaceSession for Proxy {
    fn query_custody(
        &mut self,
        run: umbra_core::RunId,
        generation: uuid::Uuid,
    ) -> Result<umbra_core::CustodyState> {
        match self.call(&Request::QueryCustody { run, generation })? {
            Response::QueryCustody(state)
                if state.record.run_id == run && state.record.generation == generation =>
            {
                Ok(state)
            }
            _ => Err(protocol_error(
                "namespace.query_custody identity or response mismatch",
            )),
        }
    }

    fn arm_custody(&mut self, record: &umbra_core::CustodyRecord) -> Result<umbra_core::Sequence> {
        match self.call(&Request::ArmCustody {
            record: record.clone(),
        })? {
            Response::ArmCustody(value) => Ok(value),
            _ => Err(protocol_error("namespace.arm_custody response mismatch")),
        }
    }
    fn fail_custody(&mut self, record: &umbra_core::CustodyRecord) -> Result<umbra_core::Sequence> {
        match self.call(&Request::FailCustody {
            record: record.clone(),
        })? {
            Response::FailCustody(value) => Ok(value),
            _ => Err(protocol_error("namespace.fail_custody response mismatch")),
        }
    }
    fn prepare_finish(
        &mut self,
        proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::Sequence> {
        match self.call(&Request::PrepareFinish {
            proof: proof.clone(),
        })? {
            Response::PrepareFinish(value) => Ok(value),
            _ => Err(protocol_error("namespace.prepare_finish response mismatch")),
        }
    }
    fn commit_custody(
        &mut self,
        proof: &umbra_core::CustodyFinishProof,
    ) -> Result<umbra_core::FinishRunReceipt> {
        match self.call(&Request::CommitCustody {
            proof: proof.clone(),
        })? {
            Response::CommitCustody(value) => Ok(value),
            _ => Err(protocol_error("namespace.commit_custody response mismatch")),
        }
    }

    fn read_link(&mut self, path: &StoragePath) -> Result<BytePath> {
        match self.call(&Request::ReadLink { path: path.clone() })? {
            Response::ReadLink(target) => Ok(target),
            _ => Err(protocol_error("namespace.read_link response mismatch")),
        }
    }
    fn stat(&mut self, path: &StoragePath, follow: bool) -> Result<umbra_core::BlobStat> {
        match self.call(&Request::Stat {
            path: path.clone(),
            follow,
        })? {
            Response::Stat(stat) => Ok(stat),
            _ => Err(protocol_error("namespace.stat response mismatch")),
        }
    }
    fn set_readlink_buffer(&mut self, address: u64, len: u32) -> Result<()> {
        match self.call(&Request::SetReadLinkBuffer { address, len })? {
            Response::SetReadLinkBuffer(()) => Ok(()),
            _ => Err(protocol_error(
                "namespace.readlink_buffer response mismatch",
            )),
        }
    }
    fn read_at(&mut self, path: &StoragePath, offset: u64, out: &mut [u8]) -> Result<usize> {
        if out.len() > umbra_core::MAX_IO_BYTES || offset.checked_add(out.len() as u64).is_none() {
            return Err(protocol_error("namespace read exceeds bounds"));
        }
        match self.call(&Request::ReadAt {
            path: path.clone(),
            offset,
            len: out.len() as u32,
        })? {
            Response::ReadAt(bytes) if bytes.len() <= out.len() => {
                out[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            _ => Err(protocol_error("namespace.read_at response mismatch")),
        }
    }
    fn list(
        &mut self,
        path: &StoragePath,
        cursor: Option<&umbra_core::ListCursor>,
        limit: u32,
    ) -> Result<umbra_core::DirectoryPage> {
        match self.call(&Request::List {
            path: path.clone(),
            cursor: cursor.cloned(),
            limit,
        })? {
            Response::List(page) if page.entries.len() <= limit as usize => Ok(page),
            _ => Err(protocol_error("namespace.list response mismatch")),
        }
    }
    fn prepare(
        &mut self,
        operation: OperationId,
        action: &ResolvedAction,
    ) -> Result<PreparedAction> {
        match self.call(&Request::Prepare {
            operation,
            action: action.clone(),
        })? {
            Response::Prepare(value) => Ok(value),
            _ => Err(protocol_error("namespace.prepare response mismatch")),
        }
    }
    fn observe_result(&mut self, operation: OperationId, result: &OperationOutcome) -> Result<()> {
        match self.call(&Request::ObserveResult {
            operation,
            result: result.clone(),
        })? {
            Response::ObserveResult(value) => Ok(value),
            _ => Err(protocol_error("namespace.observe_result response mismatch")),
        }
    }
    fn commit(&mut self, operation: OperationId) -> Result<CommitReceipt> {
        match self.call(&Request::Commit { operation })? {
            Response::Commit(value) => Ok(value),
            _ => Err(protocol_error("namespace.commit response mismatch")),
        }
    }
    fn abort(&mut self, operation: OperationId, reason: &AbortReason) -> Result<()> {
        match self.call(&Request::Abort {
            operation,
            reason: reason.clone(),
        })? {
            Response::Abort(value) => Ok(value),
            _ => Err(protocol_error("namespace.abort response mismatch")),
        }
    }
    fn checkpoint(&mut self, request: &CheckpointRequest) -> Result<Checkpoint> {
        match self.call(&Request::Checkpoint {
            request: request.clone(),
        })? {
            Response::Checkpoint(value) => Ok(*value),
            _ => Err(protocol_error("namespace.checkpoint response mismatch")),
        }
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        match self.call(&Request::RenewWriter)? {
            Response::RenewWriter(lease) => Ok(lease),
            _ => Err(protocol_error("namespace.renew_writer response mismatch")),
        }
    }
    /// A receipt is durability evidence, so it is only evidence for the run it
    /// names. Both identities are checked: the receipt's own, and the one inside
    /// the storage flush receipt it carries. A provider that answers with a
    /// well-formed receipt for another run is refused rather than believed.
    fn finish_run(&mut self, request: &FinishRunRequest) -> Result<FinishRunReceipt> {
        match self.call(&Request::FinishRun {
            request: request.clone(),
        })? {
            Response::FinishRun(receipt)
                if receipt.run_id == request.run_id
                    && receipt.durability.run_id == request.run_id =>
            {
                Ok(receipt)
            }
            Response::FinishRun(_) => Err(protocol_error(
                "namespace.finish_run receipt is for a different run",
            )),
            _ => Err(protocol_error("namespace.finish_run response mismatch")),
        }
    }
    fn fail_run(&mut self, request: &FailedRunRequest) -> Result<()> {
        match self.call(&Request::FailRun {
            request: request.clone(),
        })? {
            Response::FailRun(value) => Ok(value),
            _ => Err(protocol_error("namespace.fail_run response mismatch")),
        }
    }
}
/// Construct only this provider's backend after validating the handshake.
pub fn serve_provider<B: NamespaceSession>(
    id: &str,
    factory: impl FnOnce(&[u8]) -> Result<B>,
) -> Result<()> {
    let (connection, backend) = wire::accept(id, "namespace", |options| {
        let backend = factory(options)?;
        let capabilities = std::collections::BTreeSet::new();
        Ok((backend, capabilities))
    })?;
    serve_session(connection, backend)
}
/// Dispatch this role's schema onto an already-handshaken backend.
///
/// Split out of [`serve_provider`] the same way `umbra-platform` splits its
/// session loop: the transport is injectable, so the real dispatch table is
/// exercised over a socketpair without a provider process.
fn serve_session<B: NamespaceSession>(connection: Connection, mut backend: B) -> Result<()> {
    wire::serve(connection, |request| match request {
        Request::QueryCustody { run, generation } => backend
            .query_custody(run, generation)
            .map(Response::QueryCustody),
        Request::ArmCustody { record } => backend.arm_custody(&record).map(Response::ArmCustody),
        Request::FailCustody { record } => backend.fail_custody(&record).map(Response::FailCustody),
        Request::PrepareFinish { proof } => {
            backend.prepare_finish(&proof).map(Response::PrepareFinish)
        }
        Request::CommitCustody { proof } => {
            backend.commit_custody(&proof).map(Response::CommitCustody)
        }

        Request::ReadLink { path } => backend.read_link(&path).map(Response::ReadLink),
        Request::Stat { path, follow } => backend.stat(&path, follow).map(Response::Stat),
        Request::SetReadLinkBuffer { address, len } => backend
            .set_readlink_buffer(address, len)
            .map(Response::SetReadLinkBuffer),
        Request::ReadAt { path, offset, len } => {
            if len as usize > umbra_core::MAX_IO_BYTES || offset.checked_add(len as u64).is_none() {
                return Err(protocol_error("namespace read exceeds bounds"));
            }
            let mut bytes = vec![0; len as usize];
            let count = backend.read_at(&path, offset, &mut bytes)?;
            if count > bytes.len() {
                return Err(protocol_error("namespace read returned excessive bytes"));
            }
            bytes.truncate(count);
            Ok(Response::ReadAt(bytes))
        }
        Request::List {
            path,
            cursor,
            limit,
        } => backend
            .list(&path, cursor.as_ref(), limit)
            .map(Response::List),
        Request::BaseScript(context, path) => backend
            .base_script(&context, &path)
            .map(Response::BaseScript),
        Request::StartingDirectory(context, path) => backend
            .starting_directory(&context, &path, None)
            .map(Response::StartingDirectory),
        Request::Resolve { context, operation } => {
            backend.resolve(&context, &operation).map(Response::Resolve)
        }
        Request::Prepare { operation, action } => {
            backend.prepare(operation, &action).map(Response::Prepare)
        }
        Request::ObserveResult { operation, result } => backend
            .observe_result(operation, &result)
            .map(Response::ObserveResult),
        Request::Commit { operation } => backend.commit(operation).map(Response::Commit),
        Request::Abort { operation, reason } => {
            backend.abort(operation, &reason).map(Response::Abort)
        }
        Request::Checkpoint { request } => backend
            .checkpoint(&request)
            .map(|checkpoint| Response::Checkpoint(Box::new(checkpoint))),
        Request::RenewWriter => backend.renew_writer().map(Response::RenewWriter),
        Request::FinishRun { request } => backend.finish_run(&request).map(Response::FinishRun),
        Request::FailRun { request } => backend.fail_run(&request).map(Response::FailRun),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;
    use umbra_core::provider::{Hello, Welcome};
    use umbra_core::{
        Durability, DurabilityReceipt, Errno, ErrorKind, ExitStatus, FlushScope, LeaseEpoch, RunId,
        Sequence, UmbraError, WriterId,
    };
    use uuid::Uuid;

    fn run_id() -> RunId {
        RunId(Uuid::from_u128(0x5150))
    }
    fn lease() -> WriterLease {
        WriterLease {
            run_id: run_id(),
            writer_id: WriterId("writer-1".into()),
            epoch: LeaseEpoch(7),
            renewal_token: vec![0xff, 0x00, 0x7f],
            renew_after_millis: 30_000,
        }
    }
    fn finish_request() -> FinishRunRequest {
        FinishRunRequest {
            run_id: run_id(),
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 3,
        }
    }
    /// The root-never-launched state the field's own doc comment names. `None` is
    /// where an asymmetric serde attribute would break the round-trip, so it gets
    /// its own fixture rather than riding on the `Some` one.
    fn finish_request_without_root() -> FinishRunRequest {
        FinishRunRequest {
            run_id: run_id(),
            root_status: None,
            processes_exited: 0,
        }
    }
    fn finish_receipt() -> FinishRunReceipt {
        FinishRunReceipt {
            run_id: run_id(),
            durability: DurabilityReceipt {
                run_id: run_id(),
                writer_epoch: LeaseEpoch(7),
                scope: FlushScope::EntireRun,
                durability: Durability::Local,
                evidence: b"client-fsync".to_vec(),
            },
            completed_through: Sequence(42),
        }
    }
    fn fail_request() -> FailedRunRequest {
        FailedRunRequest {
            run_id: run_id(),
            reason: "tracee aborted".into(),
            tree_terminated: true,
        }
    }
    fn welcome() -> Welcome {
        Welcome {
            id: "fake-namespace".into(),
            role: "namespace".into(),
            version: wire::PROTOCOL_VERSION,
            capabilities: BTreeSet::new(),
        }
    }

    /// Enough of a backend to reach the three lifecycle methods, recording which
    /// one the server dispatched to so a test can prove the call crossed the
    /// wire rather than being answered by an inherited trait default.
    struct FakeBackend {
        calls: Arc<Mutex<Vec<String>>>,
        fail_with: Option<UmbraError>,
    }
    impl FakeBackend {
        fn new(calls: &Arc<Mutex<Vec<String>>>, fail_with: Option<UmbraError>) -> Self {
            Self {
                calls: calls.clone(),
                fail_with,
            }
        }
        fn record<T>(&mut self, call: String, value: T) -> Result<T> {
            self.calls.lock().expect("recorder").push(call);
            match &self.fail_with {
                Some(error) => Err(error.clone()),
                None => Ok(value),
            }
        }
        fn unused<T>(&self) -> Result<T> {
            Err(protocol_error("not exercised by the lifecycle tests"))
        }
    }
    impl NamespaceResolver for FakeBackend {
        fn resolve(&mut self, _: &ProcessContext, _: &FsOp) -> Result<ResolvedAction> {
            self.unused()
        }
    }
    impl NamespaceSession for FakeBackend {
        fn arm_custody(&mut self, record: &umbra_core::CustodyRecord) -> Result<Sequence> {
            self.record(
                format!("arm:{}:{}", record.generation, record.sequence),
                Sequence(9),
            )
        }

        fn prepare(&mut self, _: OperationId, _: &ResolvedAction) -> Result<PreparedAction> {
            self.unused()
        }
        fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
            self.unused()
        }
        fn commit(&mut self, _: OperationId) -> Result<CommitReceipt> {
            self.unused()
        }
        fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
            self.unused()
        }
        fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
            self.unused()
        }
        fn renew_writer(&mut self) -> Result<WriterLease> {
            self.record("renew_writer".into(), lease())
        }
        fn finish_run(&mut self, request: &FinishRunRequest) -> Result<FinishRunReceipt> {
            let call = format!("finish_run:{}", request.processes_exited);
            self.record(call, finish_receipt())
        }
        fn fail_run(&mut self, request: &FailedRunRequest) -> Result<()> {
            let call = format!("fail_run:{}", request.reason);
            self.record(call, ())
        }
    }

    /// Run the real handshake and dispatcher over a socketpair, and hand back a
    /// `Proxy` speaking to them. `Proxy::connect` spawns a provider process and
    /// `Proxy.client` is private, so this construction only works in-module.
    pub(crate) fn connected(
        backend: impl NamespaceSession + Send + 'static,
    ) -> (Proxy, JoinHandle<Result<()>>) {
        let (client_side, server_side) = UnixStream::pair().expect("socketpair");
        let timeout = Duration::from_secs(5);
        let worker = std::thread::spawn(move || {
            let (connection, backend) = wire::accept_connection(
                Connection::new(server_side, timeout),
                "fake-namespace",
                "namespace",
                |_options| Ok((backend, BTreeSet::new())),
            )?;
            serve_session(connection, backend)
        });
        let mut connection = Connection::new(client_side, timeout);
        connection
            .send(&Hello {
                id: "fake-namespace".into(),
                role: "namespace".into(),
                version: wire::PROTOCOL_VERSION,
                required_capabilities: BTreeSet::new(),
                options: Vec::new(),
            })
            .expect("hello");
        let welcome = connection
            .receive::<Result<Welcome>>()
            .expect("welcome frame")
            .expect("welcome");
        assert_eq!(welcome.role, "namespace");
        let proxy = Proxy {
            client: Mutex::new(Client::from_connection(connection, welcome)),
        };
        (proxy, worker)
    }

    /// The proxy closing its connection is how the server loop ends; every test
    /// drops the proxy and expects the loop to report the disconnect.
    pub(crate) fn shut_down(proxy: Proxy, worker: JoinHandle<Result<()>>) {
        drop(proxy);
        assert!(worker.join().expect("server thread").is_err());
    }

    /// The wire codec is `umbra_core::provider::{encode, decode}` (serde_json);
    /// this repo has no second codec, so both directions are checked there.
    ///
    /// Both directions run through the same derived `Serialize`/`Deserialize`, so
    /// between them they catch an *asymmetric* serde change and nothing else: a
    /// symmetric one — renaming a field, reordering variants, retagging an enum —
    /// stays green while breaking every out-of-tree peer. The golden literals below
    /// are the defence against that, and they are the only bytes of this protocol
    /// pinned anywhere in the repo. `PROTOCOL_VERSION` is not a second line of
    /// defence here: it moves for a change to the *transport's* own message
    /// shapes rather than for a namespace payload, so a peer built against an
    /// older crate can still handshake and then fail to decode.
    ///
    /// Update a literal only alongside a deliberate wire-format decision.
    #[test]
    fn lifecycle_wire_pairs_round_trip_and_re_encode_byte_identically() {
        let renew = wire::encode(&Request::RenewWriter).unwrap();
        assert_eq!(renew, br#""RenewWriter""#);
        let Request::RenewWriter = wire::decode::<Request>(&renew).unwrap() else {
            panic!("RenewWriter decoded as another request");
        };
        assert_eq!(
            wire::encode(&wire::decode::<Request>(&renew).unwrap()).unwrap(),
            renew
        );

        let finish = wire::encode(&Request::FinishRun {
            request: finish_request(),
        })
        .unwrap();
        assert_eq!(
            finish,
            br#"{"FinishRun":{"request":{"run_id":"00000000-0000-0000-0000-000000005150","root_status":{"Code":0},"processes_exited":3}}}"#
        );
        let Request::FinishRun { request } = wire::decode::<Request>(&finish).unwrap() else {
            panic!("FinishRun decoded as another request");
        };
        assert_eq!(request.run_id, finish_request().run_id);
        assert_eq!(request.root_status, finish_request().root_status);
        assert_eq!(request.processes_exited, finish_request().processes_exited);
        assert_eq!(
            wire::encode(&Request::FinishRun { request }).unwrap(),
            finish
        );

        let unlaunched = wire::encode(&Request::FinishRun {
            request: finish_request_without_root(),
        })
        .unwrap();
        // An absent root status is `null` on the wire, not an omitted key.
        assert_eq!(
            unlaunched,
            br#"{"FinishRun":{"request":{"run_id":"00000000-0000-0000-0000-000000005150","root_status":null,"processes_exited":0}}}"#
        );
        let Request::FinishRun { request } = wire::decode::<Request>(&unlaunched).unwrap() else {
            panic!("FinishRun decoded as another request");
        };
        assert_eq!(request.run_id, finish_request_without_root().run_id);
        assert_eq!(request.root_status, None);
        assert_eq!(request.processes_exited, 0);
        assert_eq!(
            wire::encode(&Request::FinishRun { request }).unwrap(),
            unlaunched
        );

        let fail = wire::encode(&Request::FailRun {
            request: fail_request(),
        })
        .unwrap();
        assert_eq!(
            fail,
            br#"{"FailRun":{"request":{"run_id":"00000000-0000-0000-0000-000000005150","reason":"tracee aborted","tree_terminated":true}}}"#
        );
        let Request::FailRun { request } = wire::decode::<Request>(&fail).unwrap() else {
            panic!("FailRun decoded as another request");
        };
        assert_eq!(request.run_id, fail_request().run_id);
        assert_eq!(request.reason, fail_request().reason);
        assert_eq!(request.tree_terminated, fail_request().tree_terminated);
        assert_eq!(wire::encode(&Request::FailRun { request }).unwrap(), fail);

        let renewed = wire::encode(&Response::RenewWriter(lease())).unwrap();
        assert_eq!(
            renewed,
            br#"{"RenewWriter":{"run_id":"00000000-0000-0000-0000-000000005150","writer_id":"writer-1","epoch":7,"renewal_token":[255,0,127],"renew_after_millis":30000}}"#
        );
        let Response::RenewWriter(value) = wire::decode::<Response>(&renewed).unwrap() else {
            panic!("RenewWriter decoded as another response");
        };
        assert_eq!(value, lease());
        assert_eq!(
            wire::encode(&Response::RenewWriter(value)).unwrap(),
            renewed
        );

        let receipt = wire::encode(&Response::FinishRun(finish_receipt())).unwrap();
        assert_eq!(
            receipt,
            br#"{"FinishRun":{"run_id":"00000000-0000-0000-0000-000000005150","durability":{"run_id":"00000000-0000-0000-0000-000000005150","writer_epoch":7,"scope":"EntireRun","durability":"Local","evidence":[99,108,105,101,110,116,45,102,115,121,110,99]},"completed_through":42}}"#
        );
        let Response::FinishRun(value) = wire::decode::<Response>(&receipt).unwrap() else {
            panic!("FinishRun decoded as another response");
        };
        assert_eq!(value.run_id, finish_receipt().run_id);
        assert_eq!(value.durability, finish_receipt().durability);
        assert_eq!(value.completed_through, finish_receipt().completed_through);
        assert_eq!(wire::encode(&Response::FinishRun(value)).unwrap(), receipt);

        let failed = wire::encode(&Response::FailRun(())).unwrap();
        assert_eq!(failed, br#"{"FailRun":null}"#);
        let Response::FailRun(value) = wire::decode::<Response>(&failed).unwrap() else {
            panic!("FailRun decoded as another response");
        };
        assert_eq!(wire::encode(&Response::FailRun(value)).unwrap(), failed);
    }

    #[test]
    fn custody_arm_crosses_the_real_dispatcher() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (mut proxy, worker) = connected(FakeBackend::new(&calls, None));
        let record = umbra_core::CustodyRecord {
            run_id: run_id(),
            generation: Uuid::new_v4(),
            sequence: 1,
            state: umbra_core::CustodyPhase::Armed {
                capacity: 64,
                startup_nonce: Uuid::new_v4(),
                participants: vec![umbra_core::CustodyParticipant { pid: 42, birth: 1 }],
            },
        };
        assert_eq!(proxy.arm_custody(&record).unwrap(), Sequence(9));
        assert_eq!(
            *calls.lock().unwrap(),
            [format!("arm:{}:1", record.generation)]
        );
        shut_down(proxy, worker);
    }

    #[test]
    fn lifecycle_calls_reach_the_backend_through_the_dispatcher() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (mut proxy, worker) = connected(FakeBackend::new(&calls, None));

        assert_eq!(proxy.renew_writer().unwrap(), lease());
        let receipt = proxy.finish_run(&finish_request()).unwrap();
        assert_eq!(receipt.run_id, finish_receipt().run_id);
        assert_eq!(receipt.durability, finish_receipt().durability);
        assert_eq!(
            receipt.completed_through,
            finish_receipt().completed_through
        );
        proxy.fail_run(&fail_request()).unwrap();

        // Each request selected its own backend method, with its payload intact.
        assert_eq!(
            *calls.lock().unwrap(),
            ["renew_writer", "finish_run:3", "fail_run:tracee aborted"]
        );
        shut_down(proxy, worker);
    }

    #[test]
    fn a_backend_lifecycle_failure_crosses_the_wire_with_every_field_intact() {
        let mut expected = UmbraError::new(
            ErrorKind::LeaseLost,
            "namespace.finish_run",
            "writer epoch advanced before the completion record was durable",
        )
        .with_errno(Errno(13));
        expected.launch_tree_terminated = true;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (mut proxy, worker) = connected(FakeBackend::new(&calls, Some(expected.clone())));

        let error = proxy.finish_run(&finish_request()).unwrap_err();
        assert_eq!(error.kind, ErrorKind::LeaseLost);
        assert_eq!(error.operation, "namespace.finish_run");
        assert_eq!(
            error.context,
            "writer epoch advanced before the completion record was durable"
        );
        assert_eq!(error.errno, Some(Errno(13)));
        assert!(error.launch_tree_terminated);
        assert_eq!(error, expected);
        // The error travelled in the transport envelope, so the session survives it.
        assert_eq!(*calls.lock().unwrap(), ["finish_run:3"]);
        shut_down(proxy, worker);
    }

    #[test]
    fn a_wrong_response_variant_is_refused_for_every_lifecycle_call() {
        let (client_side, server_side) = UnixStream::pair().expect("socketpair");
        let timeout = Duration::from_secs(5);
        // A well-formed server that answers each right request with a wrong
        // response variant: exactly what the proxy's match arms exist to catch.
        // Every answer is a *valid* response of another method, not a malformed
        // frame, so nothing but the variant check can reject it.
        let worker = std::thread::spawn(move || {
            wire::serve(
                Connection::new(server_side, timeout),
                |request: Request| match request {
                    Request::RenewWriter => Ok(Response::Commit(CommitReceipt {
                        operation_id: OperationId(Uuid::from_u128(9)),
                        sequence: Sequence(1),
                    })),
                    Request::FinishRun { .. } => Ok(Response::RenewWriter(lease())),
                    // `FailRun` is the one of the three whose payload has
                    // `()`-carrying siblings — `Abort`, `ObserveResult`,
                    // `SetReadLinkBuffer` — so its variant guard is the only thing
                    // standing between a copy-paste and a wrong-method reply the
                    // compiler accepts. Answer it with one of those siblings.
                    Request::FailRun { .. } => Ok(Response::Abort(())),
                    _ => Err(protocol_error("unexpected request")),
                },
            )
        });
        let mut proxy = Proxy {
            client: Mutex::new(Client::from_connection(
                Connection::new(client_side, timeout),
                welcome(),
            )),
        };

        for (error, expected) in [
            (
                proxy.renew_writer().unwrap_err(),
                "namespace.renew_writer response mismatch",
            ),
            (
                proxy.finish_run(&finish_request()).unwrap_err(),
                "namespace.finish_run response mismatch",
            ),
            (
                proxy.fail_run(&fail_request()).unwrap_err(),
                "namespace.fail_run response mismatch",
            ),
        ] {
            assert_eq!(error, protocol_error(expected));
            assert_eq!(error.kind, ErrorKind::ProtocolMismatch);
            assert_eq!(error.context, expected);
        }
        shut_down(proxy, worker);
    }

    /// A receipt is durability evidence, and evidence for another run is not
    /// evidence for this one. Two identities have to agree, so the two refusals
    /// below fail different halves of the conjunction: drop either check and one
    /// of them stops being refused. The third call is the control — the guard
    /// must still accept the receipt that does match.
    #[test]
    fn a_finish_run_receipt_for_another_run_is_refused() {
        let other_run = RunId(Uuid::from_u128(0x6060));
        let mut wrong_receipt = finish_receipt();
        wrong_receipt.run_id = other_run;
        let mut wrong_durability = finish_receipt();
        wrong_durability.durability.run_id = other_run;

        let (client_side, server_side) = UnixStream::pair().expect("socketpair");
        let timeout = Duration::from_secs(5);
        let scripted = Arc::new(Mutex::new(vec![
            wrong_receipt,
            wrong_durability,
            finish_receipt(),
        ]));
        let replies = scripted.clone();
        let worker = std::thread::spawn(move || {
            wire::serve(
                Connection::new(server_side, timeout),
                move |request: Request| match request {
                    Request::FinishRun { .. } => Ok(Response::FinishRun(
                        replies.lock().expect("scripted replies").remove(0),
                    )),
                    _ => Err(protocol_error("unexpected request")),
                },
            )
        });
        let mut proxy = Proxy {
            client: Mutex::new(Client::from_connection(
                Connection::new(client_side, timeout),
                welcome(),
            )),
        };

        let mismatch = protocol_error("namespace.finish_run receipt is for a different run");
        // The receipt names another run.
        assert_eq!(proxy.finish_run(&finish_request()).unwrap_err(), mismatch);
        // The receipt names this run, but the storage flush receipt inside it
        // names another -- the half a single top-level check would miss.
        assert_eq!(proxy.finish_run(&finish_request()).unwrap_err(), mismatch);
        // Control: the matching receipt is still accepted.
        let accepted = proxy
            .finish_run(&finish_request())
            .expect("matching receipt");
        assert_eq!(accepted.run_id, finish_request().run_id);
        assert_eq!(accepted.durability.run_id, finish_request().run_id);
        assert!(scripted.lock().unwrap().is_empty(), "all replies consumed");
        shut_down(proxy, worker);
    }
}
