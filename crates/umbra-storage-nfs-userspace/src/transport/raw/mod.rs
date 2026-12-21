//! `LibnfsRawTransport`: the raw-RPC implementation of [`RawTransport`].
//!
//! This module and its children are the only place in the crate where `unsafe`
//! is enabled, and the only place that knows libnfs exists. Protocol state —
//! client ids, seqids, open owners, renewal, grace, reclaim — is deliberately
//! absent: stateids and open-owner bytes travel through here as opaque owned
//! values inside [`Nfs4Op`], and nothing in this module reads, advances or
//! stores them.
//!
//! # The two spike hazards, and where each is closed
//!
//! **Borrow lifetimes (`pump.rs:13–14` in the spike).** Nothing here borrows
//! from libnfs. [`decode::compound_reply`] copies every reply byte into owned
//! Rust values *inside* the completion callback, while libnfs's buffer is still
//! valid, and the frozen [`FileHandle`](crate::handle::FileHandle) owns its
//! bytes. There is no pointer whose validity a reader has to establish from
//! scope order.
//!
//! **Stack `CallState` handed to C (`raw4.rs:646–687` in the spike).** libnfs
//! receives a `u64` call id, never the address of a Rust value
//! ([`pump::CallSlot`], [`pump`] module docs). Argument memory lives in a
//! heap [`args::CallArena`] owned by the slot for the whole dispatch, and the
//! PDU pointer is reachable exactly once through [`pump::Dispatch`], so a
//! deadline cancels and drains rather than leaking a pointer libnfs can still
//! write through.

// The single `unsafe` opt-in for the whole crate.
//
// `lib.rs` sets `#![deny(unsafe_code)]`; this is the one module the contracts
// permit to lift it, and the lint level covers the child modules below. Every
// `unsafe` block under it carries a `SAFETY:` comment naming the invariant it
// relies on, and the module-level docs above state where each of the two spike
// hazards is closed.
#![allow(unsafe_code)]

mod args;
mod decode;
mod pump;
mod sys;

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use crate::error::TransportError;
use crate::transport::{
    CallToken, Compound, CompoundReply, ConnectionEpoch, ConnectionState, Deadline, FaultAction,
    FaultContext, FaultPlan, FaultPoint, NoFaults, OpCode, OpReply, PersistenceBoundary,
    ProtocolError, RawTransport, Retirement, TransportLimits, TransportResult, WireProfile,
};

use pump::{Completion, EventPump, ServiceOutcome};

/// Where a [`LibnfsRawTransport`] connects and the bounds it will enforce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTransportConfig {
    /// Server address. Resolved by libnfs; M1 fixtures use `127.0.0.1`.
    pub host: String,
    /// TCP port. There is no portmapper query in M1.
    pub port: u16,
    /// Wire profile. Anything but [`WireProfile::V40_TCP_SYS`] is refused
    /// before a socket is opened.
    pub profile: WireProfile,
    /// Bounds this context advertises and enforces.
    pub limits: TransportLimits,
}

impl RawTransportConfig {
    /// A configuration for a loopback fixture with conservative bounds.
    pub fn loopback(port: u16) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port,
            profile: WireProfile::V40_TCP_SYS,
            limits: TransportLimits {
                max_inflight: 16,
                max_queue_depth: 64,
                max_reply_bytes: 1 << 20,
                default_deadline: Deadline { millis: 10_000 },
            },
        }
    }
}

/// A raw-RPC NFSv4.0 transport over one libnfs context.
///
/// One instance owns exactly one event pump. `submit` is the only thing that
/// drives it, and it takes `&mut self`, so there is no second pump and no
/// concurrent service of the same context.
pub struct LibnfsRawTransport {
    pump: EventPump,
    profile: WireProfile,
    limits: TransportLimits,
    faults: Box<dyn FaultPlan>,
    /// Calls registered with the pump but not yet retired.
    ///
    /// Keyed by the same integer the public [`CallToken`] carries. A slot lives
    /// here only between dispatch and retirement, and dropping it is what
    /// releases the argument arena.
    inflight: BTreeMap<u64, pump::CallSlot>,
}

impl std::fmt::Debug for LibnfsRawTransport {
    /// Reports the observable state only. No pointer is printed: a raw address
    /// in a log is noise at best and a hint about process layout at worst.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LibnfsRawTransport")
            .field("profile", &self.profile)
            .field("limits", &self.limits)
            .field("connection", &self.pump.state())
            .field("inflight", &self.inflight.len())
            .finish()
    }
}

impl LibnfsRawTransport {
    /// Validate the profile, then connect.
    ///
    /// The profile is checked **before** any socket work, so a v4.1 or non-TCP
    /// request is refused without touching the network.
    pub fn connect(config: RawTransportConfig) -> TransportResult<Self> {
        config.profile.check()?;

        let mut pump = EventPump::new(&config.host, config.port)?;
        pump.connect(config.limits.default_deadline.millis)?;

        Ok(Self {
            pump,
            profile: config.profile,
            limits: config.limits,
            faults: Box::new(NoFaults),
            inflight: BTreeMap::new(),
        })
    }

    /// The operation a fault plan is deciding about.
    ///
    /// Filehandle plumbing (`PUTFH`, `PUTROOTFH`, `GETFH`) is not what a
    /// failure-model scenario targets, so the last operation that is not
    /// plumbing is reported. That makes `PUTFH; OPEN; GETFH` decide about
    /// `Open` at index 1.
    fn subject(call: &Compound) -> (OpCode, u32) {
        let plumbing = |code: OpCode| {
            matches!(
                code,
                OpCode::PutFh | OpCode::PutRootFh | OpCode::GetFh | OpCode::SaveFh
            )
        };
        call.ops
            .iter()
            .enumerate()
            .rev()
            .find(|(_, op)| !plumbing(op.opcode()))
            .or_else(|| call.ops.iter().enumerate().next_back())
            .map(|(index, op)| (op.opcode(), index as u32))
            .unwrap_or((OpCode::PutRootFh, 0))
    }

    /// Ask the installed plan what should happen at `point`.
    fn consult(
        &mut self,
        point: FaultPoint,
        op: OpCode,
        index: u32,
        token: Option<CallToken>,
    ) -> FaultAction {
        self.faults.decide(point, FaultContext { op, index, token })
    }

    /// A reply that carries only a recorded failure.
    ///
    /// `CompoundReply::expect` returns the failure in preference to any
    /// positional result, so a substituted status reaches every caller as a
    /// protocol error rather than as a missing result.
    fn substituted(call: &Compound, status: crate::error::Nfs4Status) -> CompoundReply {
        let (op, index) = Self::subject(call);
        CompoundReply {
            tag: call.tag.clone(),
            results: Vec::new(),
            failure: Some(ProtocolError { status, op, index }),
        }
    }

    /// Apply the reply-shaping fault actions.
    fn reshape(action: &FaultAction, call: &Compound, reply: &mut CompoundReply) {
        match action {
            FaultAction::Substitute(status) => {
                let (op, index) = Self::subject(call);
                reply.failure = Some(ProtocolError {
                    status: *status,
                    op,
                    index,
                });
            }
            FaultAction::ShortWrite(count) => {
                for result in &mut reply.results {
                    if let OpReply::Write(write) = result {
                        // A short count is a real answer, so it is recorded as
                        // the server's, not turned into an error.
                        write.count = write.count.min(*count);
                    }
                }
            }
            FaultAction::RotateVerifier(verifier) => {
                for result in &mut reply.results {
                    match result {
                        OpReply::Write(write) => write.verifier = *verifier,
                        OpReply::Commit(commit) => commit.verifier = *verifier,
                        _ => {}
                    }
                }
            }
            FaultAction::Proceed | FaultAction::Fail(_) | FaultAction::DropReply => {}
        }
    }

    /// Fill in a zero-copy READ's bytes from the arena that received them.
    ///
    /// `rpc_nfs4_read_task` writes reply data straight into the destination
    /// buffer the arena owns and leaves the XDR pointer null, so the bytes are
    /// only reachable here, while the slot still holds the arena.
    fn complete_zero_copy_read(
        &mut self,
        id: u64,
        decoded: decode::DecodedReply,
    ) -> TransportResult<CompoundReply> {
        let decode::DecodedReply {
            mut reply,
            zero_copy_read,
        } = decoded;

        let Some((index, count)) = zero_copy_read else {
            return Ok(reply);
        };

        let slot = self.inflight.get(&id).ok_or_else(|| {
            TransportError::Malformed(
                "a zero-copy READ completed for a call that is no longer registered".into(),
            )
        })?;
        let bytes = slot.arena.read_bytes(count).ok_or_else(|| {
            TransportError::Malformed(format!(
                "READ declared {count} bytes, more than the destination buffer holds"
            ))
        })?;

        match reply.results.get_mut(index) {
            Some(OpReply::Read(read)) => read.data = bytes.to_vec(),
            _ => {
                return Err(TransportError::Malformed(
                    "a zero-copy READ completed against a result that is not a READ".into(),
                ))
            }
        }
        Ok(reply)
    }

    /// Retire a slot and return the proof, never leaving a registration behind.
    fn retire(&mut self, token: CallToken) -> Retirement {
        match self.cancel(token) {
            Ok(retirement) => retirement,
            // `cancel` is infallible in this implementation; if that ever
            // changes, a call must still not be reported without a retirement.
            Err(_) => Retirement::new(token, false),
        }
    }
}

impl RawTransport for LibnfsRawTransport {
    fn wire_profile(&self) -> WireProfile {
        self.profile
    }

    fn limits(&self) -> TransportLimits {
        self.limits
    }

    fn connection(&self) -> ConnectionState {
        self.pump.state()
    }

    fn submit(&mut self, call: Compound, deadline: Deadline) -> TransportResult<CompoundReply> {
        // Invariant 6: the profile is checked and never renegotiated.
        self.profile.check()?;

        let (op, index) = Self::subject(&call);
        let deadline_millis = if deadline.millis == 0 {
            self.limits.default_deadline.millis
        } else {
            deadline.millis
        };

        // --- BeforeDispatch: nothing is registered yet ----------------------
        let mut discard_reply = false;
        match self.consult(FaultPoint::BeforeDispatch, op, index, None) {
            FaultAction::Proceed => {}
            FaultAction::Fail(error) => return Err(error),
            FaultAction::Substitute(status) => return Ok(Self::substituted(&call, status)),
            FaultAction::DropReply => discard_reply = true,
            FaultAction::ShortWrite(_) | FaultAction::RotateVerifier(_) => {}
        }

        // --- Invariant 3: backpressure before dispatch ----------------------
        let inflight = self.inflight.len() as u32;
        if inflight >= self.limits.max_inflight {
            return Err(TransportError::QueueFull {
                depth: inflight,
                capacity: self.limits.max_inflight,
            });
        }
        let queued = self.pump.queue_length();
        if queued >= self.limits.max_queue_depth {
            return Err(TransportError::QueueFull {
                depth: queued,
                capacity: self.limits.max_queue_depth,
            });
        }

        // Marshalling can refuse a COMPOUND shape; refusing here means no call
        // was ever registered, so there is nothing to retire.
        let arena = args::CallArena::build(&call, &self.limits)?;
        let slot = self.pump.dispatch(arena, self.limits.max_reply_bytes)?;
        #[cfg(test)]
        for op in &call.ops {
            if let crate::transport::Nfs4Op::Write {
                stability, data, ..
            } = op
            {
                copy_work::WRITES.with(|v| {
                    if let Some(list) = v.borrow_mut().as_mut() {
                        list.push((
                            *stability == crate::transport::Stability::FileSync,
                            data.len(),
                        ));
                    }
                });
            }
        }
        let id = slot.id;
        let token = CallToken::new(NonZeroU64::new(id).expect("call ids start at one"));
        self.inflight.insert(id, slot);
        #[cfg(test)]
        copy_work::observe(id, self.inflight.len(), "registered");

        // --- AfterDispatch: the request is on the wire ----------------------
        match self.consult(FaultPoint::AfterDispatch, op, index, Some(token)) {
            FaultAction::Proceed => {}
            FaultAction::Fail(error) => {
                self.retire(token);
                return Err(error);
            }
            FaultAction::Substitute(status) => {
                self.retire(token);
                return Ok(Self::substituted(&call, status));
            }
            FaultAction::DropReply => discard_reply = true,
            FaultAction::ShortWrite(_) | FaultAction::RotateVerifier(_) => {}
        }

        if discard_reply {
            if let Some(slot) = self.inflight.get_mut(&id) {
                slot.drop_reply = true;
            }
        }

        let outcome = self.pump.service_until(id, deadline_millis, discard_reply);

        // Whatever happened, the PDU is no longer owed a cancellation once a
        // completion has been seen. R1-009: `service_until` now reconciles the
        // registry on every return, including the connection-failure paths, so a
        // completion delivered by `rpc_reconnect_requeue` on its way out reaches
        // this arm as `Completed` rather than being lost behind `Disconnected`.
        if matches!(
            outcome,
            ServiceOutcome::Completed | ServiceOutcome::Discarded
        ) {
            if let Some(slot) = self.inflight.get_mut(&id) {
                slot.dispatch.mark_completed();
                #[cfg(test)]
                copy_work::observe(id, self.inflight.len(), "completed");
            }
        }

        match outcome {
            ServiceOutcome::Completed => {
                let completion = pump::take_completion(id);
                let mut reply = match completion {
                    Some(Completion::Reply(decoded)) => {
                        // R1-010: `?` here used to return before `retire`, so a
                        // malformed or over-budget reply left its registration,
                        // slot and arena in `inflight` forever. With the loopback
                        // default of 16 concurrent calls, repeated decode failures
                        // accumulated retained slots until every later submission
                        // was refused `QueueFull`. The transport facade's
                        // all-path retirement invariant admits no exception for a
                        // reply that failed to decode.
                        //
                        // The zero-copy READ is completed from the arena first,
                        // because retiring drops the arena it reads from.
                        let outcome = (*decoded)
                            .and_then(|decoded| self.complete_zero_copy_read(id, decoded));
                        match outcome {
                            Ok(reply) => {
                                self.retire(token);
                                reply
                            }
                            Err(error) => {
                                // Retire first, then report the original error
                                // unchanged.
                                self.retire(token);
                                return Err(error);
                            }
                        }
                    }
                    Some(Completion::Failed(detail)) => {
                        self.retire(token);
                        return Err(TransportError::Disconnected {
                            epoch: self.pump.epoch(),
                            detail,
                        });
                    }
                    Some(Completion::Cancelled) => {
                        self.retire(token);
                        return Err(TransportError::Cancelled(token));
                    }
                    Some(Completion::Connected) | None => {
                        self.retire(token);
                        return Err(TransportError::Malformed(
                            "the pump reported a completion the call never made".into(),
                        ));
                    }
                };

                // --- BeforeReturn: the reply is decoded and owned -----------
                let action = self.consult(FaultPoint::BeforeReturn, op, index, Some(token));
                match action {
                    FaultAction::Fail(error) => Err(error),
                    FaultAction::DropReply => {
                        // The reply is thrown away, so the caller must see the
                        // same shape as a lost reply: a deadline, with proof
                        // the registration was withdrawn first.
                        let retirement = self.retire(token);
                        Err(TransportError::DeadlineExpired { retirement })
                    }
                    other => {
                        Self::reshape(&other, &call, &mut reply);
                        Ok(reply)
                    }
                }
            }

            ServiceOutcome::Discarded | ServiceOutcome::TimedOut => {
                // --- OnDeadline --------------------------------------------
                let action = self.consult(FaultPoint::OnDeadline, op, index, Some(token));
                // Invariant 4: retire before reporting, always.
                let retirement = self.retire(token);
                match action {
                    FaultAction::Fail(error) => Err(error),
                    FaultAction::Substitute(status) => Ok(Self::substituted(&call, status)),
                    _ => Err(TransportError::DeadlineExpired { retirement }),
                }
            }

            ServiceOutcome::Disconnected => {
                // --- OnConnection ------------------------------------------
                let action = self.consult(FaultPoint::OnConnection, op, index, Some(token));
                self.retire(token);
                let epoch = self.pump.epoch();
                match action {
                    FaultAction::Fail(error) => Err(error),
                    FaultAction::Substitute(status) => Ok(Self::substituted(&call, status)),
                    _ => Err(TransportError::Disconnected {
                        epoch,
                        detail: self.pump.error(),
                    }),
                }
            }
        }
    }

    fn cancel(&mut self, token: CallToken) -> TransportResult<Retirement> {
        let Some(mut slot) = self.inflight.remove(&token.get()) else {
            // Unknown or already retired: nothing is registered, so the pump is
            // idle with respect to this call by definition.
            return Ok(Retirement::new(token, true));
        };
        let drained = self.pump.retire(&mut slot);
        #[cfg(test)]
        copy_work::observe(token.get(), self.inflight.len(), "retired");
        // Dropping the slot here is what releases the argument arena, and it
        // happens only after libnfs has been proven to have let the PDU go.
        drop(slot);
        Ok(Retirement::new(token, drained))
    }

    fn reconnect(&mut self) -> TransportResult<ConnectionEpoch> {
        match self.consult(FaultPoint::OnConnection, OpCode::Renew, 0, None) {
            FaultAction::Fail(error) => return Err(error),
            FaultAction::Proceed
            | FaultAction::Substitute(_)
            | FaultAction::ShortWrite(_)
            | FaultAction::RotateVerifier(_)
            | FaultAction::DropReply => {}
        }

        // Every outstanding call is withdrawn before the socket goes, so no
        // arena is released while libnfs could still reach it.
        let outstanding: Vec<u64> = self.inflight.keys().copied().collect();
        for id in outstanding {
            if let Some(token) = NonZeroU64::new(id).map(CallToken::new) {
                let _ = self.cancel(token);
            }
        }

        self.pump.disconnect();
        self.pump.connect(self.limits.default_deadline.millis)
    }

    fn install_faults(&mut self, plan: Box<dyn FaultPlan>) {
        self.faults = plan;
    }

    /// The one override in the crate.
    ///
    /// This context speaks NFSv4.0 over TCP to a server process on the far side
    /// of a socket, so a COMMIT here really does cross to a remote server and a
    /// matched verifier really is that server's RFC 7530 §16.4 acknowledgement.
    /// Every other [`RawTransport`] in this crate and its tests is in-memory and
    /// correctly inherits [`PersistenceBoundary::Unqualified`].
    ///
    /// Declaring the boundary does not claim it: `open_run` still has to prove a
    /// matched-verifier COMMIT cycle against the mount this context is connected
    /// to before anything above [`umbra_core::Durability::Local`] is advertised.
    fn persistence_boundary(&self) -> PersistenceBoundary {
        PersistenceBoundary::RemoteServer
    }
}

impl Drop for LibnfsRawTransport {
    fn drop(&mut self) {
        // Retire every registration before the pump is destroyed, so a
        // teardown callback cannot find a live id.
        let outstanding: Vec<u64> = self.inflight.keys().copied().collect();
        for id in outstanding {
            if let Some(token) = NonZeroU64::new(id).map(CallToken::new) {
                let _ = self.cancel(token);
            }
        }
    }
}

#[cfg(test)]
mod c_boundary {
    //! **R3-004.** A deterministic C-boundary lifetime harness.
    //!
    //! The acceptance this closes is "exercise real queued specialized READ/WRITE
    //! buffers through local poll failure and socket-disconnect callback/free
    //! order, proving arena lifetime and no stale registration/cancellation at the
    //! actual C boundary".
    //!
    //! # Why this and not ASan
    //!
    //! The workspace pins a stable toolchain (`rust-toolchain.toml`), and
    //! `-Zsanitizer=address` is nightly-only. The review permits "an equivalent
    //! deterministic harness with observable allocation/disposal ordering", which
    //! is what `args::live_arenas()` provides: the arena count is the observable,
    //! and the assertions below pin the *ordering* of C-side disposal against
    //! Rust-side release. A sanitizer would catch a violation after the fact;
    //! this catches the state that would cause one, before it is reachable.
    //!
    //! # What is real here
    //!
    //! A live server, a real `rpc_context`, a real specialized READ PDU carrying
    //! its own destination buffer, and the real `rpc_disconnect` / `rpc_service`
    //! calls. Nothing is modelled. The tests skip when no fixture is configured.

    use super::*;
    use crate::handle::FileHandle;
    use crate::pdu::{ownership, Ownership, ServiceFailure};
    use crate::transport::{AttrMask, ComponentName, Nfs4Op};

    fn fixture() -> Option<RawTransportConfig> {
        let target = std::env::var("UMBRA_NFS_RAW_FIXTURE").ok()?;
        let (host, port) = target.rsplit_once(':')?;
        let mut config = RawTransportConfig::loopback(port.parse().ok()?);
        config.host = host.to_owned();
        Some(config)
    }

    /// A connected pump against the live fixture, and the export root handle.
    fn connected(config: &RawTransportConfig) -> (pump::EventPump, FileHandle) {
        let mut pump = pump::EventPump::new(&config.host, config.port).expect("context");
        pump.connect(config.limits.default_deadline.millis)
            .expect("connect to the fixture");
        // Resolve the export root through the ordinary path, so the handle the
        // READ below uses is a real one.
        let mut transport =
            LibnfsRawTransport::connect(config.clone()).expect("a second transport for lookup");
        let root = transport
            .root_filehandle(config.limits.default_deadline)
            .expect("PUTROOTFH; GETFH");
        (pump, root)
    }

    /// Build a real specialized READ arena addressed at `handle`.
    fn read_arena(handle: &FileHandle, limits: &TransportLimits) -> args::CallArena {
        let call = Compound::new(
            *b"r3_read",
            vec![
                Nfs4Op::PutFh(handle.clone()),
                Nfs4Op::Read {
                    stateid: crate::handle::Stateid::ANONYMOUS,
                    offset: 0,
                    count: 4096,
                },
            ],
        );
        args::CallArena::build(&call, limits).expect("a READ arena builds")
    }

    /// **R3-004.** A local poll failure with a *real queued PDU*: the arena stays
    /// alive across the disposal, C is told to dispose before anything is
    /// released, and retirement neither cancels a freed PDU nor leaves a stale
    /// registration.
    ///
    /// The round-2 tests this replaces allocated an unconnected context, used an
    /// unregistered id and had no outstanding PDU, so they exercised the branch
    /// without exercising the thing the branch is about.
    #[test]
    fn r3_004_a_queued_pdu_survives_a_local_failure_without_being_cancelled() {
        let Some(config) = fixture() else {
            eprintln!("skipped: UMBRA_NFS_RAW_FIXTURE is unset");
            return;
        };
        let (mut pump, root) = connected(&config);
        let baseline = args::live_arenas();

        // A real specialized READ, queued with libnfs holding its buffer.
        let arena = read_arena(&root, &config.limits);
        let mut slot = pump
            .dispatch(arena, config.limits.max_reply_bytes)
            .expect("the READ is queued");
        assert!(
            args::live_arenas() > baseline,
            "the arena is alive while libnfs holds the PDU"
        );
        assert!(
            slot.dispatch.is_queued(),
            "libnfs owns the PDU at this point"
        );
        let queued_in = slot.queued_in;

        // The local failure path: `poll` failed, nothing in libnfs was called yet.
        let outcome = pump.stopped(ServiceFailure::Local, slot.id, false);
        assert_eq!(outcome, ServiceOutcome::Disconnected);

        // Ordering assertion 1: C has been told to dispose, and the arena is
        // *still* alive. This is the ordering a use-after-free inverts.
        assert!(
            args::live_arenas() > baseline,
            "the arena must outlive the disposal call, not be released before it"
        );
        assert!(
            pump.disposals > queued_in,
            "a local failure disconnects, which is what actually frees the PDUs, \
             and only then records the disposal"
        );
        assert!(
            matches!(pump.state(), ConnectionState::Broken(_)),
            "the connection is not left usable"
        );

        // Ordering assertion 2: the slot is now known-freed, so retirement must
        // not hand its pointer to `rpc_cancel_pdu`.
        assert_eq!(
            ownership(slot.queued_in, pump.disposals, false),
            Ownership::Freed,
            "a PDU outstanding across a proven disposal is not cancellable"
        );
        let drained = pump.retire(&mut slot);
        assert!(drained, "retirement reports the call proven idle");
        assert!(
            !slot.dispatch.is_queued(),
            "the pointer is unreachable after retirement, not merely unused"
        );

        // Ordering assertion 3: only dropping the slot releases the arena, and it
        // returns to the baseline — nothing leaked and nothing was double-freed.
        drop(slot);
        assert_eq!(
            args::live_arenas(),
            baseline,
            "the arena is released exactly once, after C was done with it"
        );
    }

    /// **R3-004.** A real socket disconnect with a queued PDU: libnfs's own
    /// callback/free ordering is reconciled before retirement, and the arena is
    /// again released only after disposal is proven.
    ///
    /// `rpc_disconnect` is the same call `rpc_reconnect_requeue` makes on a socket
    /// error — it errors every outstanding PDU and frees it — so this drives the
    /// C-side ordering the R1-009 trace described, with a real queued call.
    #[test]
    fn r3_004_a_queued_pdu_survives_a_real_disconnect_without_being_cancelled() {
        let Some(config) = fixture() else {
            eprintln!("skipped: UMBRA_NFS_RAW_FIXTURE is unset");
            return;
        };
        let (mut pump, root) = connected(&config);
        let baseline = args::live_arenas();

        let arena = read_arena(&root, &config.limits);
        let mut slot = pump
            .dispatch(arena, config.limits.max_reply_bytes)
            .expect("the READ is queued");
        let queued_in = slot.queued_in;
        assert!(args::live_arenas() > baseline);

        // The connection goes down under the outstanding call. libnfs errors and
        // frees every PDU it holds, calling their completions on the way out.
        pump.disconnect();
        assert!(
            pump.disposals > queued_in,
            "the disconnect is proven disposal and is recorded as such"
        );
        assert!(
            args::live_arenas() > baseline,
            "the arena outlives the disposal: C read from it until this moment"
        );

        // Reconciliation happens before retirement: a completion delivered by the
        // teardown is taken rather than discarded.
        let settled = pump.stopped(ServiceFailure::LibnfsReported, slot.id, false);
        assert!(
            matches!(
                settled,
                ServiceOutcome::Completed | ServiceOutcome::Disconnected
            ),
            "the call settles one way or the other, never silently: {settled:?}"
        );

        let drained = pump.retire(&mut slot);
        assert!(drained, "no callback for this call can run again");
        assert!(
            !slot.dispatch.is_queued(),
            "the freed pointer is unreachable"
        );
        drop(slot);
        assert_eq!(
            args::live_arenas(),
            baseline,
            "released exactly once, after the disposal"
        );
    }

    /// **R3-004.** The healthy path is unaffected: an ordinary completed call
    /// still releases its arena, so the assertions above are not passing because
    /// arenas simply never drop.
    #[test]
    fn r3_004_an_ordinary_completed_call_releases_its_arena() {
        let Some(config) = fixture() else {
            eprintln!("skipped: UMBRA_NFS_RAW_FIXTURE is unset");
            return;
        };
        let baseline = args::live_arenas();
        {
            let mut transport = LibnfsRawTransport::connect(config.clone()).expect("connect");
            let root = transport
                .root_filehandle(config.limits.default_deadline)
                .expect("root");
            let _ = transport.lookup(
                &root,
                &ComponentName::new(b"export".to_vec()).unwrap(),
                AttrMask::STAT,
                config.limits.default_deadline,
            );
        }
        assert_eq!(
            args::live_arenas(),
            baseline,
            "ordinary calls release their arenas, so the counter is meaningful"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{AttrMask, ComponentName, Nfs4Op};

    fn compound(ops: Vec<Nfs4Op>) -> Compound {
        Compound::new(*b"test", ops)
    }

    #[test]
    fn a_non_v4_0_profile_is_refused_before_any_socket_work() {
        let mut config = RawTransportConfig::loopback(1);
        config.profile = WireProfile {
            minor_version: 1,
            ..WireProfile::V40_TCP_SYS
        };
        // Port 1 is never listening; reaching a connection error would prove
        // the profile was not checked first.
        let error = LibnfsRawTransport::connect(config).unwrap_err();
        assert!(matches!(error, TransportError::UnsupportedProfile(_)));
    }

    #[test]
    fn the_fault_subject_is_the_operation_not_the_filehandle_plumbing() {
        let call = compound(vec![
            Nfs4Op::PutFh(crate::handle::FileHandle::from_wire(vec![1, 2, 3]).unwrap()),
            Nfs4Op::Lookup(ComponentName::new(b"name".to_vec()).unwrap()),
            Nfs4Op::GetFh,
            Nfs4Op::GetAttr(AttrMask::STAT),
        ]);
        // GETATTR is last and is not plumbing.
        assert_eq!(LibnfsRawTransport::subject(&call), (OpCode::GetAttr, 3),);

        let open = compound(vec![
            Nfs4Op::PutFh(crate::handle::FileHandle::from_wire(vec![1, 2, 3]).unwrap()),
            Nfs4Op::GetFh,
        ]);
        // Only plumbing: the last operation is reported rather than nothing.
        assert_eq!(LibnfsRawTransport::subject(&open), (OpCode::GetFh, 1));
    }

    #[test]
    fn a_substituted_status_is_returned_by_expect_over_any_result() {
        let call = compound(vec![Nfs4Op::Renew(crate::handle::ClientId(7))]);
        let reply = LibnfsRawTransport::substituted(&call, crate::error::Nfs4Status::GRACE);
        assert_eq!(
            reply.expect(0).unwrap_err().status(),
            Some(crate::error::Nfs4Status::GRACE)
        );
    }

    #[test]
    fn a_short_write_action_lowers_the_count_and_never_raises_it() {
        let call = compound(vec![Nfs4Op::Commit {
            offset: 0,
            count: 0,
        }]);
        let mut reply = CompoundReply {
            tag: b"test".to_vec(),
            results: vec![OpReply::Write(crate::transport::WriteReply {
                count: 10,
                committed: crate::transport::Stability::FileSync,
                verifier: crate::transport::WriteVerifier([0; 8]),
            })],
            failure: None,
        };
        LibnfsRawTransport::reshape(&FaultAction::ShortWrite(4), &call, &mut reply);
        match &reply.results[0] {
            OpReply::Write(write) => assert_eq!(write.count, 4),
            other => panic!("unexpected {other:?}"),
        }
        // A cap above the real count cannot invent bytes the server never took.
        LibnfsRawTransport::reshape(&FaultAction::ShortWrite(99), &call, &mut reply);
        match &reply.results[0] {
            OpReply::Write(write) => assert_eq!(write.count, 4),
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[cfg(test)]
mod copy_work {
    use crate::storage::{NfsUserspaceConfig, NfsUserspaceStorage, FORMAT_VERSION};
    use crate::transport::Deadline;
    use umbra_core::*;
    use umbra_storage::Storage;
    use uuid::Uuid;

    type Event = (u64, usize, &'static str);
    thread_local! {
        pub(super) static WRITES:std::cell::RefCell<Option<Vec<(bool,usize)>>> =const{std::cell::RefCell::new(None)};
        static EVENTS: std::cell::RefCell<Option<Vec<Event>>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn observe(id: u64, depth: usize, event: &'static str) {
        EVENTS.with(|events| {
            if let Some(v) = events.borrow_mut().as_mut() {
                v.push((id, depth, event));
            }
        });
    }
    // Replay the copy loop's WriteAt calls at the storage boundary. Four parent
    // components give the measured lookup depth. Exclude setup and readback.
    fn copy_target(
        address: &str,
    ) -> (
        NfsUserspaceStorage,
        StoragePath,
        impl Fn() -> RequestContext,
    ) {
        let (host, port) = address.rsplit_once(':').unwrap();
        let mut storage = NfsUserspaceStorage::connect(NfsUserspaceConfig {
            host: host.as_bytes().to_vec(),
            port: port.parse().unwrap(),
            export: BytePath::new(b"umbra").unwrap(),
            run_parent: BytePath::new(b"runs").unwrap(),
            root_anchor: BytePath::new(b"root").unwrap(),
            control_anchor: BytePath::new(b"control").unwrap(),
            deadline: Deadline { millis: 10000 },
        })
        .unwrap();
        let run_id = RunId(Uuid::new_v4());
        storage
            .open_run(&OpenRunRequest {
                run_id,
                intent: OpenRunIntent::CreateNew,
                immutable_base: ImmutableBaseContract {
                    identity: "copy".into(),
                    fingerprint: vec![1],
                },
                policy: StoragePolicy {
                    read_only: false,
                    require_strict_remote_persistence: false,
                    require_kernel_shadow: false,
                    format_version: FORMAT_VERSION,
                },
            })
            .unwrap();
        let epoch = storage.admission().unwrap().admitted().epoch();
        let context = move || RequestContext {
            run_id,
            operation_id: OperationId(Uuid::new_v4()),
            idempotency_key: IdempotencyKey(Uuid::new_v4().to_string()),
            writer_epoch: Some(epoch),
        };
        let path = |s: &str| StoragePath::new(StorageAnchor::Root, s.as_bytes()).unwrap();
        for name in ["a", "a/b", "a/b/c", "a/b/c/d"] {
            storage
                .create(
                    &context(),
                    &path(name),
                    &CreateOptions {
                        kind: CreateKind::Directory,
                        mode: 0o700,
                    },
                )
                .unwrap();
        }
        let file = path("a/b/c/d/large");
        storage
            .create(
                &context(),
                &file,
                &CreateOptions {
                    kind: CreateKind::File,
                    mode: 0o600,
                },
            )
            .unwrap();
        (storage, file, context)
    }
    #[test]
    fn copy_store_work() {
        let Ok(address) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
            return;
        };
        let (mut storage, file, context) = copy_target(&address);
        let chunk = storage.capabilities().max_io_bytes as usize;
        let input: Vec<u8> = (0..16 * 1048576usize)
            .map(|i| (i.wrapping_mul(37) ^ (i >> 12) ^ (i >> 20)) as u8)
            .collect();
        let mut bytes = 0;
        let mut calls = 0;
        let mut writes = 0;
        let mut records = 0;
        for (i, b) in input.chunks(chunk).enumerate() {
            WRITES.with(|v| v.replace(Some(vec![])));
            EVENTS.with(|e| e.replace(Some(Vec::new())));
            crate::journal::WORK.with(|w| w.borrow_mut().clear());
            assert_eq!(
                storage
                    .write_at(&context(), &file, (i * chunk) as u64, b)
                    .unwrap(),
                b.len()
            );
            let events = EVENTS.with(|e| e.take().unwrap());
            assert_eq!(events.len(), 147);
            calls += events.len() / 3;
            let sizes = crate::journal::WORK.with(|w| w.take());
            assert_eq!(sizes.len(), 4);
            records += sizes.len();
            let wire = WRITES.with(|v| v.take().unwrap());
            let (j, d): (Vec<_>, Vec<_>) = wire.into_iter().partition(|w| w.0);
            assert_eq!(d, vec![(false, b.len())]);
            assert_eq!(j.len(), 4);
            assert_eq!(sizes, j.iter().map(|w| w.1).collect::<Vec<_>>());
            for (kind, size) in ["before", "index", "intent", "answer"]
                .into_iter()
                .zip(sizes)
            {
                assert!((1..=4096).contains(&size), "{kind} used {size} bytes");
            }
            bytes += j.iter().map(|w| w.1).sum::<usize>();
            writes += d.len();
        }
        let mut out = vec![0; chunk];
        let mut off = 0;
        while off < input.len() {
            let n = storage
                .read_at(&context(), &file, off as u64, &mut out)
                .unwrap();
            assert!(n > 0);
            assert_eq!(&out[..n], &input[off..off + n]);
            off += n;
        }
        assert_eq!(
            storage
                .read_at(&context(), &file, off as u64, &mut out[..1])
                .unwrap(),
            0
        );
        assert_eq!((writes, records, calls), (17, 68, 833));
        assert!(bytes > 0 && bytes <= 16 * 1104529);
        storage.close_run().unwrap();
        println!("routed: direct bytes={off} eof=0 data={writes} records={records} calls={calls} journal_writes=68 journal_bytes={bytes}");
    }
    #[test]
    fn routed_copy_requests_and_inflight() {
        let Ok(address) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
            return;
        };
        let (mut storage, file, context) = copy_target(&address);
        let input: Vec<u8> = (16..32).flat_map(|b| vec![b; MAX_IO_BYTES]).collect();
        let chunk = storage.capabilities().max_io_bytes as usize;
        assert_eq!(chunk, 1048572);
        let mut total = 0;
        let mut chunks = 0;
        for (i, data) in input.chunks(chunk).enumerate() {
            EVENTS.with(|e| e.replace(Some(Vec::new())));
            let written = storage
                .write_at(&context(), &file, (i * chunk) as u64, data)
                .unwrap();
            let events = EVENTS.with(|e| e.take().unwrap());
            assert_eq!(written, data.len());
            assert_eq!(events.len(), 3 * 49);
            for &group in events.as_chunks::<3>().0 {
                let id = group[0].0;
                assert_eq!(
                    group,
                    [
                        (id, 1, "registered"),
                        (id, 1, "completed"),
                        (id, 0, "retired")
                    ]
                );
                total += 1;
            }
            chunks += 1;
        }
        assert_eq!((chunks, total), (17, 833));
        storage.close_run().unwrap();
        println!("routed: 17 chunks, 833 matched requests, peak 1, remaining 0");
    }
    #[test]
    fn routed_retry_work() {
        let Ok(address) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
            return;
        };
        let (mut storage, file, context) = copy_target(&address);
        let chunk = storage.capabilities().max_io_bytes as usize;
        assert_eq!(chunk, 1048572);
        let mut totals = vec![];
        for high in [false, true] {
            let input: Vec<u8> = (16..32)
                .flat_map(|b| vec![if high { 255 } else { b }; MAX_IO_BYTES])
                .collect();
            let mut total = 0;
            let mut chunks = 0;
            for (i, data) in input.chunks(chunk).enumerate() {
                crate::journal::WORK.with(|w| w.borrow_mut().clear());
                assert_eq!(
                    storage
                        .write_at(&context(), &file, (i * chunk) as u64, data)
                        .unwrap(),
                    data.len()
                );
                let sizes = crate::journal::WORK.with(|w| w.take());
                assert_eq!(sizes.len(), 4, "chunk {i}");
                total += sizes.iter().sum::<usize>();
                chunks += 1;
            }
            assert_eq!(chunks, 17);
            println!(
                "routed: high={high} chunks={chunks} records/chunk=4 bytes={total} cap={}",
                2110000 * 16
            );
            totals.push(total);
        }
        storage.close_run().unwrap();
        assert!(
            totals.iter().all(|n| *n <= 2110000 * 16),
            "journal bytes exceed 2110000/MiB: {totals:?}"
        );
    }
}
