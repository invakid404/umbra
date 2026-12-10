// Scripted namespace answers isolate delivery precedence from path resolution.
// Scripted rejects unexpected readlink bindings: calling it on a wrapping range
// would prevent these answers from reaching the tracee.
struct ReadlinkAbi {
    recorder: Recorder,
    buffer: Option<IoBuffer>,
}

impl SyscallAbi for ReadlinkAbi {
    fn decode_entry(&self, registers: &RegisterSet, memory: &mut dyn TraceMemory) -> Result<Option<FsOp>> {
        self.recorder.decode_entry(registers, memory)
    }

    fn io_buffer(&self, _: &RegisterSet) -> Result<Option<IoBuffer>> {
        Ok(self.buffer)
    }

    fn apply_rewrite(&self, registers: &mut RegisterSet, rewrite: &PreparedRewrite) -> Result<()> {
        assert!(rewrite.arguments.is_empty());
        assert!(rewrite.memory_writes.is_empty());
        let _ = registers;
        Ok(())
    }

    fn emulate_result(&self, registers: &mut RegisterSet, result: &EmulatedResult) -> Result<()> {
        self.recorder.emulate_result(registers, result)
    }
}

fn wrapping_range_readlink(
    answer: Result<ResolvedAction>,
) -> (Supervisor, Arc<Mutex<Recording>>, TraceEvent) {
    let (_, event) = stat_entry();
    let op = FsOp::ReadLink {
        dir: DirRef::Cwd,
        path: BytePath::new(b"/probe".to_vec()).unwrap(),
    };
    let (mut supervisor, log) = scripted_supervisor(op.clone(), answer);
    supervisor.platform.abi = Box::new(ReadlinkAbi {
        recorder: Recorder { op, log: log.clone() },
        buffer: Some(IoBuffer { address: u64::MAX, length: 2 }),
    });
    (supervisor, log, event)
}

#[test]
fn readlink_wrapping_range_preserves_local_absence() {
    let (mut supervisor, log, event) = wrapping_range_readlink(Err(UmbraError::new(
        ErrorKind::NotFound,
        "overlay.resolve",
        "target absent",
    )));
    supervisor.handle_event(event).unwrap();
    assert_eq!(log.lock().unwrap().order(), vec!["resume"]);
    assert!(supervisor.operations.is_empty());
    assert!(!supervisor.is_poisoned());
}

#[test]
fn readlink_wrapping_range_preserves_nonlink_denial() {
    let (mut supervisor, log, event) =
        wrapping_range_readlink(Ok(ResolvedAction::Deny(Errno(22))));
    supervisor.handle_event(event).unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.order(), vec!["emulate", "set_registers", "resume"]);
    assert_eq!(log.emulated()[0].outcome, OperationOutcome::Failure(Errno(22)));
    assert!(log.emulated()[0].memory_writes.is_empty());
    assert!(supervisor.operations.is_empty());
    assert!(!supervisor.is_poisoned());
}

// Resolve consumes each accepted binding even when its answer is a denial.
// A wrapping range and a missing ABI buffer must each arrive unbound.
#[test]
fn readlink_valid_wrapping_unbound_sequence() {
    let (mut supervisor, log, _) = wrapping_range_readlink(Ok(ResolvedAction::Deny(Errno(22))));
    let history = Arc::new(Mutex::new(Vec::new()));
    supervisor.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(Scripted {
        answer: Ok(ResolvedAction::Deny(Errno(22))),
        readlink_history: Some(history.clone()),
        readlink_buffer: None,
    }));
    let valid = IoBuffer { address: 4096, length: 8 };
    for buffer in [Some(valid), Some(IoBuffer { address: u64::MAX, length: 2 }), None, Some(valid)] {
        let (_, event) = stat_entry();
        supervisor.platform.abi = Box::new(ReadlinkAbi {
            recorder: Recorder {
                op: FsOp::ReadLink { dir: DirRef::Cwd, path: BytePath::new(b"/probe".to_vec()).unwrap() },
                log: log.clone(),
            },
            buffer,
        });
        supervisor.handle_event(event).unwrap();
        supervisor.handle_event(TraceEvent::SyscallExit {
            task: task(1), thread: ThreadId(task(1).0),
            outcome: OperationOutcome::Failure(Errno(22)),
        }).unwrap();
    }
    assert_eq!(*history.lock().unwrap(), vec![Some(valid), None, None, Some(valid)]);
    assert_eq!(log.lock().unwrap().emulated().len(), 4);
    assert!(supervisor.operations.is_empty());
}

#[test]
fn readlink_wrapping_range_preserves_special_native_route() {
    let physical = PhysicalOperation {
        operation: FsOp::ReadLink { dir: DirRef::Cwd, path: BytePath::new(b"/probe".to_vec()).unwrap() },
        paths: vec![PathRewrite { operand: PathOperand::Path, path: PhysicalPath(BytePath::new(b"/dev/probe".to_vec()).unwrap()) }],
    };
    let (mut supervisor, log, event) = wrapping_range_readlink(Ok(ResolvedAction::LocalHost(physical.clone())));
    supervisor.handle_event(event).unwrap();
    assert_eq!(log.lock().unwrap().order(), vec!["set_registers", "resume"]);
    assert!(log.lock().unwrap().emulated().is_empty());
    let (_, plan) = supervisor.local_host.get(&ThreadId(task(1).0)).unwrap();
    assert_eq!(plan.operation, physical);
    assert!(plan.memory_writes.is_empty());
    assert!(supervisor.operations.is_empty());
    assert!(!supervisor.is_poisoned());
}
