//! Routed calls that write, grow, sync or set times through a descriptor, over
//! a store whose pieces, receipts and lease renewals a test controls.
use super::*;
use std::time::{Duration, Instant};
use umbra_core::WriteExtent;

const FD: TracedFd = TracedFd(4);
/// The most bytes this store takes at once.
const PIECE: usize = 4;

#[derive(Default)]
struct Steps {
    /// Pieces, renewals and length changes in order, with the number of journal
    /// records that existed when each arrived.
    log: Vec<(String, usize)>,
    /// Stop at this piece or length change (from 1), after it landed or before.
    stop: Option<(usize, bool)>,
    done: usize,
    /// How far each piece moves the clock.
    cost: Duration,
    /// Fail this renewal (from 1).
    refuse_renewal: Option<usize>,
    renewals: usize,
    /// The most bytes one write takes of what it is given.
    takes: Option<usize>,
    /// Answer a length change with another reply.
    wrong_reply: bool,
    receipt: Receipt,
}
#[derive(Clone, Copy, Default, PartialEq)]
enum Receipt {
    #[default]
    Remote,
    Local,
    NoDurability,
    OtherRun,
    OtherEpoch,
    Narrower,
    Failed,
}
struct Steered {
    inner: Box<dyn Storage>,
    steps: Arc<Mutex<Steps>>,
    journal: Arc<Mutex<Log>>,
    root: PathBuf,
}
impl Steered {
    /// Run one piece. `stop` ends it, and the store has it or has it not.
    fn step(
        &mut self,
        name: String,
        effect: impl FnOnce(&mut Self) -> Result<StorageResponse>,
    ) -> Result<StorageResponse> {
        let records = self.journal.lock().unwrap().records.len();
        let (stop, cost) = {
            let mut steps = self.steps.lock().unwrap();
            steps.log.push((name, records));
            steps.done += 1;
            let done = steps.done;
            (steps.stop.filter(|(at, _)| *at == done), steps.cost)
        };
        if let Some(now) = CLOCK.get() {
            CLOCK.set(Some(now + cost));
        }
        match stop {
            Some((_, false)) => {}
            Some((_, true)) => {
                effect(self)?;
            }
            None => return effect(self),
        }
        Err(error(ErrorKind::Io, "the store stopped"))
    }
}
impl Storage for Steered {
    fn capabilities(&self) -> StorageCapabilities {
        let mut capabilities = self.inner.capabilities();
        capabilities.max_io_bytes = PIECE as u32;
        capabilities
            .features
            .insert(capabilities::STORAGE_TIMESTAMP_FIDELITY_V1.to_owned());
        capabilities
    }
    fn open_run(&mut self, request: &OpenRunRequest) -> Result<RunBinding> {
        self.inner.open_run(request)
    }
    fn acquire_writer(&mut self, request: &AcquireWriterRequest) -> Result<WriterLease> {
        self.inner.acquire_writer(request)
    }
    fn renew_writer(&mut self, lease: &WriterLease) -> Result<WriterLease> {
        let records = self.journal.lock().unwrap().records.len();
        let mut steps = self.steps.lock().unwrap();
        steps.renewals += 1;
        steps.log.push(("renew".into(), records));
        if steps.refuse_renewal == Some(steps.renewals) {
            return Err(error(ErrorKind::LeaseLost, "the lease is gone"));
        }
        Ok(lease.clone())
    }
    fn release_writer(&mut self, lease: &WriterLease) -> Result<()> {
        self.inner.release_writer(lease)
    }
    fn execute(&mut self, request: &StorageRequest) -> Result<StorageResponse> {
        match &request.operation {
            StorageOperation::WriteAt { offset, bytes, .. } => {
                let name = format!("write {offset}+{}", bytes.len());
                let takes = self.steps.lock().unwrap().takes;
                let mut request = request.clone();
                if let StorageOperation::WriteAt { bytes, .. } = &mut request.operation {
                    bytes.truncate(takes.unwrap_or(PIECE));
                }
                self.step(name, |s| s.inner.execute(&request))
            }
            StorageOperation::ReadAt { offset, len, .. } => {
                self.step(format!("read {offset}+{len}"), |s| s.inner.execute(request))
            }
            // The local store cannot change a length, so this double does.
            StorageOperation::Truncate { path, len } => self.step(format!("length {len}"), |s| {
                let file = s.root.join(std::ffi::OsStr::from_bytes(path.as_bytes()));
                let file = fs::OpenOptions::new().write(true).open(file).unwrap();
                file.set_len(*len).unwrap();
                let wrong = s.steps.lock().unwrap().wrong_reply;
                let stat = s.inner.execute(&StorageRequest {
                    context: request.context.clone(),
                    operation: StorageOperation::Stat { path: path.clone() },
                })?;
                Ok(match stat {
                    StorageResponse::Stat(stat) if !wrong => StorageResponse::Truncated(stat),
                    other => other,
                })
            }),
            // Nor can it set times; the request is what a test looks at.
            StorageOperation::SetMetadata { path, update }
                if update.accessed_nanos.is_some() || update.modified_nanos.is_some() =>
            {
                let name = path.as_bytes().escape_ascii().to_string();
                let times = (update.accessed_nanos, update.modified_nanos);
                self.steps
                    .lock()
                    .unwrap()
                    .log
                    .push((format!("times {name} {times:?}"), 0));
                let mut request = request.clone();
                request.operation = StorageOperation::Stat { path: path.clone() };
                let StorageResponse::Stat(stat) = self.inner.execute(&request)? else {
                    panic!()
                };
                Ok(StorageResponse::MetadataSet(stat))
            }
            StorageOperation::SetMetadata { update, .. } => {
                if let Some(mode) = update.mode {
                    let mut steps = self.steps.lock().unwrap();
                    steps.log.push((format!("mode {mode:o}"), 0));
                }
                self.inner.execute(request)
            }
            _ => self.inner.execute(request),
        }
    }
    fn close_run(&mut self) -> Result<()> {
        self.inner.close_run()
    }
    fn flush(&mut self, request: &FlushRequest) -> Result<DurabilityReceipt> {
        let mut receipt = self.inner.flush(request)?;
        receipt.durability = Durability::Remote;
        match self.steps.lock().unwrap().receipt {
            Receipt::Remote => {}
            Receipt::Local => receipt.durability = Durability::Local,
            Receipt::NoDurability => receipt.durability = Durability::None,
            Receipt::OtherRun => receipt.run_id = RunId(Uuid::new_v4()),
            Receipt::OtherEpoch => receipt.writer_epoch.0 += 1,
            Receipt::Narrower => receipt.scope = FlushScope::Data { objects: vec![] },
            Receipt::Failed => return Err(error(ErrorKind::Io, "the flush failed")),
        }
        Ok(receipt)
    }
}

/// `/a` open at `FD`, with `content` in the run's store, or on the host alone.
fn steered(content: &[u8], stored: bool, append: bool) -> (Fixture, Arc<Mutex<Steps>>) {
    let mut f = descriptor_fixture(true);
    let root_of = if stored { &f.shadow_root } else { &f.base_root };
    fs::write(root_of.join("a"), content).unwrap();
    let spare = tempfile::tempdir().unwrap();
    let steps = Arc::<Mutex<Steps>>::default();
    let inner = std::mem::replace(&mut f.overlay.storage, Box::new(open_storage(&spare).0));
    f.overlay.storage = Box::new(Steered {
        inner,
        steps: steps.clone(),
        journal: f.log.clone(),
        root: f.shadow_root.clone(),
    });
    let object = f.overlay.lookup(&root(b"a").unwrap()).unwrap().0.object_id;
    let flags = OpenFlags {
        read: true,
        write: true,
        append,
        ..Default::default()
    };
    f.process.fds.insert(
        FD,
        FdState {
            filesystem: None,
            object,
            logical_path: Some(bytes(b"/a")),
            directory: false,
            flags,
            offset: 0,
        },
    );
    (f, steps)
}
fn write(offset: Option<u64>, length: usize) -> FsOp {
    FsOp::Write {
        fd: FD,
        length: length as u64,
        offset,
    }
}
fn resolve(
    f: &mut Fixture,
    op: &FsOp,
    bytes: &[u8],
    extent: WriteExtent,
) -> Result<ResolvedAction> {
    f.overlay.set_routed_request(RoutedRequest {
        descriptor: matches!(op, FsOp::Open { .. }).then_some(Ok(TracedFd(4097))),
        write_bytes: matches!(op, FsOp::Write { .. }).then(|| Ok(bytes.to_vec())),
        write_extent: extent,
        ..Default::default()
    })?;
    f.overlay.resolve(&f.process, op)
}
/// Prepare the call and, when the store has it, end it as the supervisor does.
fn apply(f: &mut Fixture, action: ResolvedAction) -> Result<u64> {
    let id = OperationId(Uuid::new_v4());
    f.overlay.prepare(id, &action)?;
    let ResolvedAction::Emulate(answer) = action else {
        panic!("not answered here")
    };
    f.overlay.observe_result(id, &answer.outcome)?;
    f.overlay.commit(id)?;
    match answer.outcome {
        OperationOutcome::Success { return_value } => Ok(return_value),
        other => panic!("{other:?}"),
    }
}
fn call(f: &mut Fixture, op: &FsOp, bytes: &[u8], extent: WriteExtent) -> Result<u64> {
    let action = resolve(f, op, bytes, extent)?;
    apply(f, action)
}
fn stored(f: &Fixture) -> Vec<u8> {
    fs::read(f.shadow_root.join("a")).unwrap()
}
fn names(steps: &Arc<Mutex<Steps>>) -> Vec<String> {
    let steps = steps.lock().unwrap();
    steps.log.iter().map(|(name, _)| name.clone()).collect()
}
const FAULT: WriteExtent = WriteExtent::Faulted {
    parts: 0,
    vector: false,
};

/// Another writer extended the file after the open and after the last write, so
/// neither the position nor an old length says where the end is.
#[test]
fn routed_append_lands_at_the_size_read_in_the_call() {
    let (mut f, _) = steered(b"base\n", true, true);
    let count = call(&mut f, &write(None, 4), b"one\n", WriteExtent::Whole).unwrap();
    assert_eq!((count, f.overlay.routed_end()), (4, Some(9)));
    let mut grown = stored(&f);
    grown.extend(b"theirs\n");
    fs::write(f.shadow_root.join("a"), &grown).unwrap();
    call(&mut f, &write(None, 4), b"two\n", WriteExtent::Whole).unwrap();
    assert_eq!(f.overlay.routed_end(), Some(20));
    assert_eq!(stored(&f), b"base\none\ntheirs\ntwo\n");
}

/// A call of three pieces that stops at one of them leaves a prefix of its bytes
/// behind the old end, and the run is over.
#[test]
fn routed_append_stopped_at_each_piece_keeps_a_prefix() {
    for piece in 1..=3 {
        for lands in [false, true] {
            let (mut f, steps) = steered(b"base\n", true, true);
            steps.lock().unwrap().stop = Some((piece, lands));
            let bytes = b"abcdefghij";
            let refused = call(&mut f, &write(None, 10), bytes, WriteExtent::Whole).unwrap_err();
            assert!(refused.to_string().contains("the store stopped"));
            let landed = ((piece - 1 + usize::from(lands)) * PIECE).min(bytes.len());
            assert_eq!(stored(&f), [b"base\n", &bytes[..landed]].concat());
            assert!(f.overlay.poisoned);
            let records = f.log.lock().unwrap().records.clone();
            assert_eq!(inventory(&records).len(), 1, "the call has no end record");
        }
    }
}

/// The next session finds the unfinished growth and does not go on over it.
fn growth_left_open(f: &Fixture) {
    assert!(f.overlay.poisoned);
    let records = f.log.lock().unwrap().records.clone();
    let pending = inventory(&records);
    assert!(
        matches!(&pending[..], [one] if matches!(one.intent, JournalIntent::Truncate { length: 40, .. })),
        "{pending:?}"
    );
    let next = reopen(move |state| {
        state.clean = false;
        state.last_valid_sequence = Sequence(records.len() as u64);
        state.pending = pending;
    });
    assert!(next.overlay.poisoned);
}

/// A pwrite past the end whose buffer cannot be read answers EFAULT natively,
/// and the file still grows to the offset.
#[test]
fn routed_fault_growth_is_recorded_before_the_store_changes() {
    let (mut f, steps) = steered(b"base\n", true, false);
    assert_eq!(call(&mut f, &write(Some(40), 0), b"", FAULT).unwrap(), 0);
    let mut expected = b"base\n".to_vec();
    expected.resize(40, 0);
    assert_eq!(stored(&f), expected);
    let steps = steps.lock().unwrap();
    let [(name, before)] = &steps.log[..] else {
        panic!("{:?}", steps.log)
    };
    assert_eq!(name, "length 40");
    let records = &f.log.lock().unwrap().records;
    assert!(records[..*before].iter().any(|record| matches!(
        &record.payload,
        JournalPayload::Prepare {
            intent: JournalIntent::Truncate { length: 40, .. }
        }
    )));
}

#[test]
fn routed_fault_growth_stopped_before_the_change() {
    let (mut f, steps) = steered(b"base\n", true, false);
    steps.lock().unwrap().stop = Some((1, false));
    call(&mut f, &write(Some(40), 0), b"", FAULT).unwrap_err();
    assert_eq!(stored(&f), b"base\n");
    growth_left_open(&f);
}

#[test]
fn routed_fault_growth_stopped_after_the_change() {
    let (mut f, steps) = steered(b"base\n", true, false);
    steps.lock().unwrap().stop = Some((1, true));
    call(&mut f, &write(Some(40), 0), b"", FAULT).unwrap_err();
    assert_eq!(stored(&f).len(), 40);
    growth_left_open(&f);
}

#[test]
fn routed_fault_growth_reply_is_checked() {
    let (mut f, steps) = steered(b"base\n", true, false);
    steps.lock().unwrap().wrong_reply = true;
    let refused = call(&mut f, &write(Some(40), 0), b"", FAULT).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
    growth_left_open(&f);
}

#[test]
fn routed_fault_without_growth_has_no_record() {
    for op in [write(Some(1), 0), write(Some(5), 0), write(None, 0)] {
        let (mut f, steps) = steered(b"base\n", true, false);
        assert_eq!(call(&mut f, &op, b"", FAULT).unwrap(), 0);
        assert_eq!(stored(&f), b"base\n");
        assert!(names(&steps).is_empty());
        assert!(f.log.lock().unwrap().records.is_empty());
    }
}

#[test]
fn routed_fault_names_call_offset_size_and_count() {
    for (offset, append, vector, name, at) in [
        (Some(2), false, true, "pwritev", 2),
        (Some(2), false, false, "pwrite", 2),
        (None, true, true, "append writev", 5),
        (None, false, true, "writev", 0),
        (None, true, false, "append write", 5),
    ] {
        let (mut f, steps) = steered(b"base\n", true, append);
        let extent = WriteExtent::Faulted { parts: 3, vector };
        let refused = resolve(&mut f, &write(offset, 3), b"abc", extent).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
        let text = refused.to_string();
        let words = format!(
            "routed {name} at offset {at} of a file of 5 bytes: \
             its buffer cannot be read after 3 bytes"
        );
        assert!(text.contains(&words), "{text}");
        assert_eq!(stored(&f), b"base\n");
        assert!(names(&steps).is_empty());
    }
}

/// The call carries no path. It changes the file that the descriptor has open and
/// no other one.
#[test]
fn routed_descriptor_times_change_the_descriptor_s_file() {
    let (mut f, steps) = steered(b"base\n", true, false);
    fs::write(f.shadow_root.join("b"), b"other\n").unwrap();
    let op = FsOp::SetDescriptorTimes {
        fd: FD,
        accessed_nanos: Some(3),
        modified_nanos: None,
    };
    call(&mut f, &op, b"", WriteExtent::Short).unwrap();
    assert_eq!(names(&steps), ["times a (Some(3), None)"]);
    assert_eq!(fs::read(f.shadow_root.join("b")).unwrap(), b"other\n");
}

/// A copy of a host file gets the time of the copying. A modification time that
/// the call leaves out is still the host file's, for a descriptor and for a path.
#[test]
fn routed_times_left_out_keep_the_host_file_s_modification_time() {
    let old = std::time::UNIX_EPOCH + Duration::new(900_000_000, 1);
    let (mut got, mut expected) = (vec![], vec![]);
    for by_path in [false, true] {
        for (accessed_nanos, modified_nanos, set) in [
            (Some(3), None, "times a (Some(3), Some(900000000000000001))"),
            (None, Some(7), "times a (None, Some(7))"),
        ] {
            let (mut f, steps) = steered(b"base", false, false);
            let host = fs::File::options().write(true).open(f.base_root.join("a"));
            host.unwrap().set_modified(old).unwrap();
            let op = if by_path {
                FsOp::SetTimes {
                    dir: DirRef::Cwd,
                    path: bytes(b"/a"),
                    accessed_nanos,
                    modified_nanos,
                    follow: true,
                }
            } else {
                FsOp::SetDescriptorTimes {
                    fd: FD,
                    accessed_nanos,
                    modified_nanos,
                }
            };
            call(&mut f, &op, b"", WriteExtent::Short).unwrap();
            got.push((by_path, names(&steps)));
            expected.push((by_path, vec!["write 0+4".to_owned(), set.to_owned()]));
        }
    }
    assert_eq!(got, expected);
}

/// The call by path keeps its own answer: it is rewritten or answered for the
/// path it names, and never for a descriptor.
#[test]
fn routed_path_times_keep_the_path_answer() {
    let (mut f, steps) = steered(b"base\n", true, false);
    let op = FsOp::SetTimes {
        dir: DirRef::Cwd,
        path: bytes(b"/b"),
        accessed_nanos: None,
        modified_nanos: Some(7),
        follow: true,
    };
    call(&mut f, &op, b"", WriteExtent::Short).unwrap();
    assert!(names(&steps).contains(&"times b (None, Some(7))".to_owned()));
    let missing = FsOp::SetTimes {
        dir: DirRef::Cwd,
        path: bytes(b"/missing"),
        accessed_nanos: None,
        modified_nanos: Some(7),
        follow: true,
    };
    let answer = resolve(&mut f, &missing, b"", WriteExtent::Short);
    assert!(
        matches!(&answer, Err(e) if e.kind == ErrorKind::NotFound)
            || matches!(answer, Ok(ResolvedAction::Deny(Errno(2)))),
        "{answer:?}"
    );
}

fn sync(receipt: Receipt) -> (Fixture, Result<u64>) {
    let (mut f, steps) = steered(b"base\n", true, false);
    steps.lock().unwrap().receipt = receipt;
    let op = FsOp::Sync {
        fd: FD,
        data_only: false,
    };
    let answer = call(&mut f, &op, b"", WriteExtent::Short);
    (f, answer)
}
#[test]
fn routed_sync_accepts_a_remote_receipt() {
    assert_eq!(sync(Receipt::Remote).1.unwrap(), 0);
}
#[test]
fn routed_sync_refuses_a_local_receipt() {
    let refused = sync(Receipt::Local).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
    let text = refused.to_string();
    assert!(text.contains("the store reports Local"), "{text}");
}
#[test]
fn routed_sync_refuses_a_receipt_without_durability() {
    let refused = sync(Receipt::NoDurability).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
    let text = refused.to_string();
    assert!(text.contains("the store reports None"), "{text}");
}
#[test]
fn routed_sync_returns_the_error_of_a_failed_flush() {
    let refused = sync(Receipt::Failed).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::Io);
    assert!(refused.to_string().contains("the flush failed"));
}
#[test]
fn routed_sync_refuses_another_run() {
    let refused = sync(Receipt::OtherRun).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
}
#[test]
fn routed_sync_refuses_another_epoch() {
    let refused = sync(Receipt::OtherEpoch).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
}

#[test]
fn routed_sync_refuses_a_receipt_for_less_than_the_run() {
    let refused = sync(Receipt::Narrower).1.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
}

/// A stopped clock for the test's thread; only the store's pieces move it.
struct Clock;
impl Clock {
    /// A lease of 200 ms, just renewed, and pieces of 60 ms: the half is reached
    /// after two of them, and again after two more.
    fn start(f: &mut Fixture, steps: &Arc<Mutex<Steps>>) -> Self {
        Self::with(f, steps, 200, 60)
    }
    fn with(f: &mut Fixture, steps: &Arc<Mutex<Steps>>, lease: u64, piece: u64) -> Self {
        let now = Instant::now();
        CLOCK.set(Some(now));
        f.overlay.renewed_at = Some(now);
        f.overlay.config.as_mut().unwrap().lease.renew_after_millis = lease;
        steps.lock().unwrap().cost = Duration::from_millis(piece);
        Self
    }
}
impl Drop for Clock {
    fn drop(&mut self) {
        CLOCK.set(None);
    }
}
fn read_whole(f: &mut Fixture, length: u32) -> Result<ResolvedAction> {
    f.overlay.set_routed_request(RoutedRequest {
        read_buffer: Some(Ok(IoBuffer { address: 0, length })),
        write_extent: WriteExtent::Whole,
        ..Default::default()
    })?;
    let op = FsOp::Read {
        fd: FD,
        length: length.into(),
        offset: None,
    };
    f.overlay.resolve(&f.process, &op)
}

#[test]
fn routed_lease_is_renewed_between_the_pieces_of_a_write() {
    let (mut f, steps) = steered(b"", true, true);
    let _clock = Clock::start(&mut f, &steps);
    let bytes = b"abcdefghijklmnopqr";
    call(&mut f, &write(None, 18), bytes, WriteExtent::Whole).unwrap();
    assert_eq!(
        names(&steps),
        [
            "write 0+4",
            "write 4+4",
            "renew",
            "write 8+4",
            "write 12+4",
            "renew",
            "write 16+2"
        ]
    );
    assert_eq!(stored(&f), bytes);
}

/// The supervisor never renews within 100 ms of the last renewal, also when half
/// the lease is shorter. A lease of 150 ms with pieces of 40 ms shows it: the half
/// is over after two pieces, the 100 ms after three.
#[test]
fn routed_lease_renewal_between_pieces_keeps_the_supervisor_s_interval() {
    let (mut f, steps) = steered(b"", true, true);
    let _clock = Clock::with(&mut f, &steps, 150, 40);
    let bytes = b"abcdefghijklmnop";
    call(&mut f, &write(None, 16), bytes, WriteExtent::Whole).unwrap();
    assert_eq!(
        names(&steps),
        ["write 0+4", "write 4+4", "write 8+4", "renew", "write 12+4"]
    );
    assert_eq!(stored(&f), bytes);
}

#[test]
fn routed_lease_is_renewed_between_the_pieces_of_a_vector_read() {
    let (mut f, steps) = steered(b"abcdefghijkl", true, false);
    let _clock = Clock::start(&mut f, &steps);
    let ResolvedAction::Emulate(answer) = read_whole(&mut f, 12).unwrap() else {
        panic!()
    };
    assert_eq!(answer.memory_writes[0].bytes, b"abcdefghijkl");
    assert_eq!(names(&steps), ["read 0+4", "read 4+4", "renew", "read 8+4"]);
}

/// The file is the host's until its first write, so the call copies it first.
#[test]
fn routed_lease_is_renewed_between_the_pieces_of_a_copy() {
    let (mut f, steps) = steered(b"abcdefghijkl", false, true);
    let _clock = Clock::start(&mut f, &steps);
    call(&mut f, &write(None, 1), b"!", WriteExtent::Whole).unwrap();
    let copied = ["write 0+4", "write 4+4", "renew", "write 8+4", "write 12+1"];
    assert_eq!(names(&steps), copied);
    assert_eq!(stored(&f), b"abcdefghijkl!");
}

/// The store may take less than one buffer of the copy. Each write is a piece.
#[test]
fn routed_lease_is_renewed_between_the_writes_of_one_copy_buffer() {
    let (mut f, steps) = steered(b"abcdefgh", false, false);
    let _clock = Clock::start(&mut f, &steps);
    steps.lock().unwrap().takes = Some(1);
    let op = FsOp::Ftruncate { fd: FD, length: 8 };
    call(&mut f, &op, b"", WriteExtent::Short).unwrap();
    assert_eq!(
        names(&steps),
        [
            "write 0+4",
            "write 1+3",
            "renew",
            "write 2+2",
            "write 3+1",
            "renew",
            "write 4+4",
            "write 5+3",
            "renew",
            "write 6+2",
            "write 7+1",
            "renew",
            "length 8"
        ]
    );
    assert_eq!(stored(&f), b"abcdefgh");
}

/// The change that follows a copy is a further piece of the same call.
#[test]
fn routed_lease_is_renewed_between_a_copy_and_the_change_after_it() {
    let open = FsOp::Open {
        dir: DirRef::Cwd,
        path: bytes(b"/a"),
        flags: OpenFlags {
            write: true,
            truncate: true,
            ..Default::default()
        },
        mode: 0,
    };
    let times = FsOp::SetDescriptorTimes {
        fd: FD,
        accessed_nanos: Some(3),
        modified_nanos: Some(7),
    };
    let (mut got, mut expected) = (vec![], vec![]);
    for (op, data, extent, change) in [
        (
            write(Some(2), 1),
            &b"!"[..],
            WriteExtent::Whole,
            "write 2+1",
        ),
        (write(Some(40), 0), b"", FAULT, "length 40"),
        (
            FsOp::Ftruncate { fd: FD, length: 3 },
            b"",
            WriteExtent::Short,
            "length 3",
        ),
        (
            FsOp::Fchmod {
                fd: FD,
                mode: 0o600,
            },
            b"",
            WriteExtent::Short,
            "mode 600",
        ),
        (times, b"", WriteExtent::Short, "times a (Some(3), Some(7))"),
        (open, b"", WriteExtent::Short, "length 0"),
    ] {
        let (mut f, steps) = steered(b"abcdefgh", false, false);
        let _clock = Clock::start(&mut f, &steps);
        let action = resolve(&mut f, &op, data, extent).unwrap();
        f.overlay
            .prepare(OperationId(Uuid::new_v4()), &action)
            .unwrap();
        got.push(names(&steps));
        expected.push(["write 0+4", "write 4+4", "renew", change].map(str::to_owned));
    }
    assert_eq!(got, expected);
}

/// No further piece is sent without the lease. The call ends the run, and what
/// landed is a prefix.
#[test]
fn routed_lease_renewal_failure_between_pieces_ends_the_call() {
    let (mut f, steps) = steered(b"", true, true);
    let clock = Clock::start(&mut f, &steps);
    steps.lock().unwrap().refuse_renewal = Some(1);
    let bytes = b"abcdefghijkl";
    let refused = call(&mut f, &write(None, 12), bytes, WriteExtent::Whole).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::LeaseLost);
    assert_eq!(names(&steps), ["write 0+4", "write 4+4", "renew"]);
    assert_eq!(stored(&f), b"abcdefgh");
    assert!(f.overlay.poisoned);
    drop(clock);

    let (mut f, steps) = steered(bytes, true, false);
    let _clock = Clock::start(&mut f, &steps);
    steps.lock().unwrap().refuse_renewal = Some(1);
    assert_eq!(
        read_whole(&mut f, 12).unwrap_err().kind,
        ErrorKind::LeaseLost
    );
    assert_eq!(names(&steps), ["read 0+4", "read 4+4", "renew"]);
    assert!(f.overlay.poisoned);
}
