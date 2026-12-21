//! The provider: configuration, product admission and the synchronous
//! [`Storage`] surface.
//!
//! A method whose semantics this provider will never offer answers
//! [`ErrorKind::UnsupportedCapability`]; a method that is authorised but not yet
//! implemented answers [`ErrorKind::NotImplemented`] naming the node that owns it.
//! Nothing here reports a success it did not perform.
//!
//! # Admission comes first
//!
//! [`NfsUserspaceStorage::open_run`] establishes a client incarnation, resolves
//! the run's anchors, and then acquires product admission through
//! [`session::Session`](crate::session::Session) **before** it publishes a
//! [`RunBinding`]. A denied session gets an error and no binding, so
//! one-session-one-Umbra is a property of the type flow rather than a rule a
//! caller is asked to respect. `close_run` releases cooperatively; a release that
//! cannot be proven clean keeps the marker held rather than freeing the run over
//! unsettled I/O.

use std::io::Write as _;

use serde::{Deserialize, Serialize};
use umbra_core::provider::decode;
use umbra_core::{
    BytePath, Durability, ErrorKind, Fencing, FlushRequest, FlushScope, IdempotencyKey, ObjectId,
    OpenRunRequest, RequestContext, Result, RunBinding, StorageAnchor, StorageCapabilities,
    StorageOperation, StoragePath, StorageRequest, StorageResponse, UmbraError, WriterLease,
};
use umbra_storage::{AcquireWriterRequest, DurabilityReceipt, Storage};

use crate::authority::admission::OutstandingIo;
use crate::authority::marker::WriterToken;
use crate::ops::{Operations, OpsContext};
use crate::replay::ReplayLog;
use crate::session::Session;
use crate::state::ProtocolState;
use crate::transport::{Deadline, RawTransport, Stability, Verifier, WireProfile, WriteVerifier};

/// Provider id under which this backend registers. Distinct from the mounted
/// `nfs` adapter, which stays the qualified fallback.
pub const PROVIDER_ID: &str = "nfs-userspace";

/// Storage format version this provider reads and writes.
///
/// The manifest matches `nfs`. Sequential resume requires an empty journal
/// or RJ3 records; mounted version 1 retry records prevent it. Only one
/// writer may hold the run.
pub const FORMAT_VERSION: u32 = 1;

/// The persistence boundary this provider can qualify — the **ceiling** on what
/// a run binding's capabilities advertise and a satisfied [`Storage::flush`]
/// returns, never by itself the value of either.
///
/// [`Durability::Remote`] is what a *qualified* run claims. Normally COMMIT
/// matches the WRITE verifier, acknowledging stable storage (RFC 7530 §16.3).
/// A waiting caller can also recover a missing or torn answer after COMMIT
/// succeeds and readback matches the stored length and SHA-256. The barrier
/// certifies that no write in scope is outstanding, indeterminate or latched-failed.
///
/// What `Remote` asserts is exactly that acknowledgement and that barrier. It does
/// **not** assert anything about the server's hardware, its export's `fsync`
/// policy or its media; it does not assert fencing ([`Fencing::ReadOnly`] is
/// unchanged), an atomic snapshot, or continuous persistence.
///
/// # Reaching this level is earned per run, not assumed
///
/// This constant used to be read straight into both
/// [`crate::ops::Operations::capabilities`] and the `flush` receipt, which made
/// the degradation rule below a sentence a human had to honour: a build with no
/// live transport linked at all still advertised `Remote`. It is now a ceiling
/// that `Operations::durability` applies only when **both** gates
/// hold for the run in hand:
///
/// 1. the bound transport declares
///    [`PersistenceBoundary::RemoteServer`](crate::transport::PersistenceBoundary::RemoteServer)
///    — a property of the implementation compiled in, defaulting to
///    `Unqualified` so that forgetting to declare degrades rather than
///    over-claims; and
/// 2. the crate-private `probe::qualify` completed a synthetic matched-verifier COMMIT
///    cycle against this run's own mount, during this `open_run`.
///
/// Anything else degrades to [`Durability::Local`], which asserts strictly less
/// and so cannot lie, while still clearing the overlay's `!= None` check. That
/// is the same degradation this comment always demanded; it is now the code path
/// rather than the instruction.
pub const QUALIFIED_DURABILITY: Durability = Durability::Remote;

/// Hard cap on the per-object settlement index the barrier ledger keeps.
///
/// A run may touch unboundedly many objects, and the ledger is per-object rather
/// than per-write, so it still needs a ceiling to stay bounded. On overflow the
/// ledger sets its `truncated` flag and stops recording new identities: a scoped
/// flush that names an object past the cap is answered `Err` (indeterminate)
/// rather than a receipt, and the run-wide `EntireRun` barrier — which reads the
/// `unsettled`/`stable_write_failure` predicate, never this map — is unaffected.
const LEDGER_OBJECT_CAP: usize = 4096;

/// Per-run, per-writer-epoch settlement record a `flush` reads to answer a barrier.
///
/// Reset wholesale in [`NfsUserspaceStorage::close_run`], beside `unsettled` and
/// `stable_write_failure`, so it never leaks into the next `open_run`: a reopened
/// run's flush is scoped to what *that* writer wrote, not vacuously to everything
/// ever. Bounded by objects touched, not writes issued — each write is
/// settled-or-failed before `WriteAt` returns, so an aggregate per object is all a
/// barrier needs, and a per-write log would be a real memory hazard on a long run.
#[derive(Debug, Default)]
struct RunLedger {
    /// Object-granular settlement, keyed by the derived contract id
    /// ([`crate::identity::object_id`]), so a scoped flush naming the same ids the
    /// caller derived can be answered from it.
    objects: std::collections::BTreeMap<ObjectId, ObjectSettlement>,
    /// Settled, verifier-matched data writes across the run. Evidence only.
    committed_writes: u64,
    recovered_by_readback: bool,
    /// The last write verifier observed on a matched COMMIT. Evidence only, never
    /// proof: the proof happened at COMMIT time, and retaining a verifier
    /// afterwards proves nothing on its own — it is an audit trail in the receipt.
    last_verifier: Option<WriteVerifier>,
    /// True once `objects` hit [`LEDGER_OBJECT_CAP`] and stopped recording ids.
    truncated: bool,
}

/// What the ledger knows about one object the run mutated.
#[derive(Clone, Debug)]
struct ObjectSettlement {
    /// Bytes acknowledged under matched-verifier COMMITs. Corroboration, not proof.
    committed_bytes: u64,
    /// Stability the WRITE itself reported (never the one requested); the matched
    /// COMMIT that made the bytes stable is evidenced by the run-wide verifier.
    reached: Stability,
    /// Whether any obligation for this object is not yet discharged. This provider
    /// settles a write before `WriteAt` returns, so a recorded object is always
    /// discharged; the flag exists for the scope predicate to read and refuse.
    outstanding: bool,
}

impl RunLedger {
    /// Fold one settled write into the run's aggregate.
    fn record_write(&mut self, settlement: &crate::ops::WriteSettlement) {
        self.committed_writes = self.committed_writes.saturating_add(1);
        self.last_verifier = Some(settlement.verifier);
        if let Some(existing) = self.objects.get_mut(&settlement.object) {
            existing.committed_bytes = existing
                .committed_bytes
                .saturating_add(settlement.committed_bytes);
            existing.reached = settlement.reached;
            existing.outstanding = false;
        } else if self.objects.len() < LEDGER_OBJECT_CAP {
            self.objects.insert(
                settlement.object,
                ObjectSettlement {
                    committed_bytes: settlement.committed_bytes,
                    reached: settlement.reached,
                    outstanding: false,
                },
            );
        } else {
            // The cap is reached and this is a new identity: degrade the answer, not
            // the honesty. A scoped flush for an object we can no longer record must
            // be refused, so mark the ledger truncated and drop the record.
            self.truncated = true;
        }
    }

    /// Whether every named object is recorded and has no outstanding obligation.
    ///
    /// A named object the ledger never recorded — including one dropped after the
    /// cap, or one written by a different writer incarnation — is not a vacuous
    /// `true`: its disposition is unknown to this run, so the caller gets `false`
    /// and `flush` refuses rather than certifying it (firewall case 8).
    fn all_settled(&self, objects: &[ObjectId]) -> bool {
        objects.iter().all(|id| {
            self.objects
                .get(id)
                .is_some_and(|settlement| !settlement.outstanding)
        })
    }
}

/// Server endpoint and run layout for one userspace NFSv4.0 session.
///
/// There is no mount root and no host path: this provider talks to the server
/// itself, so it exposes opaque handles and no `physical_path`. `umbra run`
/// selects the userspace-routing execution path when its live capability probe
/// qualifies this provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NfsUserspaceConfig {
    /// Server host as bytes, exactly as configured. No name resolution policy is
    /// implied here.
    pub host: Vec<u8>,
    /// TCP port. NFS conventionally uses 2049; nothing here assumes it.
    pub port: u16,
    /// Export path on the server, relative to the export root filehandle.
    pub export: BytePath,
    /// Export-relative parent containing run-id directories.
    pub run_parent: BytePath,
    /// Single component naming the tracee-visible anchor within each run.
    pub root_anchor: BytePath,
    /// Single component naming the control anchor within each run.
    pub control_anchor: BytePath,
    /// Deadline applied to each COMPOUND submission.
    pub deadline: Deadline,
}

impl NfsUserspaceConfig {
    /// Decode shipped provider options: the JSON encoding of this struct.
    pub fn from_options(options: &[u8]) -> Result<Self> {
        let config: Self = decode(options)?;
        config.validate()?;
        Ok(config)
    }

    /// Reject a configuration that could not name a containable run.
    pub fn validate(&self) -> Result<()> {
        if self.host.is_empty() || self.host.contains(&0) {
            return Err(config_error("host must be nonempty bytes without NUL"));
        }
        if self.port == 0 {
            return Err(config_error("port must be nonzero"));
        }
        // Export and run parent name components below the server's pseudo-root.
        // Reusing the contract's own path rule rejects an absolute path, a dot or
        // parent component and an empty component, so neither can escape the
        // export or name a host path this provider does not have.
        for relative in [&self.export, &self.run_parent] {
            StoragePath::new(StorageAnchor::Root, relative.as_bytes().to_vec())?;
        }
        for anchor in [&self.root_anchor, &self.control_anchor] {
            let bytes = anchor.as_bytes();
            if bytes.is_empty()
                || bytes.contains(&b'/')
                || bytes == b"."
                || bytes == b".."
                || bytes == b".provider"
            {
                return Err(config_error(
                    "anchor must be a single nonreserved component",
                ));
            }
        }
        if self.root_anchor == self.control_anchor {
            return Err(config_error("anchors must be disjoint"));
        }
        if self.deadline.millis == 0 || self.deadline.millis > 60_000 {
            return Err(config_error("deadline must be in 1..=60000 milliseconds"));
        }
        Ok(())
    }
}

fn config_error(context: &str) -> UmbraError {
    UmbraError::new(ErrorKind::InvalidPath, "config", context)
}

/// An indeterminate barrier: the run holds evidence that neither settles a scope
/// nor latches a specific failure, so `flush` refuses rather than issue a receipt.
///
/// Surfaced as [`ErrorKind::StorageUnavailable`], the crate's kind for an unproven
/// server-side disposition ([`unsettled_detail`] maps the same class), because
/// there is no dedicated "indeterminate" kind and this is exactly that: absence of
/// evidence, which is not evidence of absence.
fn indeterminate(context: &str) -> UmbraError {
    UmbraError::new(ErrorKind::StorageUnavailable, "flush", context)
}

fn unsupported<T>(operation: &str, context: &str) -> Result<T> {
    Err(UmbraError::new(
        ErrorKind::UnsupportedCapability,
        operation,
        context,
    ))
}

/// Userspace NFSv4.0 storage backend.
///
/// With `transport-raw`, [`Self::connect`] binds and qualifies a live transport.
/// Without that feature, it leaves the provider unbound. [`Self::with_facades`]
/// injects a transport and replay log for callers using the facade interfaces.
pub struct NfsUserspaceStorage {
    config: NfsUserspaceConfig,
    transport: Option<Box<dyn RawTransport>>,
    replay: Option<Box<dyn ReplayLog>>,
    /// Proven transfers still awaiting cache maintenance. These belong to the
    /// cache, survive close/open, and are not outstanding server I/O.
    pending_retirement: Vec<PendingRetirement>,
    operations: Option<Operations>,
    /// Umbra-owned NFSv4.0 client state: client id, open owners, seqids, lease.
    state: ProtocolState,
    /// Puts namespace mutations on the wire. Held as a field so a request can
    /// borrow it alongside the transport instead of creating one whose lifetime
    /// would end inside the call that built the context.
    dispatcher: crate::namespace::dispatch::TransportDispatcher,
    /// This provider session's writer identity.
    ///
    /// `OpenRunRequest` names no writer, so the session is the writer: admission
    /// is per Umbra process, which is what one-session-one-Umbra means. A second
    /// process gets a different id and is denied by the marker rather than
    /// sharing this one's authority.
    writer_id: umbra_core::WriterId,
    /// Product admission for the open run. `Some` exactly while a run is open,
    /// because a run that opened without admission is unrepresentable.
    session: Option<Session>,
    /// A refused open may still own the marker. Only explicit close can
    /// use this proof; it grants no access to operations or a writer lease.
    pending_release: Option<(Session, crate::anchor::RunAnchors)>,
    /// Serial of the next run session, folded into every issued
    /// [`StorageHandle`](umbra_core::StorageHandle) so a token from a closed run
    /// cannot be replayed against the next one.
    serial: u64,
    /// Whether [`Self::connect`] reached this configuration's export over a live
    /// NFSv4.0 transport and read the run parent back.
    ///
    /// The gate on [`capabilities::STORAGE_USERSPACE_NFSV4_V1`] and
    /// [`capabilities::STORAGE_USERSPACE_ROUTING_V1`], and it is a *measurement*,
    /// not a configuration flag: `with_facades` leaves it false, so a provider
    /// built over [`crate::fake::FakeTransport`] advertises neither name however
    /// complete its answers are. This mirrors `umbra-storage-nfs`, which gates
    /// `mounted-nfsv4-v1` on its own `validated` for the same reason -- a
    /// declared capability is a claim, and only a live probe qualifies it.
    validated: bool,
    /// Why this provider may no longer act on the open run, once that is settled.
    ///
    /// **R1-002.** Losing writer authority is sticky. A failed renewal, a release
    /// whose effect could not be established, or a completed handover all mean a
    /// successor may already be live, and none of them may be retried into
    /// authority by the next call that happens to find `session` populated.
    authority_loss: Option<AuthorityLoss>,
    /// The recovery that could not be settled, once one has been refused.
    ///
    /// **R3-001.** `docs/design/failure-model.md`'s BLOCKED_RECOVERABLE is a
    /// *state*, not an error return: "stop new mutations and quiesce", retain the
    /// marker, the replay data and the diagnostic, and resume only after the
    /// recovery conditions change. Returning a blocked error and then accepting
    /// the next mutation — or publishing a clean release — is none of that.
    recovery_blocked: Option<UmbraError>,
    /// The original failure of a write or barrier that did not complete.
    ///
    /// **R2-003.** `docs/design/failure-model.md`'s "Server EIO / failed stable
    /// write" row: latch the original failure, and do not issue a clean receipt
    /// or release afterwards. Held verbatim, never replaced by a later error, so
    /// a caller reads the status the server actually returned.
    stable_write_failure: Option<UmbraError>,
    /// Calls this provider issued whose server-side effect is not settled.
    ///
    /// **R1-002.** `close_run` used to assert [`OutstandingIo::Excluded`] purely
    /// because `submit` had returned. Withdrawing a local registration does not
    /// prove the server never received the request, so the evidence is collected
    /// here as it happens and the release reports what it actually knows.
    ///
    /// **I4-001.** Each entry carries the identity and the dispatch phase the
    /// call was interrupted in, not only its error prose, because those are what
    /// a later attempt needs in order to *discharge* it. A ledger of strings can
    /// only ever be added to, which turned R4-001's "resolve bounded outstanding
    /// operations" into a run that could neither mutate nor release.
    unsettled: Vec<UnsettledCall>,
    /// The barrier ledger `flush` reads: an aggregate over the settled writes of
    /// the open run, under its writer epoch. Cleared wholesale in `close_run`
    /// beside `unsettled`, so a reopened run starts empty and its flush is scoped
    /// to what that incarnation wrote.
    ledger: RunLedger,
}

/// Constructed only after matched COMMIT, durable journal settlement and
/// barrier accounting. A recorded result alone cannot construct this proof.
struct PendingRetirement {
    run: umbra_core::RunId,
    key: IdempotencyKey,
    response: StorageResponse,
    _settlement: crate::ops::WriteSettlement,
}

/// How far a call had got when its server-side disposition became unknown.
///
/// **I4-001.** Recorded at the call site, which knows structurally what had been
/// submitted by then, rather than inferred from the error's kind or prose. The
/// distinction the failure model needs is not "which error" but "could a mutation
/// still land under this identity".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DispatchPhase {
    /// Strictly before any durable intent, and strictly read-only on the wire:
    /// consulting the retry journal ([`crate::journal::lookup`], a LOOKUP plus an
    /// anonymous read) or observing the request's preconditions
    /// ([`Operations::observe`], LOOKUP and GETATTR). Neither submits an
    /// operation that can change anything, so a later proof that this key holds
    /// no record leaves nothing outstanding under it.
    BeforeIntent,
    /// The journal's own intent write. It creates the `key-`, `op-` and `pre-`
    /// records `GUARDED4`, so a lost reply leaves a create that may still land;
    /// absence observed now does not exclude it.
    IntentWrite,
    /// The mutation itself, or the settle that records its outcome. The server
    /// may have applied it, and only this key's own settled record can say.
    Effect,
    /// An interrupted intent whose disposition could not be established from
    /// evidence (**R3-001** / **R4-001**). Terminal: never discharged, and
    /// `recovery_blocked` holds the diagnosis that stops the run.
    UnresolvedRecovery,
}

/// One call whose server-side effect this provider cannot rule out.
#[derive(Clone, Debug)]
struct UnsettledCall {
    /// The mutation identity the call was issued under, where it had one.
    ///
    /// **I4-001.** The *idempotency key*, not the operation id. The durable
    /// record namespace (`.provider/retries/key-<hex>`) is keyed on it, and a
    /// caller may mint a fresh `OperationId` for a retry — so an obligation
    /// keyed on the operation id could never be recognised by the very attempt
    /// that resolves it. `None` is a call made outside any request identity, such
    /// as a renewal; nothing discharges those.
    key: Option<IdempotencyKey>,
    /// How far the call had got. See [`DispatchPhase`].
    phase: DispatchPhase,
    /// The original diagnosis, verbatim, for the refusal and the release to carry.
    detail: String,
}

/// Why a provider stopped being able to act on its open run.
///
/// Every variant is terminal for the run: the only way out is `close_run`.
#[derive(Clone, Debug)]
pub enum AuthorityLoss {
    /// Renewal found the marker no longer records this session.
    RenewalFailed(UmbraError),
    /// A release neither provably happened nor provably did not.
    UncertainRelease(UmbraError),
    /// Admission was cooperatively released. The run is no longer this session's.
    Handed,
}

impl AuthorityLoss {
    /// The error a call made after this loss must report.
    fn refuse(&self, operation: &str) -> UmbraError {
        match self {
            Self::RenewalFailed(error) => UmbraError::new(
                ErrorKind::LeaseLost,
                operation,
                format!(
                    "this provider lost writer authority and will not act on the run again \
                     until it is reopened: {error}"
                ),
            ),
            Self::UncertainRelease(error) => UmbraError::new(
                ErrorKind::LeaseLost,
                operation,
                format!(
                    "this provider's admission release could not be proven either way, so a \
                     successor may already hold the run: {error}"
                ),
            ),
            Self::Handed => UmbraError::new(
                ErrorKind::LeaseLost,
                operation,
                "this provider released admission for the run; it holds no authority to act \
                 on it, for reads or for mutations",
            ),
        }
    }
}

impl std::fmt::Debug for NfsUserspaceStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NfsUserspaceStorage")
            .field("config", &self.config)
            .field("transport_bound", &self.transport.is_some())
            .field("replay_bound", &self.replay.is_some())
            .field("run_open", &self.operations.is_some())
            .field("admitted", &self.session.is_some())
            .finish()
    }
}

impl NfsUserspaceStorage {
    /// Build the shipped provider: validate configuration, bind a live NFSv4.0
    /// transport, and qualify it against the configured export.
    ///
    /// This closed `m1_integrate`'s deferred seam. It used to leave
    /// `transport: None`, which made every `open_run` and `execute` answer
    /// [`ErrorKind::StorageUnavailable`] -- "no transport facade is bound to this
    /// provider" -- so the shipped executable could not run a run at all.
    ///
    /// # What earns the capability, and what does not
    ///
    /// With `transport-raw`, binding a socket is not qualification.
    /// `probe_export` reads the
    /// export root filehandle and walks `export/` and `run_parent/`, requiring
    /// each to be a directory on the server, and only that sets
    /// the provider's `validated` flag. [`Self::capabilities`] then advertises
    /// [`umbra_core::capabilities::STORAGE_USERSPACE_NFSV4_V1`] and
    /// [`umbra_core::capabilities::STORAGE_USERSPACE_ROUTING_V1`], and advertises neither
    /// otherwise. The precedent is exact: `umbra-storage-nfs` gates
    /// `mounted-nfsv4-v1` on its own `validated` flag rather than on
    /// configuration.
    ///
    /// # A build without `transport-raw` has nothing to bind
    ///
    /// The feature is off by default so an ordinary workspace build needs no
    /// native toolchain and no libnfs checkout. Such a build keeps
    /// `transport: None` and `validated: false`: it connects, reports its
    /// configuration, and refuses every run for the reason it always did. It
    /// does **not** advertise a capability it cannot meet, which is what keeps
    /// the "declared name is a claim, qualification is measurement" rule true for
    /// a provider whose transport was compiled out.
    pub fn connect(config: NfsUserspaceConfig) -> Result<Self> {
        let mut provider = Self::unbound(config)?;
        provider.bind_live_transport()?;
        Ok(provider)
    }

    /// The configured-but-unbound provider `connect` starts from.
    ///
    /// Also what the three "unbound provider" unit tests below build. They used
    /// to call `connect`, which was correct while `connect` bound nothing -- and
    /// became a live TCP attempt the moment it did, so under `--features
    /// transport-raw` they failed against a port with no server. `connect` is
    /// now the composition of this and [`Self::bind_live_transport`], and the
    /// unbound *state* those tests describe is this constructor's, not
    /// `connect`'s.
    fn unbound(config: NfsUserspaceConfig) -> Result<Self> {
        config.validate()?;
        let instance = NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let state = ProtocolState::new(client_identity(&config, instance));
        let config_for_writer = config.clone();
        Ok(Self {
            config,
            transport: None,
            replay: None,
            pending_retirement: Vec::new(),
            operations: None,
            state,
            dispatcher: crate::namespace::dispatch::TransportDispatcher::new(),
            writer_id: writer_id(&config_for_writer, instance),
            session: None,
            pending_release: None,
            serial: 0,
            validated: false,
            authority_loss: None,
            recovery_blocked: None,
            stable_write_failure: None,
            unsettled: Vec::new(),
            ledger: RunLedger::default(),
        })
    }

    /// Bind `LibnfsRawTransport` and qualify it. Feature-gated: see [`Self::connect`].
    #[cfg(feature = "transport-raw")]
    fn bind_live_transport(&mut self) -> Result<()> {
        use crate::transport::raw::{LibnfsRawTransport, RawTransportConfig};

        let host = String::from_utf8(self.config.host.clone())
            .map_err(|_| config_error("host must be valid UTF-8 for the raw transport"))?;
        let mut raw = RawTransportConfig::loopback(self.config.port);
        raw.host = host;
        // The per-COMPOUND deadline is the configured one, so an operator tuning
        // `deadline` tunes the transport rather than discovering a second,
        // hidden bound. The inflight and reply bounds stay at the conservative
        // `loopback` defaults: nothing in this provider pipelines.
        raw.limits.default_deadline = self.config.deadline;
        let mut transport: Box<dyn RawTransport> =
            Box::new(LibnfsRawTransport::connect(raw).map_err(|error| {
                crate::error::FacadeError::Transport(error).to_umbra("connect")
            })?);
        transport
            .wire_profile()
            .check()
            .map_err(|error| crate::error::FacadeError::Transport(error).to_umbra("connect"))?;
        Self::probe_export(&mut *transport, &self.config)?;
        self.transport = Some(transport);
        self.replay = Some(Box::new(crate::replay::InProcessReplayLog::default()));
        self.pending_retirement.clear();
        self.validated = true;
        Ok(())
    }

    /// A build with the transport compiled out binds nothing and qualifies nothing.
    #[cfg(not(feature = "transport-raw"))]
    fn bind_live_transport(&mut self) -> Result<()> {
        Ok(())
    }

    /// Prove this configuration names a reachable export and run parent.
    ///
    /// Read-only and bounded: `PUTROOTFH; GETFH` and one `LOOKUP` per configured
    /// component. It creates nothing, takes no admission and opens no run -- a
    /// probe that mutated would make connecting to a server a side effect.
    ///
    /// Each component must come back a directory. A server that answers
    /// `NFS4ERR_NOENT` for `run_parent` is a misconfiguration this reports at
    /// connect time, rather than at the first `open_run` after a lease has
    /// already been taken elsewhere.
    #[cfg(feature = "transport-raw")]
    fn probe_export(transport: &mut dyn RawTransport, config: &NfsUserspaceConfig) -> Result<()> {
        use crate::transport::{AttrMask, ComponentName, Nfs4Type};

        let deadline = config.deadline;
        let mut current = transport
            .root_filehandle(deadline)
            .map_err(|error| error.to_umbra("connect.probe"))?;
        for relative in [&config.export, &config.run_parent] {
            for component in relative
                .as_bytes()
                .split(|byte| *byte == b'/')
                .filter(|part| !part.is_empty())
            {
                let name = ComponentName::new(component.to_vec()).map_err(|error| {
                    crate::error::FacadeError::Transport(error).to_umbra("connect.probe")
                })?;
                let (handle, attrs) = transport
                    .lookup(&current, &name, AttrMask::STAT, deadline)
                    .map_err(|error| error.to_umbra("connect.probe"))?;
                if attrs.file_type != Some(Nfs4Type::Directory) {
                    return Err(UmbraError::new(
                        ErrorKind::StorageUnavailable,
                        "connect.probe",
                        format!(
                            "{} is not a directory on the server, so this configuration \
                             names no run parent",
                            String::from_utf8_lossy(component)
                        ),
                    ));
                }
                current = handle;
            }
        }
        Ok(())
    }

    /// Build a provider over supplied facades, real or fake.
    ///
    /// This is the seam that lets downstream nodes develop in parallel: the
    /// consumer code is identical whichever implementation is passed.
    pub fn with_facades(
        config: NfsUserspaceConfig,
        transport: Box<dyn RawTransport>,
        replay: Box<dyn ReplayLog>,
    ) -> Result<Self> {
        config.validate()?;
        transport
            .wire_profile()
            .check()
            .map_err(|error| crate::error::FacadeError::Transport(error).to_umbra("connect"))?;
        let instance = NEXT_INSTANCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let state = ProtocolState::new(client_identity(&config, instance));
        let config_for_writer = config.clone();
        Ok(Self {
            config,
            transport: Some(transport),
            replay: Some(replay),
            pending_retirement: Vec::new(),
            operations: None,
            state,
            dispatcher: crate::namespace::dispatch::TransportDispatcher::new(),
            writer_id: writer_id(&config_for_writer, instance),
            session: None,
            pending_release: None,
            serial: 0,
            validated: false,
            authority_loss: None,
            recovery_blocked: None,
            stable_write_failure: None,
            unsettled: Vec::new(),
            ledger: RunLedger::default(),
        })
    }

    /// The configuration this provider was built with.
    pub fn config(&self) -> &NfsUserspaceConfig {
        &self.config
    }

    fn retry_retirement(&mut self, index: usize) -> Result<()> {
        let pending = &self.pending_retirement[index];
        let result = self
            .replay
            .as_mut()
            .expect("proof belongs to bound cache")
            .retire(&pending.key);
        match result {
            Ok(()) => {
                self.pending_retirement.remove(index);
                Ok(())
            }
            Err(error) => {
                // Even an implementation that changed its map before returning
                // Err has not acknowledged the transfer. Keep the proof.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}",
                    serde_json::json!({
                        "event": "replay_retirement_failed",
                        "run": format!("{:?}", pending.run),
                        "key": format!("{:?}", pending.key),
                        "error": format!("{error:?}")
                    })
                );
                Err(UmbraError::new(
                    ErrorKind::StorageUnavailable,
                    "replay-maintenance",
                    format!("pending replay retirement for {:?}: {error:?}", pending.key),
                ))
            }
        }
    }

    /// The capability names this provider's live probe earned.
    ///
    /// Read by both arms of [`Storage::capabilities`] so an open run cannot
    /// advertise a different set from the one the handshake qualified, and
    /// derived from [`Self::validated`] alone so there is exactly one gate.
    /// Empty whenever no live transport was bound, including every
    /// [`Self::with_facades`] build and every build without `transport-raw`.
    ///
    /// The two names travel together because the same measurement establishes
    /// both: the probe proved a reachable NFSv4.0 export
    /// ([`capabilities::STORAGE_USERSPACE_NFSV4_V1`]) *and* proved it was
    /// reached without a mount, which is precisely the property
    /// [`capabilities::STORAGE_USERSPACE_ROUTING_V1`] names. Splitting the gate
    /// would let a future edit advertise routing over a backend that never
    /// answered.
    fn probed_features(&self) -> std::collections::BTreeSet<String> {
        let mut features = std::collections::BTreeSet::new();
        if self.validated {
            features.insert(umbra_core::capabilities::STORAGE_USERSPACE_NFSV4_V1.to_owned());
            features.insert(umbra_core::capabilities::STORAGE_USERSPACE_ROUTING_V1.to_owned());
        }
        features
    }

    /// The wire profile in use. Always NFSv4.0 / TCP / AUTH_SYS.
    pub fn wire_profile(&self) -> WireProfile {
        self.transport
            .as_ref()
            .map_or(WireProfile::V40_TCP_SYS, |transport| {
                transport.wire_profile()
            })
    }

    fn release_refused_open(&mut self, operation: &str) -> Result<()> {
        use crate::session::SessionRelease;
        let transport = self.transport.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no transport facade is bound to this provider",
            )
        })?;
        let (session, anchors) = self
            .pending_release
            .take()
            .expect("refused open holds admission");
        match session.release(
            transport,
            &mut self.state,
            &anchors,
            OutstandingIo::Excluded,
            operation,
            self.config.deadline,
        ) {
            SessionRelease::Released(_) => Ok(()),
            SessionRelease::Retained { session, error } => {
                self.pending_release = Some((session, anchors));
                Err(error)
            }
            SessionRelease::Uncertain(error) => Err(error),
        }
    }

    /// Borrow the transport facade, or report that none is bound.
    pub fn transport(&mut self) -> Result<&mut dyn RawTransport> {
        match self.transport.as_deref_mut() {
            Some(transport) => Ok(transport),
            None => Err(UmbraError::new(
                ErrorKind::StorageUnavailable,
                "transport",
                "no transport facade is bound to this provider",
            )),
        }
    }

    /// Borrow the replay facade, or report that none is bound.
    pub fn replay(&mut self) -> Result<&mut dyn ReplayLog> {
        match self.replay.as_deref_mut() {
            Some(replay) => Ok(replay),
            None => Err(UmbraError::new(
                ErrorKind::StorageUnavailable,
                "replay",
                "no replay facade is bound to this provider",
            )),
        }
    }

    /// The operations surface of the currently open run, if one is open.
    pub fn operations(&self) -> Option<&Operations> {
        self.operations.as_ref()
    }

    /// The Umbra-owned protocol state: client id, open owners, seqids, lease.
    pub fn state(&mut self) -> &mut ProtocolState {
        &mut self.state
    }

    /// Product admission for the open run, when one is open.
    ///
    /// `None` whenever no run is open. There is no state in which a run is open
    /// and this is `None`: `open_run` publishes a binding only after admission is
    /// granted, and `close_run` drops both together.
    pub fn admission(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// Borrow the three pieces one request needs, or report what is missing.
    ///
    /// Taken together rather than through three accessors because a request needs
    /// all three at once and each accessor would borrow the whole provider.
    /// A mutation context is supplied only while admission is held and a
    /// confirmed client incarnation can supply open owners. It also carries the
    /// retained create verifier and the namespace dispatcher.
    fn request(
        &mut self,
        operation: &str,
        key: Option<&umbra_core::IdempotencyKey>,
        operation_id: umbra_core::OperationId,
    ) -> Result<(&Operations, OpsContext<'_>)> {
        // R1-002: a latched authority loss is checked before anything is
        // borrowed, so no call after the loss can reach a dispatch path.
        if let Some(loss) = &self.authority_loss {
            return Err(loss.refuse(operation));
        }
        let deadline = self.config.deadline;
        let operations = self.operations.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no run is open on this provider",
            )
        })?;
        let transport = self.transport.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no transport facade is bound to this provider",
            )
        })?;
        let replay = self.replay.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no replay facade is bound to this provider",
            )
        })?;
        // Writer authority is exactly the admission `open_run` acquired. Without
        // it there is no mutation context at all, so the operations surface
        // reports the authority gate rather than dispatching.
        let create_verifier = key.map(|key| {
            self.state
                .create_verifiers()
                .verifier_for(key, operation_id)
        });
        let mutations = self.session.as_ref().and_then(|_| {
            self.state
                .incarnation()
                .map(|incarnation| crate::ops::MutationContext {
                    owners: incarnation.open_owners(),
                    create_verifier,
                    namespace: Some(
                        &mut self.dispatcher as &mut dyn crate::namespace::NamespaceDispatcher,
                    ),
                })
        });
        Ok((
            operations,
            OpsContext {
                transport,
                replay,
                mutations,
                deadline,
                settlement: None,
            },
        ))
    }

    /// Borrow the three pieces an authority call needs.
    ///
    /// Returned together for the same reason as [`Self::request`]: each has to
    /// come out of one `&mut self` without the others being borrowed twice.
    #[allow(clippy::type_complexity)]
    fn authority(
        &mut self,
        operation: &str,
    ) -> Result<(
        &Session,
        &Operations,
        &mut dyn RawTransport,
        &mut ProtocolState,
    )> {
        if let Some(loss) = &self.authority_loss {
            return Err(loss.refuse(operation));
        }
        let session = self.session.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no admission is held; open a run first",
            )
        })?;
        let operations = self.operations.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no run is open on this provider",
            )
        })?;
        let transport = self.transport.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no transport facade is bound to this provider",
            )
        })?;
        Ok((session, operations, transport, &mut self.state))
    }

    /// Release the held admission, keeping it on a release that is not clean.
    fn release(&mut self, operation: &str, deadline: Deadline) -> Result<()> {
        // R2-001: a provider that has already lost authority must not publish a
        // release built from its stale proof. `Session::release` overwrites the
        // marker, so doing it here could stamp `Released` at this session's old
        // epoch over evidence that has since changed — destroying exactly the
        // record the failure model requires be preserved and refused. The proof is
        // consumed instead: a session that cannot prove it holds the run holds
        // nothing, and the marker is left exactly as it was found.
        if let Some(loss) = &self.authority_loss {
            let refusal = loss.refuse(operation);
            self.session = None;
            return Err(refusal);
        }
        let Some(session) = self.session.take() else {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no admission is held",
            ));
        };
        let Some(operations) = self.operations.as_ref() else {
            // The run is gone, so the anchors the marker is addressed through are
            // gone too. Putting the session back is the only safe answer: the
            // marker stays held rather than being abandoned in an unknown phase.
            self.session = Some(session);
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no run is open, so the admission marker cannot be addressed",
            ));
        };
        let Some(transport) = self.transport.as_deref_mut() else {
            self.session = Some(session);
            return Err(UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no transport facade is bound to this provider",
            ));
        };
        // R1-002: the disposition is derived from what this provider actually
        // observed, not from the fact that `submit` returned. One COMPOUND per
        // call and one awaited reply rules out *pending* work, but a call whose
        // retirement was never proven drained, or that died with the connection,
        // may still have been received and acted on by the server.
        let outstanding = match self.unsettled.first() {
            None => OutstandingIo::Excluded,
            Some(first) => OutstandingIo::Unknown {
                detail: format!(
                    "{} call(s) issued by this session have unproven server-side disposition;                      first: {}",
                    self.unsettled.len(),
                    first.detail
                ),
            },
        };
        match session.release(
            transport,
            &mut self.state,
            operations.anchors(),
            outstanding,
            operation,
            deadline,
        ) {
            crate::session::SessionRelease::Released(_) => {
                // Admission is gone. The run surface stays addressable only so
                // `close_run` can tear it down; every contract call is refused.
                self.authority_loss = Some(AuthorityLoss::Handed);
                Ok(())
            }
            crate::session::SessionRelease::Retained { session, error } => {
                self.session = Some(session);
                Err(error)
            }
            // The proof was consumed on purpose. Putting a session back here is
            // exactly the revival R1-002 records as unsafe.
            crate::session::SessionRelease::Uncertain(error) => {
                self.authority_loss = Some(AuthorityLoss::UncertainRelease(error.clone()));
                Err(error)
            }
        }
    }

    /// Consult the durable retry journal for `request` (**R1-004**).
    /// Consult the journal for this key, observing nothing (**R3-003**).
    fn journal_lookup(
        &mut self,
        operation: &str,
        request: &StorageRequest,
    ) -> Result<crate::journal::Lookup> {
        let deadline = self.config.deadline;
        let (transport, _, private) = self.journal_scope(operation)?;
        crate::journal::lookup(transport, &private, request, operation, deadline)
    }

    /// Observe the state a fresh or interrupted mutation acts on.
    fn observe_now(
        &mut self,
        operation: &str,
        request: &StorageRequest,
    ) -> Result<crate::ops::Observation> {
        let (operations, mut context) = self.request(
            operation,
            Some(&request.context.idempotency_key),
            request.context.operation_id,
        )?;
        #[cfg(test)]
        if crate::fake::point("observation") {
            return Err(UmbraError::new(
                ErrorKind::Io,
                operation,
                "failed observation",
            ));
        }
        operations.observe(&mut context, request)
    }

    /// Record a fresh intent with its preconditions (**R2-003**).
    fn journal_admit_fresh(
        &mut self,
        operation: &str,
        request: &StorageRequest,
        preconditions: &crate::journal::Preconditions,
    ) -> Result<()> {
        let deadline = self.config.deadline;
        let (transport, owners, private) = self.journal_scope(operation)?;
        crate::journal::admit_fresh(
            transport,
            owners,
            &private,
            request,
            preconditions,
            operation,
            deadline,
        )
    }

    /// Settle an interrupted intent against the state observed now (**R2-003**).
    fn journal_recover(
        &mut self,
        operation: &str,
        request: &StorageRequest,
        recorded: &crate::journal::Preconditions,
        observed: &crate::ops::Observation,
    ) -> Result<crate::journal::Admission> {
        let deadline = self.config.deadline;
        let (transport, owners, private) = self.journal_scope(operation)?;
        crate::journal::recover_interrupted(
            transport, owners, &private, request, recorded, observed, operation, deadline,
        )
    }

    /// Record what a dispatched mutation actually did (**R1-004**).
    fn journal_settle(
        &mut self,
        operation: &str,
        request: &StorageRequest,
        outcome: &Result<StorageResponse>,
    ) -> Result<()> {
        let deadline = self.config.deadline;
        let (transport, owners, private) = self.journal_scope(operation)?;
        crate::journal::settle(
            transport, owners, &private, request, outcome, operation, deadline,
        )
    }

    /// The three pieces the retry journal needs, borrowed together.
    ///
    /// The private anchor is cloned rather than borrowed because `self.operations`
    /// and `self.transport` cannot both be borrowed out of one `&mut self`
    /// otherwise; an `Anchor` is a pinned handle and a run identity, so the clone
    /// names the same object the borrow would have.
    fn journal_scope(
        &mut self,
        operation: &str,
    ) -> Result<(
        &mut dyn RawTransport,
        &mut crate::state::open_owner::OpenOwnerRegistry,
        crate::anchor::Anchor,
    )> {
        let private = self
            .operations
            .as_ref()
            .and_then(|operations| operations.anchors().private())
            .ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    operation,
                    "the run has no .provider directory, so no retry record can be written; a                      mutation without durable replay evidence is refused",
                )
            })?
            .clone();
        let transport = self.transport.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                operation,
                "no transport facade is bound to this provider",
            )
        })?;
        let owners = self
            .state
            .incarnation()
            .ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    operation,
                    "a retry record needs open owners from a confirmed client incarnation",
                )
            })?
            .open_owners();
        Ok((transport, owners, private))
    }

    /// Everything that must hold before a request may have any effect at all.
    ///
    /// **R2-001 / R2-002.** Ordered so the broadest refusal comes first: a
    /// provider that has lost authority answers for nothing, then the run must be
    /// open, then the request must pass the surface's own rules (bounds, run
    /// binding, read-only policy, capability support), and only then is the
    /// presented writer epoch compared against the admitted one.
    ///
    /// Nothing here writes, and nothing here is reachable after the journal has
    /// run. That is the property both findings turn on.
    fn preflight(&self, operation: &str, request: &StorageRequest) -> Result<()> {
        // R2-001: the latch is consulted before the journal, not after it. A
        // provider whose renewal failed must not read a cached answer out of the
        // journal, and must not create index or intent records on the way to
        // discovering it has no authority.
        if let Some(loss) = &self.authority_loss {
            return Err(loss.refuse(operation));
        }
        // R3-001: a blocked recovery is terminal for this run. The original
        // diagnostic is reported verbatim, because the failure model requires the
        // evidence and the diagnosis to be retained, and a fresh generic error
        // would lose the reason the run stopped.
        if request.operation.is_mutation() {
            if let Some(retained) = &self.recovery_blocked {
                return Err(UmbraError::new(
                    ErrorKind::InvalidState,
                    operation,
                    format!(
                        "this run is stopped: an interrupted operation could not be settled \
                         from evidence, and it stays stopped until an operator resolves it. \
                         The original diagnosis was: {retained}"
                    ),
                ));
            }
        }
        // R2-003: a latched write failure stops further mutations. The original
        // error is reported rather than a fresh one, because the failure model
        // requires the first failure to survive: "a later successful flush cannot
        // erase lost-write evidence".
        if request.operation.is_mutation() {
            if let Some(retained) = &self.stable_write_failure {
                return Err(UmbraError::new(
                    ErrorKind::Io,
                    operation,
                    format!(
                        "this run latched a failed write and stops mutating until it is \
                         reopened; the original failure was: {retained}"
                    ),
                ));
            }
        }
        let operations = self.operations.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                operation,
                "no run is open on this provider",
            )
        })?;
        // R2-002: the surface's own rules, run here rather than after the journal.
        operations.preflight(request)?;
        // R1-003: the admitted epoch lives on the session, so the check that a
        // request presents the epoch this provider actually holds belongs here.
        // Neither `umbra_storage::validate_request` (which only asks that *some*
        // epoch is present) nor `MutationIdentity::from_context` (which accepts
        // whatever it is handed) compares it against the admission.
        if request.operation.is_mutation() {
            self.check_presented_epoch(operation, &request.context)?;
        }
        Ok(())
    }

    /// Reject a mutation whose writer epoch is not the admitted one (**R1-003**).
    ///
    /// A stale epoch is a request authorised by an admission this provider no
    /// longer holds; a forged one is a request authorised by an admission that
    /// never existed. Neither may reach a dispatch path.
    fn check_presented_epoch(&self, operation: &str, context: &RequestContext) -> Result<()> {
        let Some(session) = self.session.as_ref() else {
            return Err(UmbraError::new(
                ErrorKind::LeaseLost,
                operation,
                "no admission is held; a mutation cannot be authorised",
            ));
        };
        let current = session.admitted().epoch();
        match context.writer_epoch {
            Some(presented) if presented == current => Ok(()),
            Some(presented) => Err(crate::error::FacadeError::Authority(
                crate::error::AuthorityError::StaleEpoch {
                    held: presented,
                    current,
                },
            )
            .to_umbra(operation)),
            None => Err(crate::error::FacadeError::Authority(
                crate::error::AuthorityError::NoWriterEpoch,
            )
            .to_umbra(operation)),
        }
    }

    /// The durability this provider has actually earned right now.
    ///
    /// One derivation, read by both [`Storage::capabilities`] and the `flush`
    /// receipt, so the two can never disagree. With a run open it is the run's
    /// own probed qualification; with no run open it is the same
    /// [`Durability::None`] floor `capabilities` reports, because without a
    /// bound run there is nothing qualified to claim. `flush` refuses long
    /// before it could observe that floor — case 10 has already returned — so
    /// the arm exists to make the floor total rather than to be reached.
    fn qualified_durability(&self) -> Durability {
        match &self.operations {
            Some(operations) => operations.durability(),
            None => Durability::None,
        }
    }

    /// The `evidence` bytes a satisfied barrier carries.
    ///
    /// Names the method, the writer epoch, the settled-write count, the last
    /// matched verifier and the per-object aggregate the ledger holds, as an audit
    /// trail. The verifier and byte counts are corroboration, not proof — the proof
    /// came from matching verifiers or a COMMIT followed by matching readback.
    /// The blob also disclaims, in words, what `Remote`
    /// does not assert, so a reader of the receipt is not left to infer it.
    fn barrier_evidence(&self, lease: &WriterLease) -> Vec<u8> {
        let ledger = &self.ledger;
        let total_bytes: u64 = ledger.objects.values().map(|o| o.committed_bytes).sum();
        let all_discharged = ledger.objects.values().all(|o| !o.outstanding);
        let reached_label = match ledger
            .objects
            .values()
            .map(|o| o.reached)
            .min_by_key(|s| *s as u8)
        {
            Some(Stability::Unstable) => "unstable+matched-commit",
            Some(Stability::DataSync) => "data_sync",
            Some(Stability::FileSync) => "file_sync",
            None => "none",
        };
        let last_verifier = ledger
            .last_verifier
            .map(|verifier| format!("{:02x?}", verifier.0))
            .unwrap_or_else(|| "none".to_owned());
        let (barrier, proof) = if ledger.recovered_by_readback {
            ("COMMIT", "; recovered_by_readback=true. Asserts: recovery COMMIT succeeded and readback matched; counted writes had matching verifiers, and none in scope is")
        } else {
            ("matched-verifier COMMIT", ". Asserts: the server acknowledged, via matched-verifier COMMIT, that every byte in scope reached its stable storage, and none in scope is")
        };
        format!(
            "nfs-userspace barrier-flush v1: {barrier} completeness barrier; \
             writer_epoch={epoch}; committed_writes={writes}; objects={objects}{truncated}; \
             committed_bytes={bytes}; weakest_write_reached={reached}; all_discharged={discharged}; \
             last_verifier={verifier}{proof} \
             outstanding. Does NOT assert server hardware, export fsync policy or media; writer \
             fencing (ReadOnly, unchanged); an atomic snapshot; or continuous persistence.",
            epoch = lease.epoch.0,
            writes = ledger.committed_writes,
            objects = ledger.objects.len(),
            truncated = if ledger.truncated { " (truncated)" } else { "" },
            bytes = total_bytes,
            reached = reached_label,
            discharged = all_discharged,
            verifier = last_verifier,
        )
        .into_bytes()
    }

    /// Put the run into the terminal blocked state, retaining `error` verbatim.
    ///
    /// **R4-001.** Called from the paths that *are* unresolved recovery, rather
    /// than from a predicate over the error's kind or prose. An observation that
    /// failed with `InvalidPath` carries no blocked marker and is not
    /// `CorruptJournal`, but the run is in exactly the same state as if it had:
    /// an interrupted intent whose disposition could not be established.
    fn block_recovery(&mut self, operation: &str, key: &IdempotencyKey, error: &UmbraError) {
        if self.recovery_blocked.is_none() {
            self.recovery_blocked = Some(error.clone());
        }
        self.unsettled.push(UnsettledCall {
            key: Some(key.clone()),
            phase: DispatchPhase::UnresolvedRecovery,
            detail: format!("{operation}: unresolved recovery: {}", error.context),
        });
    }

    /// Note a failed request: its disposition, and the write latch it may trip.
    ///
    /// **R2-003.** Called at every stage a mutation can fail — observing the
    /// preconditions, the journal's own round trips, and the dispatch itself —
    /// because an `NFS4ERR_IO` during any of them leaves a write that did not
    /// complete, which is the failure model's "Server EIO / failed stable write"
    /// row whichever call reported it.
    fn note_failure(
        &mut self,
        operation: &str,
        request: &StorageRequest,
        phase: DispatchPhase,
        error: &UmbraError,
    ) {
        self.observe_disposition(
            operation,
            Some(&request.context.idempotency_key),
            phase,
            error,
        );
        // R3-001: a blocked recovery becomes a provider state, and it counts as
        // unsettled work so the release that follows cannot be reported clean.
        // An interrupted intent that could not be settled is precisely "uncertain
        // old I/O" — handing the run on over it is what the failure model forbids.
        // A corrupt record is the failure model's CORRUPTED row — "preserve
        // remaining bytes; refuse automatic repair" — and it stops the run for the
        // same reason a contradictory one does: what the journal says about this
        // run can no longer be read, so nothing further may be built on it.
        let stops_the_run = crate::journal::is_blocked(error)
            || crate::journal::is_version_refusal(error)
            || error.kind == ErrorKind::CorruptJournal;
        if stops_the_run && self.recovery_blocked.is_none() {
            self.recovery_blocked = Some(error.clone());
            self.unsettled.push(UnsettledCall {
                key: Some(request.context.idempotency_key.clone()),
                phase: DispatchPhase::UnresolvedRecovery,
                detail: format!("{operation}: unsettled recovery: {}", error.context),
            });
        }
        // R2-003, widened by R3-001: any journalled mutation whose I/O failed —
        // not only a `WriteAt` — latches. A FILE_SYNC journal write for a Rename
        // or Create that fails leaves exactly the same unresolved record, and the
        // old request-kind filter let those through.
        if request.operation.is_mutation()
            && error.kind == ErrorKind::Io
            && self.stable_write_failure.is_none()
        {
            self.stable_write_failure = Some(error.clone());
            self.unsettled.push(UnsettledCall {
                key: Some(request.context.idempotency_key.clone()),
                // A write that did not complete is a latched, terminal state of
                // its own (R2-003). It is never discharged by a later attempt.
                phase: DispatchPhase::UnresolvedRecovery,
                detail: format!("{operation}: latched write failure: {}", error.context),
            });
        }
    }

    /// Record a `WRITE(UNSTABLE)` that landed but whose `COMMIT` failed — durability
    /// unproven — as an unresolved-recovery obligation (**CR-2**).
    ///
    /// [`Self::note_failure`] records the transport case (`StorageUnavailable` →
    /// `unsettled`) and the I/O case (`Io` → `stable_write_failure`), but a COMMIT
    /// may legitimately return `NFS4ERR_ACCESS`/`STALE`/`INVAL`/… which map to
    /// `Denied`/`StaleHandle`/`InvalidInput` and trip neither. Left alone, such a
    /// write leaves no ledger entry and no marker, and `flush(EntireRun)` certifies
    /// `Remote` over bytes still in the server's volatile storage — the exact
    /// durability-without-evidence lie the firewall exists to prevent (audit §F
    /// case 3). The obligation is [`DispatchPhase::UnresolvedRecovery`], so it
    /// survives `discharge_settled` and keeps `flush` refusing until the run is
    /// reopened; it does not set `recovery_blocked`, staying an outstanding
    /// obligation in the existing ledger rather than a new terminal state.
    fn note_unproven_commit(&mut self, operation: &str, key: &IdempotencyKey, error: &UmbraError) {
        self.unsettled.push(UnsettledCall {
            key: Some(key.clone()),
            phase: DispatchPhase::UnresolvedRecovery,
            detail: format!(
                "{operation}: WRITE(UNSTABLE) landed but its COMMIT did not prove it stable: {}",
                error.context
            ),
        });
    }

    /// Record a call whose server-side effect this provider cannot rule out.
    ///
    /// **R1-002.** Only failures that leave the request possibly *received* count.
    /// A refusal before dispatch (`QueueFull`), a malformed reply, or a deadline
    /// whose retirement was proven drained leave nothing outstanding.
    fn observe_disposition(
        &mut self,
        operation: &str,
        key: Option<&IdempotencyKey>,
        phase: DispatchPhase,
        error: &UmbraError,
    ) {
        let Some(detail) = unsettled_detail(operation, error) else {
            return;
        };
        self.unsettled.push(UnsettledCall {
            key: key.cloned(),
            phase,
            detail,
        });
    }

    /// Retire the obligation a proven-absent record discharges (**I4-001**).
    ///
    /// Called only from the fresh-key branch, where `journal::lookup` has just
    /// answered `Fresh` for this key over a healthy round trip. That answer
    /// proves the key holds no durable intent, which resolves an obligation
    /// raised *before* any intent write was attempted: nothing that mutates was
    /// submitted under it, so there is no delayed write for absence to mis-read.
    ///
    /// Deliberately narrow. An obligation from the intent write itself, or from a
    /// dispatch, is not discharged here — a `GUARDED4` record create or the
    /// mutation itself may still land, and absence alone does not exclude that.
    /// Obligations under every *other* key stay exactly where they were, so one
    /// resolved call does not open the gate for the rest.
    fn discharge_pre_intent(&mut self, key: &IdempotencyKey) {
        self.unsettled.retain(|call| {
            call.phase != DispatchPhase::BeforeIntent || call.key.as_ref() != Some(key)
        });
    }

    /// Retire every obligation this key's settled record now accounts for
    /// (**I4-001**).
    ///
    /// A record carrying a settled result — read back, reconstructed by recovery,
    /// or written by the settle that follows a dispatch — *is* the disposition
    /// the ledger was holding the run open for, so continuing to refuse new work
    /// over it refuses it for an operation whose outcome is durably known.
    ///
    /// [`DispatchPhase::UnresolvedRecovery`] survives: a blocked recovery and a
    /// latched write failure are terminal states with their own retained
    /// diagnosis, not obligations a later settle can answer.
    fn discharge_settled(&mut self, key: &IdempotencyKey) {
        self.unsettled.retain(|call| {
            call.phase == DispatchPhase::UnresolvedRecovery || call.key.as_ref() != Some(key)
        });
    }
}

/// Whether an error leaves a dispatched request's server-side effect unknown.
///
/// Every transport failure in this crate surfaces as
/// [`ErrorKind::StorageUnavailable`] (`FacadeError::to_umbra`), which covers a
/// lost connection, an elapsed deadline and a cancelled call — each of which can
/// leave a request already received and applied by the server.
///
/// A failure that carries an NFS status is *not* outstanding: the server answered,
/// so the outcome is known even though it is an error. A refusal before dispatch
/// is not outstanding either, but it arrives as `StorageUnavailable` too, so it is
/// counted here. That direction is deliberate: over-reporting keeps the marker
/// held and only costs a cooperative handover, while under-reporting is the
/// two-live-owners failure R1-002 describes.
fn unsettled_detail(operation: &str, error: &UmbraError) -> Option<String> {
    match error.kind {
        ErrorKind::StorageUnavailable => Some(format!("{operation}: {}", error.context)),
        _ => None,
    }
}

/// A discriminator making each provider instance its own NFSv4 client.
///
/// RFC 7530 §9.1.1 identifies a client by its id *string*. Two providers sharing
/// one string are one client to the server, so the second `SETCLIENTID_CONFIRM`
/// with a different verifier is answered `NFS4ERR_CLID_INUSE` — the server
/// correctly refusing to let one client silently displace another's state. Two
/// providers are two clients, so they get two strings.
static NEXT_INSTANCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The client identity this provider instance presents in SETCLIENTID.
///
/// Stable for the instance's lifetime, which is what a reconnect needs: a v4.0
/// `CLAIM_PREVIOUS` reclaim inside the server's grace window works only if the
/// reconnecting client presents the same id string it held before.
///
/// It is deliberately *not* stable across processes. The boot verifier changes on
/// restart anyway, so a restarted process is a new incarnation that cannot prove
/// it still owns the old state — and `authority_recovery` denies a restarted
/// process the admission marker for the same reason.
fn client_identity(
    config: &NfsUserspaceConfig,
    instance: u64,
) -> crate::state::client_id::ClientIdentity {
    let label = format!(
        "umbra:{}:{}:{}:{}:{}:{instance}",
        String::from_utf8_lossy(&config.host),
        config.port,
        String::from_utf8_lossy(config.export.as_bytes()),
        String::from_utf8_lossy(config.run_parent.as_bytes()),
        std::process::id(),
    );
    crate::integration::identity_for(&label, boot_verifier())
}

/// A per-process boot verifier.
///
/// Uniqueness matters more than unpredictability: its whole job is to tell the
/// server that this incarnation is not the previous one. Two incarnations that
/// shared a verifier would be indistinguishable to the server's client table.
fn boot_verifier() -> Verifier {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64);
    let pid = u64::from(std::process::id());
    Verifier((nanos ^ pid.rotate_left(32)).to_be_bytes())
}

/// The token this session records in the run's admission marker.
///
/// Derived from the run and writer the caller named, so the same session
/// re-presenting itself produces the same token. It is an identity, never a
/// capability: `authority_recovery` denies a held marker *even to the same
/// token*, so possessing this grants nothing on its own.
fn writer_token(run: umbra_core::RunId, writer: &umbra_core::WriterId) -> WriterToken {
    let mut bytes = *run.0.as_bytes();
    for (slot, byte) in bytes
        .iter_mut()
        .zip(writer.0.as_bytes().iter().cycle().take(16))
    {
        *slot ^= byte;
    }
    WriterToken(bytes)
}

/// This provider session's writer identity.
///
/// Endpoint and layout so two providers pointed at different runs are different
/// writers, plus the process id so two processes against the *same* run are too
/// — which is the case admission exists to deny.
fn writer_id(config: &NfsUserspaceConfig, instance: u64) -> umbra_core::WriterId {
    umbra_core::WriterId(format!(
        "{PROVIDER_ID}:{}:{}:{}:{}:{instance}",
        String::from_utf8_lossy(&config.host),
        config.port,
        String::from_utf8_lossy(config.run_parent.as_bytes()),
        std::process::id(),
    ))
}

/// Milliseconds since the epoch, for the lease clock.
///
/// The lease clock measures this session's own idleness so it can renew before
/// the server would drop it. It never decides admission: nothing in
/// [`Session`](crate::session::Session) reads a clock.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl Storage for NfsUserspaceStorage {
    /// Only what an open run can actually meet.
    ///
    /// An open run advertises what that run proved: `operations.capabilities()`
    /// returns [`QUALIFIED_DURABILITY`] when the bound transport declared a
    /// remote persistence boundary *and* this run's probe completed a
    /// matched-verifier COMMIT cycle across it, and `Durability::Local`
    /// otherwise — the level a satisfied `flush` then delivers, because the
    /// receipt reads the same derivation. Without a bound transport there is
    /// nothing qualified to claim at all, so the unbound floor is
    /// `Durability::None`. In every case `Fencing::ReadOnly` stays: this
    /// provider has no independent termination verifier, and the barrier says
    /// nothing about fencing.
    ///
    /// The finite I/O and page limits are zero until a run is open, because
    /// without a bound transport there is no bound to honour. Advertising a limit
    /// the provider could not meet would fail a caller's request after it had
    /// already been shaped around the claim.
    fn capabilities(&self) -> StorageCapabilities {
        match &self.operations {
            Some(operations) => {
                let mut capabilities = operations.capabilities();
                capabilities.features.extend(self.probed_features());
                capabilities
            }
            None => StorageCapabilities {
                features: self.probed_features(),
                durability: Durability::None,
                strict_remote_persistence: false,
                fencing: Fencing::ReadOnly,
                // No kernel-visible path exists: this is a userspace client.
                kernel_shadow: false,
                complete_emulation: false,
                hard_links: false,
                logical_symlinks: false,
                xattrs: false,
                atomic_replace: false,
                atomic_swap: false,
                max_io_bytes: 0,
                max_directory_entries: 0,
            },
        }
    }

    fn open_run(&mut self, request: &OpenRunRequest) -> Result<RunBinding> {
        if self.pending_release.is_some() {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "open_run",
                "a refused open still holds the writer marker; call close_run first",
            ));
        }
        if self.operations.is_some() {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "open_run",
                "a run is already open; close it before opening another",
            ));
        }
        let deadline = self.config.deadline;
        let serial = self.serial;
        let config = self.config.clone();
        // A newly admitted run starts with no lost authority and nothing
        // outstanding. `close_run` clears both as well; doing it here too means a
        // run that is opened after a failed close cannot inherit the old verdict.
        self.authority_loss = None;
        self.recovery_blocked = None;
        self.stable_write_failure = None;
        self.unsettled.clear();
        let transport = self.transport.as_deref_mut().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::StorageUnavailable,
                "open_run",
                "no transport facade is bound to this provider",
            )
        })?;

        // A confirmed client incarnation first: the admission marker's opens are
        // sequenced through this session's open owners, so admission cannot be
        // taken by a client the server has not confirmed.
        if self.state.incarnation().is_none() {
            let root = transport
                .root_filehandle(deadline)
                .map_err(|error| error.to_umbra("open_run"))?;
            let outcome = self
                .state
                .establish(transport, &root, now_millis(), deadline);
            match outcome.error().cloned() {
                None => {
                    let incarnation = outcome
                        .established()
                        .expect("an outcome carrying no error is established");
                    self.state.adopt(incarnation);
                }
                Some(error) => return Err(error.to_umbra("open_run")),
            }
        }

        // Failure must not publish a partially usable binding, so the surface is
        // built completely before anything is stored on the provider.
        let mut operations = Operations::open(transport, &config, request, serial, deadline)?;

        // Both adapters provision the same manifest, epoch and empty retries directory.
        if request.intent == umbra_core::OpenRunIntent::CreateNew {
            let private = operations.anchors().private().ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    "open_run",
                    "a created run must have a .provider directory",
                )
            })?;
            let owners = self
                .state
                .incarnation()
                .ok_or_else(|| {
                    UmbraError::new(
                        ErrorKind::InvalidState,
                        "open_run",
                        "creating run state needs open owners from a confirmed incarnation",
                    )
                })?
                .open_owners();
            crate::anchor::provision_private_state(
                transport,
                owners,
                private,
                request.run_id,
                &request.immutable_base,
                FORMAT_VERSION,
                deadline,
            )?;
        }

        // R1-005: an existing run's own durable evidence is read and validated
        // before admission. `OpenExisting` used to check the caller's format
        // version and nothing else, so a run whose manifest named another base,
        // another run or another format was admitted, and a missing or malformed
        // manifest was indistinguishable from a healthy one.
        //
        // The epoch floor comes from the same read. A run the mounted adapter
        // released cleanly has no marker but may have reached epoch 7; creating a
        // fresh marker at epoch 1 there would regress the run's authority epoch.
        let epoch_floor = if request.intent == umbra_core::OpenRunIntent::CreateNew {
            umbra_core::LeaseEpoch(0)
        } else {
            let private = operations.anchors().private().ok_or_else(|| {
                UmbraError::new(
                    ErrorKind::InvalidState,
                    "open_run",
                    "the run has no .provider directory, so its recorded identity cannot be                      read; opening without one would be an unverified session",
                )
            })?;
            let persisted = crate::anchor::read_persisted_state(
                transport,
                private,
                request.run_id,
                &request.immutable_base,
                FORMAT_VERSION,
                deadline,
            )?;
            // Refuse an existing mounted journal before creating a writer marker
            // that the mounted adapter cannot reuse, even after release.
            crate::journal::check_versions(transport, private, deadline, false)?;
            persisted.epoch
        };

        // Product admission, before the binding exists. A denial returns here and
        // leaves `self.operations` untouched, so the caller has nothing to use.
        let writer = self.writer_id.clone();
        let session = Session::admit(
            transport,
            &mut self.state,
            operations.anchors(),
            crate::session::Claim {
                run: request.run_id,
                token: writer_token(request.run_id, &writer),
                writer,
                epoch_floor,
            },
            deadline,
        )?;

        // A mounted writer could have written and released between the first
        // scan and admission. Check under the lock before publishing a binding.
        let mut pending = Vec::new();
        if request.intent == umbra_core::OpenRunIntent::OpenExisting {
            let private = operations.anchors().private().expect("validated above");
            match crate::journal::check_versions(
                transport,
                private,
                deadline,
                !operations.policy().read_only,
            ) {
                Ok(writes) => pending = writes,
                Err(mut refusal) => {
                    // Only reads have run since admission. No mutation is outstanding.
                    self.pending_release = Some((session, operations.anchors().clone()));
                    if let Err(error) = self.release_refused_open("open_run") {
                        refusal
                            .context
                            .push_str(&format!("; writer release not proven: {error}"));
                        if self.pending_release.is_some() {
                            refusal
                                .context
                                .push_str("; writer marker retained, call close_run to release it");
                        }
                    }
                    return Err(refusal);
                }
            }
        }

        // The persistence boundary is proven here, and nowhere else.
        //
        // Placement is load-bearing at both ends. It cannot run earlier: the
        // probe's OPEN is sequenced through the open owners of a *confirmed*
        // incarnation, and those exist only once `Session::admit` above has
        // returned. It cannot run later: `operations.binding()` on the next line
        // publishes `capabilities.durability` to the caller, and a binding built
        // before the probe would advertise a claim this run had not earned.
        //
        // A read-only run is never probed and so never qualifies. That is the
        // honest answer rather than a gap: `preflight` refuses every mutation on
        // such a run, so the cycle cannot be driven, and a boundary that was
        // never proven must not be claimed.
        //
        // Nothing here can fail the open. `probe::qualify` consumes every error
        // it meets and yields only this boolean; in particular it never records
        // into `unsettled`, `stable_write_failure`, `recovery_blocked` or the
        // barrier ledger. A probe that failed means "this run may not claim
        // `Remote`" and must never come to mean "this run can never flush".
        let qualified = match (
            operations.policy().read_only,
            operations.anchors().private(),
            self.state.incarnation(),
        ) {
            (false, Some(private), Some(incarnation)) => {
                // `private` borrows `operations`, so the qualification is
                // computed before the surface is mutated below.
                crate::probe::qualify(transport, incarnation.open_owners(), private, deadline)
            }
            _ => false,
        };
        operations.qualify_boundary(qualified);

        let mut binding = operations.binding();
        // Report the identity the durable marker now holds.
        //
        // This provider admits in `open_run`, before any binding exists, so by
        // the time a caller could name a writer the marker already names one --
        // and `acquire_writer` refuses to hand this session's lease to a
        // different name, because doing so would report an admission that writer
        // never obtained. Publishing the identity here is what lets a caller
        // acquire under it instead of guessing; `RunBinding::admitted_writer`
        // states the rule, and `run`/`resume` follow it.
        binding.admitted_writer = Some(session.lease().writer_id.clone());
        self.serial = self.serial.saturating_add(1);
        self.operations = Some(operations);
        let epoch = session.admitted().epoch();
        self.session = Some(session);
        for write in pending {
            // A request of this epoch can still be presented with its bytes.
            // Only a prior writer's unanswered request has lost its caller.
            if write.context.run_id != request.run_id
                || !matches!(write.context.writer_epoch,Some(old) if old.0<epoch.0)
            {
                continue;
            }
            let mut replacing = false;
            let Ok(now) = self.observe_now("open_run", &write) else {
                continue;
            };
            let result = {
                let (transport, owners, private) = self.journal_scope("open_run")?;
                crate::journal::settle_unanswered(
                    transport,
                    owners,
                    &private,
                    &write,
                    &now,
                    deadline,
                    &mut replacing,
                )
            };
            if let Err(mut error) = result {
                // A lost reply to either the record write or its size update
                // leaves the same outstanding work as ordinary settlement.
                if replacing {
                    self.note_failure("open_run", &write, DispatchPhase::Effect, &error);
                }
                if let Err(close) = self.close_run() {
                    error.context.push_str(&format!(
                        "; writer release not proven, marker retained: {close}"
                    ));
                }
                return Err(error);
            }
        }
        // The binding's capabilities are **this provider's own answer for this
        // run**, taken from the one place that produces it rather than from a
        // second expression that could drift from it.
        //
        // `Operations::binding` fills them from `Operations::capabilities`, which
        // does not know about `probed_features` -- so the binding advertised a
        // strictly smaller set than `Storage::capabilities` did, and a consumer
        // that adopts the binding (every `umbra-storage::provider::Proxy` does)
        // silently disagreed with the provider it fronts for the life of the run.
        // Reading the value back through the trait, after the surface is
        // installed, makes the two the same expression.
        binding.capabilities = <Self as Storage>::capabilities(self);
        Ok(binding)
    }

    fn acquire_writer(&mut self, request: &AcquireWriterRequest) -> Result<WriterLease> {
        if request.takeover != umbra_core::TakeoverPolicy::Refuse {
            // Expiry is never proof of former-writer termination, and no
            // independent verifier exists, so takeover is refused outright.
            return unsupported(
                "acquire_writer",
                "takeover requires independently confirmed termination",
            );
        }
        // Admission is acquired by `open_run`, not here: a run this provider has
        // open is a run it was already admitted to. This method hands back the
        // lease for that admission, and refuses to invent one for a different
        // run or a different writer.
        let session = self.session.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                "acquire_writer",
                "no run is open on this provider, so no admission is held",
            )
        })?;
        let lease = session.lease();
        if lease.run_id != request.run_id {
            return Err(UmbraError::new(
                ErrorKind::InvalidInput,
                "acquire_writer",
                "this provider holds admission for a different run",
            ));
        }
        if lease.writer_id != request.writer_id {
            // The marker names one writer. Handing this lease to a different
            // writer id would report an admission that writer never obtained.
            return Err(UmbraError::new(
                ErrorKind::LeaseLost,
                "acquire_writer",
                "the run's admission marker records a different writer",
            ));
        }
        Ok(lease)
    }

    fn renew_writer(&mut self, lease: &WriterLease) -> Result<WriterLease> {
        let deadline = self.config.deadline;
        // A lease this session never issued is a rejected argument, not a lost
        // admission: nothing about the durable marker has been observed yet. Only
        // the marker re-proof below can latch authority loss (R1-002).
        {
            let (session, ..) = self.authority("renew_writer")?;
            if !session.owns_lease(lease) {
                return Err(UmbraError::new(
                    ErrorKind::LeaseLost,
                    "renew_writer",
                    "the presented lease is not the one this session holds",
                ));
            }
        }
        let renewed = {
            let (session, operations, transport, state) = self.authority("renew_writer")?;
            session.renew(transport, state, operations.anchors(), lease, deadline)
        };
        match renewed {
            Ok(lease) => Ok(lease),
            // R1-002: a renewal that could not re-prove this session's ownership
            // is terminal. Returning the error and leaving the session installed
            // let the very next mutation build a context and dispatch anyway.
            Err(error) => {
                self.observe_disposition("renew_writer", None, DispatchPhase::Effect, &error);
                self.authority_loss = Some(AuthorityLoss::RenewalFailed(error.clone()));
                Err(error)
            }
        }
    }

    fn release_writer(&mut self, lease: &WriterLease) -> Result<()> {
        let deadline = self.config.deadline;
        {
            let (session, _, _, _) = self.authority("release_writer")?;
            if session.lease() != *lease {
                return Err(UmbraError::new(
                    ErrorKind::LeaseLost,
                    "release_writer",
                    "the presented lease is not the one this session holds",
                ));
            }
        }
        self.release("release_writer", deadline)
    }

    fn execute(&mut self, request: &StorageRequest) -> Result<StorageResponse> {
        let operation = crate::capability::operation_name(&request.operation);
        // R2-001 / R2-002: one gate, before anything durable happens. This used to
        // be two half-checks in the wrong places — the epoch here, and everything
        // else inside `Operations::execute`, which the journal already ran ahead
        // of. A request naming another run, a mutation on a read-only run, an
        // unsupported operation or an oversized one therefore consumed an
        // operation id and left `GUARDED4`-created index and intent records in
        // `.provider/retries` before being refused.
        self.preflight(operation, request)?;
        // R1-004: every supported mutation goes through the durable retry journal
        // before it reaches the wire. A recorded key is answered from its record
        // and never re-dispatched; a fresh key has its request identity persisted as
        // an intent first, so a lost reply can be reconciled from evidence rather
        // than by re-deriving the answer from the namespace as it stands now.
        //
        // Reads are not journalled: they have no effect to reconcile, and
        // recording one would consume durable space per lookup.
        let journalled = request.operation.is_mutation();
        // Whether this call is replaying an interrupted intent. A redispatch that
        // then fails on pre-existence is the exclusive verifier refusing to
        // recognise the object as ours, which is a safe give-up rather than an
        // ordinary settled failure (R4-002).
        let mut recovering = false;
        let mut recovered_target = None;
        if journalled {
            // R3-003: the record is consulted *before* anything about the
            // request's target is observed. A settled key's answer is its record;
            // making it depend on resolving the target again meant a completed
            // operation could stop being answerable because an external editor
            // later replaced a path component with a symlink, or made the lookup
            // fail with ACCESS. The journal itself stays readable in both cases.
            //
            // The journal's own round trips can still fail the way a dispatched
            // mutation can, so their disposition is observed too (R1-002).
            let found = match self.journal_lookup(operation, request) {
                Ok(found) => found,
                Err(error) => {
                    // I4-001: the lookup is a LOOKUP and an anonymous read. It
                    // submits nothing that can change the run, so an obligation
                    // it raises is one a later proof of absence can discharge.
                    self.note_failure(operation, request, DispatchPhase::BeforeIntent, &error);
                    return Err(error);
                }
            };
            match found {
                // Settled: answered from the record, target untouched.
                crate::journal::Lookup::Recorded(result) => {
                    // I4-001: the record settles this key's disposition, so any
                    // obligation still standing under it is discharged rather
                    // than left to refuse the run's next unrelated mutation.
                    self.discharge_settled(&request.context.idempotency_key);
                    if let Some(index) = self.pending_retirement.iter().position(|pending| {
                        pending.run == request.context.run_id
                            && pending.key == request.context.idempotency_key
                            && result.as_ref().ok() == Some(&pending.response)
                    }) {
                        let _ = self.retry_retirement(index);
                    }
                    return result;
                }
                crate::journal::Lookup::Fresh => {
                    // R4-001: a call whose server-side disposition this provider
                    // could not establish leaves the run in the failure model's
                    // RECOVERING posture — "stop new mutations and quiesce;
                    // resolve bounded outstanding operations". Round 3 recorded
                    // those calls and let the *release* refuse over them, but
                    // mutation admission went on accepting fresh work: a timed-out
                    // call on a still-usable connection was followed by a healthy
                    // RPC under a new identity, with the old operation unresolved.
                    //
                    // The gate belongs here, not in `preflight`, because the two
                    // halves of that sentence pull in opposite directions.
                    // *Resolving* an outstanding operation means retrying its own
                    // key, and a gate that refused every mutation would make the
                    // recovery it demands unreachable.
                    //
                    // I4-001: "a key with no record is new work" was the half that
                    // did not hold. When the lost reply lands before the intent is
                    // durable, the interrupted key has no record either, so the
                    // only request that could resolve it was refused as new work
                    // and the run could neither mutate nor release. The lookup
                    // that just answered `Fresh` is the proof that discharges such
                    // an obligation — for this key, and only for the phase where
                    // absence really does exclude a delayed write.
                    self.discharge_pre_intent(&request.context.idempotency_key);
                    // Maintain the existing cache using each proof's original
                    // identity, before any new run can admit a coincident key.
                    while !self.pending_retirement.is_empty() {
                        self.retry_retirement(0)?;
                    }
                    if let Some(first) = self.unsettled.first() {
                        let refusal = UmbraError::new(
                            ErrorKind::InvalidState,
                            operation,
                            format!(
                                "this run has {} call(s) whose server-side disposition is \
                                 unknown and admits no new mutation until they are resolved; \
                                 the first was: {}",
                                self.unsettled.len(),
                                first.detail
                            ),
                        );
                        return Err(refusal);
                    }
                    // R2-003: the state this mutation is about to act on is
                    // observed before anything is written, and recorded beside
                    // the intent as the precondition evidence a record must carry.
                    let observed = match self.observe_now(operation, request) {
                        Ok(observed) => observed,
                        Err(error) => {
                            // Still read-only, still before any durable intent.
                            self.note_failure(
                                operation,
                                request,
                                DispatchPhase::BeforeIntent,
                                &error,
                            );
                            return Err(error);
                        }
                    };
                    if let Err(error) =
                        self.journal_admit_fresh(operation, request, &observed.evidence)
                    {
                        // I4-001: from here a `GUARDED4` record create is in
                        // flight, so a later absence does not exclude it landing.
                        self.note_failure(operation, request, DispatchPhase::IntentWrite, &error);
                        return Err(error);
                    }
                }
                crate::journal::Lookup::Interrupted(recorded) => {
                    // R4-001: from here the run holds an unresolved interrupted
                    // intent. Whether it becomes resolved depends on the next two
                    // steps, and *any* failure in either leaves it unresolved —
                    // not just one whose error happens to carry a blocked marker
                    // or a particular `ErrorKind`. Recognising the state by the
                    // path taken rather than by the prose of the error is the
                    // whole point: an observation that fails with `InvalidPath`
                    // or `ACCESS` leaves exactly the same unresolved record as a
                    // contradictory one.
                    recovering = true;
                    let key = request.context.idempotency_key.clone();
                    let observed = match self.observe_now(operation, request) {
                        Ok(observed) => observed,
                        Err(error) => {
                            self.block_recovery(operation, &key, &error);
                            self.note_failure(operation, request, DispatchPhase::Effect, &error);
                            return Err(error);
                        }
                    };
                    let settled = self.journal_recover(operation, request, &recorded, &observed);
                    match settled {
                        Ok(crate::journal::Admission::Recorded(result)) => {
                            if matches!(result, Ok(umbra_core::StorageResponse::WriteAt(_))) {
                                self.ledger.recovered_by_readback = true;
                            }
                            // I4-001: recovery reconstructed this key's outcome
                            // from evidence, which settles its disposition.
                            self.discharge_settled(&key);
                            return result;
                        }
                        // A mismatch permits one send at the original offset.
                        Ok(crate::journal::Admission::Redispatch)
                            if matches!(
                                request.operation,
                                umbra_core::StorageOperation::WriteAt { .. }
                            ) =>
                        {
                            recovered_target = recorded.target.map(|target| target.identity);
                            // A volatile WRITE ticket can outlive the bytes it described.
                            // After a range mismatch, discard that ticket so write() sends
                            // the caller's bytes and COMMIT checks the new verifier.
                            let replay = self.replay.as_mut().expect("bound replay log");
                            // A lost reply leaves a Failed ticket even when
                            // the server wrote part of the range.
                            if replay.get(&key).is_some_and(|r| r.outcome.is_some()) {
                                replay.retire(&key).map_err(|e| {
                                    crate::error::FacadeError::Replay(e).to_umbra(operation)
                                })?;
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.block_recovery(operation, &key, &error);
                            self.note_failure(operation, request, DispatchPhase::Effect, &error);
                            return Err(error);
                        }
                    }
                }
            }
        }

        let (outcome, settlement) = {
            let (operations, mut context) = self.request(
                operation,
                Some(&request.context.idempotency_key),
                request.context.operation_id,
            )?;
            #[cfg(test)]
            crate::fake::point("dispatch");
            #[cfg(test)]
            let outcome = if crate::fake::point("denied")
                || crate::fake::CASE.with(|c| c.borrow().deny_copy)
            {
                Err(UmbraError::new(
                    ErrorKind::Denied,
                    "dispatch",
                    "forced settled denial",
                ))
            } else {
                operations.execute_checked(&mut context, request, recovered_target)
            };
            #[cfg(not(test))]
            let outcome = operations.execute_checked(&mut context, request, recovered_target);
            // Lift the write settlement out before the borrow of `self` ends, so it
            // can be folded into the ledger below. A read or a failed write leaves
            // it `None`.
            (outcome, context.settlement.take())
        };
        #[cfg(test)]
        assert!(!crate::fake::point("effect"), "stop after effect");
        // R1-002: record, as it happens, any call whose server-side effect this
        // provider cannot rule out. `close_run` reads this ledger rather than
        // asserting `Excluded` from the shape of the dispatch loop.
        if let Err(error) = &outcome {
            // R4-002: a replayed exclusive create that comes back
            // `NFS4ERR_EXIST` means the server did not recognise the verifier as
            // the one it stored for that name — the object is somebody else's.
            // The failure model puts a conflicting external creation during an
            // interrupted operation outside deterministic reconciliation, so this
            // is a safe give-up with the original status retained, not an
            // ordinary settled failure a later retry would treat as final.
            if recovering && error.kind == ErrorKind::AlreadyExists {
                self.block_recovery(operation, &request.context.idempotency_key, error);
            }
            self.note_failure(operation, request, DispatchPhase::Effect, error);
            // CR-2: a WRITE that landed but whose COMMIT failed with a status outside
            // `note_failure`'s coverage would otherwise leave no obligation and let
            // `flush` certify `Remote` over volatile-only bytes. `StorageUnavailable`
            // (which a changed verifier also maps to) and `Io` are already recorded,
            // so they are preserved rather than doubled; every other kind gets an
            // unresolved-recovery obligation here, before the journal result settles.
            if settlement
                .as_ref()
                .is_some_and(|settlement| !settlement.committed)
                && error.kind != ErrorKind::StorageUnavailable
                && error.kind != ErrorKind::Io
            {
                self.note_unproven_commit(operation, &request.context.idempotency_key, error);
            }
        }
        if journalled {
            // The outcome is recorded as it happened, a *settled* failure
            // included: a retry of a key that failed must be told the failure
            // rather than allowed to try again under the same identity.
            //
            // An outcome whose server-side disposition is unknown is deliberately
            // NOT settled. Recording "this failed" for a request that may well
            // have been applied would hand a later retry a wrong answer with the
            // authority of a durable record. The intent stays unsettled instead,
            // so the retry is told the operation is indeterminate and needs
            // reconciliation — which is what the replay facade's
            // `Admission::Indeterminate` means.
            let settled = match &outcome {
                Ok(_) => true,
                Err(error) => unsettled_detail(operation, error).is_none(),
            };
            if settled {
                // A journal write that itself fails is reported: the operation may
                // well have taken effect, and returning the result while its
                // record says the attempt is still in flight would leave a retry
                // unable to tell.
                if let Err(error) = self.journal_settle(operation, request, &outcome) {
                    self.note_failure(operation, request, DispatchPhase::Effect, &error);
                    return Err(error);
                }
                // I4-001: the record now carries this operation's settled result,
                // which is the proof the ledger was holding the run open for. Only
                // this key's obligations are retired; a blocked recovery, a
                // latched write failure and every other key stay exactly as they
                // were.
                self.discharge_settled(&request.context.idempotency_key);
            }
        }
        // A successful write is folded into the barrier ledger only here, after its
        // outcome has settled: a `WriteAt` reaches this point Ok exactly when its
        // WRITE was accepted and its COMMIT matched, and a journal-settle failure
        // above has already returned before now. A failed write left the ledger
        // untouched and its evidence is instead in `unsettled`/`stable_write_failure`.
        if let Ok(response) = &outcome {
            if let Some(settlement) = settlement {
                self.ledger.record_write(&settlement);
                self.pending_retirement.push(PendingRetirement {
                    run: request.context.run_id,
                    key: request.context.idempotency_key.clone(),
                    response: response.clone(),
                    _settlement: settlement,
                });
                let index = self.pending_retirement.len() - 1;
                let _ = self.retry_retirement(index);
            }
        }
        outcome
    }

    /// Certify a completeness barrier over the run's settled writes.
    ///
    /// # This is a zero-I/O bookkeeping barrier, not a persistence mechanism
    ///
    /// Normal `WriteAt` settlement performs WRITE(UNSTABLE) → COMMIT → verifier-compare
    /// before it returns, and per RFC 7530 §16.3 a matched-verifier COMMIT places
    /// the bytes on the server's stable storage permanently — a later server reboot
    /// does not un-commit them. So `flush` has nothing left to COMMIT: re-COMMITting
    /// would be N round trips for zero new evidence. It reads in-memory state only,
    /// consumes none of the IPC deadline, and what it adds is the aggregate the
    /// per-write path cannot: as of this call, under this writer epoch, every
    /// mutation in scope is settled (matching verifier or COMMIT and matching
    /// readback), and none is outstanding,
    /// indeterminate or latched-failed.
    ///
    /// # The receipt never outruns its evidence
    ///
    /// A [`Durability::Remote`] receipt reports which COMMIT proof supports
    /// this barrier. It asserts nothing about the server's
    /// hardware, its export's `fsync` policy or its media; nothing about fencing
    /// ([`Fencing::ReadOnly`] is unchanged); no atomic snapshot; no continuous
    /// persistence. Any failure — a latched lost write, an unsettled call, a
    /// changed or unknown verifier, a lost authority, an object the ledger never
    /// recorded — returns `Err` and never a receipt. That firewall is what earns
    /// the claim, and it is why a partial scope is refused outright rather than
    /// certified in part.
    fn flush(&mut self, request: &FlushRequest) -> Result<DurabilityReceipt> {
        // Case 10: no run open — matches `close_run`'s precedent.
        let session = self.session.as_ref().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                "flush",
                "no run is open on this provider",
            )
        })?;
        let lease = session.lease();

        // Case 11: authority lost — a receipt carries `writer_epoch`, and issuing
        // one without authority asserts a writer we no longer are. The latched
        // reason is reported verbatim.
        if let Some(loss) = &self.authority_loss {
            return Err(loss.refuse("flush"));
        }
        // Case 11: a blocked recovery is terminal for the run; its diagnosis is
        // retained and reported rather than a fresh generic error.
        if let Some(retained) = &self.recovery_blocked {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "flush",
                format!(
                    "this run is stopped: an interrupted operation could not be settled from \
                     evidence, so no barrier can be certified over it. The original diagnosis \
                     was: {retained}"
                ),
            ));
        }
        // Case 2: a latched write failure means lost-write evidence a later flush
        // cannot erase (storage.rs invariant). The *original* error survives
        // verbatim — the first failure must be the one the caller reads.
        if let Some(retained) = &self.stable_write_failure {
            return Err(retained.clone());
        }
        // Writer epoch must be the admitted one: a flush presented under a stale or
        // absent epoch certifies a writer this provider is not, so it is refused
        // exactly as a mutation would be.
        self.check_presented_epoch("flush", &request.context)?;

        // CR-1: the request must name the run this provider holds. The receipt's
        // `run_id` is `lease.run_id`, so a flush naming a different run under a
        // matching epoch would otherwise receive a receipt for the run it did not
        // ask about. `execute` already refuses exactly this (ops.rs preflight); a
        // caller that is not the overlay has no `receipt.run_id` cross-check.
        if request.context.run_id != lease.run_id {
            return Err(UmbraError::new(
                ErrorKind::InvalidInput,
                "flush",
                format!(
                    "the request names run {}, but this provider holds run {}",
                    request.context.run_id.0, lease.run_id.0
                ),
            ));
        }

        // Case 3: any unsettled call means an unproven server-side disposition in
        // the run. `EntireRun` cannot exclude it, and a scoped flush cannot prove
        // the unsettled call did not touch a named object, so both refuse. Absence
        // of evidence is not evidence.
        if !self.unsettled.is_empty() {
            return Err(indeterminate(
                "a call in this run has an unproven server-side disposition, so the barrier is \
                 indeterminate; it is not a receipt",
            ));
        }

        // Case 8/9: a scoped flush is satisfied only when every named object is
        // recorded and discharged; an empty scope is a genuine barrier over nothing
        // outstanding. `EntireRun` is answered wholly from the predicate above.
        match &request.scope {
            FlushScope::Data { objects } | FlushScope::DataAndMetadata { objects } => {
                if !self.ledger.all_settled(objects) {
                    return Err(indeterminate(
                        "the scope names an object this run's ledger did not record as settled, \
                         so its disposition is indeterminate; it is not a receipt",
                    ));
                }
            }
            FlushScope::EntireRun => {}
        }

        Ok(DurabilityReceipt {
            run_id: lease.run_id,
            writer_epoch: lease.epoch,
            scope: request.scope.clone(),
            // Inherited, never re-asserted. Reading the constant here would let a
            // receipt outrun the binding: `capabilities.durability` is now
            // derived per run from the boundary probe, and a `flush` that
            // stamped the constant would claim `Remote` for a run that had
            // advertised `Local`. This is the receipt taking the run's own
            // qualification, and it changes nothing else about the barrier —
            // still zero I/O, still the same eight refusals above, still the
            // same ledger and the same evidence below.
            durability: self.qualified_durability(),
            evidence: self.barrier_evidence(&lease),
        })
    }

    fn close_run(&mut self) -> Result<()> {
        if self.pending_release.is_some() {
            return self.release_refused_open("close_run");
        }
        if self.operations.is_none() {
            return Err(UmbraError::new(
                ErrorKind::InvalidState,
                "close_run",
                "no run is open on this provider",
            ));
        }
        let deadline = self.config.deadline;
        // R2-001: a latched authority loss is surrendered, not released. The run
        // is torn down locally — it is unusable either way — but nothing is
        // written to the marker, so a successor's record survives intact. The
        // caller is told, because a close that published no release is not the
        // clean handover a plain `Ok` would imply.
        if self.session.is_some() && self.authority_loss.is_some() {
            let surrendered = self.release("close_run", deadline);
            self.operations = None;
            self.authority_loss = None;
            self.stable_write_failure = None;
            self.unsettled.clear();
            self.ledger = RunLedger::default();
            // The boundary qualification goes with the ledger, for the same
            // reason: it was true of that run's probe and of nothing else. It
            // lives on the `Operations` this teardown dropped above, so there is
            // no separate cache that could survive — asserted, not assumed.
            debug_assert_eq!(self.qualified_durability(), Durability::None);
            return surrendered;
        }
        // Release admission before dropping the run, so the next session can
        // acquire. A release that cannot be proven clean keeps the marker held
        // and keeps the run open: reporting a clean close over unsettled state
        // would hand the run to a follow-on session that could overlap this one.
        if self.session.is_some() {
            self.release("close_run", deadline)?;
        }
        self.operations = None;
        // The run is gone, and with it everything that was true only of that run:
        // the authority latch (R1-002) and the unsettled-call ledger both belong
        // to the closed run, not to the provider. Carrying either into the next
        // `open_run` would refuse a fresh, properly admitted run.
        self.authority_loss = None;
        self.recovery_blocked = None;
        self.stable_write_failure = None;
        self.unsettled.clear();
        // The barrier ledger belongs to the closed run too: carrying it into the
        // next `open_run` would let a fresh run's flush be scoped, or vacuously
        // certified, against writes a previous incarnation made.
        self.ledger = RunLedger::default();
        // And so does the boundary qualification: it records what *that* run's
        // probe proved about *that* mount. It lives on the `Operations` dropped
        // above, so one probe per `open_run` is structural and no cross-run
        // cache exists to go stale. Asserted rather than assumed.
        debug_assert_eq!(self.qualified_durability(), Durability::None);
        // Every handle this session issued carries its serial, which `open_run`
        // has already advanced, so all of them are now rejected on presentation.
        // A close never implies a flush.
        Ok(())
    }

    fn read_at(
        &mut self,
        context: &RequestContext,
        path: &umbra_core::StoragePath,
        offset: u64,
        out: &mut [u8],
    ) -> Result<usize> {
        // Overridden so an unopened run is reported as such. The default helper
        // would fail the advertised-limit check first, which is true but says
        // nothing about the actual problem, and a caller reading `Ok(0)` as EOF
        // is the failure this override exists to keep impossible.
        let response = self.execute(&StorageRequest {
            context: context.clone(),
            operation: StorageOperation::ReadAt {
                path: path.clone(),
                offset,
                len: u32::try_from(out.len()).map_err(|_| {
                    UmbraError::new(
                        ErrorKind::InvalidInput,
                        "read_at",
                        "the output buffer exceeds the largest representable read",
                    )
                })?,
            },
        })?;
        match response {
            StorageResponse::ReadAt(bytes) if bytes.len() <= out.len() => {
                out[..bytes.len()].copy_from_slice(&bytes);
                Ok(bytes.len())
            }
            _ => Err(UmbraError::new(
                ErrorKind::ProtocolMismatch,
                "read_at",
                "unexpected response kind or invalid response bounds",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeReplayLog, FakeTransport};
    use umbra_core::{ImmutableBaseContract, OpenRunIntent, RunId, StoragePolicy, TakeoverPolicy};
    use uuid::Uuid;

    fn config() -> NfsUserspaceConfig {
        NfsUserspaceConfig {
            host: b"127.0.0.1".to_vec(),
            port: 2049,
            export: BytePath::new(b"export".to_vec()).unwrap(),
            run_parent: BytePath::new(b"runs".to_vec()).unwrap(),
            root_anchor: BytePath::new(b"root".to_vec()).unwrap(),
            control_anchor: BytePath::new(b"control".to_vec()).unwrap(),
            deadline: Deadline { millis: 5_000 },
        }
    }

    #[test]
    fn options_round_trip_through_the_provider_encoding() {
        let encoded = umbra_core::provider::encode(&config()).unwrap();
        assert_eq!(
            NfsUserspaceConfig::from_options(&encoded).unwrap(),
            config()
        );
    }

    #[test]
    fn configuration_rejects_unanchorable_layouts() {
        for broken in [
            NfsUserspaceConfig {
                host: Vec::new(),
                ..config()
            },
            NfsUserspaceConfig {
                port: 0,
                ..config()
            },
            NfsUserspaceConfig {
                root_anchor: BytePath::new(b".provider".to_vec()).unwrap(),
                ..config()
            },
            NfsUserspaceConfig {
                control_anchor: BytePath::new(b"root".to_vec()).unwrap(),
                ..config()
            },
            NfsUserspaceConfig {
                deadline: Deadline { millis: 0 },
                ..config()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?} must be rejected");
        }
    }

    #[test]
    fn an_unwired_provider_advertises_nothing_and_names_what_is_missing() {
        let mut storage = NfsUserspaceStorage::unbound(config()).unwrap();
        let capabilities = storage.capabilities();
        assert_eq!(capabilities.durability, Durability::None);
        assert_eq!(capabilities.fencing, Fencing::ReadOnly);
        assert!(capabilities.features.is_empty());
        // Without a transport there is no bound to honour, so none is advertised.
        assert_eq!(capabilities.max_io_bytes, 0);
        assert_eq!(capabilities.max_directory_entries, 0);

        let request = OpenRunRequest {
            run_id: RunId(Uuid::nil()),
            intent: OpenRunIntent::OpenExisting,
            immutable_base: ImmutableBaseContract {
                identity: "base".into(),
                fingerprint: vec![1, 2, 3],
            },
            policy: StoragePolicy {
                read_only: true,
                require_strict_remote_persistence: false,
                require_kernel_shadow: false,
                format_version: FORMAT_VERSION,
            },
        };
        // The operations surface is wired; what is absent here is the facade it
        // would run over, and the error says exactly that rather than reporting a
        // gate that no longer exists.
        assert_eq!(
            storage.open_run(&request).unwrap_err().kind,
            ErrorKind::StorageUnavailable
        );
        assert_eq!(
            storage.close_run().unwrap_err().kind,
            ErrorKind::InvalidState
        );
        // Writer authority is wired to product admission now, and admission is
        // acquired by `open_run`. With no run open there is no admission to
        // renew or release, and the error says that rather than naming a gate
        // that no longer exists.
        for kind in [
            storage.acquire_writer(&acquire()).unwrap_err().kind,
            storage.renew_writer(&lease()).unwrap_err().kind,
            storage.release_writer(&lease()).unwrap_err().kind,
        ] {
            assert_eq!(kind, ErrorKind::InvalidState);
        }
        // `flush` is wired now, and with no run open it reports exactly that —
        // there is no barrier to certify without a run — rather than a gate that no
        // longer exists. This is the firewall's "no run open" case, and it matches
        // `close_run` above.
        assert_eq!(
            storage
                .flush(&FlushRequest {
                    context: RequestContext {
                        run_id: RunId(Uuid::nil()),
                        operation_id: umbra_core::OperationId(Uuid::nil()),
                        writer_epoch: None,
                        idempotency_key: umbra_core::IdempotencyKey("k".into()),
                    },
                    scope: umbra_core::FlushScope::Data {
                        objects: Vec::new(),
                    },
                })
                .unwrap_err()
                .kind,
            ErrorKind::InvalidState
        );
    }

    fn acquire() -> AcquireWriterRequest {
        AcquireWriterRequest {
            run_id: RunId(Uuid::nil()),
            writer_id: umbra_core::WriterId("writer".into()),
            takeover: TakeoverPolicy::Refuse,
        }
    }

    fn lease() -> WriterLease {
        WriterLease {
            run_id: RunId(Uuid::nil()),
            writer_id: umbra_core::WriterId("writer".into()),
            epoch: umbra_core::LeaseEpoch(1),
            renewal_token: Vec::new(),
            renew_after_millis: 1_000,
        }
    }

    #[test]
    fn takeover_is_refused_before_the_gate_is_reached() {
        let mut storage = NfsUserspaceStorage::unbound(config()).unwrap();
        let request = AcquireWriterRequest {
            run_id: RunId(Uuid::nil()),
            writer_id: umbra_core::WriterId("writer".into()),
            takeover: TakeoverPolicy::FencePreviousWriter,
        };
        assert_eq!(
            storage.acquire_writer(&request).unwrap_err().kind,
            ErrorKind::UnsupportedCapability
        );
    }

    #[test]
    fn the_same_provider_accepts_a_fake_transport_without_consumer_changes() {
        let mut storage = NfsUserspaceStorage::with_facades(
            config(),
            Box::new(FakeTransport::new()),
            Box::new(FakeReplayLog::default()),
        )
        .unwrap();
        assert_eq!(storage.wire_profile(), WireProfile::V40_TCP_SYS);
        let deadline = storage.config().deadline;
        let root = storage.transport().unwrap().root_filehandle(deadline);
        assert!(root.is_ok());
        assert!(storage.replay().is_ok());
    }

    #[test]
    fn an_unbound_provider_says_so_rather_than_pretending() {
        let mut storage = NfsUserspaceStorage::unbound(config()).unwrap();
        assert_eq!(
            storage.transport().err().unwrap().kind,
            ErrorKind::StorageUnavailable
        );
        assert_eq!(
            storage.replay().err().unwrap().kind,
            ErrorKind::StorageUnavailable
        );
    }
}

#[cfg(test)]
mod retry_tests;
