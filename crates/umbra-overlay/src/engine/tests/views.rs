//! Mapped files: what reaches the store and the log, in which order, and what each
//! failure leaves behind. The store and the log are the real local ones; a recorder
//! around each notes the order and fails the chosen step.
use super::*;
use std::os::unix::fs::FileExt;
use umbra_journal_file::FileJournal;

const PIECE: usize = 1 << 20;

/// What happened, in order.
type Events = Arc<Mutex<Vec<String>>>;
/// The step that fails, once set.
type Fault = Arc<Mutex<&'static str>>;

struct Store {
    inner: Box<dyn Storage>,
    events: Events,
    fault: Fault,
}
impl Storage for Store {
    fn capabilities(&self) -> StorageCapabilities {
        self.inner.capabilities()
    }
    fn open_run(&mut self, request: &OpenRunRequest) -> Result<RunBinding> {
        self.inner.open_run(request)
    }
    fn acquire_writer(&mut self, request: &AcquireWriterRequest) -> Result<WriterLease> {
        self.inner.acquire_writer(request)
    }
    fn renew_writer(&mut self, lease: &WriterLease) -> Result<WriterLease> {
        self.inner.renew_writer(lease)
    }
    fn release_writer(&mut self, lease: &WriterLease) -> Result<()> {
        self.inner.release_writer(lease)
    }
    fn execute(&mut self, request: &StorageRequest) -> Result<StorageResponse> {
        if let StorageOperation::WriteAt {
            path,
            offset,
            bytes,
        } = &request.operation
        {
            if path.anchor() == StorageAnchor::Root {
                if *self.fault.lock().unwrap() == "write takes nothing" {
                    return Ok(StorageResponse::WriteAt(0));
                }
                let event = format!("write {offset} {}", bytes.len());
                self.events.lock().unwrap().push(event);
            }
        }
        self.inner.execute(request)
    }
    fn flush(&mut self, request: &FlushRequest) -> Result<DurabilityReceipt> {
        if *self.fault.lock().unwrap() == "store flush" {
            return Err(error(ErrorKind::Io, "injected flush failure"));
        }
        self.events.lock().unwrap().push("flush".into());
        let mut receipt = self.inner.flush(request)?;
        receipt.durability = Durability::Remote;
        Ok(receipt)
    }
    fn close_run(&mut self) -> Result<()> {
        self.inner.close_run()
    }
}

struct Log {
    inner: Box<dyn Journal>,
    events: Events,
    fault: Fault,
}
impl Journal for Log {
    fn open(&mut self, request: &JournalOpenRequest) -> Result<RecoveryState> {
        self.inner.open(request)
    }
    fn append(&mut self, record: &JournalRecord) -> Result<Sequence> {
        let event = match &record.payload {
            JournalPayload::Lifecycle(JournalLifecycle::MappedStoresOpen { file }) => {
                if file.is_some() {
                    "open"
                } else {
                    "settle"
                }
            }
            JournalPayload::Lifecycle(JournalLifecycle::RunCompleted { .. }) => "complete",
            JournalPayload::Custody(_) => "custody",
            _ => return self.inner.append(record),
        };
        if *self.fault.lock().unwrap() == event {
            return Err(unsupported("journal log is full"));
        }
        self.events.lock().unwrap().push(event.into());
        self.inner.append(record)
    }
    fn flush(&mut self, through: Sequence) -> Result<DurableSequence> {
        if *self.fault.lock().unwrap() == "log flush" {
            return Err(error(ErrorKind::Io, "injected log flush failure"));
        }
        self.inner.flush(through)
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

struct Mapped {
    f: Fixture,
    request: JournalOpenRequest,
    proof: CustodyFinishProof,
    events: Events,
    fault: Fault,
    views: PathBuf,
}
impl Mapped {
    /// A run with stored files of these sizes, each open for reading and writing at
    /// descriptor 4096 and up.
    fn new(managed: bool, files: &[(&[u8], usize)]) -> Self {
        let (mut f, request, proof) = custody::setup_with_arm(managed);
        let (events, fault) = (Events::default(), Fault::default());
        f.overlay
            .config
            .as_mut()
            .unwrap()
            .binding
            .root
            .physical_path = None;
        for (k, (name, size)) in files.iter().enumerate() {
            let native = f.shadow_root.join(std::ffi::OsStr::from_bytes(name));
            fs::write(native, vec![b'a'; *size]).unwrap();
            let object = f.overlay.lookup(&root(name).unwrap()).unwrap().0.object_id;
            let state = FdState {
                filesystem: None,
                object,
                logical_path: Some(bytes(&[b"/", *name].concat())),
                directory: false,
                flags: OpenFlags {
                    read: true,
                    write: true,
                    ..Default::default()
                },
                offset: 0,
            };
            f.process.fds.insert(TracedFd(4096 + k as i32), state);
        }
        let spare = Box::new(LocalStorage::new(&f.base_root).unwrap());
        let storage = std::mem::replace(&mut f.overlay.storage, spare);
        let inner = std::mem::replace(&mut f.overlay.journal, Box::new(FileJournal::new()));
        f.overlay.storage = Box::new(Store {
            inner: storage,
            events: events.clone(),
            fault: fault.clone(),
        });
        f.overlay.journal = Box::new(Log {
            inner,
            events: events.clone(),
            fault: fault.clone(),
        });
        let views = f.control.with_file_name("views");
        f.overlay.set_mapped_views(views.clone());
        Self {
            f,
            request,
            proof,
            events,
            fault,
            views,
        }
    }
    /// A program maps the file, shared, and can store to it.
    fn lend(&mut self, k: i32) -> Result<fs::File> {
        let lent = self
            .f
            .overlay
            .lend_mapping(&self.f.process, TracedFd(4096 + k), true)?;
        let Ok(Lent::File(file)) = lent else {
            panic!("{lent:?}")
        };
        assert!(file.write && file.object.is_none());
        let mut view = fs::File::options();
        Ok(view
            .read(true)
            .write(true)
            .open(native(&file.path))
            .unwrap())
    }
    /// `fsync`, up to its answer.
    fn sync(&mut self, fd: i32) -> Result<Option<Errno>> {
        self.sync_between(fd, |_| ())
    }
    /// The same, with a change of the store after the look and before the flush.
    fn sync_between(&mut self, fd: i32, then: impl FnOnce(&Path)) -> Result<Option<Errno>> {
        let (fd, data_only) = (TracedFd(fd), false);
        let op = FsOp::Sync { fd, data_only };
        let action = self.f.overlay.resolve(&self.f.process, &op)?;
        if let ResolvedAction::Deny(errno) = action {
            return Ok(Some(errno));
        }
        then(&self.f.shadow_root);
        let id = OperationId(Uuid::new_v4());
        self.f.overlay.prepare(id, &action)?;
        let done = OperationOutcome::Success { return_value: 0 };
        self.f.overlay.observe_result(id, &done)?;
        self.f.overlay.commit(id)?;
        Ok(None)
    }
    fn fail(&self, step: &'static str) {
        *self.fault.lock().unwrap() = step;
    }
    fn events(&self) -> Vec<String> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn stored(&self, name: &str) -> Vec<u8> {
        fs::read(self.f.shadow_root.join(name)).unwrap()
    }
    fn names(&self) -> Vec<BytePath> {
        self.f.overlay.mapped_views().unwrap()
    }
    fn finish(&mut self) -> Result<FinishRunReceipt> {
        let run_id = self.request.control.run_id;
        self.f.overlay.finish_run(&FinishRunRequest {
            run_id,
            root_status: Some(ExitStatus::Code(0)),
            processes_exited: 1,
        })
    }
    /// The run was cut off here. What does the next one find?
    fn reopen(mut self) -> Vec<(MappedStores, Vec<u8>)> {
        let recovery = custody::reopen(&self.request);
        assert_eq!(recovery.clean, recovery.mapped_stores.is_empty());
        let kept = |file: MappedStores| {
            let bytes = fs::read(native(&file.view)).expect("the view is kept");
            (file, bytes)
        };
        let found: Vec<_> = recovery.mapped_stores.iter().cloned().map(kept).collect();
        let mut config = self.f.overlay.config.take().unwrap();
        config.recovery = recovery;
        let base = self.f.overlay.base.take().unwrap();
        self.f.overlay.bind(config, base).unwrap();
        assert_eq!(
            self.f.overlay.requires_recovery().unwrap(),
            !found.is_empty()
        );
        found
    }
}

/// The log names the file before a program can have it, and not when that fails.
#[test]
fn mapped_list_before_loan() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    let view = run.lend(0).unwrap();
    assert_eq!(run.events(), ["open"]);
    // A second mapping of a listed file adds nothing.
    run.lend(0).unwrap();
    assert_eq!(run.events(), Vec::<String>::new());
    drop(view);
    let found = run.reopen();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.name, bytes(b"/file"));
}

#[test]
fn mapped_list_not_flushed() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    run.fail("log flush");
    let refusal = run.lend(0).unwrap_err();
    assert!(refusal.context.contains("log flush failure"));
    assert!(run.names().is_empty(), "nothing was lent");
}

#[test]
fn mapped_list_log_full() {
    let mut run = Mapped::new(false, &[(b"first", 3), (b"second", 3)]);
    run.lend(0).unwrap();
    run.fail("open");
    let answer = run
        .f
        .overlay
        .lend_mapping(&run.f.process, TracedFd(4097), true);
    let Ok(Ok(Lent::Refused { reason, room, .. })) = answer else {
        panic!("{answer:?}")
    };
    assert!(reason.context.contains("journal log is full") && !room);
    assert_eq!(run.names().len(), 1);
    let found = run.reopen();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.name, bytes(b"/first"));
}

/// No room for the folder of the copies, or for a file in it. A mapping can then be refused
/// for room, which lets a plain private read work, also before the first copy. When there is
/// room again the file is lent. Any other failure there is an error.
#[test]
fn mapped_no_room_for_entries() {
    let fails = &super::super::views::FAILS;
    let mut wrong = Vec::new();
    for what in ["folder", "file"] {
        let mut run = Mapped::new(false, &[(b"file", 3)]);
        let fd = TracedFd(4096);
        fails.set((what, 28));
        for shared in [false, true] {
            let answer = run.f.overlay.lend_mapping(&run.f.process, fd, shared);
            match answer {
                Ok(Ok(Lent::Refused {
                    room: true, reason, ..
                })) if reason.context.contains("no room") => {}
                answer => wrong.push(format!("{what}, shared {shared}: {answer:?}")),
            }
        }
        fails.set((what, 13));
        let answer = run.f.overlay.lend_mapping(&run.f.process, fd, false);
        if !matches!(&answer, Err(e) if e.kind == ErrorKind::Io) {
            wrong.push(format!("{what} without the right: {answer:?}"));
        }
        fails.set(("", 0));
        run.lend(0).unwrap();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Only the changed pieces of the synced range are sent, and then flushed.
#[test]
fn mapped_msync_pieces() {
    let mut run = Mapped::new(false, &[(b"file", 3 * PIECE)]);
    let view = run.lend(0).unwrap();
    view.write_all_at(b"X", 7).unwrap();
    view.write_all_at(b"Y", PIECE as u64 + 7).unwrap();
    run.events();
    let name = run.names().remove(0);
    let page = |n: usize| (n * 0x4000) as u64;
    let range = [(name.clone(), page(64), page(65))];
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), None);
    assert_eq!(
        run.events(),
        [format!("write {PIECE} {PIECE}"), "flush".into()]
    );
    let stored = run.stored("file");
    assert_eq!((stored[7], stored[PIECE + 7]), (b'a', b'Y'));
    // Nothing changed since, so nothing is sent again.
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), None);
    assert_eq!(run.events(), ["flush"]);
    run.finish().unwrap();
    let first = format!("write 0 {PIECE}");
    assert_eq!(run.events(), [&first, "flush", "settle", "complete"]);
    assert_eq!(run.stored("file")[7], b'X');
}

/// A sync the store did not take is an errno 5, and the next one sends the bytes again.
#[test]
fn mapped_sync_failures() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    let view = run.lend(0).unwrap();
    view.write_all_at(b"X", 1).unwrap();
    run.events();
    let range = [(run.names().remove(0), 0, 0x4000)];
    run.fail("write takes nothing");
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), Some(Errno(5)));
    assert_eq!(run.events(), Vec::<String>::new());
    run.fail("store flush");
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), Some(Errno(5)));
    assert_eq!(run.events(), ["write 0 3"]);
    let op = FsOp::Sync {
        fd: TracedFd(4096),
        data_only: false,
    };
    let answer = run.f.overlay.resolve(&run.f.process, &op).unwrap();
    assert_eq!(answer, ResolvedAction::Deny(Errno(5)), "fsync too");
    assert_eq!(run.events(), ["write 0 3"]);
    run.fail("");
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), None);
    assert_eq!(run.events(), ["write 0 3", "flush"]);
    assert_eq!(run.f.overlay.sync_mapped(&range).unwrap(), None);
    assert_eq!(run.events(), ["flush"]);
    assert_eq!(run.stored("file"), b"aXa");
}

/// `fsync` answers from the open file. Its name can lead nowhere by then, with and without
/// another file's mapped stores to send, and nothing looks at the name.
#[test]
fn mapped_sync_needs_no_name() {
    let mut wrong = Vec::new();
    for other_due in [false, true] {
        let mut run = Mapped::new(false, &[(b"file", 3), (b"other", 3)]);
        if other_due {
            run.lend(1).unwrap().write_all_at(b"X", 1).unwrap();
        }
        let file = run.f.shadow_root.join("file");
        fs::rename(&file, run.f.shadow_root.join("moved")).unwrap();
        std::os::unix::fs::symlink("file", &file).unwrap();
        run.events();
        super::DESCRIPTOR_WALKS.with(|n| n.set(0));
        // The local store cannot flush a folder with a link in it.
        let back = |store: &Path| fs::rename(store.join("moved"), store.join("file")).unwrap();
        let found = run.sync_between(4096, back);
        let found = found.map_err(|e| e.to_string());
        let walks = super::DESCRIPTOR_WALKS.with(|n| n.get());
        let events = run.events();
        if found != Ok(None) || events != ["flush"] || walks != 0 {
            wrong.push(format!(
                "due {other_due}: {found:?} {events:?} walks={walks}"
            ));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Every descriptor of a file with mapped stores sends them, also one that was opened before
/// the run had its copy. One flush makes them safe, and a failure is the call's own.
#[test]
fn mapped_sync_once() {
    let mut wrong = Vec::new();
    for before_copy in [false, true] {
        let mut run = Mapped::new(false, &[(b"file", 3), (b"other", 3)]);
        let view = run.lend(0).unwrap();
        let mut second = run.f.process.fds[&TracedFd(4096)].clone();
        if before_copy {
            // The host's file, whose copy this is.
            let host = run.f.process.fds[&TracedFd(4097)].object;
            let copy = std::mem::replace(&mut second.object, host);
            let copies = &mut run.f.overlay.routed_copies;
            copies.insert(b"file".to_vec(), (host, copy));
        }
        run.f.process.fds.insert(TracedFd(5000), second);
        for (step, expected, events) in [
            ("write takes nothing", Some(Errno(5)), vec![]),
            ("store flush", Some(Errno(5)), vec!["write 0 3"]),
            ("", None, vec!["write 0 3", "flush"]),
        ] {
            view.write_all_at(b"X", 1).unwrap();
            run.events();
            run.fail(step);
            let found = run.sync(5000).map_err(|e| e.to_string());
            let seen = run.events();
            if found != Ok(expected) || seen != events {
                wrong.push(format!(
                    "before {before_copy}, {step:?}: {found:?} {seen:?}"
                ));
            }
        }
        assert_eq!(run.stored("file"), b"aXa");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A flush that failed may have lost what was sent before it. A later sync of another
/// range that works does not change that: the first range is sent again.
#[test]
fn mapped_sync_after_failed_flush() {
    let mut run = Mapped::new(false, &[(b"file", PIECE + 3)]);
    let view = run.lend(0).unwrap();
    let name = run.names().remove(0);
    let first = [(name.clone(), 0, 0x4000)];
    let last = [(name, PIECE as u64, PIECE as u64 + 3)];
    view.write_all_at(b"X", 1).unwrap();
    run.events();
    run.fail("store flush");
    assert_eq!(run.f.overlay.sync_mapped(&first).unwrap(), Some(Errno(5)));
    run.fail("");
    run.events();
    view.write_all_at(b"Y", PIECE as u64).unwrap();
    assert_eq!(run.f.overlay.sync_mapped(&last).unwrap(), None);
    assert_eq!(run.events(), [format!("write {PIECE} 3"), "flush".into()]);
    assert_eq!(run.f.overlay.sync_mapped(&first).unwrap(), None);
    assert_eq!(run.events(), [format!("write 0 {PIECE}"), "flush".into()]);
    assert_eq!(run.f.overlay.sync_mapped(&first).unwrap(), None);
    assert_eq!(run.events(), ["flush"]);
}

/// Send, flush, settle, complete. The views go with the completed run only.
#[test]
fn mapped_finish_unmanaged() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    run.lend(0).unwrap().write_all_at(b"X", 1).unwrap();
    run.events();
    assert!(run.views.exists());
    run.finish().unwrap();
    assert_eq!(run.events(), ["write 0 3", "flush", "settle", "complete"]);
    assert_eq!(run.stored("file"), b"aXa");
    assert!(!run.views.exists());
    assert!(custody::reopen(&run.request).mapped_stores.is_empty());
}

#[test]
fn mapped_finish_managed_and_repeated() {
    let mut run = Mapped::new(true, &[(b"file", 3)]);
    run.lend(0).unwrap().write_all_at(b"X", 1).unwrap();
    run.events();
    let proof = run.proof.clone();
    let first = run.f.overlay.prepare_finish(proof.clone()).unwrap();
    assert_eq!(run.events(), ["write 0 3", "flush", "settle", "custody"]);
    assert!(run.views.exists(), "not complete yet");
    // The answer was lost, so both steps are asked for again.
    assert_eq!(run.f.overlay.prepare_finish(proof.clone()).unwrap(), first);
    assert_eq!(run.events(), Vec::<String>::new());
    let receipt = run.f.overlay.commit_custody(&proof).unwrap();
    assert_eq!(run.events(), ["custody"]);
    let again = run.f.overlay.commit_custody(&proof).unwrap();
    assert_eq!(again.completed_through, receipt.completed_through);
    assert_eq!(run.events(), Vec::<String>::new());
    assert_eq!(run.stored("file"), b"aXa");
    assert!(!run.views.exists());
}

#[test]
fn mapped_settle_fails() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    run.lend(0).unwrap().write_all_at(b"X", 1).unwrap();
    run.events();
    run.fail("settle");
    run.finish().unwrap_err();
    assert_eq!(run.events(), ["write 0 3", "flush"], "not complete");
    assert_eq!(run.reopen().len(), 1);
}

/// Cut off before the stores were sent, or sent and not flushed: both files are named.
#[test]
fn mapped_cut_off() {
    for step in ["", "store flush"] {
        let mut run = Mapped::new(false, &[(b"one", 3), (b"two", 3)]);
        for k in [0, 1] {
            run.lend(k).unwrap().write_all_at(b"X", 1).unwrap();
        }
        if !step.is_empty() {
            run.fail(step);
            run.finish().unwrap_err();
        }
        let found = run.reopen();
        let names: Vec<_> = found.iter().map(|f| f.0.name.as_bytes()).collect();
        assert_eq!(names, [&b"/one"[..], b"/two"], "{step}");
        assert_ne!(found[0].0.view, found[1].0.view);
        assert_eq!([&found[0].1[..], &found[1].1], [b"aXa"; 2]);
    }
}

/// The store has the write and the view has not: old bytes must never go over it.
#[test]
fn mapped_view_update_fails() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    run.lend(0).unwrap();
    run.events();
    run.f.overlay.views.stop_writes(&root(b"file").unwrap());
    let op = FsOp::Write {
        fd: TracedFd(4096),
        length: 1,
        offset: Some(1),
    };
    let request = RoutedRequest {
        write_bytes: Some(Ok(b"Z".to_vec())),
        ..Default::default()
    };
    run.f.overlay.set_routed_request(request).unwrap();
    let action = run.f.overlay.resolve(&run.f.process, &op).unwrap();
    let id = OperationId(Uuid::new_v4());
    run.f.overlay.prepare(id, &action).unwrap_err();
    assert!(run.f.overlay.requires_recovery().unwrap());
    assert_eq!(run.events(), ["write 1 1"]);
    run.finish().unwrap_err();
    assert_eq!(run.events(), Vec::<String>::new());
    assert_eq!(run.stored("file"), b"aZa");
}

/// Whether a file is a script is read from the view, with no sync before.
#[test]
fn mapped_script_marker() {
    let mut run = Mapped::new(false, &[(b"file", 3)]);
    let view = run.lend(0).unwrap();
    let script = |run: &mut Mapped| {
        let (overlay, process) = (&mut run.f.overlay, &run.f.process);
        overlay.base_script(process, &bytes(b"/file")).unwrap()
    };
    assert_eq!(script(&mut run), ScriptView::ShadowNonScript);
    view.write_all_at(b"#!", 0).unwrap();
    assert_eq!(script(&mut run), ScriptView::Modified);
    assert_eq!(run.stored("file"), b"aaa");
}

/// From its first change on, the file is its view: size, reads and the stored copy, though
/// another program changes the host file meanwhile.
#[test]
fn mapped_first_change_reads_the_view() {
    let mut f = positioned_fixture();
    f.lend(TracedFd(4096));
    f.process.fds.get_mut(&TracedFd(4096)).unwrap().flags.write = true;
    let op = FsOp::Write {
        fd: TracedFd(4096),
        length: 1,
        offset: Some(1),
    };
    let request = RoutedRequest {
        write_bytes: Some(Ok(b"Z".to_vec())),
        ..Default::default()
    };
    f.overlay.set_routed_request(request).unwrap();
    f.overlay.resolve(&f.process, &op).unwrap_err();
    let (host, view) = f.overlay.mapping_to_move().unwrap().unwrap();
    assert_eq!(host.path, bytes(b"/seed"));
    // The platform makes the view and moves the mappings. Then the host file shrinks.
    fs::copy(f.base_root.join("seed"), native(&view)).unwrap();
    f.overlay.mapping_moved().unwrap();
    fs::write(f.base_root.join("seed"), b"#!").unwrap();
    assert!(f.overlay.mapping_to_move().unwrap().is_none());
    let path = root(b"seed").unwrap();
    assert_eq!(f.overlay.lookup(&path).unwrap().0.len, 8);
    assert_eq!(f.read(b"seed").unwrap(), b"original");
    // The same call is resolved again with its own request.
    let action = f.overlay.resolve(&f.process, &op).unwrap();
    let id = OperationId(Uuid::new_v4());
    f.overlay.prepare(id, &action).unwrap();
    let outcome = OperationOutcome::Success { return_value: 1 };
    f.overlay.observe_result(id, &outcome).unwrap();
    f.overlay.commit(id).unwrap();
    assert_eq!(fs::read(f.shadow_root.join("seed")).unwrap(), b"oZiginal");
    assert_eq!(fs::read(native(&view)).unwrap(), b"oZiginal");
    assert_eq!(fs::read(f.base_root.join("seed")).unwrap(), b"#!");
    assert_eq!(f.read(b"seed").unwrap(), b"oZiginal");
}
