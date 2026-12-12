//! Namespace transaction and checkpoint values shared by providers and supervisor.
use crate::{
    CheckpointId, DurabilityReceipt, Errno, ExitStatus, JournalFingerprints, JournalLogicalState,
    OperationId, ResolvedAction, RunId, Sequence, UmbraError,
};
use serde::{Deserialize, Serialize};

/// Logical provenance resolved before a local open changes storage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedOpen {
    /// Resolved logical pathname, with the open operation's link policy.
    pub logical_path: crate::BytePath,
    /// A directory's overlay object identity; absent for ordinary files.
    pub directory: Option<crate::ObjectId>,
}

/// Runtime executable action after journaled preparation; never persistent identity.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedAction {
    /// Stable operation identity used for ordering and reconciliation.
    pub operation_id: OperationId,
    /// Action.
    pub action: ResolvedAction,
    /// Local open provenance captured before preparation changes storage.
    pub local_open: Option<PreparedOpen>,
}

/// Confirmation of committed namespace metadata, distinct from a durability receipt.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommitReceipt {
    /// Stable operation identity used for ordering and reconciliation.
    pub operation_id: OperationId,
    /// Monotonic position in the journal.
    pub sequence: Sequence,
}

/// Why an operation must be reconciled or abandoned; does not assert rollback.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AbortReason {
    /// Cancelled.
    Cancelled,
    /// Failed.
    Failed(UmbraError),
    /// Recovery required.
    RecoveryRequired(String),
    /// The rewritten syscall reached the kernel and the kernel refused it with
    /// this errno.
    ///
    /// This is an *observed outcome of a syscall that ran*, not a failure of the
    /// interception: the transaction's effects are exactly the ones `prepare`
    /// journaled, the kernel's verdict is journaled by `observe_result`, and the
    /// tracee is owed the errno in its own return register. It is therefore the
    /// one reason a namespace may reconcile rather than poison
    /// ([#53](https://github.com/invakid404/umbra/issues/53)): without it an
    /// ordinary `EPERM` on a `Materialise` operation ends the whole run.
    ///
    /// It is a licence to reconcile, not an instruction to. A namespace that
    /// cannot account for the transaction's effects must still refuse: a
    /// preparation that published an object which did not previously exist, and
    /// that the namespace cannot take back, stays fatal whatever the kernel said.
    /// That is the obligation, not a predicate — a namespace may discharge it
    /// with a conservative approximation that refuses more often than strictly
    /// needed, and the overlay does. The overlay now records an undo for every
    /// prepare-time creation it makes — a file via `unlink`, a directory
    /// materialised over nothing via `remove_directory`, and a logical symlink
    /// as three ordered `unlink`s of its backing index, target blob and
    /// placeholder — and on a corroborated `KernelRefused`, `abort` unwinds
    /// the recorded list in reverse insertion order; the three `unlink`s
    /// inside a symlink entry run in field order (index first, so no later
    /// removal outlives the identity-dependent name that resolves the
    /// index — see [#69](https://github.com/invakid404/umbra/issues/69)). An undo that itself fails
    /// still poisons; the mirror direction (prepare-time destruction with no
    /// recorded inverse) also still poisons, tracked in
    /// [#66](https://github.com/invakid404/umbra/issues/66). Rolling back is
    /// still the namespace's own business — this variant neither promises nor
    /// requires it. See [#53](https://github.com/invakid404/umbra/issues/53)
    /// → [#55](https://github.com/invakid404/umbra/issues/55) →
    /// [#64](https://github.com/invakid404/umbra/issues/64) →
    /// [#69](https://github.com/invakid404/umbra/issues/69) for the arc.
    ///
    /// Every other variant means the *interception* broke down — the effects a
    /// mutating `prepare` already applied are unaccounted for — and keeps the
    /// poison-and-error behaviour. The two modes stay structurally distinct:
    /// this variant never widens to cover them, and they never narrow to cover
    /// it. A namespace that honours this variant must also corroborate it
    /// against the outcome it already observed, so a caller cannot claim a
    /// kernel refusal that never happened. A `KernelRefused` whose errno the
    /// session did not observe is structural corruption of the namespace's
    /// own record — it never reaches the reconcile path, no recorded undo
    /// runs, and the abort poisons the run unconditionally.
    KernelRefused(Errno),
}

/// Logical checkpoint input excluding physical roots and live process state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckpointRequest {
    /// Id.
    pub id: CheckpointId,
    /// Fingerprints.
    pub fingerprints: JournalFingerprints,
    /// State.
    pub state: JournalLogicalState,
}

/// Ask the namespace owner to durably complete a run and release its authority.
///
/// This is the fresh-command-run end state, not a resumable clean checkpoint: it
/// records that the supervised tree finished and that the run's data and journal
/// reached their persistence boundary. It publishes no checkpoint and authorizes
/// no takeover.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinishRunRequest {
    /// Stable run identity; independent of the physical mount root.
    pub run_id: RunId,
    /// Normalized root-process outcome, absent when the root never launched.
    pub root_status: Option<ExitStatus>,
    /// Supervised processes observed exiting, including the root.
    pub processes_exited: u64,
}

/// Evidence that a run's data, journal and writer authority reached their end
/// state. A receipt is returned only after every one of those steps succeeded.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FinishRunReceipt {
    /// Stable run identity; independent of the physical mount root.
    pub run_id: RunId,
    /// Backing-store durability boundary actually reached for this run's data.
    pub durability: DurabilityReceipt,
    /// Journal sequence of the durable completion record.
    pub completed_through: Sequence,
}

/// Ask the namespace owner to leave a run explicitly failed.
///
/// No completion record is written and no checkpoint is published. The writer
/// lease is released only when `tree_terminated` proves that nothing can still
/// mutate the run; otherwise the writer marker is deliberately retained so a
/// later writer cannot take over an uncertain run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailedRunRequest {
    /// Stable run identity; independent of the physical mount root.
    pub run_id: RunId,
    /// Diagnostic reason preserved alongside the primary error.
    pub reason: String,
    /// Independently established evidence that no tracee remains that could write.
    pub tree_terminated: bool,
}
