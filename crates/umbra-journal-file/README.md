# umbra-journal-file

File-backed implementation of the Journal contract: a bounded, CRC32-checksummed
append-only framed log plus immutable checkpoint publication, beneath the runtime
control directory supplied through `Journal::open`. This crate owns `src/lib.rs`,
`src/main.rs`, its manifest and `provider.json`. It accepts no provider options
and performs no lease acquisition; writer authority is injected.

Layout under `<control>/journal/`: `log` holds a format header followed by frames,
`checkpoints/<uuid>.json` holds snapshot contents, and `checkpoint` names the
current snapshot. Each frame is `length: u32 BE | crc32: u32 BE | payload`, where
the payload is the encoded record carrying the sequence the log actually assigned.
Length is validated before any allocation. CRC-32 is computed in-crate rather than
pulled in as a dependency.

Boundaries the implementation keeps:

- `open` validates format version, run identity, access intent and injected writer
  authority before opening anything for mutation, then replays to establish the
  last valid sequence and the prepared-but-uncommitted operations for the
  namespace owner to reconcile. Recovery is clean only with no pending operations,
  an intact tail, no unresolved managed custody, and no `RecoveryRequired` verdict from a prior session -- the
  `RecoveryRequired` condition is not implied by an empty pending set, because the session that declares itself
  unrecoverable also writes the terminal record that empties `pending` of the
  operation it is about. It is also not clean while a file named by
  `MappedStoresOpen` is not settled by a later record. Readable frames are never treated as evidence of a
  previous flush receipt. A zero-length log left by interrupted creation is
  treated as absent; writer open reinstalls its header. A nonempty invalid header
  remains corruption.
- A demonstrably incomplete final frame is the only recoverable log damage, reported as
  `IncompleteFinalFrame`; truncating it requires writer authority, so a read-only
  open reports it without repairing. Reopening Armed, FinishPrepared or Failed
  custody also permits inspection only, even with a candidate writer claim:
  append, checkpoint publication and tail repair remain forbidden.
  A complete frame with a bad checksum, or any
  interior corruption or sequence gap, is `CorruptJournal`.
- `append` assigns and persists the sequence itself; a caller's sequence is not
  authority to place a frame. A record whose epoch does not match the session's
  writer authority is `LeaseLost`. Appends refuse to exceed the 512 MiB replay
  limit; an oversized existing log is `UnsupportedCapability`, not corruption.
  Acceptance is not durability. The session retains its opened log handle for
  append, flush, replay and close, so replacing the pathname does not redirect
  a live session's writes.
- `flush` fsyncs and returns a receipt; a sequence beyond the log is rejected.
- `write_checkpoint` requires the checkpoint's last committed sequence to have been
  flushed, and writes snapshot contents durably before the reference that names
  them. The reference is written to `checkpoint.tmp`, fsynced, renamed over
  `checkpoint`, then the journal directory is fsynced. An empty reference left
  by an older writer falls back to full log replay without selecting a snapshot.
- `close` surfaces the error from its final flush rather than reporting a clean
  shutdown over a failed write.

Managed CLI and executable-library runs write custody before allowing native
acquisition and commit it after validated cleanup. The authoritative stream
validates run, writer epoch, generation, sequence and phase transitions:
Armed -> FinishPrepared -> Complete, or Armed/FinishPrepared -> Failed.
Failed is terminal; advancing a writer epoch does not resolve custody.
Exact retransmission of the latest custody record returns its original journal
sequence without appending another record. A lost Complete acknowledgement can
therefore be resolved by inspecting the committed generation.

Custody flush includes the journal directory and its parent before returning a
durability receipt. Ordinary unarmed journals retain their existing record
format, replay and flush ordering. Custody is separate from the irreversible
`RecoveryRequired` latch: completing custody cannot clear that prior failure.
Recovery inspection does not create a checkpoint directory. Directory creation
waits until replay has established authorized writable access; an unresolved
custody generation remains read-only even when supplied a candidate writer claim.

Resumable checkpoint recovery is out of scope here: this backend publishes and
reads checkpoints, but reconciling a nonempty recovery into a running namespace is
not implemented in the overlay. Since
[#65](https://github.com/invakid404/umbra/issues/65) the overlay does *read* the
inventory `apply_recovery` builds — it poisons the session for any unfinished
operation whose `Prepare` intent implies a creation — but that is detection, not
reconciliation, and a recovery carrying a checkpoint is still refused.

The package supplies its own provider binary and `provider.json` installation
template. See [provider setup](../../docs/providers.md).

```sh
cargo check -p umbra-journal-file
cargo test -p umbra-journal-file
```
