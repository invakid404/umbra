use super::*;
use umbra_journal_file::FileJournal;

fn setup() -> (Fixture, JournalOpenRequest, CustodyFinishProof) {
    setup_with_arm(true)
}

pub(super) fn setup_with_arm(arm: bool) -> (Fixture, JournalOpenRequest, CustodyFinishProof) {
    let mut fixture = Fixture::new(&[]);
    if let Some(descriptor) = registry_descriptor() {
        let config = fixture.overlay.config.as_mut().unwrap();
        fixture
            .overlay
            .storage
            .release_writer(&config.lease)
            .unwrap();
        fixture.overlay.storage.close_run().unwrap();
        let mut storage = umbra_storage::provider::Proxy::connect(&descriptor, 12_000).unwrap();
        let binding = storage
            .open_run(&registry_request(config.context.run_id, false))
            .unwrap();
        assert!(
            binding.root.physical_path.is_none(),
            "registry qualification must use routed storage"
        );
        let writer_id = binding
            .admitted_writer
            .clone()
            .expect("routed storage must identify its admitted writer");
        let lease = storage
            .acquire_writer(&AcquireWriterRequest {
                run_id: binding.run_id,
                writer_id,
                takeover: TakeoverPolicy::Refuse,
            })
            .unwrap();
        config.context.writer_epoch = Some(lease.epoch);
        config.binding = binding;
        config.lease = lease;
        fixture.overlay.storage = Box::new(storage);
        let config = fixture.overlay.config.take().unwrap();
        let base = fixture.overlay.base.take().unwrap();
        fixture.overlay.bind(config, base).unwrap();
        eprintln!(
            "CUSTODY_REGISTRY actual routed storage connected: {}",
            descriptor.id
        );
    }
    setup_fixture(fixture, arm)
}

fn registry_descriptor() -> Option<umbra_core::provider::ProviderDescriptor> {
    let path = std::env::var_os("UMBRA_CUSTODY_STORAGE_DESCRIPTOR");
    if std::env::var_os("UMBRA_CUSTODY_REGISTRY_REQUIRED").is_some() {
        assert!(
            path.is_some(),
            "routed custody qualification needs its explicit descriptor"
        );
    }
    path.map(|path| umbra_core::provider::decode(&std::fs::read(path).unwrap()).unwrap())
}

fn registry_request(run_id: RunId, existing: bool) -> OpenRunRequest {
    OpenRunRequest {
        run_id,
        intent: if existing {
            OpenRunIntent::OpenExisting
        } else {
            OpenRunIntent::CreateNew
        },
        immutable_base: ImmutableBaseContract {
            identity: "test-base".into(),
            fingerprint: vec![1],
        },
        policy: StoragePolicy {
            read_only: false,
            require_strict_remote_persistence: false,
            require_kernel_shadow: false,
            format_version: 1,
        },
    }
}

fn setup_fixture(mut f: Fixture, arm: bool) -> (Fixture, JournalOpenRequest, CustodyFinishProof) {
    let config = f.overlay.config().unwrap();
    let run_id = config.context.run_id;
    let request = JournalOpenRequest {
        control: JournalControlBinding {
            run_id,
            directory: PhysicalPath(bytes(f.control.as_os_str().as_bytes())),
        },
        access: JournalAccess::Writer(JournalWriterAuthority {
            run_id,
            writer_instance_id: "custody-test".into(),
            host_fingerprint: "test".into(),
            supervisor_version: "test".into(),
            acquired_at: 0,
            renewed_at: 0,
            lease_epoch: config.lease.epoch,
            fencing: JournalFencingEvidence::Fenced {
                mechanism: "local writer claim".into(),
                evidence: vec![],
            },
        }),
        format: JournalFormatPolicy {
            readable_versions: vec![1],
            write_version: 1,
        },
    };
    let mut journal = FileJournal::new();
    assert!(journal.open(&request).unwrap().clean);
    f.overlay.journal = Box::new(journal);
    let generation = Uuid::new_v4();
    if arm {
        f.overlay
            .arm_custody(CustodyRecord {
                run_id,
                generation,
                sequence: 1,
                state: CustodyPhase::Armed {
                    capacity: 64,
                    startup_nonce: Uuid::new_v4(),
                    participants: vec![CustodyParticipant {
                        pid: std::process::id(),
                        birth: 1,
                    }],
                },
            })
            .unwrap();
    }
    let proof = CustodyFinishProof {
        generation,
        certificate: [7; 32],
        ledger_final: true,
        provider_collected: true,
        creators_terminal: true,
        cleanup_confirmed: true,
        root_result: 0,
    };
    (f, request, proof)
}

#[test]
fn r2_child_checkpoint_writer() {
    let Ok(encoded) = std::env::var("UMBRA_FIX_299_JOURNAL_REQUEST") else {
        return;
    };
    let request: JournalOpenRequest = umbra_core::provider::decode(encoded.as_bytes()).unwrap();
    let JournalAccess::Writer(authority) = &request.access else {
        panic!("writer required")
    };
    let mut journal = FileJournal::new();
    journal.open(&request).unwrap();
    let sequence = journal
        .append(&JournalRecord {
            format_version: 1,
            sequence: Sequence(0),
            operation_id: OperationId(Uuid::new_v4()),
            writer_epoch: authority.lease_epoch,
            payload: JournalPayload::Custody(CustodyRecord {
                run_id: request.control.run_id,
                generation: Uuid::new_v4(),
                sequence: 1,
                state: CustodyPhase::Armed {
                    capacity: 64,
                    startup_nonce: Uuid::new_v4(),
                    participants: vec![CustodyParticipant {
                        pid: std::process::id(),
                        birth: 1,
                    }],
                },
            }),
        })
        .unwrap();
    journal.flush(sequence).unwrap();
    // Simulate abrupt worker completion: no journal close or Rust destructors.
    std::process::exit(0);
}

#[test]
fn r2_uncertain_armed_append_retains_authority() {
    uncertain_arm(false);
}

#[test]
fn r2_armed_requires_durable_receipt() {
    uncertain_arm(true);
}

fn uncertain_arm(fail_flush: bool) {
    let mut f = Fixture::new(&[]);
    let run_id = f.overlay.config().unwrap().context.run_id;
    {
        let mut log = f.log.lock().unwrap();
        log.fail_custody = !fail_flush;
        log.fail_flush = fail_flush;
    }
    assert!(f
        .overlay
        .arm_custody(CustodyRecord {
            run_id,
            generation: Uuid::new_v4(),
            sequence: 1,
            state: CustodyPhase::Armed {
                capacity: 64,
                startup_nonce: Uuid::new_v4(),
                participants: vec![CustodyParticipant {
                    pid: std::process::id(),
                    birth: 1
                }],
            },
        })
        .is_err());
    assert!(f
        .overlay
        .fail_run(&FailedRunRequest {
            run_id,
            reason: "uncertain append".into(),
            tree_terminated: true,
        })
        .is_err());
    assert!(f.overlay.config.is_some());
    assert!(f
        .overlay
        .storage
        .acquire_writer(&AcquireWriterRequest {
            run_id,
            writer_id: WriterId("contender".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .is_err());
}

#[test]
fn r2_reopen_armed_before_go() {
    let (mut f, request, _) = setup_with_arm(false);
    f.overlay.journal.close().unwrap();
    let encoded = String::from_utf8(umbra_core::provider::encode(&request).unwrap()).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "engine::tests::custody::r2_child_checkpoint_writer",
            "--nocapture",
        ])
        .env("UMBRA_FIX_299_JOURNAL_REQUEST", encoded)
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("checkpoint child exceeded five seconds");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let recovered = reopen(&request);
    assert!(!recovered.clean);
    let mut journal = FileJournal::new();
    journal.open(&request).unwrap();
    f.overlay.journal = Box::new(journal);
    let mut config = f.overlay.config.take().unwrap();
    config.recovery = recovered;
    let base = f.overlay.base.take().unwrap();
    f.overlay.bind(config, base).unwrap();
    assert!(f.overlay.requires_recovery().unwrap());
    assert!(f.overlay.idle().is_err());
}

pub(super) fn reopen(request: &JournalOpenRequest) -> RecoveryState {
    let mut request = request.clone();
    request.access = JournalAccess::ReadOnly;
    FileJournal::new().open(&request).unwrap()
}

#[test]
fn r2_finish_prepare_retains_authority() {
    let (mut f, request, proof) = setup();
    f.overlay.prepare_finish(proof.clone()).unwrap();
    let state = reopen(&request);
    assert!(!state.clean);
    assert!(matches!(
        state.custody.unwrap().record.state,
        CustodyPhase::FinishPrepared { .. }
    ));
    let run_id = request.control.run_id;
    assert!(
        f.overlay
            .storage
            .acquire_writer(&AcquireWriterRequest {
                run_id,
                writer_id: WriterId("contender".into()),
                takeover: TakeoverPolicy::Refuse,
            })
            .is_err(),
        "PrepareFinish must retain the exclusive claim"
    );
    assert!(
        f.overlay.idle().is_err(),
        "prepared namespaces cannot mutate"
    );
    f.overlay.commit_custody(&proof).unwrap();
    assert!(reopen(&request).clean);
}

#[test]
fn r2_reopen_final_without_wait() {
    let (mut f, request, mut proof) = setup();
    proof.provider_collected = false;
    assert!(f.overlay.prepare_finish(proof).is_err());
    assert!(matches!(
        reopen(&request).custody.unwrap().record.state,
        CustodyPhase::Armed { .. }
    ));
}

#[test]
fn r2_finish_commit_ack_lost() {
    let (mut f, request, proof) = setup();
    f.overlay.prepare_finish(proof.clone()).unwrap();
    let receipt = f.overlay.commit_custody(&proof).unwrap();
    let queried =
        NamespaceSession::query_custody(&mut f.overlay, request.control.run_id, proof.generation)
            .unwrap();
    assert!(matches!(
        queried.record.state,
        CustodyPhase::Complete { .. }
    ));
    assert!(NamespaceSession::query_custody(
        &mut f.overlay,
        request.control.run_id,
        Uuid::new_v4(),
    )
    .is_err());
    // Discarding the response cannot undo the durable decision.
    let state = reopen(&request);
    assert!(state.clean);
    assert_eq!(state.last_valid_sequence, receipt.completed_through);
    assert!(matches!(
        state.custody.unwrap().record.state,
        CustodyPhase::Complete { .. }
    ));
}

#[test]
fn r2_finish_retries_keep_exact_proof_and_durable_sequence() {
    let (mut f, request, proof) = setup();
    let prepared = f.overlay.prepare_finish(proof.clone()).unwrap();
    assert_eq!(f.overlay.prepare_finish(proof.clone()).unwrap(), prepared);
    let mut changed = proof.clone();
    changed.root_result += 1;
    assert!(f.overlay.prepare_finish(changed.clone()).is_err());
    assert!(f.overlay.commit_custody(&changed).is_err());
    let committed = f.overlay.commit_custody(&proof).unwrap();
    let repeated = f.overlay.commit_custody(&proof).unwrap();
    assert_eq!(committed.run_id, repeated.run_id);
    assert_eq!(committed.completed_through, repeated.completed_through);
    assert_eq!(committed.durability, repeated.durability);
    assert_eq!(f.overlay.prepare_finish(proof).unwrap(), prepared);
    assert!(f.overlay.commit_custody(&changed).is_err());
    assert_eq!(reopen(&request).custody.unwrap().record.sequence, 3);
}

#[test]
fn r2_recovery_cannot_erase_unknown_creator() {
    let (mut f, request, _) = setup();
    let state = reopen(&request);
    let mut config = f.overlay.config.take().unwrap();
    config.recovery = state;
    let base = f.overlay.base.take().unwrap();
    f.overlay.bind(config, base).unwrap();
    assert!(f.overlay.requires_recovery().unwrap());
    assert!(f.overlay.idle().is_err());
    let mut candidate = FileJournal::new();
    let recovered = candidate.open(&request).unwrap();
    assert!(!recovered.clean);
    assert!(
        candidate
            .append(&JournalRecord {
                format_version: 1,
                sequence: Sequence(0),
                operation_id: OperationId(Uuid::new_v4()),
                writer_epoch: f.overlay.config().unwrap().lease.epoch,
                payload: JournalPayload::Lifecycle(JournalLifecycle::RunCompleted {
                    through: Sequence(1)
                }),
            })
            .is_err(),
        "a candidate lease cannot authorize mutation of unresolved custody"
    );
}

#[test]
fn r2_stale_owner_failure_generation() {
    let (mut f, request, proof) = setup();
    let mut stale = f.overlay.custody.as_ref().unwrap().record.clone();
    stale.generation = Uuid::new_v4();
    stale.sequence = 2;
    stale.state = CustodyPhase::Failed {
        reason: "delayed owner receipt".into(),
    };
    assert!(f.overlay.persist_custody(stale).is_err());
    // A rejected stale message cannot change the current generation's outcome.
    f.overlay.prepare_finish(proof.clone()).unwrap();
    f.overlay.commit_custody(&proof).unwrap();
    assert!(reopen(&request).clean);
}

#[test]
fn r2_concurrent_resume_single_writer() {
    let (mut f, request, _) = setup();
    let run_id = request.control.run_id;
    let failed = f.overlay.fail_run(&FailedRunRequest {
        run_id,
        tree_terminated: true,
        reason: "caller ended before managed custody was completed".into(),
    });
    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let path = f._dirs[1].path();
        let handles: Vec<_> = ["resume-a", "resume-b"]
            .into_iter()
            .map(|writer| {
                let ready = &ready;
                scope.spawn(move || {
                    if let Some(descriptor) = registry_descriptor() {
                        let mut contender =
                            umbra_storage::provider::Proxy::connect(&descriptor, 12_000).unwrap();
                        ready.wait();
                        // Routed storage admits its writer during OpenExisting.
                        // A second writer must be refused at that boundary.
                        let error = contender
                            .open_run(&registry_request(run_id, true))
                            .expect_err("unresolved custody admitted a routed contender");
                        assert_eq!(error.kind, ErrorKind::LeaseLost);
                        assert!(error.context.contains("admission refused"), "{error}");
                        return true;
                    }
                    let mut contender = LocalStorage::new(path).unwrap();
                    contender
                        .open_run(&OpenRunRequest {
                            run_id,
                            intent: OpenRunIntent::OpenExisting,
                            immutable_base: ImmutableBaseContract {
                                identity: "test-base".into(),
                                fingerprint: vec![1],
                            },
                            policy: StoragePolicy {
                                read_only: false,
                                require_strict_remote_persistence: false,
                                require_kernel_shadow: false,
                                format_version: 1,
                            },
                        })
                        .unwrap();
                    ready.wait();
                    contender
                        .acquire_writer(&AcquireWriterRequest {
                            run_id,
                            writer_id: WriterId(writer.into()),
                            takeover: TakeoverPolicy::Refuse,
                        })
                        .is_err()
                })
            })
            .collect();
        for handle in handles {
            assert!(handle.join().unwrap());
        }
    });
    assert!(
        failed.is_err(),
        "unresolved custody released writer authority"
    );
    assert!(!reopen(&request).clean);
}

#[test]
fn r2_reopen_after_admission_timeout() {
    let (mut f, request, proof) = setup();
    let mut failed = f.overlay.custody.as_ref().unwrap().record.clone();
    failed.sequence = 2;
    failed.state = CustodyPhase::Failed {
        reason: "admission acknowledgement timed out".into(),
    };
    f.overlay.fail_custody(failed).unwrap();
    assert!(f.overlay.prepare_finish(proof).is_err());
    let recovered = reopen(&request);
    assert!(!recovered.clean);
    assert!(matches!(
        recovered.custody.unwrap().record.state,
        CustodyPhase::Failed { .. }
    ));
}

#[test]
fn r2_warning_unwind_retains_custody() {
    let (mut f, request, _) = setup();
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        panic!("injected warning observer unwind");
    }));
    assert!(unwind.is_err());
    assert!(f
        .overlay
        .fail_run(&FailedRunRequest {
            run_id: request.control.run_id,
            tree_terminated: true,
            reason: "warning observer unwind".into(),
        })
        .is_err());
    assert!(!reopen(&request).clean);
    assert!(
        f.overlay.config.is_some(),
        "failed custody retains writer authority"
    );
}

#[test]
fn r2_complete_reopen_unarmed_finish() {
    complete_reopen_finish(false);
}

#[test]
fn r2_complete_reopen_new_generation() {
    complete_reopen_finish(true);
}

fn complete_reopen_finish(arm_again: bool) {
    let (mut f, mut request, mut proof) = setup();
    let base = f.overlay.base.take().unwrap();
    let old_epoch = f.overlay.config().unwrap().lease.epoch;
    let old_generation = proof.generation;
    f.overlay.prepare_finish(proof.clone()).unwrap();
    f.overlay.commit_custody(&proof).unwrap();
    let run_id = request.control.run_id;
    let mut storage = LocalStorage::new(f._dirs[1].path()).unwrap();
    let binding = storage
        .open_run(&OpenRunRequest {
            run_id,
            intent: OpenRunIntent::OpenExisting,
            immutable_base: ImmutableBaseContract {
                identity: "test-base".into(),
                fingerprint: vec![1],
            },
            policy: StoragePolicy {
                read_only: false,
                require_strict_remote_persistence: false,
                require_kernel_shadow: false,
                format_version: 1,
            },
        })
        .unwrap();
    let lease = storage
        .acquire_writer(&AcquireWriterRequest {
            run_id,
            writer_id: WriterId("next-invocation".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .unwrap();
    assert!(lease.epoch.0 > old_epoch.0);
    let JournalAccess::Writer(authority) = &mut request.access else {
        unreachable!()
    };
    authority.lease_epoch = lease.epoch;
    authority.writer_instance_id = "next-invocation".into();
    let mut journal = FileJournal::new();
    let recovered = journal.open(&request).unwrap();
    assert!(recovered.clean);
    let prior = recovered.custody.clone().unwrap();
    let mut overlay = Overlay::new(Box::new(storage), Box::new(journal));
    overlay
        .bind(
            SessionConfig {
                context: context(run_id, Some(lease.epoch)),
                binding,
                lease: lease.clone(),
                recovery: recovered,
            },
            base,
        )
        .unwrap();
    if arm_again {
        let mut armed = CustodyRecord {
            run_id,
            generation: Uuid::new_v4(),
            sequence: 1,
            state: CustodyPhase::Armed {
                capacity: 64,
                startup_nonce: Uuid::new_v4(),
                participants: vec![CustodyParticipant {
                    pid: std::process::id(),
                    birth: 1,
                }],
            },
        };
        assert!(CustodyState::transition(Some(&prior), run_id, old_epoch, &armed).is_err());
        armed.generation = old_generation;
        assert!(CustodyState::transition(Some(&prior), run_id, lease.epoch, &armed).is_err());
        armed.generation = Uuid::new_v4();
        proof.generation = armed.generation;
        overlay.arm_custody(armed).unwrap();
    }
    f.overlay = overlay;
    f.run(&FsOp::Mkdir {
        dir: DirRef::Cwd,
        path: bytes(b"continued"),
        mode: 0o750,
    });
    assert!(f.shadow_root.join("continued").is_dir());
    if arm_again {
        f.overlay.prepare_finish(proof.clone()).unwrap();
        f.overlay.commit_custody(&proof).unwrap();
    } else {
        f.overlay
            .finish_run(&FinishRunRequest {
                run_id,
                root_status: Some(ExitStatus::Code(0)),
                processes_exited: 1,
            })
            .unwrap();
    }
    let recovered = reopen(&request);
    assert!(recovered.clean);
    assert_eq!(
        recovered.custody.unwrap().record.generation,
        if arm_again {
            proof.generation
        } else {
            old_generation
        }
    );
}

#[test]
fn r2_arm_rejects_duplicate_complete_phase() {
    let (mut f, request, proof) = setup();
    f.overlay.prepare_finish(proof).unwrap();
    let mut complete = f.overlay.custody.as_ref().unwrap().record.clone();
    complete.sequence += 1;
    complete.state = CustodyPhase::Complete {
        certificate: [7; 32],
    };
    // Keep the session bound while exercising the actual journal transition.
    f.overlay.persist_custody(complete.clone()).unwrap();
    f.overlay.prepared_custody = None;
    assert_eq!(
        f.overlay.arm_custody(complete).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    assert!(matches!(
        f.overlay.custody.as_ref().unwrap().record.state,
        CustodyPhase::Complete { .. }
    ));
    assert_eq!(reopen(&request).custody.unwrap().record.sequence, 3);
}

#[test]
fn r2_prepare_finish_requires_entire_run_receipt() {
    let fixture = Fixture::build(
        &[],
        Setup {
            mismatch: Some(4),
            ..Setup::default()
        },
    );
    let (mut f, request, proof) = setup_fixture(fixture, true);
    assert_eq!(
        f.overlay.prepare_finish(proof.clone()).unwrap_err().kind,
        ErrorKind::ProtocolMismatch
    );
    assert!(f.overlay.prepared_custody.is_none());
    assert!(f.overlay.commit_custody(&proof).is_err());
    assert!(matches!(
        reopen(&request).custody.unwrap().record.state,
        CustodyPhase::Armed { .. }
    ));
    assert!(f
        .overlay
        .storage
        .acquire_writer(&AcquireWriterRequest {
            run_id: request.control.run_id,
            writer_id: WriterId("receipt-contender".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .is_err());
}

#[test]
fn f311_prepared_custody_still_refuses() {
    let (mut f, request, proof) = setup();
    f.overlay.prepare_finish(proof.clone()).unwrap();
    let before = reopen(&request);
    let refusal = f
        .overlay
        .prepare(OperationId(Uuid::new_v4()), &ResolvedAction::Deny(Errno(1)))
        .unwrap_err();
    assert_eq!(refusal.kind, ErrorKind::InvalidState);
    assert_eq!(refusal.context, "transaction pending or recovery required");
    assert_eq!(f.overlay.idle().unwrap_err().kind, ErrorKind::InvalidState);
    let operation = super::chown(b"file", Some(0), Some(0), true);
    assert_eq!(
        f.overlay.resolve(&f.process, &operation).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    assert!(matches!(
        reopen(&request).custody.unwrap().record.state,
        CustodyPhase::FinishPrepared { .. }
    ));
    assert_eq!(reopen(&request), before);
    f.overlay.commit_custody(&proof).unwrap();
    assert!(reopen(&request).clean);
}

#[test]
fn f311_prepared_custody_replay_still_refuses() {
    let (mut f, request, proof) = setup();
    f.overlay.prepare_finish(proof.clone()).unwrap();
    let recovered = reopen(&request);
    assert!(matches!(
        recovered.custody.as_ref().unwrap().record.state,
        CustodyPhase::FinishPrepared { .. }
    ));
    let mut config = f.overlay.config.take().unwrap();
    config.recovery = recovered.clone();
    let base = f.overlay.base.take().unwrap();
    let (storage, journal) = f.overlay.into_backends();
    let mut overlay = Overlay::new(storage, journal);
    overlay.bind(config, base).unwrap();
    assert!(overlay.requires_recovery().unwrap());
    let operation = super::chown(b"file", Some(0), Some(0), true);
    assert_eq!(
        overlay.resolve(&f.process, &operation).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    let refusal = overlay
        .prepare(OperationId(Uuid::new_v4()), &ResolvedAction::Deny(Errno(1)))
        .unwrap_err();
    assert_eq!(refusal.kind, ErrorKind::InvalidState);
    assert_eq!(refusal.context, "transaction pending or recovery required");
    let mut wrong = proof.clone();
    wrong.generation = Uuid::new_v4();
    assert_eq!(
        overlay.commit_custody(&wrong).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    assert_eq!(
        overlay.commit_custody(&proof).unwrap_err().kind,
        ErrorKind::InvalidState
    );
    assert_eq!(reopen(&request), recovered);
}

fn records(r: &JournalOpenRequest, id: OperationId) -> Vec<JournalPayload> {
    let mut req = r.clone();
    req.access = JournalAccess::ReadOnly;
    let mut j = FileJournal::new();
    j.open(&req).unwrap();
    j.replay(Sequence(0))
        .unwrap()
        .map(Result::unwrap)
        .filter(|x| x.operation_id == id)
        .map(|x| x.payload)
        .collect()
}

fn finish_once(f: &mut Fixture, r: &JournalOpenRequest, p: &CustodyFinishProof) {
    let result = f.overlay.prepare_finish(p.clone());
    eprintln!("cleanup: prepare {result:?}");
    let seq = result.unwrap();
    let receipt = f.overlay.commit_custody(p).unwrap();
    let state = reopen(r);
    assert!(
        state.clean
            && matches!(
                state.custody.as_ref().unwrap().record.state,
                CustodyPhase::Complete { .. }
            )
    );
    assert_eq!(f.overlay.prepare_finish(p.clone()).unwrap(), seq);
    assert_eq!(
        f.overlay.commit_custody(p).unwrap().completed_through,
        receipt.completed_through
    );
    assert_eq!(state, reopen(r));
    let mut storage = LocalStorage::new(f._dirs[1].path()).unwrap();
    let run_id = r.control.run_id;
    storage.open_run(&registry_request(run_id, true)).unwrap();
    let lease = storage
        .acquire_writer(&AcquireWriterRequest {
            run_id,
            writer_id: WriterId("next".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .unwrap();
    assert!(lease.epoch.0 > receipt.durability.writer_epoch.0);
}

#[test]
fn cleanup_read_cancel() {
    let (mut f, r, p) = setup_fixture(Fixture::new(&[(b"file", b"data")]), true);
    let id = f.prepare(&stat(b"file")).operation_id;
    finish_once(&mut f, &r, &p);
    assert!(records(&r, id).is_empty());
}

#[test]
fn cleanup_known_success() {
    let (mut f, r, p) = setup_fixture(Fixture::new(&[]), true);
    let id = f.prepare(&create_open(b"fresh")).operation_id;
    let file = f.shadow_root.join("fresh");
    assert!(file.is_file());
    let fd = fs::OpenOptions::new().write(true).open(&file).unwrap();
    std::io::Write::write_all(&mut &fd, b"visible").unwrap();
    fd.sync_all().unwrap();
    let outcome = OperationOutcome::Success {
        return_value: std::os::fd::AsRawFd::as_raw_fd(&fd) as u64,
    };
    f.overlay.observe_result(id, &outcome).unwrap();
    drop(fd);
    finish_once(&mut f, &r, &p);
    assert_eq!(fs::read(file).unwrap(), b"visible");
    let rows = records(&r, id);
    assert!(
        matches!(&rows[..],[JournalPayload::Prepare{..},JournalPayload::ObservedResult{outcome:o},JournalPayload::Commit] if o==&outcome)
    );
}

#[test]
fn cleanup_known_errno() {
    let (mut f, r, p) = setup_fixture(Fixture::new(&[]), true);
    let id = f.prepare(&create_open(b"fresh")).operation_id;
    let file = f.shadow_root.join("fresh");
    assert!(file.is_file());
    f.overlay
        .observe_result(id, &OperationOutcome::Failure(EPERM))
        .unwrap();
    finish_once(&mut f, &r, &p);
    assert!(!file.exists());
    let rows = records(&r, id);
    assert!(
        matches!(&rows[..],[JournalPayload::Prepare{..},JournalPayload::ObservedResult{outcome:OperationOutcome::Failure(EPERM)},JournalPayload::Abort{reason}] if reason==&format!("{:?}",AbortReason::KernelRefused(EPERM)))
    );
}

#[test]
fn cleanup_unknown_change() {
    let (mut f, r, p) = setup_fixture(Fixture::new(&[]), true);
    let id = f.prepare(&create_open(b"fresh")).operation_id;
    let file = f.shadow_root.join("fresh");
    fs::write(&file, b"unknown").unwrap();
    let err = f.overlay.prepare_finish(p.clone()).unwrap_err();
    let state = reopen(&r);
    eprintln!(
        "cleanup: {err} recovery_required={}",
        state.recovery_required
    );
    assert!(matches!(
        state.custody.unwrap().record.state,
        CustodyPhase::Armed { .. }
    ));
    assert_eq!(fs::read(file).unwrap(), b"unknown");
    assert!(
        state.recovery_required,
        "missing durable recovery declaration"
    );
    assert!(
        matches!(&records(&r,id)[..],[JournalPayload::Prepare{..},JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired),JournalPayload::Abort{reason}] if reason=="Cancelled")
    );
    assert!(f.overlay.commit_custody(&p).is_err());
    assert!(f.overlay.resolve(&f.process, &stat(b"fresh")).is_err());
    let mut config = f.overlay.config.take().unwrap();
    config.recovery = reopen(&r);
    let base = f.overlay.base.take().unwrap();
    let (s, j) = f.overlay.into_backends();
    let mut o = Overlay::new(s, j);
    o.bind(config, base).unwrap();
    assert!(o.requires_recovery().unwrap());
    assert!(o.resolve(&f.process, &stat(b"fresh")).is_err());
}

#[test]
fn cleanup_poisoned() {
    for (pending, lost) in [(false, false), (false, true), (true, true)] {
        let (mut f, r, p) = setup_fixture(Fixture::new(&[(b"file", b"data")]), true);
        if pending {
            f.prepare(&stat(b"file"));
        }
        if lost {
            let lease = f.overlay.config().unwrap().lease.clone();
            f.overlay.storage.release_writer(&lease).unwrap();
            let err = f.overlay.renew_writer().unwrap_err();
            assert_eq!(err.kind, ErrorKind::LeaseLost);
            assert!(f.overlay.poisoned);
            assert_eq!(f.overlay.pending.is_some(), pending);
            let failure = f.overlay.prepare_finish(p).unwrap_err();
            eprintln!("cleanup: pending={pending} first={err} then {failure}");
            assert_eq!(failure.context, "transaction pending or recovery required");
            assert!(matches!(
                reopen(&r).custody.unwrap().record.state,
                CustodyPhase::Armed { .. }
            ));
        } else {
            finish_once(&mut f, &r, &p);
            assert!(reopen(&r).clean);
        }
    }
}

#[test]
fn cleanup_nonlocal() {
    let (mut f, r, mut p) = setup_fixture(Fixture::new(&[]), true);
    f.overlay.set_local_descriptors(false);
    let id = f.prepare(&create_open(b"fresh")).operation_id;
    for valid in [false, true] {
        p.cleanup_confirmed = valid;
        let err = f.overlay.prepare_finish(p.clone()).unwrap_err();
        eprintln!("cleanup: nonlocal {err}");
        assert_eq!(err.context, "transaction pending or recovery required");
        assert_eq!(f.overlay.pending.as_ref().unwrap().id, id);
        assert_eq!(records(&r, id).len(), 1);
    }
}

#[test]
fn cleanup_bad_proof() {
    for case in 0..5 {
        let (mut f, r, mut p) = setup_fixture(Fixture::new(&[]), true);
        let id = f.prepare(&create_open(b"fresh")).operation_id;
        f.overlay
            .observe_result(id, &OperationOutcome::Failure(EPERM))
            .unwrap();
        let before = reopen(&r);
        match case {
            0 => p.cleanup_confirmed = false,
            1 => p.generation = Uuid::new_v4(),
            2 => f.overlay.custody.as_mut().unwrap().record.sequence = u64::MAX,
            3 => f.overlay.custody.as_mut().unwrap().record.sequence = u64::MAX - 1,
            _ => {
                f.overlay.custody.as_mut().unwrap().record.state = CustodyPhase::Complete {
                    certificate: p.certificate,
                }
            }
        };
        let err = f.overlay.prepare_finish(p).unwrap_err();
        eprintln!("cleanup: proof {case} {err}");
        assert_eq!(reopen(&r), before);
        assert!(f.shadow_root.join("fresh").exists());
        assert_eq!(f.overlay.pending.as_ref().unwrap().id, id);
    }
}

struct LostReply(Box<dyn Journal>);
impl Journal for LostReply {
    fn open(&mut self, r: &JournalOpenRequest) -> Result<RecoveryState> {
        self.0.open(r)
    }
    fn append(&mut self, r: &JournalRecord) -> Result<Sequence> {
        let n = self.0.append(r)?;
        if matches!(r.payload, JournalPayload::ObservedResult { .. }) {
            return Err(error(ErrorKind::Io, "lost observation reply"));
        }
        if matches!(
            r.payload,
            JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired)
        ) {
            return Err(error(ErrorKind::Io, "lost recovery reply"));
        }
        Ok(n)
    }
    fn flush(&mut self, n: Sequence) -> Result<DurableSequence> {
        self.0.flush(n)
    }
    fn replay(
        &mut self,
        n: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        self.0.replay(n)
    }
    fn write_checkpoint(&mut self, c: &Checkpoint) -> Result<CheckpointId> {
        self.0.write_checkpoint(c)
    }
    fn close(&mut self) -> Result<()> {
        self.0.close()
    }
}

#[test]
fn cleanup_failed_effects() {
    for case in ["undo", "flush", "append", "lease"] {
        let (mut f, r, p) = setup_fixture(
            Fixture::with_bad_receipt(&[], (case == "flush").then_some(0)),
            true,
        );
        let id = f.prepare(&create_open(b"fresh")).operation_id;
        if case == "append" {
            let j = std::mem::replace(&mut f.overlay.journal, Box::new(FileJournal::new()));
            f.overlay.journal = Box::new(LostReply(j));
        }
        let observed = f
            .overlay
            .observe_result(id, &OperationOutcome::Failure(EPERM));
        if case == "append" {
            assert_eq!(observed.unwrap_err().context, "lost observation reply");
        } else {
            observed.unwrap();
        }
        if case == "lease" {
            let lease = f.overlay.config().unwrap().lease.clone();
            f.overlay.storage.release_writer(&lease).unwrap();
            f.overlay.renew_writer().unwrap_err();
        }
        eprintln!("cleanup: {case} {id:?}");
        let restore = fs::metadata(&f.shadow_root).unwrap().permissions();
        if case == "undo" {
            fs::set_permissions(&f.shadow_root, fs::Permissions::from_mode(0o500)).unwrap();
        }
        if matches!(case, "undo" | "flush") {
            let err = f
                .overlay
                .abort(id, &AbortReason::KernelRefused(EPERM))
                .unwrap_err();
            eprintln!("cleanup: {case} {err}");
        }
        fs::set_permissions(&f.shadow_root, restore).unwrap();
        assert!(f.overlay.poisoned);
        let before = reopen(&r);
        assert_eq!(before.pending[0].operation_id, id);
        assert!(before.custody.as_ref().unwrap().recovery_only());
        assert!(f.overlay.prepare_finish(p.clone()).is_err());
        assert!(f.overlay.commit_custody(&p).is_err());
        assert_eq!(reopen(&r), before);
        assert_eq!(f.shadow_root.join("fresh").exists(), case != "flush");
        assert_eq!(records(&r, id).len(), 2);
    }
}

#[test]
fn cleanup_lost_recovery() {
    let (mut f, r, p) = setup_fixture(Fixture::new(&[]), true);
    let id = f.prepare(&create_open(b"fresh")).operation_id;
    let j = std::mem::replace(&mut f.overlay.journal, Box::new(FileJournal::new()));
    f.overlay.journal = Box::new(LostReply(j));
    let err = f.overlay.prepare_finish(p.clone()).unwrap_err();
    eprintln!("cleanup: {err}");
    assert_eq!(err.context, "lost recovery reply");
    assert!(f.overlay.poisoned);
    let state = reopen(&r);
    assert_eq!(state.pending[0].operation_id, id);
    assert!(state.custody.as_ref().unwrap().recovery_only());
    assert!(f.overlay.prepare_finish(p.clone()).is_err());
    assert!(f.overlay.commit_custody(&p).is_err());
    assert_eq!(reopen(&r), state);
    assert!(matches!(
        &records(&r, id)[..],
        [
            JournalPayload::Prepare { .. },
            JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired)
        ]
    ));
    assert!(f.shadow_root.join("fresh").exists());
}

struct FlushWitness(Box<dyn Journal>, OperationId, Option<Sequence>, bool);
impl Journal for FlushWitness {
    fn open(&mut self, r: &JournalOpenRequest) -> Result<RecoveryState> {
        self.0.open(r)
    }
    fn append(&mut self, r: &JournalRecord) -> Result<Sequence> {
        assert_eq!(r.operation_id, self.1);
        if matches!(r.payload, JournalPayload::Abort { .. }) {
            assert!(self.3);
            eprintln!("cleanup: abort after durable recovery {:?}", self.1);
        }
        let n = self.0.append(r)?;
        if matches!(
            r.payload,
            JournalPayload::Lifecycle(JournalLifecycle::RecoveryRequired)
        ) {
            self.2 = Some(n);
        }
        Ok(n)
    }
    fn flush(&mut self, n: Sequence) -> Result<DurableSequence> {
        let receipt = self.0.flush(n)?;
        if self.2 == Some(n) {
            assert!(receipt.sequence.0 >= n.0);
            self.3 = true;
        }
        Ok(receipt)
    }
    fn replay(
        &mut self,
        n: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        self.0.replay(n)
    }
    fn write_checkpoint(&mut self, c: &Checkpoint) -> Result<CheckpointId> {
        self.0.write_checkpoint(c)
    }
    fn close(&mut self) -> Result<()> {
        self.0.close()
    }
}

#[test]
fn cleanup_during_finish() {
    for case in ["undo", "flush", "unknown", "commit-flush"] {
        let (mut f, r, p) = setup_fixture(
            Fixture::with_bad_receipt(&[], case.ends_with("flush").then_some(3)),
            true,
        );
        let id = f.prepare(&create_open(b"fresh")).operation_id;
        if case == "unknown" {
            let j = std::mem::replace(&mut f.overlay.journal, Box::new(FileJournal::new()));
            f.overlay.journal = Box::new(FlushWitness(j, id, None, false));
        } else {
            f.overlay
                .observe_result(
                    id,
                    &if case == "commit-flush" {
                        OperationOutcome::Success { return_value: 7 }
                    } else {
                        OperationOutcome::Failure(EPERM)
                    },
                )
                .unwrap();
        }
        eprintln!("cleanup: {case} {id:?}");
        let restore = fs::metadata(&f.shadow_root).unwrap().permissions();
        if case == "undo" {
            fs::set_permissions(&f.shadow_root, fs::Permissions::from_mode(0o500)).unwrap();
        }
        let first = f.overlay.prepare_finish(p.clone()).unwrap_err();
        fs::set_permissions(&f.shadow_root, restore).unwrap();
        eprintln!("cleanup: {case} {first}");
        if case.ends_with("flush") {
            assert_eq!(first.kind, ErrorKind::Io);
        }
        assert!(f.overlay.poisoned);
        let before = reopen(&r);
        assert!(before.custody.as_ref().unwrap().recovery_only());
        assert!(!before.clean);
        if case == "unknown" {
            assert!(before.recovery_required);
            assert_eq!(records(&r, id).len(), 3);
        } else {
            assert_eq!(before.pending[0].operation_id, id);
            assert_eq!(records(&r, id).len(), 2);
        }
        assert!(f.overlay.prepare_finish(p.clone()).is_err());
        assert!(f.overlay.commit_custody(&p).is_err());
        assert_eq!(reopen(&r), before);
        assert_eq!(f.shadow_root.join("fresh").exists(), case != "flush");
        let mut config = f.overlay.config.take().unwrap();
        config.recovery = before;
        let base = f.overlay.base.take().unwrap();
        let (s, j) = f.overlay.into_backends();
        let mut o = Overlay::new(s, j);
        o.bind(config, base).unwrap();
        assert!(o.requires_recovery().unwrap());
    }
}
