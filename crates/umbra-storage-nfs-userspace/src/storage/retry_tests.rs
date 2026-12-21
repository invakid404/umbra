//! Force one stop or fault per request and inspect the server independently
//! of the reply. A restart copies the retained server objects, never the client.
use umbra_core::{
    BytePath, CreateKind, CreateOptions, ErrorKind, IdempotencyKey, ImmutableBaseContract,
    OpenRunIntent, OpenRunRequest, OperationId, RequestContext, RunId, StorageAnchor,
    StorageOperation, StoragePath, StoragePolicy, StorageRequest,
};
use umbra_core::{MetadataUpdate, RenameMode, StorageResponse as Resp};
use umbra_storage::Storage;
use uuid::Uuid;

use crate::{
    fake::{Cut, FakeReplayLog, FakeTransport, CASE, SNAP},
    handle::FileHandle,
    layout,
    storage::{NfsUserspaceConfig, NfsUserspaceStorage, FORMAT_VERSION},
    transport::{AttrMask, ComponentName, Deadline, RawTransport},
};
const EXPORT: &[u8] = b"umbra";
const RUN_PARENT: &[u8] = b"runs";

fn deadline() -> Deadline {
    Deadline { millis: 5_000 }
}

fn config() -> NfsUserspaceConfig {
    NfsUserspaceConfig {
        host: b"127.0.0.1".to_vec(),
        // The fake never opens a socket.
        port: 12126,
        export: BytePath::new(EXPORT).expect("export path"),
        run_parent: BytePath::new(RUN_PARENT).expect("run parent"),
        root_anchor: BytePath::new(b"root").expect("root anchor"),
        control_anchor: BytePath::new(b"control").expect("control anchor"),
        deadline: deadline(),
    }
}

fn fake_server() -> FakeTransport {
    let mut fake = FakeTransport::new();
    let mut current = fake.root();
    for part in EXPORT.split(|byte| *byte == b'/') {
        current = fake.insert_directory(&current, part);
    }
    fake.insert_directory(&current, RUN_PARENT);
    fake
}

fn base() -> ImmutableBaseContract {
    ImmutableBaseContract {
        identity: "umbra-review-base".into(),
        fingerprint: vec![0xDE, 0xAD, 0xBE, 0xEF],
    }
}

fn policy() -> StoragePolicy {
    StoragePolicy {
        read_only: false,
        require_strict_remote_persistence: false,
        require_kernel_shadow: false,
        format_version: FORMAT_VERSION,
    }
}

fn create_run(run_id: RunId) -> OpenRunRequest {
    OpenRunRequest {
        run_id,
        intent: OpenRunIntent::CreateNew,
        immutable_base: base(),
        policy: policy(),
    }
}

fn fresh_run() -> RunId {
    RunId(Uuid::new_v4())
}

fn path(bytes: &[u8]) -> StoragePath {
    StoragePath::new(StorageAnchor::Root, bytes.to_vec()).expect("a valid contract path")
}
fn name(bytes: &[u8]) -> ComponentName {
    ComponentName::new(bytes.to_vec()).expect("a valid component")
}

/// A context naming the run and epoch the provider actually holds.
fn authorised(storage: &NfsUserspaceStorage, run_id: RunId, key: &str) -> RequestContext {
    let epoch = storage
        .admission()
        .expect("a run is open")
        .admitted()
        .epoch();
    RequestContext {
        run_id,
        operation_id: OperationId(Uuid::new_v4()),
        idempotency_key: IdempotencyKey(key.into()),
        writer_epoch: Some(epoch),
    }
}

fn create_file(context: RequestContext, file: &[u8]) -> StorageRequest {
    StorageRequest {
        context,
        operation: StorageOperation::Create {
            path: path(file),
            options: CreateOptions {
                kind: CreateKind::File,
                mode: 0o644,
            },
        },
    }
}
/// Walk to a directory inside the open run.
fn walk(transport: &mut dyn RawTransport, run_id: RunId, parts: &[&[u8]]) -> FileHandle {
    let mut cursor = transport.root_filehandle(deadline()).expect("root");
    let run = run_id.0.hyphenated().to_string();
    let mut components: Vec<&[u8]> = EXPORT.split(|byte| *byte == b'/').collect();
    components.push(RUN_PARENT);
    components.push(run.as_bytes());
    components.extend_from_slice(parts);
    for part in components {
        cursor = transport
            .lookup(&cursor, &name(part), AttrMask::STAT, deadline())
            .unwrap_or_else(|error| panic!("walk {:?}: {error:?}", String::from_utf8_lossy(part)))
            .0;
    }
    cursor
}
fn seed_released_run(run_id: RunId, epoch: Option<u64>) -> FakeTransport {
    let mut fake = FakeTransport::new();
    let mut current = fake.root();
    for part in EXPORT.split(|byte| *byte == b'/') {
        current = fake.insert_directory(&current, part);
    }
    let run_parent = fake.insert_directory(&current, RUN_PARENT);
    let run = fake.insert_directory(&run_parent, run_id.0.hyphenated().to_string().as_bytes());
    fake.insert_directory(&run, b"root");
    fake.insert_directory(&run, b"control");
    let private = fake.insert_directory(&run, layout::PRIVATE_DIR);
    fake.insert_directory(&private, layout::RETRIES_DIR);
    fake.insert_file(
        &private,
        layout::MANIFEST_FILE,
        serde_json::to_vec(&(run_id, &base(), FORMAT_VERSION)).expect("manifest encodes"),
    );
    if let Some(epoch) = epoch {
        fake.insert_file(&private, layout::EPOCH_FILE, epoch.to_le_bytes().to_vec());
    }
    fake
}

fn over(fake: FakeTransport) -> NfsUserspaceStorage {
    NfsUserspaceStorage::with_facades(config(), Box::new(fake), Box::new(FakeReplayLog::default()))
        .expect("provider")
}

fn open_existing(storage: &mut NfsUserspaceStorage, run_id: RunId) -> umbra_core::Result<()> {
    storage
        .open_run(&OpenRunRequest {
            run_id,
            intent: OpenRunIntent::OpenExisting,
            immutable_base: base(),
            policy: policy(),
        })
        .map(|_| ())
}
fn evidence_of(
    storage: &mut NfsUserspaceStorage,
    run_id: RunId,
    name: &[u8],
) -> crate::journal::ObjectEvidence {
    let transport = storage.transport().expect("transport");
    let root = walk(transport, run_id, &[b"root"]);
    let (_, attributes) = transport
        .lookup(
            &root,
            &ComponentName::new(name.to_vec()).expect("component"),
            AttrMask::STAT,
            deadline(),
        )
        .expect("the object resolves");
    evidence_from(&attributes)
}

fn root_evidence(
    storage: &mut NfsUserspaceStorage,
    run_id: RunId,
) -> crate::journal::ObjectEvidence {
    let transport = storage.transport().expect("transport");
    let root = walk(transport, run_id, &[b"root"]);
    let attributes = transport
        .getattr(&root, AttrMask::STAT, deadline())
        .expect("the root anchor resolves");
    evidence_from(&attributes)
}

fn evidence_from(attributes: &crate::transport::Attributes) -> crate::journal::ObjectEvidence {
    crate::journal::ObjectEvidence {
        identity: crate::handle::ObjectIdentity {
            fsid: attributes.fsid.expect("fsid"),
            fileid: attributes.fileid.expect("fileid"),
        },
        change: attributes.change,
        size: attributes.size,
        modified_nanos: attributes
            .time_modify
            .map(|t| i128::from(t.seconds) * 1_000_000_000 + i128::from(t.nanoseconds)),
    }
}

/// The same evidence with a different identity, for "an external client replaced
/// this object" cases.
fn with_other_identity(
    mut evidence: crate::journal::ObjectEvidence,
    bump: u64,
) -> crate::journal::ObjectEvidence {
    evidence.identity.fileid += bump;
    evidence
}

/// The same evidence with a moved change attribute, for "this directory or object
/// has been mutated since" cases.
fn with_other_change(
    mut evidence: crate::journal::ObjectEvidence,
) -> crate::journal::ObjectEvidence {
    evidence.change = Some(evidence.change.unwrap_or(0).wrapping_add(1));
    evidence
}
fn provider() -> NfsUserspaceStorage {
    over(fake_server())
}

fn arm(tag: &'static str, k: usize) {
    CASE.with(|c| {
        c.replace(Cut {
            tag,
            occurrence: k,
            ..Default::default()
        })
    });
}
fn fired() -> bool {
    CASE.with(|c| c.borrow().fired)
}
fn sends() -> usize {
    CASE.with(|c| c.borrow().dispatches)
}
fn image() -> FakeTransport {
    SNAP.with(|c| c.borrow().as_ref().unwrap().image())
}
fn ask(st: &NfsUserspaceStorage, id: RunId, k: &str, op: StorageOperation) -> StorageRequest {
    StorageRequest {
        context: authorised(st, id, k),
        operation: op,
    }
}
fn wr(off: u64, n: usize) -> StorageOperation {
    StorageOperation::WriteAt {
        path: path(b"t"),
        offset: off,
        bytes: vec![255; n],
    }
}
fn started() -> (NfsUserspaceStorage, RunId) {
    arm("seed", 0);
    let mut s = provider();
    let id = fresh_run();
    s.open_run(&create_run(id)).unwrap();
    (s, id)
}
fn seeded() -> (NfsUserspaceStorage, RunId) {
    let (mut s, id) = started();
    s.execute(&create_file(authorised(&s, id, "seed"), b"t"))
        .unwrap();
    let r = ask(&s, id, "first", wr(0, 512));
    assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(512));
    (s, id)
}
#[test]
fn damaged_answer_retry() {
    damaged_answer(false, false);
}

#[test]
fn damaged_answer_restart() {
    damaged_answer(true, false);
}

#[test]
fn missing_original_write_stays_pending() {
    let (mut s, id) = started();
    let r = ask(&s, id, "k", wr(0, 2));
    stop(&mut s, &r, "record", 3);
    let record = image().content(b"key-6b").unwrap();
    arm("create after miss", 1);
    let result = s.execute(&r);
    assert!(fired());
    assert_eq!(sends(), 0);
    assert_eq!(image().content(b"t").unwrap(), vec![7; 8]);
    assert_eq!(image().content(b"key-6b").unwrap(), record);
    assert_eq!(result.unwrap_err().kind, ErrorKind::InvalidState);
}

#[test]
fn reopen_small_replies() {
    let (mut s, id) = seeded();
    s.close_run().unwrap();
    arm("small replies", 0);
    open_existing(&mut over(image()), id).unwrap();
}

#[test]
fn damaged_answer_excessive_retry() {
    damaged_answer(false, true);
}

#[test]
fn damaged_answer_excessive_restart() {
    damaged_answer(true, true);
}

fn damaged_answer(restart: bool, excessive: bool) {
    let (mut s, id) = seeded();
    let r = ask(&s, id, "k", wr(512, 2));
    stop(&mut s, &r, "record", 4);
    let mut record = image().content(b"key-6b").unwrap();
    assert!(record.ends_with(br#"{"Ok":{"WriteAt":2}}"#));
    if excessive {
        let count = record.len() - 3;
        record[count] = b'3';
    } else {
        *record.last_mut().unwrap() = b' ';
    }
    let mut data = image().content(b"t").unwrap();
    assert_ne!(data.last(), Some(&99));
    if !excessive {
        *data.last_mut().unwrap() = 99;
    }
    if restart {
        s.close_run().unwrap();
        s = over(image());
    }
    arm(
        if excessive {
            "excessive answer"
        } else {
            "damage answer"
        },
        1,
    );
    let result = if restart {
        open_existing(&mut s, id)
    } else {
        s.execute(&r).map(|_| ())
    };
    assert!(fired());
    assert_eq!(sends(), 0);
    assert_eq!(image().content(b"t").unwrap(), data);
    assert_eq!(image().content(b"key-6b").unwrap(), record);
    let err = result.unwrap_err();
    assert_eq!(err.kind, ErrorKind::CorruptJournal);
    assert!(err.context.contains("damaged RJ3"));
}
fn stop(s: &mut NfsUserspaceStorage, r: &StorageRequest, tag: &'static str, k: usize) {
    arm(tag, k);
    let a = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(r)));
    assert!(fired() && a.is_err(), "{k} {a:?}");
    assert_eq!(sends(), usize::from(tag == "effect" || k == 4));
    arm("resume", 0);
}

fn state(kind: usize, done: bool, orig: u64) {
    let f = image();
    let new = f.row(b"new");
    let t = f.row(b"t");
    let dir = f.row(b"dir");
    if done && kind < 2 {
        let (i, d, m, b) = new.unwrap();
        assert_ne!(i, orig);
        assert_eq!(
            (d, m, b),
            (kind == 1, if kind == 1 { 0o700 } else { 0o644 }, vec![])
        );
    } else {
        assert_eq!(
            new,
            if done && kind == 3 {
                Some((orig, false, 0o644, vec![255; 512]))
            } else {
                None
            }
        );
    }
    assert_eq!(
        t,
        if done && (kind == 2 || kind == 3) {
            None
        } else {
            Some((
                orig,
                false,
                if done && kind == 5 { 0o600 } else { 0o644 },
                vec![
                    255;
                    if done && kind == 6 {
                        22
                    } else if done && kind == 7 {
                        543
                    } else {
                        512
                    }
                ],
            ))
        }
    );
    if kind == 4 && !done {
        let (_, d, m, b) = dir.unwrap();
        assert_eq!((d, m, b), (true, 0o700, vec![]));
    } else {
        assert_eq!(dir, None);
    }
}
fn answer(s: &mut NfsUserspaceStorage, id: RunId, kind: usize) -> Resp {
    match kind {
        2 => Resp::Unlinked,
        4 => Resp::DirectoryRemoved,
        7 => Resp::WriteAt(31),
        _ => {
            let q = ask(
                s,
                id,
                "observe",
                StorageOperation::Lookup {
                    path: path(if kind <= 3 { b"new" } else { b"t" }),
                },
            );
            let Resp::Lookup(o) = s.execute(&q).unwrap() else {
                panic!()
            };
            match kind {
                0 | 1 => Resp::Created(o),
                3 => Resp::Renamed(o),
                5 => Resp::MetadataSet(o.stat),
                _ => Resp::Truncated(o.stat),
            }
        }
    }
}
fn mutation(kind: usize) -> (NfsUserspaceStorage, RunId, StorageRequest) {
    let (mut s, id) = seeded();
    if kind == 4 {
        let dir = ask(
            &s,
            id,
            "dir",
            StorageOperation::CreateParents {
                path: path(b"dir"),
                mode: 0o700,
            },
        );
        s.execute(&dir).unwrap();
    }
    let op = match kind {
        0 => create_file(authorised(&s, id, "unused"), b"new").operation,
        1 => StorageOperation::CreateParents {
            path: path(b"new"),
            mode: 0o700,
        },
        2 => StorageOperation::Unlink { path: path(b"t") },
        3 => StorageOperation::Rename {
            source: path(b"t"),
            destination: path(b"new"),
            mode: RenameMode::Replace,
        },
        4 => StorageOperation::RemoveDirectory { path: path(b"dir") },
        5 => StorageOperation::SetMetadata {
            path: path(b"t"),
            update: MetadataUpdate {
                mode: Some(0o600),
                uid: None,
                gid: None,
                accessed_nanos: None,
                modified_nanos: None,
            },
        },
        6 => StorageOperation::Truncate {
            path: path(b"t"),
            len: 22,
        },
        _ => wr(512, 31),
    };
    let r = ask(&s, id, "k", op);
    (s, id, r)
}
// Stops 1..4 count successful journal closes. Stop 5 sits between intent
// and outcome, when the mutation has returned but settlement has not begun.
fn row(kind: usize, k: usize, restart: bool) {
    let (mut s, id, r) = mutation(kind);
    let orig = image().row(b"t").unwrap().0;
    if k == 5 {
        stop(&mut s, &r, "effect", 1)
    } else {
        stop(&mut s, &r, "record", k)
    }

    let landed = k >= 4;
    state(kind, landed, orig);
    if restart {
        let mut stranger = over(image());
        let locked = open_existing(&mut stranger, id).unwrap_err();
        assert_eq!((locked.kind, locked.errno), (ErrorKind::LeaseLost, None));
        assert_eq!(sends(), 0);
        s.close_run().unwrap();
        let released = image();
        state(kind, landed, orig);
        for old in [true, false] {
            let mut fresh = over(released.image());
            arm("open", 0);
            open_existing(&mut fresh, id).unwrap();
            assert_eq!(sends(), 0);
            let mut rr = r.clone();
            let ep = fresh.admission().unwrap().admitted().epoch();
            assert_ne!(rr.context.writer_epoch, Some(ep));
            if !old {
                rr.context.writer_epoch = Some(ep);
            }
            let a = fresh.execute(&rr);
            let ok = !old && k < 3;
            assert_eq!(sends(), usize::from(ok));
            state(kind, landed || ok, orig);
            if ok {
                assert_eq!(a.unwrap(), answer(&mut fresh, id, kind));
            } else {
                let e = a.unwrap_err();
                assert_eq!(
                    (e.kind, e.errno),
                    (
                        if old {
                            ErrorKind::LeaseLost
                        } else {
                            ErrorKind::InvalidInput
                        },
                        None
                    )
                );
            }
        }
    } else {
        let a = s.execute(&r);
        let n = usize::from(k < 4 || k == 5 && kind < 2);
        assert_eq!(sends(), n);
        state(kind, true, orig);
        let repeated = s.execute(&r);
        let stuck = k == 5 && matches!(kind, 5 | 6);
        if stuck {
            let e = a.as_ref().unwrap_err();
            assert!(e.context.contains("state moved"));
            let later = repeated.as_ref().unwrap_err();
            assert_eq!((later.kind, later.errno), (ErrorKind::InvalidState, None));
            assert!(
                later.context.contains("this run is stopped") && later.context.contains(&e.context)
            );
        } else {
            assert_eq!(repeated, a);
        }
        assert_eq!(sends(), n);
        for key in [false, true] {
            let mut bad = r.clone();
            if key {
                bad.context.idempotency_key = IdempotencyKey("other".into());
            } else {
                bad.context.operation_id = OperationId(Uuid::new_v4());
            }
            let e = s.execute(&bad).unwrap_err();
            if stuck {
                assert_eq!(Some(&e), repeated.as_ref().err());
            } else {
                assert_eq!((e.kind, e.errno), (ErrorKind::InvalidInput, None));
            }
            assert_eq!(sends(), n);
        }
        state(kind, true, orig);
        if k == 5 && matches!(kind, 5 | 6) {
            let e = a.unwrap_err();
            assert_eq!((e.kind, e.errno), (ErrorKind::InvalidState, None));
        } else {
            assert_eq!(a.unwrap(), answer(&mut s, id, kind));
        }
    }
}

#[test]
fn same_session() {
    check_rows(false)
}
#[test]
fn recorded_release() {
    check_rows(true)
}
fn check_rows(restart: bool) {
    let mut checked = 0;
    for kind in 0..8 {
        for k in [1, 2, 3, 5, 4] {
            row(kind, k, restart);
            checked += 1;
        }
    }
    assert_eq!(checked, 40);
}
#[test]
fn faults_exact() {
    let mut checked = 0;
    for (tag, k) in [
        ("short", 1),
        ("zero", 1),
        ("space", 1),
        ("data", 1),
        ("commit", 1),
        ("verifier", 1),
        ("journal", 1),
        ("journal", 2),
        ("journal", 3),
        ("journal", 4),
        ("split", 4),
    ] {
        let (mut s, id) = seeded();
        let r = ask(&s, id, "k", wr(512, 31));
        arm(tag, k);
        let a = s.execute(&r);
        assert!(fired(), "{tag}{k}");
        let bytes = image().content(b"t").unwrap();
        assert_eq!(
            bytes,
            vec![
                255;
                match tag {
                    "short" => 529,
                    "commit" | "verifier" | "split" => 543,
                    "journal" if k == 4 => 543,
                    _ => 512,
                }
            ]
        );

        let ok = matches!(tag, "short" | "zero" | "split");
        let count = match tag {
            "short" => 17,
            "zero" => 0,
            _ => 31,
        };
        let first = usize::from(tag != "journal" || k == 4);
        assert_eq!(sends(), first);
        let result = |v: umbra_core::Result<Resp>| v.map_err(|e| (e.kind, e.errno));
        let expected = |step| {
            if ok || (tag == "verifier" && step > 0) {
                Ok(Resp::WriteAt(if step == 2 { 14 } else { count }))
            } else {
                Err((
                    if tag == "verifier" {
                        ErrorKind::StorageUnavailable
                    } else {
                        ErrorKind::Io
                    },
                    None,
                ))
            }
        };
        assert_eq!(result(a), expected(0));
        arm("again", 0);
        assert_eq!(result(s.execute(&r)), expected(1));
        assert_eq!(sends(), 0);
        assert_eq!(image().content(b"t").unwrap(), bytes);
        let next = ask(&s, id, "next", wr(bytes.len() as u64, 14));
        assert_eq!(result(s.execute(&next)), expected(2));
        let continued = ok || tag == "verifier";
        assert_eq!(sends(), usize::from(continued));
        assert_eq!(
            image().content(b"t").unwrap(),
            vec![255; bytes.len() + if continued { 14 } else { 0 }]
        );
        checked += 1;
    }
    assert_eq!(checked, 11);
}
#[test]
fn routed_retry_damage() {
    let (mut s, _, unlink) = mutation(2);
    stop(&mut s, &unlink, "record", 3);
    let meta_end = image().content(b"key-6b").unwrap().len() - 4;
    for (record, cut) in [(3, meta_end), (4, meta_end + 1)] {
        let (mut s, id, unlink) = mutation(2);
        let orig = image().row(b"t").unwrap().0;
        arm("tear", record);
        CASE.with(|c| c.borrow_mut().tear = cut);
        let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&unlink)));
        assert!(crash.is_err() && fired());
        let bytes = image().content(b"key-6b").unwrap();
        assert_eq!(
            &bytes[meta_end..],
            if record == 3 { &b""[..] } else { b"{ull" }
        );
        assert_eq!(sends(), usize::from(record == 4));
        s.close_run().unwrap();
        let mut next = over(image());
        arm("open", 0);
        open_existing(&mut next, id).unwrap();
        assert_eq!(sends(), 0);
        state(2, record == 4, orig);
        let fresh = create_file(authorised(&next, id, "fresh"), b"fresh");
        next.execute(&fresh).unwrap();
        assert_eq!(sends(), 1);
        state(2, record == 4, orig);
    }
    let (mut damaged, id) = seeded();
    let req = ask(&damaged, id, "k", wr(512, 31));
    stop(&mut damaged, &req, "record", 3);
    damaged.close_run().unwrap();
    let mut server = image();
    server.damage_header(b"key-6b");
    arm("open", 0);
    let err = open_existing(&mut over(server), id).unwrap_err();
    assert!(err.context.contains("damaged RJ3"), "{err:?}");
    assert_eq!(sends(), 0);
    let (mut s, id) = seeded();
    let r = ask(&s, id, "k", wr(512, 31));
    stop(&mut s, &r, "record", 3);
    let len = image().content(b"key-6b").unwrap().len();
    // A cut while creating the intent precedes dispatch. The scan must
    // still allow unrelated work even if only part of the header exists.
    for n in [0, 1, 5, 11, 40, len - 5, len - 1] {
        let (mut s, id) = seeded();
        let r = ask(&s, id, "k", wr(512, 31));
        arm("tear", 3);
        CASE.with(|c| c.borrow_mut().tear = n);
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r)));
        assert!(cut.is_err() && fired());
        assert_eq!(sends(), 0);
        assert_eq!(image().content(b"key-6b").unwrap().len(), n);
        s.close_run().unwrap();
        let mut next = over(image());
        arm("open", 0);
        open_existing(&mut next, id).unwrap();
        assert_eq!(sends(), 0);
        assert_eq!(CASE.with(|c| c.borrow().commits), 0);
        let fresh = ask(&next, id, "fresh", wr(512, 1));
        assert_eq!(next.execute(&fresh).unwrap(), Resp::WriteAt(1));
    }
    for n in [1, 11, len - 4, len - 3, len - 2, len - 1, len, len + 1] {
        let (mut s, id) = seeded();
        let r = ask(&s, id, "k", wr(512, 31));
        arm("tear", 4);
        CASE.with(|c| c.borrow_mut().tear = n);
        let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r)));
        assert!(fired() && cut.is_err());
        assert_eq!(sends(), 1);
        arm("resume", 0);
        let a = s.execute(&r);
        println!(
            "routed: prefix {n}/{len} {:?} sends={}",
            a.as_ref().err().map(|e| &e.kind),
            sends()
        );
        // A committed range equal to the intent gives the native full count,
        // even when only a prefix of the answer reached the journal.
        assert_eq!(a.unwrap(), Resp::WriteAt(31));
        assert_eq!(CASE.with(|c| c.borrow().commits), 1);
        assert_eq!(sends(), 0);
        assert_eq!(image().content(b"t").unwrap(), vec![255; 543]);
    }
}
#[test]
fn amend_evidence() {
    use crate::journal::{recover, Preconditions, Recovery};
    let (mut s, id) = seeded();
    let obj = evidence_of(&mut s, id, b"t");
    let parent = root_evidence(&mut s, id);
    let op = wr(0, 1);
    let mut p = Preconditions {
        target: Some(obj),
        parent: Some(parent),
        destination: None,
        destination_parent: None,
    };
    for target in [Some(obj), None] {
        p.target = target;
        assert_eq!(recover(&op, &p, &p), Recovery::NotApplied);
        for par in [None, Some(with_other_identity(parent, 1))] {
            let mut q = p.clone();
            q.parent = par;
            assert!(matches!(recover(&op, &p, &q), Recovery::Ambiguous(_)));
            assert!(matches!(recover(&op, &q, &p), Recovery::Ambiguous(_)));
        }
    }
    p.target = Some(obj);
    for i in 0..5 {
        let mut o = obj;
        match i {
            0 => o.change = None,
            1 => o = with_other_change(obj),
            2 => o.size = Some(7),
            3 => o.modified_nanos = Some(-2),
            _ => o = with_other_identity(obj, 2),
        }
        let mut q = p.clone();
        q.target = Some(o);
        assert!(matches!(recover(&op, &p, &q), Recovery::Ambiguous(_)));
        assert!(matches!(recover(&op, &q, &p), Recovery::Ambiguous(_)));
    }
}
#[test]
fn amend_settled() {
    for kind in 0..8 {
        let (mut s, _, r) = mutation(kind);
        arm("denied", 1);
        let a = s.execute(&r);
        assert!(fired());
        assert_eq!(a.as_ref().unwrap_err().kind, ErrorKind::Denied);
        arm("retry", 0);
        assert_eq!(s.execute(&r), a);
        assert_eq!(sends(), 0);
    }
}
#[test]
fn amend_version() {
    for outcome in [
        None,
        Some(Ok(Resp::WriteAt(1))),
        Some(Err(umbra_core::UmbraError::new(
            ErrorKind::Io,
            "write",
            "failed",
        ))),
    ] {
        let id = fresh_run();
        let mut fake = seed_released_run(id, Some(7));
        let retries = walk(&mut fake, id, &[layout::PRIVATE_DIR, layout::RETRIES_DIR]);
        let request = StorageRequest {
            context: RequestContext {
                run_id: id,
                operation_id: OperationId(Uuid::new_v4()),
                idempotency_key: IdempotencyKey("k".into()),
                writer_epoch: Some(umbra_core::LeaseEpoch(7)),
            },
            operation: wr(0, 1),
        };
        fake.insert_file(
            &retries,
            b"key-6b",
            serde_json::to_vec(&(request, outcome)).unwrap(),
        );
        let mut storage = over(fake);
        arm("open", 0);
        let e = open_existing(&mut storage, id).unwrap_err();
        assert_eq!(e.kind, ErrorKind::ProtocolMismatch);
        assert!(e.context.contains("journal version 1") && e.context.contains("RJ3"));
        assert_eq!(sends(), 0);
    }
}

#[test]
fn version_at_admission() {
    let id = fresh_run();
    let mut fake = seed_released_run(id, Some(7));
    let dir = walk(&mut fake, id, &[layout::PRIVATE_DIR, layout::RETRIES_DIR]);
    let request = StorageRequest {
        context: RequestContext {
            run_id: id,
            operation_id: OperationId(Uuid::new_v4()),
            idempotency_key: IdempotencyKey("k".into()),
            writer_epoch: Some(umbra_core::LeaseEpoch(7)),
        },
        operation: wr(0, 1),
    };
    let bytes = serde_json::to_vec(&(
        request,
        Some(Ok::<_, umbra_core::UmbraError>(Resp::WriteAt(1))),
    ))
    .unwrap();
    let mut s = over(fake);
    // The mounted writer leaves this record and releases just before exclusive create.
    arm("before admission", 0);
    CASE.with(|c| c.borrow_mut().late_record = Some((dir, bytes)));
    let result = open_existing(&mut s, id);
    assert!(fired());
    assert_eq!(result.unwrap_err().kind, ErrorKind::ProtocolMismatch);
    assert!(s.admission().is_none());
    assert_eq!(sends(), 0);
    // Check the marker itself: an early refusal on reopen would hide a held lock.
    use crate::authority::marker::{AdmissionMarker, AdmissionPhase};
    let marker = AdmissionMarker::decode(&image().content(b"writer.lock").unwrap()).unwrap();
    assert_eq!(marker.phase(), AdmissionPhase::Released);
    assert_eq!(marker.epoch(), umbra_core::LeaseEpoch(8));
    // A refused open must not strand the writer lock.
    assert_eq!(
        open_existing(&mut over(image()), id).unwrap_err().kind,
        ErrorKind::ProtocolMismatch
    );
}

#[test]
fn version_scan_outage() {
    for uncertain in [true, false] {
        let id = fresh_run();
        let mut s = over(seed_released_run(id, Some(7)));
        // Admission writes Held. Fail the next listing, the release write,
        // and, in one case, the read deciding whether that write landed.
        arm("scan outage", 1);
        CASE.with(|c| c.borrow_mut().lose_readback = uncertain);
        let error = open_existing(&mut s, id).unwrap_err();
        assert!(fired());
        assert!(
            error.context.contains("writer release not proven"),
            "{error}"
        );
        assert!(s.admission().is_none() && s.operations.is_none());
        assert_eq!(sends(), 0);
        CASE.with(|c| {
            assert_eq!(c.borrow().marker_writes, 2);
            c.borrow_mut().lose_readback = false;
        });
        if uncertain {
            assert!(s.close_run().is_err());
            CASE.with(|c| assert_eq!(c.borrow().marker_writes, 2));
        } else {
            assert!(open_existing(&mut s, id).is_err());
            s.close_run().unwrap();
            CASE.with(|c| assert_eq!(c.borrow().marker_writes, 3));
            open_existing(&mut over(image()), id).unwrap();
        }
    }
}

#[test]
fn version_stops_replay() {
    let (mut s, id) = seeded();
    let lease = s.admission().unwrap().lease();
    let r = ask(&s, id, "k", wr(0, 1));
    let dir = walk(
        s.transport().unwrap(),
        id,
        &[layout::PRIVATE_DIR, layout::RETRIES_DIR],
    );
    let bytes = serde_json::to_vec(&(&r, None::<umbra_core::Result<Resp>>)).unwrap();
    arm("before replay", 0);
    CASE.with(|c| c.borrow_mut().late_record = Some((dir, bytes)));
    let first = s.execute(&r).unwrap_err();
    assert!(fired());
    assert_eq!(first.kind, ErrorKind::ProtocolMismatch);
    assert!(first.context.contains("journal version 1"));
    assert_eq!(sends(), 0);
    let fresh = ask(&s, id, "fresh", wr(512, 1));
    let stopped = s.execute(&fresh).unwrap_err();
    assert_eq!(stopped.kind, ErrorKind::InvalidState);
    assert!(stopped.context.contains(&first.context));
    assert_eq!(sends(), 0);
    let flush = s
        .flush(&umbra_core::FlushRequest {
            context: authorised(&s, id, "flush"),
            scope: umbra_core::FlushScope::Data { objects: vec![] },
        })
        .unwrap_err();
    assert_eq!(flush.kind, ErrorKind::InvalidState);
    assert!(flush.context.contains(&first.context));
    assert!(s.release_writer(&lease).is_err());
    assert!(s.admission().is_some());
    assert_eq!(sends(), 0);
}

#[test]
fn write_lengths() {
    for n in [0, 7, umbra_core::MAX_IO_BYTES - 4] {
        for k in [3, 4] {
            let (mut s, id) = seeded();
            let r = ask(&s, id, "k", wr(512, n));
            stop(&mut s, &r, "record", k);
            arm("again", 0);
            assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(n as u32));
            assert_eq!(sends(), usize::from(k == 3 && n != 0));
            assert_eq!(image().content(b"t").unwrap(), vec![255; 512 + n]);
        }
    }
    println!("routed: empty short full pending settled");
}

fn copy_row(i: usize) -> (NfsUserspaceStorage, RunId, StorageRequest, Vec<u8>) {
    copy_len(i, if i == 2 { 27 } else { 64 })
}
fn copy_len(i: usize, count: usize) -> (NfsUserspaceStorage, RunId, StorageRequest, Vec<u8>) {
    let (mut s, id) = started();
    s.execute(&create_file(authorised(&s, id, "seed"), b"t"))
        .unwrap();
    let bytes: Vec<u8> = (0..i * 64 + count).map(|x| (x * 37) as u8).collect();
    for j in 0..i {
        let c = authorised(&s, id, &format!("prior{j}"));
        assert_eq!(
            s.write_at(
                &c,
                &path(b"t"),
                (64 * j) as u64,
                &bytes[j * 64..j * 64 + 64]
            )
            .unwrap(),
            64
        );
    }
    let end = ((i + 1) * 64).min(bytes.len());
    let r = ask(
        &s,
        id,
        "k",
        StorageOperation::WriteAt {
            path: path(b"t"),
            offset: (i * 64) as u64,
            bytes: bytes[i * 64..end].to_vec(),
        },
    );
    (s, id, r, bytes[..end].to_vec())
}
fn copy_restart(
    s: &mut NfsUserspaceStorage,
    id: RunId,
    r: &StorageRequest,
    early: bool,
    expected: &[u8],
) {
    arm("exclude", 0);
    let mut other = over(image());
    assert_eq!(
        open_existing(&mut other, id).unwrap_err().kind,
        ErrorKind::LeaseLost
    );
    assert_eq!(sends(), 0);
    s.close_run().unwrap();
    let released = image();
    for old in [true, false] {
        let mut f = over(released.image());
        arm("open", 0);
        open_existing(&mut f, id).unwrap();
        let mut rr = r.clone();
        if !old {
            rr.context.writer_epoch = Some(f.admission().unwrap().admitted().epoch())
        }
        let a = f.execute(&rr);
        if !old && early {
            assert!(a.is_ok());
            assert_eq!(sends(), 1)
        } else {
            let e = a.unwrap_err();
            assert_eq!(
                e.kind,
                if old {
                    ErrorKind::LeaseLost
                } else {
                    ErrorKind::InvalidInput
                }
            );
            assert_eq!(sends(), 0);
            assert_eq!(image().content(b"t").unwrap(), expected);
        }
    }
}
#[test]
fn copy_boundaries() {
    for i in 0..3 {
        for restart in [false, true] {
            for (tag, k) in [
                ("record", 1),
                ("record", 2),
                ("record", 3),
                ("unproved", 1),
                ("effect", 1),
                ("record", 4),
            ] {
                let (mut s, id, r, bytes) = copy_row(i);
                let landed = tag != "record" || k == 4;
                arm(tag, k);
                let a = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r)));
                assert!(a.is_err() && fired());
                assert_eq!(sends(), usize::from(landed));
                let expected = if landed { &bytes[..] } else { &bytes[..64 * i] };
                assert_eq!(image().content(b"t").unwrap(), expected);
                if restart {
                    copy_restart(&mut s, id, &r, !landed && k < 3, expected);
                    continue;
                }
                arm("again", 0);
                let a = s.execute(&r);
                assert_eq!(a.unwrap(), Resp::WriteAt((bytes.len() - 64 * i) as u32));
                assert_eq!(sends(), usize::from(!landed));
                assert_eq!(image().content(b"t").unwrap(), bytes);
            }
        }
    }
    println!("routed: chunks=3 stops=6 sessions=2 rows=36");
}
#[test]
fn copy_faults() {
    for i in 0..3 {
        let mut checked = 0;
        for (tag, k) in [
            ("short", 1),
            ("zero", 1),
            ("space", 1),
            ("data", 1),
            ("commit", 1),
            ("verifier", 1),
            ("journal", 1),
            ("journal", 2),
            ("journal", 3),
            ("journal", 4),
            ("split", 4),
        ] {
            let (mut s, id, r, full) = copy_row(i);
            let n = full.len() - 64 * i;
            arm(tag, k);
            let a = s.execute(&r);
            assert!(fired(), "{tag}{k}");
            let bytes = image().content(b"t").unwrap();
            assert_eq!(
                bytes,
                full[..match tag {
                    "short" => 64 * i + 17,
                    "commit" | "verifier" | "split" => full.len(),
                    "journal" if k == 4 => full.len(),
                    _ => 64 * i,
                }]
            );

            let ok = matches!(tag, "short" | "zero" | "split");
            let count = match tag {
                "short" => 17,
                "zero" => 0,
                _ => n as u32,
            };
            let first = usize::from(tag != "journal" || k == 4);
            assert_eq!(sends(), first);
            let result = |v: umbra_core::Result<Resp>| v.map_err(|e| (e.kind, e.errno));
            let expected = |step| {
                if ok || (tag == "verifier" && step > 0) {
                    Ok(Resp::WriteAt(if step == 2 { 14 } else { count }))
                } else {
                    Err((
                        if tag == "verifier" {
                            ErrorKind::StorageUnavailable
                        } else {
                            ErrorKind::Io
                        },
                        None,
                    ))
                }
            };
            assert_eq!(result(a), expected(0));
            arm("again", 0);
            assert_eq!(result(s.execute(&r)), expected(1));
            assert_eq!(sends(), 0);
            assert_eq!(image().content(b"t").unwrap(), bytes);
            let next = ask(&s, id, "next", wr(bytes.len() as u64, 14));
            assert_eq!(result(s.execute(&next)), expected(2));
            let continued = ok || tag == "verifier";
            assert_eq!(sends(), usize::from(continued));
            assert_eq!(
                image().content(b"t").unwrap(),
                [bytes.clone(), vec![255; if continued { 14 } else { 0 }]].concat()
            );
            checked += 1;
        }
        assert_eq!(checked, 11);
    }
    println!("routed: chunks=3 faults=33");
}
#[test]
fn old_version_at_admission() {
    let id = fresh_run();
    let mut fake = seed_released_run(id, Some(7));
    let dir = walk(&mut fake, id, &[layout::PRIVATE_DIR, layout::RETRIES_DIR]);
    let mut s = over(fake);
    let bytes = include_bytes!("../../tests/goldens/rj2-pending.bin").to_vec();
    arm("before admission", 0);
    CASE.with(|c| c.borrow_mut().late_record = Some((dir, bytes)));
    let result = open_existing(&mut s, id);
    assert!(fired());
    let err = result.unwrap_err();
    assert_eq!(err.kind, ErrorKind::ProtocolMismatch);
    assert!(err.context.contains("RJ2 unsupported; expected RJ3"));
    assert!(s.admission().is_none());
    assert_eq!(sends(), 0);
    // Check the marker itself: an early refusal on reopen would hide a held lock.
    use crate::authority::marker::{AdmissionMarker, AdmissionPhase};
    let marker = AdmissionMarker::decode(&image().content(b"writer.lock").unwrap()).unwrap();
    assert_eq!(marker.phase(), AdmissionPhase::Released);
    assert_eq!(marker.epoch(), umbra_core::LeaseEpoch(8));
    println!("routed: RJ2 admission refused");
}

#[test]
fn old_version_stops_replay() {
    let (mut s, id) = seeded();
    let lease = s.admission().unwrap().lease();
    let r = ask(&s, id, "k", wr(0, 1));
    let dir = walk(
        s.transport().unwrap(),
        id,
        &[layout::PRIVATE_DIR, layout::RETRIES_DIR],
    );
    let bytes = include_bytes!("../../tests/goldens/rj2-pending.bin").to_vec();
    arm("before replay", 0);
    CASE.with(|c| c.borrow_mut().late_record = Some((dir, bytes)));
    let first = s.execute(&r).unwrap_err();
    assert!(fired());
    assert_eq!(first.kind, ErrorKind::ProtocolMismatch);
    assert!(first.context.contains("journal version RJ2"));
    println!("routed: RJ2 replay refused");
    assert_eq!(sends(), 0);
    let fresh = ask(&s, id, "fresh", wr(512, 1));
    let stopped = s.execute(&fresh).unwrap_err();
    assert_eq!(stopped.kind, ErrorKind::InvalidState);
    assert!(stopped.context.contains(&first.context));
    assert_eq!(sends(), 0);
    let flush = s
        .flush(&umbra_core::FlushRequest {
            context: authorised(&s, id, "flush"),
            scope: umbra_core::FlushScope::Data { objects: vec![] },
        })
        .unwrap_err();
    assert_eq!(flush.kind, ErrorKind::InvalidState);
    assert!(flush.context.contains(&first.context));
    assert!(s.release_writer(&lease).is_err());
    assert!(s.admission().is_some());
    assert_eq!(sends(), 0);
}

#[test]
fn digest_identity() {
    for i in 0..3 {
        let (mut s, _, r, bytes) = copy_row(i);
        let a = s.execute(&r).unwrap();
        for change in 0..3 {
            let mut other = r.clone();
            if let StorageOperation::WriteAt { bytes, offset, .. } = &mut other.operation {
                match change {
                    0 => bytes[0] ^= 1,
                    1 => bytes.push(1),
                    _ => *offset += 1,
                }
            }
            arm("changed", 0);
            assert_eq!(s.execute(&other).unwrap_err().kind, ErrorKind::InvalidInput);
            assert_eq!(sends(), 0);
            assert_eq!(s.execute(&r).unwrap(), a);
            assert_eq!(sends(), 0);
            assert_eq!(image().content(b"t").unwrap(), bytes);
        }
    }
    println!("routed: changed requests refused=9");
}
fn resume_unanswered(mut s: NfsUserspaceStorage, id: RunId, prefix: &[u8]) {
    s.close_run().unwrap();
    let mut reopened = over(image());
    arm("open", 0);
    open_existing(&mut reopened, id).unwrap();
    assert_eq!(sends(), 0);
    assert_eq!(CASE.with(|c| c.borrow().commits), 1);
    let record = image().content(b"key-6b").unwrap();
    assert!(String::from_utf8_lossy(&record).contains("unanswered write"));
    assert_eq!(image().content(b"t").unwrap(), prefix);
    let next = ask(&reopened, id, "more", wr(prefix.len() as u64, 1));
    assert_eq!(reopened.execute(&next).unwrap(), Resp::WriteAt(1));
    assert_eq!(sends(), 1);
    assert_eq!(image().content(b"t").unwrap(), [prefix, &[255]].concat());
}
#[test]
fn reopen_settlement() {
    for fault in ["failed settlement", "lost settlement"] {
        let (mut s, id, r, _) = copy_row(1);
        arm("tear", 4);
        CASE.with(|c| {
            c.borrow_mut().tear = 1;
            c.borrow_mut().deny_copy = true;
        });
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r))).is_err());
        assert!(fired());
        s.close_run().unwrap();
        let mut reopened = over(image());
        arm(fault, 1);
        let error = open_existing(&mut reopened, id).unwrap_err();
        assert!(fired());
        let mut next = over(image());
        arm("next", 0);
        let successor = open_existing(&mut next, id).unwrap_err();
        assert_eq!(successor.kind, ErrorKind::LeaseLost);
        assert!(successor.context.contains("held by writer"));
        assert!(error.context.contains("marker retained"));
        let expected = if fault == "lost settlement" {
            ErrorKind::StorageUnavailable
        } else {
            ErrorKind::Io
        };
        assert_eq!(error.kind, expected);
    }
    println!("routed: reopen settlement failed and lost replies");
}

#[test]
fn physical_copy() {
    let mut failures = Vec::new();
    for restart in [false, true] {
        if std::panic::catch_unwind(|| answer_cut(2, 27, 17, false, 302, restart)).is_err() {
            failures.push(restart);
        }
    }
    assert!(failures.is_empty(), "short cut failed restart={failures:?}");
    for fault in ["partial", "commit", "readback", "observation"] {
        for restart in [false, true] {
            let (mut s, id, r, bytes) = copy_len(2, 31);
            stop(&mut s, &r, "effect", 1);
            if restart {
                s.close_run().unwrap();
                s = over(image());
            }
            arm(fault, 1);
            CASE.with(|c| c.borrow_mut().change_on_commit = fault == "partial");
            if restart {
                open_existing(&mut s, id).unwrap();
                let record = image().content(b"key-6b").unwrap();
                assert_eq!(
                    record.ends_with(b"null"),
                    matches!(fault, "commit" | "observation")
                );
            } else if fault == "partial" {
                assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(31));
            } else {
                let kind = if fault == "readback" {
                    ErrorKind::Denied
                } else {
                    ErrorKind::Io
                };
                assert_eq!(s.execute(&r).unwrap_err().kind, kind);
                let next = ask(&s, id, "more", wr(159, 1));
                assert!(s.execute(&next).is_err());
            }
            let resend = !restart && fault == "partial";
            assert_eq!(
                fired(),
                fault != "partial" && !(restart && fault == "readback")
            );
            assert_eq!(
                CASE.with(|c| c.borrow().commits),
                usize::from(fault != "observation") + usize::from(resend)
            );
            assert_eq!(sends(), usize::from(resend));
            assert_eq!(
                image().content(b"t").unwrap(),
                bytes[..bytes.len() - usize::from(restart && fault == "partial")]
            );
        }
    }
    let (mut s, _, r, bytes) = copy_len(2, 27);
    stop(&mut s, &r, "record", 3);
    arm("short", 1);
    assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(17));
    assert!(fired());
    assert_eq!(sends(), 1);
    assert_eq!(CASE.with(|c| c.borrow().commits), 2);
    assert_eq!(image().content(b"t").unwrap(), bytes[..145]);
    assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(17));
    assert_eq!(sends(), 1);
    for n in 288..=288 + copy_answer(64, false).len() {
        let (mut s, _, r, bytes) = copy_row(0);
        arm("tear", 4);
        CASE.with(|c| {
            let mut c = c.borrow_mut();
            c.tear = 316;
            c.deny_copy = true;
        });
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r))).is_err()
                && fired()
        );
        arm("tear", 1);
        CASE.with(|c| c.borrow_mut().tear = n);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r))).is_err()
                && fired()
        );
        assert_eq!(sends(), 1);
        arm("retry", 0);
        assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(64));
        assert_eq!(sends(), 0);
        assert_eq!(image().content(b"t").unwrap(), bytes);
    }
    // Exercise the original failure separately so all six results are visible.
    let mut failures = Vec::new();
    for count in [27, 0, 35] {
        for restart in [false, true] {
            if std::panic::catch_unwind(|| answer_cut(2, count, count, false, 302, restart))
                .is_err()
            {
                failures.push((count, restart));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "cut 302 failed (count, restart): {failures:?}"
    );
    for i in 0..3 {
        for (count, actual) in [(0, 0), (27, 17), (27, 27), (31, 31), (35, 35), (64, 64)] {
            for denied in [false, true] {
                let answer = copy_answer(actual, denied);
                let end = [252, 253, 254][i] + 36 + answer.len();
                for n in 0..=end {
                    for restart in [false, true] {
                        answer_cut(i, count, actual, denied, n, restart);
                    }
                }
            }
        }
    }
    println!("routed: physical cuts first middle last both sessions");
}
fn copy_answer(count: usize, denied: bool) -> Vec<u8> {
    let outcome = if denied {
        Err(umbra_core::UmbraError::new(
            ErrorKind::Denied,
            "dispatch",
            "forced settled denial",
        ))
    } else {
        Ok(Resp::WriteAt(count as u32))
    };
    serde_json::to_vec(&outcome).unwrap()
}
fn answer_cut(i: usize, count: usize, actual: usize, denied: bool, n: usize, restart: bool) {
    let (mut s, id, r, bytes) = copy_len(i, count);
    if n == 0 {
        arm("effect", 1);
    } else {
        arm("tear", 4);
    }
    CASE.with(|c| {
        let mut c = c.borrow_mut();
        c.tear = n;
        c.deny_copy = denied;
        c.short_copy = count != actual;
    });
    let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r)));
    assert!(fired() && cut.is_err());
    assert_eq!(sends(), 1);
    let expected = &bytes[..i * 64 + if denied { 0 } else { actual }];
    assert_eq!(image().content(b"t").unwrap(), expected);
    let complete = image()
        .content(b"key-6b")
        .unwrap()
        .ends_with(&copy_answer(actual, denied));
    assert_eq!(
        complete,
        n == [252, 253, 254][i] + 36 + copy_answer(actual, denied).len()
    );
    if restart && !complete {
        resume_unanswered(s, id, expected);
        return;
    }
    let resend = !complete && count != 0 && (denied || count != actual);
    let outcome = if complete {
        copy_answer(actual, denied)
    } else {
        serde_json::to_vec(&umbra_core::Result::Ok(Resp::WriteAt(count as u32))).unwrap()
    };
    if restart {
        s.close_run().unwrap();
        let mut reopened = over(image());
        arm("open", 0);
        open_existing(&mut reopened, id).unwrap();
    } else {
        arm("resume", 0);
        assert_eq!(serde_json::to_vec(&s.execute(&r)).unwrap(), outcome);
    }
    assert_eq!(
        CASE.with(|c| c.borrow().commits),
        usize::from(!complete) + usize::from(resend)
    );
    assert_eq!(sends(), usize::from(resend));
    assert!(image().content(b"key-6b").unwrap().ends_with(&outcome));
    assert_eq!(
        image().content(b"t").unwrap(),
        if resend { &bytes[..] } else { expected }
    );
}
#[test]
fn lost_verifier() {
    for restart in [false, true] {
        let (mut s, id, r, bytes) = copy_row(1);
        arm("lost", 1);
        if restart {
            CASE.with(|c| c.borrow_mut().crash_after_commit = true);
            let cut = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.execute(&r)))
                .unwrap_err();
            assert_eq!(
                cut.downcast_ref::<&str>(),
                Some(&"crash after changed verifier")
            );
            CASE.with(|c| c.borrow_mut().crash_after_commit = false);
        } else {
            assert_eq!(
                s.execute(&r).unwrap_err().kind,
                ErrorKind::StorageUnavailable
            );
        }
        assert!(fired());
        assert_eq!(CASE.with(|c| c.borrow().commits), 1);
        assert_eq!(sends(), 1);
        assert!(image().content(b"key-6b").unwrap().ends_with(b"null"));
        assert_eq!(image().content(b"t").unwrap(), bytes[..64]);
        if restart {
            resume_unanswered(s, id, &bytes[..64]);
        } else {
            arm("resume", 0);
            assert_eq!(s.execute(&r).unwrap(), Resp::WriteAt(64));
            assert_eq!(CASE.with(|c| c.borrow().commits), 2);
            assert_eq!(sends(), 1);
            assert_eq!(image().content(b"t").unwrap(), bytes);
        }
    }
    println!("routed: lost verifier held resend and restart");
}
