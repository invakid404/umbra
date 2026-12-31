/// A platform, ABI and namespace for one routed descriptor call. Memory is
/// what `memory` holds; every other address is unmapped.
#[derive(Clone)]
struct Ground(Arc<std::sync::Mutex<GroundState>>);
struct GroundState {
    memory: std::collections::BTreeMap<u64, u8>,
    /// A read that starts here fails for another reason than the address.
    broken: Option<u64>,
    /// The same, once: the kind of the failure. The next read there succeeds.
    broken_once: Option<(u64, ErrorKind)>,
    /// The registers cannot be read while such a failure lasts, and once after it.
    registers_fail: bool,
    /// What a lease renewal fails with.
    renewal: Option<UmbraError>,
    /// Low numbers the kernel has, and the ones that carry the library's mark.
    kernel: Vec<i32>,
    marked: Vec<i32>,
    /// What a read finds, where an append ends, the short-write bound, and how
    /// much of a partly readable write lands.
    content: Vec<u8>,
    end: Option<u64>,
    bound: u64,
    lands: u64,
    request: RoutedRequest,
    resolved: Vec<(FsOp, RoutedRequest)>,
    answers: Vec<OperationOutcome>,
    listings: Vec<(i32, i32)>,
}
const GROUND_PAGE: u64 = 0x4000;
impl Ground {
    fn get(&self) -> std::sync::MutexGuard<'_, GroundState> {
        self.0.lock().unwrap()
    }
    fn map(&self, address: u64, bytes: &[u8]) {
        let mut state = self.get();
        for (at, byte) in (address..).zip(bytes) {
            state.memory.insert(at, *byte);
        }
    }
    fn parts(&self, address: u64, parts: &[(u64, u64)]) {
        let list: Vec<u8> = parts
            .iter()
            .flat_map(|(at, size)| [at.to_le_bytes(), size.to_le_bytes()].concat())
            .collect();
        self.map(address, &list);
    }
    fn bytes(&self, address: u64, count: u64) -> Vec<u8> {
        let state = self.get();
        (address..address + count)
            .map(|at| state.memory[&at])
            .collect()
    }
    fn answer(&self) -> OperationOutcome {
        self.get().answers.last().expect("an answer").clone()
    }
    fn number(&self) -> u64 {
        match self.answer() {
            OperationOutcome::Success { return_value } => return_value,
            other => panic!("{other:?}"),
        }
    }
}
fn unmapped() -> UmbraError {
    error(ErrorKind::Io, "test.memory", "unmapped page")
}
/// As the platform client: a range past the last address is a malformed request.
fn client_range(address: u64, length: usize) -> Result<()> {
    if address.checked_add(length as u64).is_none() {
        return Err(error(ErrorKind::ProtocolMismatch, "test.memory", "bounds"));
    }
    Ok(())
}
impl TraceBackend for Ground {
    fn launch(&mut self, _: LaunchSpec) -> Result<ProcessHandle> {
        unreachable!()
    }
    fn next_event(&mut self) -> Result<TraceEvent> {
        unreachable!()
    }
    fn poll_event(&mut self, _: std::time::Duration) -> Result<umbra_platform::EventPoll> {
        unreachable!()
    }
    fn read_memory(&mut self, _: TaskId, address: u64, out: &mut [u8]) -> Result<()> {
        client_range(address, out.len())?;
        let mut state = self.get();
        if let Some((_, kind)) = state.broken_once.take_if(|(at, _)| *at == address) {
            return Err(error(kind, "test.memory", "once"));
        }
        if state.broken == Some(address) {
            return Err(error(ErrorKind::ProtocolMismatch, "test.memory", "broken"));
        }
        for (at, byte) in (address..).zip(out) {
            *byte = *state.memory.get(&at).ok_or_else(unmapped)?;
        }
        Ok(())
    }
    fn write_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
        unreachable!()
    }
    fn copyout_memory(&mut self, _: TaskId, _: u64, _: &[u8]) -> Result<()> {
        unreachable!()
    }
    /// As the macOS backend: one unmapped page refuses the whole copy.
    fn copyout_read(&mut self, _: TaskId, address: u64, bytes: &[u8]) -> Result<ReadCopy> {
        client_range(address, bytes.len())?;
        let mut state = self.get();
        let end = address + bytes.len() as u64;
        if (address..end).any(|at| !state.memory.contains_key(&at)) {
            return Ok(ReadCopy::Unmapped);
        }
        state
            .memory
            .extend((address..end).zip(bytes.iter().copied()));
        Ok(ReadCopy::Complete)
    }
    fn registers(&mut self, _: ThreadId) -> Result<RegisterSet> {
        if std::mem::take(&mut self.get().registers_fail) {
            return Err(error(ErrorKind::Io, "test.registers", "once"));
        }
        Ok(close_registers())
    }
    fn set_registers(&mut self, _: ThreadId, _: &RegisterSet) -> Result<()> {
        Ok(())
    }
    fn resume(&mut self, _: ResumeCommand) -> Result<()> {
        Ok(())
    }
}
impl TraceControl for Ground {
    fn capabilities(&self) -> PlatformCapabilities {
        PlatformCapabilities::default()
    }
    fn kernel_descriptors(&mut self, _: TaskId) -> Result<Vec<i32>> {
        Ok(self.get().kernel.clone())
    }
    fn inspect_descriptor(&mut self, _: ThreadId, fd: TracedFd) -> Result<DescriptorInspection> {
        let state = self.get();
        Ok(if state.marked.contains(&fd.0) {
            DescriptorInspection::Reserved
        } else if state.kernel.contains(&fd.0) {
            DescriptorInspection::NonDirectory
        } else {
            DescriptorInspection::Closed
        })
    }
    fn quiesce(&mut self, _: ProcessHandle) -> Result<QuiescedTree> {
        unreachable!()
    }
    fn terminate(&mut self, _: ProcessHandle, _: TerminationPolicy) -> Result<()> {
        Ok(())
    }
}
impl SyscallAbi for Ground {
    fn decode_entry(
        &self,
        registers: &RegisterSet,
        memory: &mut dyn TraceMemory,
    ) -> Result<Option<FsOp>> {
        use umbra_platform::*;
        let word = |slot| darwin_word(registers, slot).unwrap();
        let fd = TracedFd(word(1) as i32);
        Ok(Some(match word(0) {
            3 => FsOp::Write {
                fd,
                length: word(3),
                offset: None,
            },
            INTERPOSE_PWRITE => FsOp::Write {
                fd,
                length: word(3),
                offset: Some(word(4)),
            },
            INTERPOSE_WRITEV => FsOp::Write {
                fd,
                length: 0,
                offset: None,
            },
            INTERPOSE_READV => FsOp::Read {
                fd,
                length: 0,
                offset: None,
            },
            // As the macOS ABI: the block of the library, then the list, then the
            // times, each range checked before its read.
            INTERPOSE_SETTIMES => {
                let mut call = [0u8; 32];
                memory.read(word(2), &mut call)?;
                let at = |slot: usize| {
                    u64::from_le_bytes(call[slot * 8..slot * 8 + 8].try_into().unwrap())
                };
                for (address, size) in [(at(0), 24), (at(1), at(2) as usize)] {
                    if address.checked_add(size as u64).is_none() {
                        let refused = error(ErrorKind::Io, "test.decode", "past the end");
                        return Err(refused.with_errno(Errno(14)));
                    }
                    memory.read(address, &mut vec![0; size])?;
                }
                panic!("a decoded time change")
            }
            other => panic!("op {other}"),
        }))
    }
    fn apply_rewrite(&self, _: &mut RegisterSet, _: &PreparedRewrite) -> Result<()> {
        unreachable!()
    }
    fn emulate_result(&self, _: &mut RegisterSet, result: &EmulatedResult) -> Result<()> {
        self.get().answers.push(result.outcome.clone());
        Ok(())
    }
}
impl NamespaceResolver for Ground {
    fn resolve(&mut self, _: &ProcessContext, operation: &FsOp) -> Result<ResolvedAction> {
        let mut state = self.get();
        let request = std::mem::take(&mut state.request);
        let (count, memory_writes) = match operation {
            FsOp::Read { length, .. } => {
                let bytes: Vec<u8> = state
                    .content
                    .iter()
                    .take(*length as usize)
                    .copied()
                    .collect();
                (bytes.len() as u64, vec![MemoryWrite { address: 0, bytes }])
            }
            _ if matches!(request.write_extent, WriteExtent::Faulted { .. }) => {
                (state.lands, vec![])
            }
            _ => match &request.write_bytes {
                Some(Ok(bytes)) => (bytes.len() as u64, vec![]),
                other => panic!("{other:?}"),
            },
        };
        state.resolved.push((operation.clone(), request));
        Ok(ResolvedAction::Emulate(EmulatedResult {
            outcome: OperationOutcome::Success {
                return_value: count,
            },
            memory_writes,
        }))
    }
}
impl NamespaceSession for Ground {
    fn set_routed_request(&mut self, request: RoutedRequest) -> Result<()> {
        self.get().request = request;
        Ok(())
    }
    fn routed_end(&self) -> Option<u64> {
        self.get().end
    }
    fn routed_bound(&self) -> Result<u64> {
        Ok(self.get().bound)
    }
    fn duplicate_listing(
        &mut self,
        _: &ProcessContext,
        source: TracedFd,
        target: TracedFd,
    ) -> Result<()> {
        self.get().listings.push((source.0, target.0));
        Ok(())
    }
    fn renew_writer(&mut self) -> Result<WriterLease> {
        Err(self.get().renewal.clone().expect("the clock is stopped"))
    }
    fn prepare(&mut self, id: OperationId, action: &ResolvedAction) -> Result<PreparedAction> {
        Ok(PreparedAction {
            operation_id: id,
            action: action.clone(),
            local_open: None,
        })
    }
    fn observe_result(&mut self, _: OperationId, _: &OperationOutcome) -> Result<()> {
        Ok(())
    }
    fn commit(&mut self, operation_id: OperationId) -> Result<CommitReceipt> {
        Ok(CommitReceipt {
            operation_id,
            sequence: umbra_core::Sequence(1),
        })
    }
    fn abort(&mut self, _: OperationId, _: &AbortReason) -> Result<()> {
        Ok(())
    }
    fn checkpoint(&mut self, _: &CheckpointRequest) -> Result<Checkpoint> {
        unreachable!()
    }
}
/// Task 1 with a file open at 4096. The clock stands until the third value goes.
fn ground() -> (Supervisor, Ground, StoppedClock) {
    let clock = StoppedClock::at(Instant::now());
    let mut s = supervisor();
    let mut budget = routed_budget(4096);
    budget.routed_chdir = true;
    s.budget = Some(budget);
    s.keeps_close_on_fork = Some(true);
    let ground = Ground(Arc::new(std::sync::Mutex::new(GroundState {
        memory: std::collections::BTreeMap::new(),
        broken: None,
        broken_once: None,
        registers_fail: false,
        renewal: None,
        kernel: vec![0, 1, 2],
        marked: vec![],
        content: vec![],
        end: None,
        bound: MAX_IO_BYTES as u64,
        lands: 0,
        request: RoutedRequest::default(),
        resolved: vec![],
        answers: vec![],
        listings: vec![],
    })));
    s.platform.control = Box::new(ground.clone());
    s.platform.abi = Box::new(ground.clone());
    s.namespace = crate::namespace_owner::NamespaceOwner::Unmanaged(Box::new(ground.clone()));
    open_routed(&mut s, task(1), TracedFd(4096), routed_file(false));
    (s, ground, clock)
}
/// One call through the library, from its entry to its return.
fn library_call(s: &mut Supervisor, ground: &Ground, words: &[u64]) -> Result<()> {
    let mut bytes = vec![0; 272];
    bytes[128..136].copy_from_slice(&umbra_platform::INTERPOSE_TRAP.to_le_bytes());
    for (slot, word) in words.iter().enumerate() {
        bytes[slot * 8..slot * 8 + 8].copy_from_slice(&word.to_le_bytes());
    }
    s.handle_event(entry_with(
        1,
        RegisterSet::new(Architecture::Aarch64, bytes).unwrap(),
    ))?;
    if s.operations.is_empty() {
        return Ok(());
    }
    s.handle_event(TraceEvent::SyscallExit {
        task: task(1),
        thread: ThreadId(task(1).0),
        outcome: ground.answer(),
    })
}
/// `fcntl(F_DUPFD)` as the library ends it, with `number` already reserved.
fn copy_to(s: &mut Supervisor, ground: &Ground, source: u64, number: u64) {
    ground.get().kernel.push(number as i32);
    ground.get().marked.push(number as i32);
    let words = [umbra_platform::INTERPOSE_DUPFD, source, number, 0];
    library_call(s, ground, &words).unwrap();
    assert_eq!(ground.number(), number);
}
fn close_routed(s: &mut Supervisor, fd: i32) {
    routed_outcome(
        s,
        task(1),
        RoutedEffect::Closed(TracedFd(fd)),
        OperationOutcome::Success { return_value: 0 },
    );
}
fn bound(s: &Supervisor, owner: TaskId) -> Vec<i32> {
    let context = &s.process(owner).unwrap().context;
    context.fds.keys().map(|fd| fd.0).collect()
}

#[test]
fn routed_status_bits_are_shared_by_copies() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    child_of(&mut s, task(1), task(2), ChildKind::Fork);
    let appends = |s: &Supervisor, owner, fd| {
        s.process(owner).unwrap().context.fds[&TracedFd(fd)]
            .flags
            .append
    };
    for (through, flags) in [(4096, 8 | 4), (7, 0)] {
        let set = [umbra_platform::INTERPOSE_SETFL, through, flags];
        library_call(&mut s, &ground, &set).unwrap();
        for fd in [4096, 7] {
            library_call(&mut s, &ground, &[umbra_platform::INTERPOSE_GETFL, fd]).unwrap();
            assert_eq!(ground.number(), 1 | flags, "O_WRONLY and the bits, on {fd}");
            for owner in [task(1), task(2)] {
                assert_eq!(appends(&s, owner, fd as i32), flags & 8 != 0);
            }
        }
    }
}

#[test]
fn routed_position_follows_an_append() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    ground.map(1 << 20, b"line\n");
    ground.get().end = Some(25);
    library_call(&mut s, &ground, &[3, 4096, 1 << 20, 5]).unwrap();
    assert_eq!(ground.number(), 5);
    assert_eq!([view(&s, task(1), 4096), view(&s, task(1), 7)], [25, 25]);
}

#[test]
fn routed_copy_number_replaces_a_binding_closed_behind_umbra() {
    let (mut s, ground, _clock) = ground();
    open_routed(&mut s, task(1), TracedFd(4097), routed_file(false));
    let [first, second, copy] = [4096, 4097, 7].map(|fd| (task(1), TracedFd(fd)));
    copy_to(&mut s, &ground, 4096, 7);
    assert!(s.ofds.same(first, copy));
    copy_to(&mut s, &ground, 4097, 7);
    assert!(s.ofds.same(second, copy) && !s.ofds.same(first, copy));
    assert_eq!(s.ofds.references(first), Some(1));
}

#[test]
fn routed_traced_call_drops_a_copy_without_its_mark() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    let mut bytes = vec![0; 272];
    bytes[..8].copy_from_slice(&7u64.to_le_bytes());
    let registers = RegisterSet::new(Architecture::Aarch64, bytes).unwrap();
    let thread = ThreadId(task(1).0);
    s.drop_closed_copies(task(1), thread, &registers).unwrap();
    assert_eq!(bound(&s, task(1)), [7, 4096], "a marked number stays");
    // A host file has taken the number.
    ground.get().marked.clear();
    s.drop_closed_copies(task(1), thread, &registers).unwrap();
    assert_eq!(bound(&s, task(1)), [4096]);
    assert_eq!(s.ofds.references((task(1), TracedFd(4096))), Some(1));
    assert!(s.carried.is_empty());
}

#[test]
fn routed_call_on_a_copy_closed_by_another_thread_answers_ebadf() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    close_routed(&mut s, 7);
    let call = |fd| [umbra_platform::INTERPOSE_PWRITE, fd, 1 << 20, 1, 0];
    library_call(&mut s, &ground, &call(7)).unwrap();
    assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(9)));
    // A number that never held a copy cannot come from the library.
    assert_eq!(
        library_call(&mut s, &ground, &call(8)).unwrap_err().kind,
        ErrorKind::UnsupportedCapability
    );
}

#[test]
fn routed_vector_read_moves_the_position_once() {
    let (mut s, ground, _clock) = ground();
    ground.get().content = b"abcdefghij".to_vec();
    ground.map(1 << 20, &[0; 64]);
    ground.map(2 << 20, &[0; 64]);
    ground.parts(4096, &[(1 << 20, 3), (9 << 20, 0), (2 << 20, 5)]);
    let call = [umbra_platform::INTERPOSE_READV, 4096, 4096, 3];
    library_call(&mut s, &ground, &call).unwrap();
    assert_eq!(ground.number(), 8);
    assert_eq!(ground.bytes(1 << 20, 4), b"abc\0");
    assert_eq!(ground.bytes(2 << 20, 6), b"defgh\0");
    assert_eq!(view(&s, task(1), 4096), 8);
    assert_eq!(ground.get().resolved.len(), 1);
}

#[test]
fn routed_vector_read_fault_keeps_filled_parts() {
    let (mut s, ground, _clock) = ground();
    ground.get().content = b"abcdefghij".to_vec();
    ground.map(1 << 20, &[0; 64]);
    ground.parts(4096, &[(1 << 20, 3), (9 << 20, 5)]);
    let call = [umbra_platform::INTERPOSE_READV, 4096, 4096, 2];
    library_call(&mut s, &ground, &call).unwrap();
    assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(14)));
    assert_eq!(ground.bytes(1 << 20, 4), b"abc\0");
    assert_eq!(view(&s, task(1), 4096), 3);
}

#[test]
fn routed_vector_read_unmapped_part_fills_the_pages_before_it() {
    let (mut s, ground, _clock) = ground();
    ground.get().content = vec![b'x'; 3 * GROUND_PAGE as usize];
    ground.map(1 << 20, &vec![0; 2 * GROUND_PAGE as usize]);
    ground.parts(4096, &[(1 << 20, 3 * GROUND_PAGE)]);
    let call = [umbra_platform::INTERPOSE_READV, 4096, 4096, 1];
    library_call(&mut s, &ground, &call).unwrap();
    assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(14)));
    let filled = ground.bytes(1 << 20, 2 * GROUND_PAGE);
    assert!(filled.iter().all(|byte| *byte == b'x'));
    assert_eq!(view(&s, task(1), 4096), 2 * GROUND_PAGE);
}

/// A plain write answers short, so what lies past one transfer is not read.
#[test]
fn routed_plain_cap_ignores_a_bad_tail() {
    let (mut s, ground, _clock) = ground();
    ground.get().bound = 4;
    ground.map(1 << 20, b"four");
    library_call(&mut s, &ground, &[3, 4096, 1 << 20, 100]).unwrap();
    assert_eq!(ground.number(), 4);
    assert_eq!(view(&s, task(1), 4096), 4);
    let (_, request) = ground.get().resolved.pop().unwrap();
    assert_eq!(request.write_bytes, Some(Ok(b"four".to_vec())));
}

/// The bytes before the unreadable one, how many of them are in whole parts,
/// and EFAULT for the program while the position keeps what landed.
#[test]
fn routed_vector_write_fault_counts_the_whole_parts() {
    let (mut s, ground, _clock) = ground();
    ground.get().lands = 3;
    ground.map(1 << 20, b"abc");
    let last = (3 << 20) - 2;
    ground.map(last, b"de");
    ground.parts(4096, &[(1 << 20, 3), (last, 9)]);
    let call = [umbra_platform::INTERPOSE_WRITEV, 4096, 4096, 2];
    library_call(&mut s, &ground, &call).unwrap();
    assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(14)));
    assert_eq!(view(&s, task(1), 4096), 3);
    let (_, request) = ground.get().resolved.pop().unwrap();
    assert_eq!(request.write_bytes, Some(Ok(b"abcde".to_vec())));
    assert_eq!(
        request.write_extent,
        WriteExtent::Faulted {
            parts: 3,
            vector: true
        }
    );
}

/// The last page has no next page, so its end cannot be computed from one.
#[test]
fn routed_write_from_the_last_page_of_addresses_is_efault() {
    let (mut s, ground, _clock) = ground();
    for call in [3, umbra_platform::INTERPOSE_PWRITE] {
        library_call(&mut s, &ground, &[call, 4096, u64::MAX - 7, 4, 0]).unwrap();
        assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(14)));
    }
}

/// The platform client ends the run on a range past the last address, so no such
/// range from the program may reach it.
#[test]
fn routed_ranges_past_the_last_address_are_efault() {
    use umbra_platform::*;
    let (mut s, ground, _clock) = ground();
    let (top, list, first) = (u64::MAX - 7, 1 << 16, 1 << 20);
    ground.map(first, b"abcdefg");
    let fails = |s: &mut Supervisor, words: &[u64], errno| {
        library_call(s, &ground, words).unwrap();
        let answer = ground.answer();
        assert_eq!(answer, OperationOutcome::Failure(Errno(errno)), "{words:?}");
    };
    ground.parts(list, &[(top, 8), (first, 3)]);
    for size in [4, 8, 16, 2 * GROUND_PAGE] {
        fails(&mut s, &[3, 4096, top, size, 0], 14);
    }
    for call in [INTERPOSE_WRITEV, INTERPOSE_READV] {
        fails(&mut s, &[call, 4096, top, 1, 0], 14);
        fails(&mut s, &[call, 4096, top - 8, 1, 0], 14);
    }
    assert!(ground.get().resolved.is_empty());

    // The parts before it are kept, as before any other unreadable one.
    ground.parts(list, &[(first, 3), (top, 8)]);
    ground.get().lands = 3;
    library_call(&mut s, &ground, &[INTERPOSE_WRITEV, 4096, list, 2, 0]).unwrap();
    let (_, request) = ground.get().resolved.pop().unwrap();
    assert_eq!(request.write_bytes, Some(Ok(b"abc".to_vec())));
    assert!(matches!(
        request.write_extent,
        WriteExtent::Faulted { parts: 3, .. }
    ));
    ground.get().content = b"base|0123456789".to_vec();
    fails(&mut s, &[INTERPOSE_READV, 4096, list, 2, 0], 14);
    assert_eq!(ground.bytes(first, 4), b"basd");
}

/// A time change names two addresses that the decode reads. Either may be bad; a
/// decode that fails while both can be read still ends the run.
#[test]
fn routed_time_change_with_an_unreadable_address_is_efault() {
    let (mut s, ground, _clock) = ground();
    let (top, hole, list, times, block) = (u64::MAX - 7, 1 << 30, 1 << 16, 1 << 17, 1 << 18);
    ground.map(list, &[0; 24]);
    ground.map(times, &[0; 16]);
    let call = umbra_platform::INTERPOSE_SETTIMES;
    for (list, times) in [(hole, times), (top, times), (0, times), (list, hole), (list, top)] {
        ground.parts(block, &[(list, times), (16, 0)]);
        for (fd, errno) in [(4096, 14), (4097, 9)] {
            library_call(&mut s, &ground, &[call, fd, block, 0]).unwrap();
            assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(errno)));
        }
    }
    ground.parts(block, &[(list, times), (16, 0)]);
    ground.get().broken = Some(list);
    let refused = library_call(&mut s, &ground, &[call, 4096, block, 0]).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
}

/// A failure that lasts for one read ends the run with its own error, also when a
/// later look would find a bad address.
#[test]
fn routed_time_change_ends_the_run_with_its_first_error() {
    let (hole, list, times, block) = (1 << 30, 1 << 16, 1 << 17, 1 << 18);
    let call = umbra_platform::INTERPOSE_SETTIMES;
    let refused = |list_at, times_at, at, kind, registers_fail| {
        let (mut s, ground, _clock) = ground();
        ground.map(list, &[0; 24]);
        ground.map(times, &[0; 16]);
        ground.parts(block, &[(list_at, times_at), (16, 0)]);
        ground.get().broken_once = Some((at, kind));
        ground.get().registers_fail = registers_fail;
        let result = library_call(&mut s, &ground, &[call, 4096, block, 0]);
        assert!(ground.get().answers.is_empty(), "{:?}", ground.answer());
        let refused = result.unwrap_err();
        assert_eq!((refused.kind, &*refused.context), (kind, "once"));
    };
    // The library's own block, with bad addresses behind it.
    for kind in [ErrorKind::ProtocolMismatch, ErrorKind::Io] {
        refused(hole, times, block, kind, false);
        refused(list, hole, block, kind, false);
    }
    // The list, then the times: another kind, and a platform that fails as a whole.
    for (list_at, times_at, at) in [(list, hole, list), (hole, times, hole), (list, hole, hole)] {
        refused(list_at, times_at, at, ErrorKind::ProtocolMismatch, false);
        refused(list_at, times_at, at, ErrorKind::Io, true);
    }
}

/// A failed renewal before one of the program's addresses is read is Umbra's own
/// error, whatever errno it carries.
#[test]
fn routed_time_change_ends_the_run_with_a_failed_renewal() {
    let (_s, ground, _clock) = ground();
    ground.map(1 << 18, &[0; 32]);
    let renewal = error(ErrorKind::Io, "test.renewal", "lost").with_errno(Errno(14));
    ground.get().renewal = Some(renewal.clone());
    let (mut control, mut namespace, mut renew_at) = (ground.clone(), ground.clone(), None);
    let mut memory = TaskMemory {
        control: &mut control,
        task: task(1),
        namespace: &mut namespace,
        renew_at: &mut renew_at,
        interval: Some(Duration::from_secs(1)),
        times: Some(ThreadId(task(1).0)),
        block_read: false,
        failed: None,
    };
    memory.read(1 << 18, &mut [0; 32]).unwrap();
    *memory.renew_at = Some(clock_now());
    let refused = memory.read(1 << 30, &mut [0; 24]).unwrap_err();
    assert_eq!(refused, renewal);
    assert!(!memory.program_fault(&refused));
}

/// Only an unreadable address is the program's EFAULT. The read of the pages one
/// by one keeps that rule: any other error ends the run.
#[test]
fn routed_write_page_read_that_fails_otherwise_ends_the_run() {
    let (mut s, ground, _clock) = ground();
    ground.map(1 << 20, &vec![b'x'; GROUND_PAGE as usize]);
    ground.get().broken = Some((1 << 20) + GROUND_PAGE);
    let call = umbra_platform::INTERPOSE_PWRITE;
    let words = [call, 4096, 1 << 20, GROUND_PAGE + 9, 0];
    let refused = library_call(&mut s, &ground, &words).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::ProtocolMismatch);
    assert!(ground.get().resolved.is_empty());
}

#[test]
fn routed_write_count_above_the_largest_int_is_refused_as_einval() {
    let (mut s, ground, _clock) = ground();
    for words in [
        [3, 4096, 1 << 20, 1 << 31, 0],
        [
            umbra_platform::INTERPOSE_PWRITE,
            4096,
            1 << 20,
            u64::MAX,
            0,
        ],
    ] {
        library_call(&mut s, &ground, &words).unwrap();
        assert_eq!(ground.answer(), OperationOutcome::Failure(Errno(22)));
    }
    assert!(ground.get().resolved.is_empty());
}

#[test]
fn routed_write_buffer_that_cannot_be_reserved_is_named() {
    let refused = call_buffer("write", 1 << 63).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
    let text = refused.to_string();
    assert!(
        text.contains("routed write of 9223372036854775808 bytes") && text.contains("reserve"),
        "{text}"
    );
}

fn exec(s: &mut Supervisor) -> Result<()> {
    s.handle_event(TraceEvent::Exec {
        task: task(1),
        thread: ThreadId(task(1).0),
        exec_generation: 1,
    })
}

#[test]
fn routed_carried_copy_passes_exec() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    copy_to(&mut s, &ground, 4096, 8);
    // The kernel closed 8 in the new image.
    ground.get().kernel.retain(|fd| *fd != 8);
    exec(&mut s).unwrap();
    assert_eq!(bound(&s, task(1)), [7, 4096]);
    assert_eq!(s.ofds.references((task(1), TracedFd(7))), Some(2));
    assert_eq!(s.carried.len(), 1);
}

/// dup2 puts an ordinary copy on the number, and exec refuses that one.
#[test]
fn routed_carried_copy_mark_ends_at_dup2() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    let dup2 = [umbra_platform::INTERPOSE_DUP2, 4096, 7];
    library_call(&mut s, &ground, &dup2).unwrap();
    assert!(s.carried.is_empty());
    let refused = exec(&mut s).unwrap_err().to_string();
    assert!(refused.contains("below the descriptor fence"), "{refused}");
}

#[test]
fn routed_carried_copy_mark_ends_at_close() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    close_routed(&mut s, 7);
    assert!(s.carried.is_empty());
    assert_eq!(bound(&s, task(1)), [4096]);
}

#[test]
fn routed_carried_copy_marks_end_with_the_process() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    child_of(&mut s, task(1), task(2), ChildKind::Fork);
    let owners = |s: &Supervisor| s.carried.iter().map(|(owner, _)| *owner).collect::<Vec<_>>();
    assert_eq!(owners(&s), [task(1), task(2)]);
    s.handle_event(TraceEvent::Exit {
        task: task(2),
        status: ExitStatus::Code(0),
    })
    .unwrap();
    assert_eq!(owners(&s), [task(1)]);
    assert_eq!(s.ofds.references((task(1), TracedFd(7))), Some(2));
}

fn set_flags(s: &mut Supervisor, ground: &Ground, fd: u64, mark: u64) -> Result<()> {
    library_call(s, ground, &[umbra_platform::INTERPOSE_SETFD, fd, mark])
}

#[test]
fn routed_close_on_fork_leaves_the_child() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    copy_to(&mut s, &ground, 4096, 8);
    set_flags(&mut s, &ground, 4096, 2).unwrap();
    set_flags(&mut s, &ground, 7, 2).unwrap();
    child_of(&mut s, task(1), task(2), ChildKind::Fork);
    assert_eq!(bound(&s, task(2)), [8]);
    assert_eq!(bound(&s, task(1)), [7, 8, 4096]);
}

/// Bit 2 of the mark is what FIOCLEX and FIONCLEX send.
#[test]
fn routed_close_on_fork_stays_over_a_close_on_exec_change() {
    let (mut s, ground, _clock) = ground();
    copy_to(&mut s, &ground, 4096, 7);
    for fd in [4096, 7] {
        for (mark, flags) in [(2, 2), (4 | 1, 3), (4, 2)] {
            set_flags(&mut s, &ground, fd, mark).unwrap();
            library_call(&mut s, &ground, &[5, fd]).unwrap();
            assert_eq!(ground.number(), flags, "mark {mark} on {fd}");
        }
        set_flags(&mut s, &ground, fd, 0).unwrap();
        assert!(!s.unforked.contains(&(task(1), TracedFd(fd as i32))));
    }
}

/// xnu-11215.1.10 (macOS 15) and xnu-12377.1.9 (macOS 26) answer 0 and drop the
/// bit, on every kind of descriptor: it reads back as unset, the other flag
/// follows the call, a fork child keeps the descriptor, and a dup2 copy has
/// nothing to refuse.
#[test]
fn routed_close_on_fork_is_dropped_where_the_kernel_drops_it() {
    let (mut s, ground, _clock) = ground();
    s.keeps_close_on_fork = Some(false);
    copy_to(&mut s, &ground, 4096, 7);
    let dup2 = [umbra_platform::INTERPOSE_DUP2, 4096, 9];
    library_call(&mut s, &ground, &dup2).unwrap();
    for fd in [4096, 7, 9] {
        for (mark, exec) in [(3, true), (2, false)] {
            set_flags(&mut s, &ground, fd, mark).unwrap();
            let number = TracedFd(fd as i32);
            assert!(!s.unforked.contains(&(task(1), number)));
            let flags = &s.process(task(1)).unwrap().context.fds[&number].flags;
            assert_eq!(flags.close_on_exec, exec, "mark {mark} on {fd}");
        }
    }
    child_of(&mut s, task(1), task(2), ChildKind::Fork);
    assert_eq!(bound(&s, task(2)), [7, 9, 4096]);
}

/// The answer is the kernel's own, so this holds on every system.
#[cfg(target_os = "macos")]
#[test]
fn routed_close_on_fork_follows_this_kernel() {
    use rustix::io::{fcntl_getfd, fcntl_setfd, FdFlags};
    let file = std::fs::File::open("/dev/null").unwrap();
    fcntl_setfd(&file, FdFlags::from_bits_retain(2)).unwrap();
    let flags = fcntl_getfd(&file).unwrap().bits();
    println!("routed: this kernel reads back {flags} after F_SETFD 2");
    let (mut s, _ground, _clock) = ground();
    s.keeps_close_on_fork = None;
    assert_eq!(s.keeps_close_on_fork().unwrap(), flags == 2);
}

#[test]
fn routed_close_on_fork_of_a_dup2_copy_is_refused_by_name() {
    for (mark, words) in [
        (2, "F_SETFD 2 (FD_CLOFORK) on descriptor 9, a dup2 copy"),
        (3, "F_SETFD 3 (FD_CLOFORK) on descriptor 9, a dup2 copy"),
        (u64::MAX, "flag of descriptor 9 could not be set"),
    ] {
        let (mut s, ground, _clock) = ground();
        let dup2 = [umbra_platform::INTERPOSE_DUP2, 4096, 9];
        library_call(&mut s, &ground, &dup2).unwrap();
        let refused = set_flags(&mut s, &ground, 9, mark).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::UnsupportedCapability);
        let text = refused.to_string();
        assert!(text.contains("unsupported low alias flags"), "{text}");
        assert!(text.contains(words), "{text}");
    }
}

/// Copies of one folder read one position, also under a number that a spawn
/// action gave it.
#[test]
fn routed_moved_folder_copies_share_a_listing() {
    let (mut s, ground, _clock) = ground();
    let mut folder = bound_fd(b"/list");
    folder.directory = true;
    open_routed(&mut s, task(1), TracedFd(4097), folder);
    copy_to(&mut s, &ground, 4097, 7);
    let (request, authorization) = directory_request(&s, 1, vec![SpawnAction::Dup2(7, 20)]);
    s.dispatch(request).unwrap();
    ground.get().kernel.push(20);
    ground.get().listings.clear();
    s.dispatch(TraceEvent::SpawnChild {
        authorization,
        child: ProcessHandle(task(3)),
    })
    .unwrap();
    assert_eq!(bound(&s, task(3)), [7, 20, 4096, 4097]);
    assert_eq!(ground.get().listings, [(7, 20), (7, 4097)]);
}
