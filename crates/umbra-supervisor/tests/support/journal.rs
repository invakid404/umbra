//! A purely in-memory [`Journal`] for the integration harness.
//!
//! The harness is an end-to-end *transaction-verdict* test, not an end-to-end
//! *run* test, and this file is why: nothing here can fail, nothing here reaches
//! a durability boundary, and `flush` returns a receipt the engine's own
//! validation accepts by construction. Do not add a durability assertion against
//! it — a journal that cannot fail proves nothing about ordering or persistence.
//! `umbra-journal-file`'s `FileJournal` is the object that boundary belongs to,
//! and swapping it in is a `Harness` constructor change plus one dev-dep.
//!
//! Deliberately smaller than `umbra-overlay`'s own `MemoryJournal`: the
//! `fail_prepare` / `fail_commit` / `fail_close` injection switches and the
//! `closes` counter are stripped, because no test here needs them and an unused
//! switch is an invitation to assert vacuously.
//!
//! Appended records are shared with the harness for semantic journal assertions.

use umbra_core::{
    Checkpoint, CheckpointId, DurableSequence, JournalOpenRequest, JournalRecord,
    JournalTailRecovery, LeaseEpoch, RecoveryState, Result, RunId, Sequence,
};
use umbra_journal::Journal;

/// The recovery inventory `Overlay::bind` validates.
///
/// Hand-built rather than read back from `Journal::open`, because `bind` never
/// calls `open`: it takes the inventory through `SessionConfig::recovery` and
/// checks it against the binding, the lease and its own classification of that
/// inventory.
///
/// Pristine, which since [#65](https://github.com/invakid404/umbra/issues/65) is
/// a choice rather than the only option `bind` has. `bind` now accepts a journal
/// carrying unfinished operations and poisons the session for any whose `Prepare`
/// intent implies a prepare-time creation; only a checkpoint or a torn tail is
/// still refused. These fixtures want a session that *serves*, so they keep
/// handing it the state that binds clean. A supervisor test that wants the
/// poisoned branch has to build the inventory itself — see `umbra-overlay`'s
/// `reopen` helper for the shape.
pub fn recovery(run_id: RunId) -> RecoveryState {
    RecoveryState {
        custody: None,
        run_id,
        checkpoint: None,
        last_valid_sequence: Sequence(0),
        durable: None,
        pending: vec![],
        tail: JournalTailRecovery::Intact,
        // Nothing declared this run unrecoverable; see the field.
        recovery_required: false,
        clean: true,
    }
}

/// An ordered log in a `Vec`, with no framing, no checksums and no I/O.
pub struct MemoryJournal {
    pub records: std::sync::Arc<std::sync::Mutex<Vec<JournalRecord>>>,
    run: RunId,
    epoch: LeaseEpoch,
}

impl MemoryJournal {
    /// Bind the log to the run and writer epoch whose receipts it must echo.
    ///
    /// `Overlay::flush_journal` rejects a receipt naming a different run or
    /// epoch, so these are not decoration: they are what makes `flush` valid.
    pub fn new(run: RunId, epoch: LeaseEpoch) -> Self {
        Self {
            records: Default::default(),
            run,
            epoch,
        }
    }
}

impl Journal for MemoryJournal {
    fn open(&mut self, _: &JournalOpenRequest) -> Result<RecoveryState> {
        Ok(recovery(self.run))
    }
    fn append(&mut self, record: &JournalRecord) -> Result<Sequence> {
        let sequence = Sequence(self.records.lock().unwrap().len() as u64 + 1);
        let mut record = record.clone();
        record.sequence = sequence;
        self.records.lock().unwrap().push(record);
        Ok(sequence)
    }
    fn flush(&mut self, through: Sequence) -> Result<DurableSequence> {
        assert!(
            through.0 <= self.records.lock().unwrap().len() as u64,
            "a flush beyond the log is an engine bug, not an injectable failure"
        );
        Ok(DurableSequence {
            run_id: self.run,
            writer_epoch: self.epoch,
            sequence: through,
        })
    }
    fn replay(
        &mut self,
        after: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        let records: Vec<_> = self
            .records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.sequence.0 > after.0)
            .cloned()
            .map(Ok)
            .collect();
        Ok(Box::new(records.into_iter()))
    }
    fn write_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<CheckpointId> {
        Ok(checkpoint.id)
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Records successful real backend receipts without inventing durability.
pub struct ObservedJournal {
    pub inner: Box<dyn Journal + Send>,
    pub records: std::sync::Arc<std::sync::Mutex<Vec<JournalRecord>>>,
    pub flushes: std::sync::Arc<std::sync::Mutex<Vec<DurableSequence>>>,
}
impl Journal for ObservedJournal {
    fn open(&mut self, request: &JournalOpenRequest) -> Result<RecoveryState> {
        self.inner.open(request)
    }
    fn append(&mut self, record: &JournalRecord) -> Result<Sequence> {
        let sequence = self.inner.append(record)?;
        let mut record = record.clone();
        record.sequence = sequence;
        self.records.lock().unwrap().push(record);
        Ok(sequence)
    }
    fn flush(&mut self, through: Sequence) -> Result<DurableSequence> {
        let receipt = self.inner.flush(through)?;
        self.flushes.lock().unwrap().push(receipt.clone());
        Ok(receipt)
    }
    fn replay(
        &mut self,
        after: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        self.inner.replay(after)
    }
    fn write_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<CheckpointId> {
        self.inner.write_checkpoint(checkpoint)
    }
    fn close(&mut self) -> Result<()> {
        self.inner.close()
    }
}
