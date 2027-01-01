//! Journal adapters for the integration harness.
//!
//! `MemoryJournal` records transaction verdicts without I/O. Its constructed
//! flush receipts are not durability evidence. Durable interruption cases use
//! `ObservedJournal` around a real `FileJournal`; it records only successful
//! backend append sequences and flush acknowledgements, before interruption.
//!
//! Both adapters share appended records for semantic assertions. The forwarding
//! adapter preserves backend errors and does not turn close or replay visibility
//! into evidence of an earlier durability boundary.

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
        mapped_stores: vec![],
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
