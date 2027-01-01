#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod support;
#[path = "support/twinsign.rs"]
mod twinsign;
mod zombies;
use std::{
    collections::BTreeMap,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
use umbra_core::*;
use umbra_platform::{SyscallAbi, TraceBackend, TraceControl, TraceMemory};
use umbra_platform_macos::{
    BarrierEvidence, BarrierReading, DarwinArm64Abi, MacosTraceBackend, Options, TeardownReport,
    TeardownStep,
};
fn byte_path(path: &Path) -> BytePath {
    BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap()
}
fn bytes(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}
struct Memory<'a>(&'a mut MacosTraceBackend, TaskId);
impl TraceMemory for Memory<'_> {
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
        self.0.read_memory(self.1, address, out)
    }
}
/// Bare-name cases: the child is launched as `<vendor path> <case> <output>`,
/// and this harness owns the `CAPTURED` verdict.
fn fixture(case: &str, expected: &[u8]) {
    fixture_argv(case, expected, true, |vendor, host| {
        vec![bytes(vendor), case.as_bytes().to_vec(), bytes(host)]
    })
}
thread_local! {
    /// The cases of this thread start the child through a link to its folder.
    static LINKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Serializes every fixture launch in this binary, from the process snapshot
/// `StrayFixtureChildren` takes to the moment its cleanup finishes.
///
/// **Why a lock and not a tighter filter.** The stray reaper identifies a child
/// it never had a handle on by diffing two process snapshots, and that is only
/// sound if nothing else in this binary starts a fixture child in between. It is
/// not sound by itself: a matching child created *after* the before-snapshot by a
/// concurrently running test is indistinguishable from the stray one, and killing
/// it would fail an unrelated test non-deterministically. `cargo test` runs a
/// harness's tests on several threads unless told otherwise, so that is the
/// default configuration, not an exotic one. Trading a leaked process for a flaky
/// test is a bad trade, so the snapshot window is made exclusive instead.
///
/// **A process-level lock is deliberately not used.** The hazard is threads
/// within one test binary; `cargo` runs each test *target*'s executable in
/// sequence rather than concurrently, and this repository's CI additionally
/// passes `--test-threads=1`. Nothing in this workspace supports two fixture test
/// processes running at once — the tracer takes a debugger connection and a shared
/// resigned-twin cache, neither of which is contended for here — so an
/// interprocess lock would add a failure mode without removing one. If that ever
/// changes, this is the place that has to change with it.
///
/// **What did change: two fixture suites at once now kill each other, and this is
/// the notice that premise asked for.** The reaper reaches every process on the
/// machine whose executable basename matches `UMBRA_TEST_FIXTURE_PATH`'s, so it
/// cannot tell a *sibling suite's live tracee* from its own stray. It is built only
/// by `mt_fixture`, and while `mt_write` and `mt_spawn` were `#[ignore]`d it
/// therefore never ran in a default suite run; they run by default now, so it does.
/// Measured on one host: run this suite against itself in two worktrees and the
/// victim's tracee takes a `SIGKILL` mid-syscall and surfaces as
/// `fatal signal/exception: T09` in whichever case happened to be live. Run the
/// suite twice in a row and nothing is reaped at all.
///
/// **So do not run two fixture suites concurrently on one machine** — two
/// worktrees, or a second terminal — and if a case fails with `T09` on a tracee
/// you did not kill, look for the other suite before looking at the tracer.
///
/// **No CI path that has been measured is affected, and the measurement is what
/// that rests on** — not an argument that CI is safe in general. `cargo`
/// serialises test executables and sampling the process table throughout a real
/// invocation never observed two at once; the main workspace job sets no fixture
/// environment, so `mt_fixture` returns before this guard is ever constructed and
/// `Drop` never runs at all; and the two macOS jobs use *different* fixture
/// basenames, so they could not cross-kill even sharing a runner. **What that
/// covers is concurrency within one workflow run.** Two workflow runs can coexist
/// — the concurrency group is per ref — and that path was neither measured nor
/// excluded, so it is named here rather than claimed.
///
/// **Not repaired here, deliberately.** Filtering the reap to this process's
/// descendants would correctly spare a sibling suite's tracee — that tracee is not
/// a descendant — but the stray this reaper exists for has been **reparented to
/// `launchd`** by the time it is reaped, so descent would fail in exactly the case
/// the reaper is for. Trading the reaper's job for concurrency-safety is a design
/// decision on the suspended-orphan machinery, which is deferred to its own arc.
///
/// Poisoning is absorbed rather than propagated: a panicking case leaves the mutex
/// poisoned, and that must not turn the cases after it into secondary failures.
/// This mattered most when `mt_write` and `mt_spawn` panicked **by design** on
/// every run and a poisoned mutex was the normal state after them; they pass now,
/// so the absorption is a guard against an ordinary failure rather than the
/// expected path — but a suite whose first failure silently became several would
/// be just as misleading either way.
static FIXTURE_LAUNCH: Mutex<()> = Mutex::new(());

fn fixture_launch_lock() -> std::sync::MutexGuard<'static, ()> {
    FIXTURE_LAUNCH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `argv` builds the launch argv from the absolute vendor executable and the
/// logical output path. `harness_verdict` is false for cases whose child prints
/// `CAPTURED <case>` itself; every assertion below still gates the test result.
///
/// Takes the launch lock and delegates. Callers that need the lock held across
/// more than one launch — or across a launch *and* their own stray cleanup, which
/// is what `mt_fixture` needs — hold it themselves and call
/// [`fixture_argv_locked`] instead; taking it twice on one thread would deadlock.
fn fixture_argv(
    case: &str,
    expected: &[u8],
    harness_verdict: bool,
    argv: impl FnOnce(&Path, &Path) -> Vec<Vec<u8>>,
) {
    let _serial = fixture_launch_lock();
    fixture_argv_locked(case, expected, harness_verdict, argv)
}

/// The body of [`fixture_argv`], for callers already holding the launch lock.
fn fixture_argv_locked(
    case: &str,
    expected: &[u8],
    harness_verdict: bool,
    argv: impl FnOnce(&Path, &Path) -> Vec<Vec<u8>>,
) {
    let (Some(fixture), Some(root)) = (
        std::env::var_os("UMBRA_TEST_FIXTURE_PATH"),
        std::env::var_os("UMBRA_TEST_REDIRECT_ROOT"),
    ) else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT"
        );
        eprintln!("SKIP {case}: set UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT");
        return;
    };
    let mut fixture = PathBuf::from(fixture);
    let linked = LINKED.get().then(|| tempfile::tempdir().unwrap());
    if let Some(folder) = &linked {
        let link = folder.path().join("link");
        let home = fixture.parent().unwrap().canonicalize().unwrap();
        std::os::unix::fs::symlink(home, &link).unwrap();
        fixture = link.join(fixture.file_name().unwrap());
    }
    let root = support::redirect_root(root);
    let host_dir =
        std::env::temp_dir().join(format!("umbra-rust-fixture-{}-{case}", std::process::id()));
    std::fs::create_dir_all(&host_dir).unwrap();
    let host = host_dir.join("output");
    let shadow = root.join(host.strip_prefix("/").unwrap());
    assert!(!host.exists(), "fixture host output already exists");
    assert!(!shadow.exists(), "fixture shadow output already exists");
    #[cfg(feature = "test-park-order")]
    let mut write_open = None;
    #[cfg(feature = "test-park-order")]
    let timeout_ms = if case == "mt_park_opt_in_expiry" {
        4000
    } else {
        25_000
    };
    #[cfg(not(feature = "test-park-order"))]
    let timeout_ms = 25_000;
    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(timeout_ms),
        #[cfg(feature = "test-park-order")]
        twin_cache: std::env::var_os("UMBRA_PARK_CACHE").map(PathBuf::from),
        ..Options::default()
    });
    let process = tracer
        .launch_experimental(LaunchSpec {
            executable: byte_path(&fixture),
            argv: argv(&fixture, &host),
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: if cfg!(feature = "test-park-order")
                    && case == "mt_nonlocal_park_refused"
                {
                    PersistencePolicy::NfsClientFsync
                } else {
                    PersistencePolicy::LocalDevelopment
                },
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                // Not a routed launch: no interposer, no descriptor fence.
                interpose: false,
                descriptor_limit: None,
            },
            // Direct tracer coverage, deliberately without enforcement: these
            // cases measure interception, not the sandbox boundary. `umbra run`
            // cannot select this; it always renders and requires a profile.
            sandbox: SandboxRequirement::UnsandboxedExperiment,
        })
        .unwrap();
    let mut live = 1;
    let mut opens = 0;
    let mut links = 0;
    let mut threads = BTreeMap::new();
    while live > 0 {
        let event = tracer.next_event().unwrap();
        eprintln!("{case}: {event:?}");
        let resume = match event {
            TraceEvent::ThreadStarted { task, thread } => {
                threads.insert(task, thread);
                Some(thread)
            }
            TraceEvent::Child { .. } => {
                live += 1;
                None
            }
            TraceEvent::SyscallEntry {
                task,
                thread,
                mut registers,
            } => {
                let op = DarwinArm64Abi
                    .decode_entry(&registers, &mut Memory(&mut tracer, task))
                    .unwrap()
                    .unwrap();
                match op {
                    FsOp::Open {
                        ref path, flags, ..
                    } => {
                        assert!(path.is_absolute(), "relative paths are not qualified");
                        // Only rewrite write-intent opens to the shadow root; leave
                        // read-only opens (library/dyld loads, runtime resource reads)
                        // pointing at the host so the tracee can actually start.
                        let write_intent =
                            flags.write || flags.append || flags.create || flags.truncate;
                        if write_intent {
                            let physical = root.join(
                                Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()))
                                    .strip_prefix("/")
                                    .unwrap(),
                            );
                            std::fs::create_dir_all(physical.parent().unwrap()).unwrap();
                            let plan = tracer
                                .prepare_rewrite(thread, &byte_path(&physical), op)
                                .unwrap();
                            for write in &plan.memory_writes {
                                tracer
                                    .write_memory(task, write.address, &write.bytes)
                                    .unwrap();
                            }
                            DarwinArm64Abi.apply_rewrite(&mut registers, &plan).unwrap();
                            tracer.set_registers(thread, &registers).unwrap();
                            #[cfg(feature = "test-park-order")]
                            if case.starts_with("mt_park_") {
                                eprintln!(
                                    "fork: open pid={} tid={}",
                                    task.0.native_id, thread.0.native_id
                                );
                                assert!(write_open.replace(thread).is_none());
                            }
                            opens += 1;
                        }
                    }
                    // Let through to the kernel unmodified, which is what this
                    // harness has always done for a read-only open.
                    //
                    // **This arm is why the panic below is still meaningful.**
                    // `fstat` joined the breakpointed stub list, and libSystem
                    // issues it on a *kernel* descriptor before `main` in every
                    // process -- `_os_feature_table_once` on fd 3 -- so every
                    // case here now sees one before it sees an open. There is no
                    // namespace in this harness and the descriptor is real, so
                    // letting the kernel answer is the honest result, and it is
                    // the same disposition the supervisor's descriptor fence
                    // reaches for a sub-floor descriptor.
                    //
                    // Named rather than folded into a wildcard: this driver
                    // rewrites write-intent opens and nothing else, and an
                    // operation it has no plan for should still stop the case
                    // loudly rather than be silently resumed.
                    FsOp::Fstat { .. } => {}
                    // The same disposition as `fstat` above, for the same
                    // reason and one stub list later.
                    //
                    // `close`(6) and `__close_nocancel`(399) joined the
                    // breakpointed stubs so a *virtual* dirfd could be released
                    // -- `fts` closes its directory descriptor through 399,
                    // which had been neither interposed nor breakpointed then.
                    // The consequence here is the one `TRACED_STUBS`' own doc
                    // comment warns about: **routing one member of a refused set
                    // makes the next member reachable for the first time.**
                    // Every `close` in the process now traps, and dyld closes
                    // kernel descriptors before `main` in every case this file
                    // runs -- measured, fd 3, in all nine that failed when this
                    // arm was missing.
                    //
                    // There is no namespace in this harness and the descriptor
                    // is a real kernel one, so letting the kernel answer is the
                    // honest result -- identical to what the supervisor's
                    // descriptor fence does for a sub-floor descriptor.
                    //
                    // **`ReadDir`(461) and `Fchdir`(13) joined the same stub
                    // list and deliberately have no arm.** They cannot reach
                    // here: `umbra-test-child.c` issues no directory read and no
                    // `fchdir` (measured -- zero occurrences of
                    // `getattrlistbulk`, `fchdir`, `opendir`, `readdir` or
                    // `fts_` in its source), and neither is issued by libSystem
                    // before `main` the way `fstat` and `close` are. If one ever
                    // does arrive, the panic below is the right outcome: this
                    // driver has no plan for a directory read, and inventing an
                    // empty arm for it now would be the wildcard this comment
                    // exists to refuse.
                    FsOp::Close { .. } => {}
                    // The child resolves its own path, and that is the path it was
                    // started by. A link in it is the host's, so the kernel answers.
                    FsOp::ReadLink {
                        dir: DirRef::Cwd,
                        ref path,
                    } if fixture.ancestors().skip(1).any(|folder| {
                        folder.is_symlink()
                            && folder.parent().unwrap().canonicalize().is_ok_and(|up| {
                                byte_path(&up.join(folder.file_name().unwrap())) == *path
                            })
                    }) =>
                    {
                        links += 1
                    }
                    other => panic!("unexpected operation {other:?}"),
                }
                Some(thread)
            }
            #[cfg(feature = "test-park-order")]
            TraceEvent::SyscallExit {
                thread, outcome, ..
            } if write_open.is_some() => {
                eprintln!("fork: open return tid={} {outcome:?}", thread.0.native_id);
                assert_eq!(write_open.take(), Some(thread));
                assert!(matches!(outcome, OperationOutcome::Success { .. }));
                Some(thread)
            }
            #[cfg(feature = "test-park-order")]
            TraceEvent::ScriptLookup { thread, .. } if case == "mt_park_failed_exec" => {
                eprintln!("fork: failed exec lookup");
                tracer
                    .resume(ResumeCommand {
                        thread,
                        mode: ResumeMode::ScriptBase(ScriptView::Base),
                        signal: None,
                    })
                    .unwrap();
                None
            }
            #[cfg(feature = "test-park-order")]
            TraceEvent::Signal {
                thread,
                signal,
                token,
                ..
            } if case == "mt_park_signal_resume" => {
                let command = || ResumeCommand {
                    thread,
                    mode: ResumeMode::Signal(token),
                    signal: Some(signal),
                };
                tracer.resume(command()).unwrap();
                let replay = tracer.resume(command());
                eprintln!("fork: signal replay={replay:?}");
                assert!(replay.is_err());
                None
            }
            #[cfg(feature = "test-park-order")]
            TraceEvent::Exit { task, status }
                if case.starts_with("mt_park_") && task != process.0 =>
            {
                eprintln!("fork: child exit pid={} {status:?}", task.0.native_id);
                assert_eq!(status, ExitStatus::Code(37));
                live -= 1;
                None
            }
            TraceEvent::SyscallExit { thread, .. } => {
                // Non-rewritten (read-only) opens legitimately return errors
                // (files missing under this test harness); the target write
                // opens are asserted by the final shadow-content check.
                Some(thread)
            }
            TraceEvent::Exec { thread, .. } => Some(thread),
            TraceEvent::Exit { status, .. } => {
                assert_eq!(status, ExitStatus::Code(0));
                live -= 1;
                None
            }
            other => panic!("unexpected event {other:?}"),
        };
        if let Some(thread) = resume {
            tracer
                .resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                })
                .unwrap();
        }
    }
    tracer
        .terminate(process, TerminationPolicy::Immediate)
        .unwrap();
    // #186 (implement ruling 1, I3.2): a normal run's ordered teardown never
    // reports "tracee termination unconfirmed". The orphaned-child topology
    // (`mt-spawn`: the root exits before its traced child, whose tracer then
    // reaps it with no handback) must be admitted as `TracerReportedExit`
    // instead, or that false-warning class could come back silently.
    let reports = tracer.teardown_reports();
    assert!(
        reports.iter().all(|r| !r.timed_out),
        "{case}: a normal run's teardown warned 'tracee termination unconfirmed': {reports:?}"
    );
    if case == "mt-spawn" {
        assert!(
            reports.iter().any(|r| r.steps.iter().any(|s| matches!(
                s,
                TeardownStep::Barrier(BarrierReading::Confirmed(
                    BarrierEvidence::TracerReportedExit { .. }
                ))
            ))),
            "{case}: the orphaned child was not admitted as TracerReportedExit: {reports:?}"
        );
    }
    #[cfg(feature = "test-park-order")]
    if case.starts_with("mt_park_") {
        let count = match case {
            "mt_park_stub_contention" => 2,
            "mt_park_quiesce_race"
            | "mt_park_mediated_sibling"
            | "mt_park_edit"
            | "mt_park_absorbed_signal"
            | "mt_park_child_first_call"
            | "mt_park_spawn" => 1,
            _ => 0,
        };
        eprintln!("fork: write opens={opens} pending={write_open:?}");
        assert_eq!(opens, count);
        assert!(write_open.is_none());
        for suffix in ["", ".2"].iter().take(count) {
            assert!(!PathBuf::from(format!("{}{suffix}", host.display())).exists());
            assert_eq!(
                std::fs::read(format!("{}{suffix}", shadow.display())).unwrap(),
                b"ok"
            );
        }
        eprintln!("fork: shadow-only={count}");
        return;
    }
    assert!(opens > 0);
    assert!(linked.is_none() || links > 0, "{case}: no link was read");
    assert!(!host.exists(), "MISSED {case}: host output exists");
    assert_eq!(
        std::fs::read(&shadow).unwrap(),
        expected,
        "MISSED {case}: shadow content"
    );
    if harness_verdict {
        eprintln!("CAPTURED {case}");
    }
    std::fs::remove_file(shadow).unwrap();
    std::fs::remove_dir(host_dir).unwrap();
}
#[test]
fn open_libc() {
    fixture("open-libc", b"libc\n")
}
#[test]
fn open_svc() {
    fixture("open-svc", b"libc\n")
}
#[test]
fn fork_write() {
    fixture("fork-write", b"fork\n")
}
#[test]
fn posix_spawn_write() {
    fixture("posix-spawn-write", b"libc\n")
}
#[test]
fn exec_write() {
    fixture("exec-write", b"libc\n")
}
/// The children find their program through the link that it was started by.
#[test]
fn own_path_through_a_link() {
    LINKED.set(true);
    fixture("exec-write", b"libc\n");
    fixture("posix-spawn-write", b"libc\n");
}
#[test]
fn grandchild_write() {
    fixture("grandchild-write", b"grandchild\n")
}
#[test]
fn dup_inherit_write() {
    fixture("dup-inherit-write", b"dup\n")
}
/// WNOHANG must be honoured for both `__wait4` (syscall 7) and
/// `__wait4_nocancel` (400). The child is held on a pipe, so every poll runs
/// against a live, unreaped child: a poll that wrongly blocks deadlocks and
/// fails against the 25 s session deadline instead of passing on timing. Under
/// the tracer a native wait would report ECHILD — debugger attach reparents
/// children — so the zero returns the fixture asserts can only come from the
/// tracer's own virtualization. The fixture prints `CAPTURED wnohang-wait`.
#[test]
fn wnohang_wait() {
    fixture_argv("wnohang-wait", b"wnohang\n", false, |vendor, host| {
        vec![bytes(vendor), b"--wnohang-wait".to_vec(), bytes(host)]
    })
}
/// argv[0] must arrive as the absolute vendor path even though the tracer
/// launches a signed twin. The launcher is handed a deliberately different
/// argv[0], so the child's check — argv[0] equal to the vendor path — can only
/// hold if `launch_traced` substituted it. That a twin runs is checked from
/// outside the run, in `own_path_running_image_from_outside`. The child prints
/// `CAPTURED argv0-check` once its check passes; the shadow content asserted here
/// is written only after it.
#[test]
fn argv0_check() {
    fixture_argv("argv0-check", b"argv0\n", false, |vendor, host| {
        vec![
            b"umbra-decoy-argv0".to_vec(),
            b"--argv0-check".to_vec(),
            bytes(host),
            bytes(vendor),
        ]
    })
}

// ---------------------------------------------------------------------------
// Multithreaded cases, on the dispatch paths `single_thread()` does not gate.
//
// Fork always checks for one thread. Park can admit local waits or routed
// waits with a verified sibling list. Parking itself opens no window.
// A routed waiter can open one to deliver another child’s caught SIGCHLD
// before wake.
//
//   | arm            | gated | `Session::entry` | `Session::pending`          |
//   |----------------|-------|------------------|-----------------------------|
//   | `Namespace`    | no    | set at the entry | one hop later, via `resume`  |
//   | `Fork`         | YES   | --               | `return_stop`               |
//   | `Wait`+`Poll`  | no    | --               | -- (neither slot)           |
//   | `Wait`+`Park`  | varies| --               | -- (`parked` or `waiting`)  |
//   | `Wait`+`Native`| no    | --               | `return_stop`               |
//   | `Exec`         | no    | --               | `return_stop`               |
//
// `Delivery::Namespace` does not call `return_stop` itself: it only records the
// entry PC and emits the event. The return gate is planted one hop later, when
// the caller resumes the thread -- `Session::resume` takes the entry slot and
// calls `return_stop(ReturnKind::Syscall)`. `mt_write` reached the window
// through that hop, not from `intercept`.
//
// So a multithreaded tracee doing ordinary file I/O or a `posix_spawn` was not
// refused: it was unmediated in the window between a return gate being planted
// and the return arriving. These two cases drive that window on purpose, and
// **that window is now closed** -- `return_stop` resumes only the trapping
// thread, so no sibling is running to enter it. They pass; they are kept
// because the window is what they exist to hold shut.
//
// `WaitPlan::Native` also opens a return window. The separate parked-wait
// cases check the kernel's ECHILD answer after the successful reap.
// ---------------------------------------------------------------------------

/// A second destination alongside the one `fixture_argv` owns.
///
/// `fixture_argv` is one-destination-per-case, and so is `matrix()` in
/// `umbra-cli/tests/run_fixtures.rs`; reshaping either is not what these cases
/// need. What they need is a second file with a different name and different
/// bytes, written by a different thread, and that can be an extra argv operand
/// the case builds for itself -- the `--dirfd-rename` shape, which already
/// hands the child a root of its own rather than a single output path.
///
/// Deliberately **not** inside the directory `fixture_argv` creates and removes.
/// A host-side leak there would surface as a failed `remove_dir` naming a
/// directory rather than as an assertion naming the defect, and this is the one
/// assertion the whole slice turns on.
///
/// It owns its own teardown through `Drop`, which is what makes the teardown
/// panic-safe. When these cases were measurements that failed by design,
/// `mt_write`'s assertion and the tracer's own `debug_assert!` both unwound past
/// the end of this function, so anything cleaned up by statements after the
/// assertion was not cleaned up on the runs that mattered. Both cases capture
/// now, so the unwinding path is the ordinary failure path rather than the
/// expected one -- and teardown that only works when the test passes is exactly
/// what a failing test must not leave behind.
/// **Nothing is removed that this test did not create, and the type is what
/// enforces it.** The value is constructed only after both absence checks have
/// passed, so arming cleanup and proving the outputs are absent are the same
/// event; and the directory is carried as an `Option` that is `Some` only when
/// exclusive creation succeeded. A test destructor that deletes a path it did not
/// make is worse than the leak this machinery exists to close, so the ownership is
/// tracked rather than assumed.
struct Second {
    /// `Some` only when `create_dir` — not `create_dir_all` — established that
    /// this test made the directory. A directory that already existed belongs to
    /// something else and is left alone however the run ends.
    owned_directory: Option<PathBuf>,
    /// The logical path handed to the tracee, which is also the host path a
    /// rewrite that never happened would write to.
    host: PathBuf,
    /// Where a rewritten open must land instead.
    shadow: PathBuf,
}
impl Drop for Second {
    /// Best-effort and infallible: this runs while a panic is already unwinding,
    /// so a failure here must not replace the assertion that is being reported.
    ///
    /// The escaped host file is removed rather than left as evidence, and the
    /// assertion message carries its bytes instead — a leaked file in `TMPDIR` is
    /// residue that accumulates across developer runs, while the bytes in the
    /// failure output are the part anybody reads.
    fn drop(&mut self) {
        // The two output paths this test is answerable for, and nothing else.
        // Both were proven absent before this value existed, so removing them
        // cannot remove somebody else's file.
        let _ = std::fs::remove_file(&self.host);
        let _ = std::fs::remove_file(&self.shadow);
        if let Some(directory) = &self.owned_directory {
            // `remove_dir`, never `remove_dir_all`: with the output above gone a
            // directory this test created is empty, and anything still in it is
            // something this test did not put there. The call refusing a
            // non-empty directory *is* the check.
            let _ = std::fs::remove_dir(directory);
        }
    }
}

/// Every process whose executable has the fixture's file name, by pid.
///
/// **Why a process scan rather than a handle.** `mt_spawn`'s tracee
/// `posix_spawn`s a child that the tracer has not attached yet — the return gate
/// has not fired — so no session, no watchdog and no `Drop` in the backend owns
/// it, and the harness never receives its pid either. It is created
/// `POSIX_SPAWN_START_SUSPENDED`, survives the tracee being killed, gets
/// reparented away from this process so `waitpid` cannot see it, and holds the
/// inherited descriptors 0/1/2 open until something kills it. Measured on every
/// `mt-spawn` run **while that case still failed inside the spawn's error
/// window**; both reviews of the slice that measured it reaped such children by
/// hand. It is not measured on every run now -- the case captures, so the window
/// is not entered -- but the leak is a property of that error window rather than
/// of the tripwire, it reproduces in release where the assertion is compiled
/// out, and it is filed separately. The reaper stays because any error between
/// the spawn's `svc` and `finish_return` still reaches it.
///
/// So the only way to own it is to notice it: snapshot before the run, snapshot
/// after, and kill the difference.
///
/// **The diff alone is not enough to make that safe, and it is worth being exact
/// about why.** It excludes processes that already existed when the before
/// snapshot was taken — it does *not* distinguish a child this run leaked from a
/// child some other test started afterwards. Both appear only in the "after" set.
/// What makes the difference attributable is `FIXTURE_LAUNCH`, which every
/// fixture entrypoint holds from before its snapshot until after this cleanup, so
/// no other launch in this binary can occur inside the window. The exclusivity is
/// the correctness argument; the diff is only the mechanism.
///
/// Matching is on the executable's file name because the tracer launches a
/// *resigned twin* out of its cache, at a path the harness does not know, which
/// keeps the vendor binary's name.
fn fixture_named_processes() -> Option<BTreeMap<i32, PathBuf>> {
    let name = Path::new(&std::env::var_os("UMBRA_TEST_FIXTURE_PATH")?)
        .file_name()?
        .to_owned();
    // **Units, because getting them wrong is not hypothetical — it shipped.** Both
    // of `proc_listallpids`' arguments and one of its results are counted
    // differently, and an earlier revision of this function divided the result by
    // `size_of::<i32>()` as if it were bytes:
    //
    //   * `buffersize` is in **bytes**;
    //   * the return is a **pid count** — libproc's wrapper divides the kernel's
    //     byte count by `sizeof(int)` before returning it.
    //
    // Measured on this host to settle it rather than reasoning from the header: the
    // null call answered 1094, the filled call answered 1075, the buffer held 1074
    // positive pids and `ps` saw 1077. Dividing again kept 268 — about a quarter —
    // so both snapshots were silently truncated and could disagree arbitrarily,
    // which is the reaper missing strays or diffing two inconsistent views.
    //
    // SAFETY, both calls: the documented two-call form. A null buffer with size 0
    // asks how many pids there are; the second call is handed a buffer and its true
    // length in bytes.
    const ATTEMPTS: usize = 4;
    let mut capacity = match unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) } {
        count if count > 0 => count as usize * 2,
        // Cannot enumerate, so cannot attribute anything. `None`, never an empty
        // map: an empty "before" would make every matching process look new.
        _ => return None,
    };
    for _ in 0..ATTEMPTS {
        let mut pids = vec![0i32; capacity];
        let size = (std::mem::size_of::<i32>() * pids.len()) as i32;
        let written =
            unsafe { libc::proc_listallpids(pids.as_mut_ptr() as *mut libc::c_void, size) };
        if written <= 0 {
            return None;
        }
        let written = written as usize;
        // A reply that exactly fills the buffer may have been cut off by it, and a
        // truncated snapshot is the dangerous kind of wrong: a process missing from
        // "before" but present in "after" is diffed as a stray and killed. Grow and
        // ask again rather than accept a list that might be short.
        if written >= pids.len() {
            capacity *= 2;
            continue;
        }
        // `min` with the buffer length as well, so a reply larger than the buffer
        // can never index past it even if the guard above is ever relaxed.
        pids.truncate(written.min(pids.len()));
        return Some(fixture_processes_named(&pids, &name));
    }
    // Never converged, so completeness is unproven. Refuse rather than guess.
    None
}

/// Resolve each pid's executable and keep the ones whose file name matches.
fn fixture_processes_named(pids: &[i32], name: &std::ffi::OsString) -> BTreeMap<i32, PathBuf> {
    let mut found = BTreeMap::new();
    for pid in pids.iter().copied().filter(|pid| *pid > 0) {
        let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: owned buffer with its true length; the call writes at most that
        // many bytes and reports how many. A process this test cannot inspect
        // answers <= 0 and is skipped.
        let bytes = unsafe {
            libc::proc_pidpath(
                pid,
                buffer.as_mut_ptr() as *mut libc::c_void,
                buffer.len() as u32,
            )
        };
        if bytes <= 0 {
            continue;
        }
        // `proc_pidpath` reports a **byte** length, unlike `proc_listallpids`
        // above, and it excludes the terminating NUL. Same convention as
        // `native.rs`'s own `image_path`.
        buffer.truncate(bytes as usize);
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(&buffer));
        if path.file_name() == Some(name.as_os_str()) {
            found.insert(pid, path);
        }
    }
    found
}

/// Run-scoped ownership of the fixture children nothing else owns.
///
/// Constructed before the traced run and dropped after it, including while a
/// panic unwinds. That path was once the only one that mattered: on `mt-spawn`
/// the tracer's `debug_assert!` fired *inside* `next_event`, so every statement
/// after the harness's own assertions was skipped. **That assertion no longer
/// fires** -- the tripwire is per thread now and the case captures -- so the
/// unwinding path is the ordinary failure path rather than the expected one, and
/// `Drop` is what keeps cleanup on it either way.
///
/// Correct only while `FIXTURE_LAUNCH` is held across the whole window — see
/// [`fixture_named_processes`] for why the snapshot diff does not stand on its own.
///
/// This fixes the **harness**, and only the harness. The leak it cleans up is a
/// property of the error window between the spawn's `svc` and `finish_return` --
/// any error reaching that window leaks, measured 10/10 including the release
/// runs where the assertion is compiled out — and that defect is filed
/// separately. Closing the multithreaded window did not close it: it is not a
/// property of the tripwire, which is why it survives a run in which nothing
/// trips. Reaping here does not close it either and must not be read as closing
/// it; what it closes is this test suite accumulating suspended processes across
/// repeated runs.
struct StrayFixtureChildren {
    case: String,
    /// `None` when the process list could not be enumerated completely, which
    /// disables reaping entirely — see `Drop`.
    before: Option<BTreeMap<i32, PathBuf>>,
}
impl Drop for StrayFixtureChildren {
    fn drop(&mut self) {
        // **Uncertainty means reap nothing.** A snapshot that could be incomplete
        // is worse than no snapshot: a process missing from `before` but present
        // now is indistinguishable from a stray, and killing it is the failure mode
        // this guard exists to avoid. Both sides must be known-complete.
        let (Some(before), Some(after)) = (self.before.as_ref(), fixture_named_processes()) else {
            eprintln!(
                "REAP SKIPPED {}: the process list could not be enumerated completely,                  so nothing was killed",
                self.case
            );
            return;
        };
        for (pid, path) in after {
            if before.contains_key(&pid) {
                continue;
            }
            // SIGKILL rather than SIGTERM: the child is held suspended before its
            // first instruction, so it has no handler and will never run one.
            // SAFETY: a pid this scan just observed; a stale pid answers ESRCH.
            let killed = unsafe { libc::kill(pid, libc::SIGKILL) } == 0;
            // Never silent. A reaped child is a defect of the run that produced
            // it, and the count is what the follow-up issue is about.
            eprintln!(
                "REAPED {}: stray fixture child pid {pid} ({}){}",
                self.case,
                path.display(),
                if killed { "" } else { " — kill failed" }
            );
        }
    }
}

/// Drive one multithreaded case and check both destinations.
///
/// `first` is asserted by `fixture_argv`, which owns that destination, the
/// host-absence check on it and the tracer event loop. `second` is asserted here.
/// Both differ in name and in bytes, so a rewrite that reached the wrong thread
/// shows up three ways: wrong content in a shadow file, a shadow file that is
/// not there at all, or bytes on the host under the unrewritten name.
///
/// **The journal is not an oracle for any of that.** `JournalRecord` carries no
/// task or thread field, so a cross-thread mix-up still journals
/// `Prepare`/`ObservedResult`/`Commit` triples that pair correctly by
/// `OperationId`. Tracee-visible entry names and bytes are the only witness,
/// which is the #121/#117 pattern.
///
/// `harness_verdict` is false and `CAPTURED` is printed here instead, after the
/// second destination has been checked too. A verdict printed while an assertion
/// is still outstanding is lesson 23's skip-as-pass wearing a different hat.
fn mt_fixture(case: &str, option: &str, first: &[u8], second: &[u8]) {
    let Some(root) = std::env::var_os("UMBRA_TEST_REDIRECT_ROOT")
        .filter(|_| std::env::var_os("UMBRA_TEST_FIXTURE_PATH").is_some())
    else {
        // `fixture_argv` owns the `SKIP` line and the `UMBRA_INTEGRATION_REQUIRED`
        // assertion that makes a skip fatal in CI; reach it rather than
        // re-deciding here what a missing environment means.
        return fixture_argv(case, first, false, |vendor, host| {
            vec![bytes(vendor), option.as_bytes().to_vec(), bytes(host)]
        });
    };
    // Declared first so it is dropped **last**, and acquired before *setup* rather
    // than just before the launch: the exclusive `create_dir` below is what proves
    // this test owns the directory, and a concurrent case observing or creating the
    // same path would make that proof worthless. One region covers setup, the
    // before-snapshot, the traced run and the stray cleanup. `fixture_argv_locked`
    // is called below rather than `fixture_argv` because taking this same lock
    // twice on one thread would deadlock.
    let _serial = fixture_launch_lock();
    let root = support::redirect_root(root);
    let directory = std::env::temp_dir().join(format!(
        "umbra-rust-fixture-{}-{case}-b",
        std::process::id()
    ));
    // `create_dir`, not `create_dir_all`: success means this test made the
    // directory and may remove it, `AlreadyExists` means something else owns it and
    // it must survive the run. Process ids are recycled, so a directory left by an
    // older binary at this path is a real possibility rather than a hypothetical.
    let owned_directory = match std::fs::create_dir(&directory) {
        Ok(()) => Some(directory.clone()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
        Err(e) => panic!("second destination directory {}: {e}", directory.display()),
    };
    let host = directory.join("output");
    let shadow = root.join(host.strip_prefix("/").unwrap());
    // Both checks precede the construction below, so cleanup is armed only for
    // paths just proven absent. A failure here leaves an empty directory behind
    // rather than deleting a file the test cannot account for.
    assert!(!host.exists(), "second host output already exists");
    assert!(!shadow.exists(), "second shadow output already exists");
    let extra = Second {
        owned_directory,
        host,
        shadow,
    };
    // Dropped in reverse declaration order after the run, and on an unwinding
    // panic too -- which is what happened on every run while these cases were
    // failing measurements, and is now the ordinary failure path: strays are
    // reaped first, then the destinations are cleared, then the lock is released.
    let _strays = StrayFixtureChildren {
        case: case.to_owned(),
        before: fixture_named_processes(),
    };
    let operand = bytes(&extra.host);
    fixture_argv_locked(case, first, false, |vendor, host| {
        vec![
            bytes(vendor),
            option.as_bytes().to_vec(),
            bytes(host),
            operand,
        ]
    });
    // Read before asserting: `Second::drop` removes this file, so the bytes have
    // to travel in the failure message rather than being left on disk.
    let escaped = std::fs::read(&extra.host).ok();
    assert!(
        escaped.is_none(),
        "MISSED {case}: the second thread's output reached the host at {}, holding {:?}",
        extra.host.display(),
        escaped.as_deref().map(String::from_utf8_lossy)
    );
    assert_eq!(
        std::fs::read(&extra.shadow).unwrap(),
        second,
        "MISSED {case}: second destination content"
    );
    eprintln!("CAPTURED {case}");
}

/// Two threads opening and writing distinct files inside one window, entirely on
/// the ungated `Delivery::Namespace` path.
///
/// **Measured against master (`e44d0db8`), three runs out of three:**
///
/// ```text
/// MISSED mt-write: the second thread's output reached the host at
/// /var/folders/.../umbra-rust-fixture-<pid>-mt-write-b/output
/// ```
///
/// In that measurement the host file held `two\n` and no shadow file was ever
/// created for it. The event stream named exactly one worker thread: the other
/// issued its `open`, `write` and `close` without producing a single
/// `SyscallEntry`. It was not misattributed, it was **not intercepted at all**,
/// so the rewrite never happened and the tracee's own path was what reached the
/// kernel.
///
/// **The paragraphs below describe the mechanism as it stood at that
/// measurement. It has since been closed; the description is kept because it is
/// what the case exists to hold shut.**
///
/// The mechanism was `Session::return_stop`, and it was not the single-slot
/// overwrite its comment then described. To let the stopped thread execute the
/// `svc` it sits on, `return_stop` *releases the entry breakpoint* --
/// `remove_breakpoint(pc)`, a `z0` -- plants the return gate at `pc + 4`, and
/// resumes. `install_breakpoint(pending.entry, ..)` in `finish_return` is what
/// puts it back. Between those two points the stub carries no breakpoint **for
/// the whole process**, because a debugserver `Z0` is per-process — and the
/// resume was then a bare `c`, which put **every** thread back on the road. A
/// sibling reaching the same stub inside that window walked straight through it.
///
/// **What closed it:** that resume is now `vCont;c:<tid>`, so only the trapping
/// thread runs and no sibling is left to reach the stub. The `z0`/`Z0` sequence
/// above is unchanged — only which threads run changed.
///
/// **Why this case and `mt_spawn` failed differently, in one sentence.** Both of
/// this case's threads call `open`, so they share *one stub at one address*, and
/// the `z0` window on that address un-armed it for the sibling -- an escape.
/// `mt_spawn`'s two threads use *different* stubs (`__posix_spawn` and
/// `__open_nocancel`), so neither un-armed the other and the collision landed on
/// the shared `pending` slot instead -- an assertion. That is why per-thread
/// slots were expected to close one and not the other; measured, the per-thread
/// resume closes both, and the slots are not what keeps `mt_spawn` green.
///
/// So making `Session::pending` and `Session::entry` per-thread does **not**
/// close this: the hole is in the shared breakpoint registry, not in the slot.
/// Closing it needs the entry site to stay armed while another thread could
/// reach it. Three shapes, not two: single-step the trapping thread over the
/// `svc`; hold the siblings stopped over the Mach task port this backend
/// already owns (`task_threads` + `thread_suspend`, no new RSP surface); or
/// per-thread RSP resume (`vCont`).
///
/// **That paragraph was a prediction when it was written, and it has now been
/// measured true.** The third shape was taken: `return_stop` resumes the
/// trapping thread alone with `vCont;c:<tid>` and the siblings stay stopped for
/// the whole of the window, so the stub cannot be reached while it is un-armed.
/// The discrimination is direct -- with the per-thread slots kept and *only* that
/// resume reverted to a bare `c`, this case fails again with the same escaped
/// `two\n` on the host, while `mt_spawn` still passes. The slots did not close
/// this one; the resume did.
///
/// **On failure the evidence is in the message, not on disk.** `Second::drop` runs
/// on the unwinding path and removes the escaped host file, plus the directory
/// holding it when this test created that directory; what survives is the
/// assertion's own text, which carries the bytes it found -- `holding
/// Some("two\n")`. That is the deliberate trade: a leaked file accumulates across
/// developer runs, while the failure output is the part anybody reads. Two earlier
/// revisions of this comment were wrong about this -- one describing the opposite
/// before the guard existed, one before the guard tracked what it owned.
#[test]
fn mt_write() {
    #[cfg(feature = "test-park-order")]
    if std::env::var_os("UMBRA_FORCE_DUPLICATE").is_some() {
        return MacosTraceBackend::qualify_duplicate_stop(|| {
            mt_fixture("mt-write", "--mt-write", b"one\n", b"two\n");
        });
    }
    mt_fixture("mt-write", "--mt-write", b"one\n", b"two\n")
}

/// A `posix_spawn` with an unrelated namespace call in flight on another thread:
/// the ungated `Delivery::Exec` path, which is where the audit measured Node and
/// Tokio's process creation.
///
/// **Measured against master (`e44d0db8`), three runs out of three:**
///
/// ```text
/// thread 'mt_spawn' panicked at crates/umbra-platform-macos/src/native.rs:571:9:
/// a second intercepted syscall entered while one was still in flight: this
/// session's pending entry breakpoint, return gate and exec candidate would all
/// be overwritten
/// ```
///
/// That was the `debug_assert!` `return_stop`'s comment planted for this arc,
/// reached exactly the way it predicted: the spawn's `ReturnKind::Spawn` was in
/// flight on one thread while the other's `open` return opened a second
/// transaction on the same slot. Being a `debug_assert!`, **the backend** took
/// the overwrite in a release build -- losing the spawn's gate, its entry
/// breakpoint, and the pid pointer the child would have been attached by.
///
/// **The run did not fail silently in release, though, and saying it did was
/// wrong.** For *this* case what ended it was the path decode refusing the
/// overwritten operand -- `Io during path: null or overflowing pointer` (`EFAULT`),
/// 5 of 5 enforced release runs. Measured: 10 enforced `umbra run` executions of
/// this case, 5 of them release, exited non-zero every time. **None of that is
/// reachable now, in either profile**: the slot is per thread and no second
/// transaction opens on it.
///
/// The supervisor also holds a second tripwire that ships -- `syscall_entry`
/// refuses a second entry for a thread whose operation is still awaiting its exit
/// (`umbra-supervisor/src/events.rs`, `operations: BTreeMap<ThreadId,
/// OperationId>`) with a real `Err(InvalidState)`, not an assertion -- and it is
/// keyed by thread, which said that layer already modelled per-thread operations
/// correctly while this backend's slots did not. **That asymmetry is gone**: this
/// backend's slots are keyed by thread too, which is what the arc that closed
/// these cases did. The observation is kept because the asymmetry was the
/// argument for closing it. **The supervisor guard is not what makes this case
/// non-silent**: it is a
/// contention-dependent race that fired in 0 of 10 runs of `mt_spawn`, and an
/// earlier revision of this comment wrongly leaned on it.
///
/// Unlike `mt_write`, this one *is* the slot -- and it is now closed twice over,
/// which the comment that predicted it did not foresee. Per-thread slots close
/// it: with the per-thread resume reverted to a bare `c`, this case still passes
/// while `mt_write` fails. **But so does the per-thread resume on its own**: with
/// every return window keyed back onto one shared slot -- the pre-#135 `pending`
/// -- and the per-thread resume left in place, this case also still passes, 3
/// runs of 3. The reason is that the resume removes the
/// interleaving the slot collision needed -- a thread inside a window is the only
/// thread running, so no sibling is left to open a second transaction, and the
/// tripwire below never gets the chance to fire.
///
/// So the per-thread `pending` is **not** what keeps this case green today, and a
/// reader looking for the guard that is should look at `return_stop`'s per-thread
/// resume. Only that half was reverted; `entry` stayed per-thread through the
/// probe, so nothing here claims anything about it. The slots are still what
/// makes the invariant expressible -- the
/// tripwire is per thread, `thread_index` resolves from them, and `Pending`
/// carries the thread its return is attributed to -- but this case does not
/// discriminate them, and saying it did would be the prediction this paragraph
/// replaced, made twice.
///
/// This case leaves the child exit to the harness. `mt_park_spawn` separately
/// checks a positive-PID wait through syscall 7 with a live sibling.
///
/// **One measured side effect, and the harness contains it.** The tripwire fired
/// after the `posix_spawn` syscall had already run, so the child existed, was
/// held by `POSIX_SPAWN_START_SUSPENDED`, and had not been attached to any session
/// yet -- nothing in the backend owned it, so neither `Session::drop` nor the
/// watchdog killed it, and it survived the panic still holding the inherited
/// descriptors 0/1/2. The tripwire no longer fires, but **any** error reaching
/// that window has the same effect, which is why the reaper stays.
///
/// `StrayFixtureChildren` reaps it: this test runs under a guard whose `Drop`
/// snapshots the fixture's processes before the run and kills whatever appeared
/// by the time it unwinds, printing a `REAPED` line naming the pid. What makes
/// "whatever appeared" attributable to *this* run is `FIXTURE_LAUNCH`, held across
/// the whole window so no other launch in this binary can occur inside it. So a
/// developer running this repeatedly no longer accumulates suspended processes or
/// keeps a captured pipe open.
///
/// **That fixes the harness and not the defect.** The leak is a property of
/// master's **error window**, not of the tripwire, and it is measured rather than
/// argued: under an enforced `umbra run` -- which does not go through this harness
/// at all -- the case leaked exactly one suspended orphan in 10 of 10 runs,
/// including the 5 release runs where the `debug_assert!` is compiled out and the
/// run instead fails on an unrelated `Io during path` refusal. Any error between
/// the spawn's `svc` and `finish_return` reaches it. Reaping here does not close
/// that, and a `REAPED` line is evidence of it rather than of its absence.
#[test]
fn mt_spawn() {
    mt_fixture("mt-spawn", "--mt-spawn", b"libc\n", b"two\n")
}

// ---------------------------------------------------------------------------
// dirfd-rename runs the same tracer through the real overlay transaction flow
// -- resolve, prepare, apply the rewrite, observe_result, commit -- instead of
// the prefix redirect the cases above use. A prefix redirect is not copy-up or
// whiteout semantics, so it cannot qualify a two-operand rename.
// ---------------------------------------------------------------------------
use std::sync::{Arc, Mutex};
use umbra_journal::Journal;
use umbra_overlay::{
    NamespaceResolver, NamespaceSession, Overlay, SessionConfig, StatEncoder, StorageBase,
};
use umbra_platform_macos::abi;
use umbra_storage::Storage;
use umbra_storage_local::LocalStorage;
use uuid::Uuid;

/// Logical roots the overlay-backed cases work under. These are namespace
/// paths, not host paths: nothing exists there on the host, so an operand the
/// tracer fails to rewrite lands somewhere absent and fails loudly instead of
/// quietly working.
const DIRFD_ROOT: &[u8] = b"/umbra-dirfd";
const SYMLINK_ROOT: &[u8] = b"/umbra-symlink";

/// Output-buffer address for the stat currently stopped at its entry. The
/// overlay's encoder contract carries logical metadata only, so the harness
/// binds the tracee's buffer alongside it.
#[derive(Clone, Default)]
struct StatBuffer(Arc<Mutex<Option<u64>>>);
/// Encodes overlay metadata into Darwin's `struct stat`. A logical symlink is
/// reported as a link with its target length, never as the placeholder object
/// the overlay stores for it.
struct DarwinStat(StatBuffer);
impl StatEncoder for DarwinStat {
    fn encode(
        &mut self,
        _context: &ProcessContext,
        _operation: &FsOp,
        stat: &BlobStat,
    ) -> Result<EmulatedResult> {
        let address = self.0 .0.lock().unwrap().take().ok_or_else(|| {
            UmbraError::new(
                ErrorKind::InvalidState,
                "stat encoder",
                "no bound output buffer",
            )
        })?;
        Ok(EmulatedResult {
            outcome: OperationOutcome::Success { return_value: 0 },
            memory_writes: vec![MemoryWrite {
                address,
                bytes: abi::encode_stat(stat)?,
            }],
        })
    }
}

/// Records every journal record: the overlay's Prepare/ObservedResult/Commit
/// ordering is evidence this test asserts, not noise to discard.
struct RecordingJournal {
    records: Arc<Mutex<Vec<JournalRecord>>>,
    run: RunId,
    epoch: LeaseEpoch,
}
impl Journal for RecordingJournal {
    fn open(&mut self, _: &JournalOpenRequest) -> Result<RecoveryState> {
        Ok(recovery(self.run))
    }
    fn append(&mut self, record: &JournalRecord) -> Result<Sequence> {
        let mut records = self.records.lock().unwrap();
        let sequence = Sequence(records.len() as u64 + 1);
        let mut record = record.clone();
        record.sequence = sequence;
        records.push(record);
        Ok(sequence)
    }
    fn flush(&mut self, sequence: Sequence) -> Result<DurableSequence> {
        Ok(DurableSequence {
            run_id: self.run,
            writer_epoch: self.epoch,
            sequence,
        })
    }
    fn replay(
        &mut self,
        after: Sequence,
    ) -> Result<Box<dyn Iterator<Item = Result<JournalRecord>> + Send + '_>> {
        let records = self
            .records
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.sequence.0 > after.0)
            .cloned()
            .map(Ok)
            .collect::<Vec<_>>();
        Ok(Box::new(records.into_iter()))
    }
    fn write_checkpoint(&mut self, checkpoint: &Checkpoint) -> Result<CheckpointId> {
        Ok(checkpoint.id)
    }
    fn close(&mut self) -> Result<()> {
        Ok(())
    }
}
fn recovery(run_id: RunId) -> RecoveryState {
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
fn request(run_id: RunId, epoch: Option<LeaseEpoch>) -> RequestContext {
    RequestContext {
        run_id,
        operation_id: OperationId(Uuid::new_v4()),
        idempotency_key: IdempotencyKey(Uuid::new_v4().to_string()),
        writer_epoch: epoch,
    }
}
fn open_run(dir: &Path) -> (LocalStorage, RunBinding, WriterLease) {
    let mut storage = LocalStorage::new(dir).unwrap();
    let run_id = RunId(Uuid::new_v4());
    let binding = storage
        .open_run(&OpenRunRequest {
            run_id,
            intent: OpenRunIntent::CreateNew,
            immutable_base: ImmutableBaseContract {
                identity: "umbra-dirfd-base".into(),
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
            writer_id: WriterId("umbra-dirfd".into()),
            takeover: TakeoverPolicy::Refuse,
        })
        .unwrap();
    (storage, binding, lease)
}
/// Every (anchor, path) pair an operation names, so the harness can tell the
/// case's own traffic from dyld and library startup reads.
fn operands(op: &FsOp) -> Vec<(DirRef, &BytePath)> {
    match op {
        FsOp::Open { dir, path, .. }
        | FsOp::Stat { dir, path, .. }
        | FsOp::Access { dir, path, .. }
        | FsOp::Unlink { dir, path, .. }
        | FsOp::ReadLink { dir, path }
        | FsOp::Mkdir { dir, path, .. }
        | FsOp::Chmod { dir, path, .. }
        | FsOp::Fchownat { dir, path, .. }
        // `SetTimes` carries exactly this shape and was missing, so
        // `case_traffic` answered `false` for it and the driver below resumed
        // the syscall **unrewritten** -- the kernel would have applied the times
        // to the host path, or Seatbelt refused, and either way the case would
        // have passed or failed for a reason that has nothing to do with the
        // overlay. Latent when it was introduced (no case issues `utimensat`)
        // and named rather than left to be discovered, because a harness that
        // silently stops mediating an operation class it appears to mediate is
        // worse than one that never claimed to.
        //
        // The wildcard below is what made it silent. It is kept, because the
        // descriptor-relative operations genuinely name no path operand and
        // adding them here would be wrong -- but every *path-carrying* variant
        // must be listed, and that is the rule a future `FsOp` addition has to
        // check against rather than a shape this match happens to have today.
        | FsOp::SetTimes { dir, path, .. } => vec![(*dir, path)],
        FsOp::Rename {
            from_dir,
            from,
            to_dir,
            to,
        } => vec![(*from_dir, from), (*to_dir, to)],
        FsOp::Link {
            from_dir,
            from,
            to_dir,
            to,
            ..
        } => vec![(*from_dir, from), (*to_dir, to)],
        FsOp::Symlink {
            link_dir,
            link_name,
            ..
        } => vec![(*link_dir, link_name)],
        _ => vec![],
    }
}
/// True when the operation belongs to the case rather than to startup traffic.
///
/// This harness binds an empty immutable base, so dyld and the shared cache
/// could not resolve through it; those reads are left pointing at the host,
/// unrewritten. Everything the case itself does is either under the logical
/// root or anchored on a descriptor this harness tracked.
fn case_traffic(op: &FsOp, root: &[u8], fds: &BTreeMap<TracedFd, FdState>) -> bool {
    operands(op).iter().any(|(dir, path)| {
        path.as_bytes().starts_with(root) || matches!(dir, DirRef::Fd(fd) if fds.contains_key(fd))
    })
}
/// Errno for a refused resolution. A refusal is a real syscall result for the
/// tracee, not a harness failure: this case deliberately looks up a name the
/// rename removed. Structured kinds are translated; anything else is a genuine
/// harness failure and stays loud.
fn denial(error: &UmbraError) -> Errno {
    error.errno.unwrap_or_else(|| match error.kind {
        ErrorKind::NotFound => Errno(2),
        ErrorKind::Denied => Errno(13),
        ErrorKind::AlreadyExists => Errno(17),
        ErrorKind::InvalidPath => Errno(22),
        // Loop exhaustion is a distinct kind precisely so this mapping does
        // not have to read an error message. ELOOP is 62 on Darwin.
        ErrorKind::SymlinkLoop => Errno(62),
        _ => panic!("MISSED dirfd-rename: {error:?}"),
    })
}
/// Absolute logical path of an operand, for descriptor bookkeeping.
fn logical(dir: DirRef, path: &BytePath, fds: &BTreeMap<TracedFd, FdState>) -> BytePath {
    if path.is_absolute() {
        return path.clone();
    }
    let anchor = match dir {
        DirRef::Fd(fd) => fds[&fd].logical_path.clone().unwrap(),
        DirRef::Cwd => panic!("relative cwd anchor is not used by this case"),
    };
    let mut bytes = anchor.as_bytes().to_vec();
    bytes.push(b'/');
    bytes.extend(path.as_bytes());
    BytePath::new(bytes).unwrap()
}

/// Drives one fixture case through the real overlay transaction flow --
/// `resolve` -> `prepare` -> apply the rewrite or the emulated result ->
/// `observe_result` -> `commit`/`abort` -- against a real local storage shadow,
/// an approved empty immutable base and a recording journal. A prefix redirect
/// is not copy-up or whiteout semantics, so it cannot qualify these cases.
///
/// dyld and library startup reads are left pointing at the host, unrewritten:
/// the bound base is empty, so the tracee could not otherwise start. That
/// carve-out is a property of this harness, not of the tracer.
fn overlay_fixture(
    case: &str,
    option: &str,
    root: &[u8],
    verify: impl FnOnce(&mut Overlay, &ProcessContext, &[JournalRecord], &Path, &[FsOp]),
) {
    let (Some(fixture), Some(_)) = (
        std::env::var_os("UMBRA_TEST_FIXTURE_PATH"),
        std::env::var_os("UMBRA_TEST_REDIRECT_ROOT"),
    ) else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT"
        );
        eprintln!("SKIP {case}: set UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT");
        return;
    };
    // This entrypoint launches a tracee too, so it belongs inside the same
    // serialized region -- otherwise a concurrent `mt_fixture` would see this
    // case's child appear after its before-snapshot and reap it.
    let _serial = fixture_launch_lock();
    let fixture = PathBuf::from(fixture);
    let host_root = Path::new(std::ffi::OsStr::from_bytes(root));
    assert!(
        !host_root.exists(),
        "the logical root must not exist on the host"
    );

    let base_dir = tempfile::tempdir().unwrap();
    let shadow_dir = tempfile::tempdir().unwrap();
    let (mut base_storage, base_binding, base_lease) = open_run(base_dir.path());
    let base_root = PathBuf::from(std::ffi::OsStr::from_bytes(
        base_binding.root.physical_path.as_ref().unwrap().as_bytes(),
    ));
    base_storage.release_writer(&base_lease).unwrap();
    let base = StorageBase::new(
        Box::new(base_storage),
        base_binding.clone(),
        request(base_binding.run_id, None),
    )
    .unwrap();
    let (shadow, binding, lease) = open_run(shadow_dir.path());
    let records = Arc::new(Mutex::new(Vec::new()));
    let journal = RecordingJournal {
        records: records.clone(),
        run: binding.run_id,
        epoch: lease.epoch,
    };
    let control_root = PathBuf::from(std::ffi::OsStr::from_bytes(
        binding.control.physical_path.as_ref().unwrap().as_bytes(),
    ));
    let config = SessionConfig {
        context: request(binding.run_id, Some(lease.epoch)),
        recovery: recovery(binding.run_id),
        binding,
        lease,
    };
    let mut overlay = Overlay::new(Box::new(shadow), Box::new(journal));
    overlay.bind(config, Box::new(base)).unwrap();
    let stat_buffer = StatBuffer::default();
    overlay
        .set_stat_encoder(Box::new(DarwinStat(stat_buffer.clone())))
        .unwrap();

    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(25_000),
        ..Options::default()
    });
    let handle = tracer
        .launch_experimental(LaunchSpec {
            executable: byte_path(&fixture),
            argv: vec![bytes(&fixture), option.as_bytes().to_vec(), root.to_vec()],
            environment: vec![],
            sandbox: SandboxRequirement::UnsandboxedExperiment,
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                // Not a routed launch: no interposer, no descriptor fence.
                interpose: false,
                descriptor_limit: None,
            },
        })
        .unwrap();
    let mut process = ProcessContext {
        task: TaskId(TaskIdentity {
            native_id: 0,
            generation: 0,
        }),
        parent: None,
        architecture: Architecture::Aarch64,
        abi: "darwin-arm64-abi-v1".into(),
        exec_generation: 0,
        root: byte_path(Path::new("/")),
        cwd: byte_path(&std::env::current_dir().unwrap()),
        fds: BTreeMap::new(),
    };
    let mut pending: Option<(PreparedAction, FsOp)> = None;
    let mut observed = Vec::new();
    let mut live = 1;
    while live > 0 {
        let event = tracer.next_event().unwrap();
        let resume = match event {
            TraceEvent::ThreadStarted { task, thread } => {
                process.task = task;
                Some(thread)
            }
            TraceEvent::SyscallEntry {
                task,
                thread,
                mut registers,
            } => {
                let op = DarwinArm64Abi
                    .decode_entry(&registers, &mut Memory(&mut tracer, task))
                    .unwrap();
                match op {
                    Some(op) if case_traffic(&op, root, &process.fds) => {
                        eprintln!("{case}: {op:?}");
                        observed.push(op.clone());
                        // The overlay owns logical metadata, so the tracee's
                        // own output buffers are bound here, from the stopped
                        // call's registers, before resolution consumes them.
                        match &op {
                            FsOp::ReadLink { .. } => {
                                let (address, len) = abi::readlink_buffer(&registers).unwrap();
                                overlay.set_readlink_buffer(address, len).unwrap();
                            }
                            FsOp::Stat { .. } => {
                                *stat_buffer.0.lock().unwrap() =
                                    Some(abi::stat_buffer(&registers).unwrap());
                            }
                            _ => {}
                        }
                        let action = match overlay.resolve(&process, &op) {
                            Ok(action) => action,
                            Err(refused) => {
                                // A truly-absent, non-mutating NotFound is not a
                                // refusal the overlay owns: with the host as base
                                // the kernel produces the same ENOENT, so the
                                // supervisor resumes the tracee's own unrewritten
                                // syscall (events.rs, gated on `!mutation`) instead
                                // of emulating. Model that gate here so the two
                                // NotFound shapes stay distinct: a regression that
                                // turned genuine absence into an emulated denial
                                // would change this path rather than be masked by
                                // the harness emulating the same errno, and a
                                // whiteout-hidden path already arrives above as
                                // `Deny`, not here.
                                //
                                // The `!mutation` gate is load-bearing: resuming a
                                // *mutating* NotFound unrewritten would run the real
                                // syscall against the host path — an `O_CREAT` open
                                // could create a file under `host_root` and trip the
                                // end-of-run "touched the host" invariant — so a
                                // mutating NotFound, and every non-NotFound refusal,
                                // is still emulated as a denial via `denial()`.
                                let mutation = matches!(
                                    umbra_overlay::dispatch(&op),
                                    umbra_overlay::Dispatch::Materialise
                                        | umbra_overlay::Dispatch::Whiteout
                                );
                                if refused.kind == ErrorKind::NotFound && !mutation {
                                    tracer
                                        .resume(ResumeCommand {
                                            thread,
                                            mode: ResumeMode::Syscall,
                                            signal: None,
                                        })
                                        .unwrap();
                                    continue;
                                }
                                let result = EmulatedResult {
                                    outcome: OperationOutcome::Failure(denial(&refused)),
                                    memory_writes: vec![],
                                };
                                DarwinArm64Abi
                                    .emulate_result(&mut registers, &result)
                                    .unwrap();
                                tracer.set_registers(thread, &registers).unwrap();
                                tracer
                                    .resume(ResumeCommand {
                                        thread,
                                        mode: ResumeMode::Syscall,
                                        signal: None,
                                    })
                                    .unwrap();
                                continue;
                            }
                        };
                        // A denial mints no operation: the overlay returns it
                        // before planning (`self.planned` stays `None`), so
                        // `prepare` would refuse with "resolve must precede
                        // prepare". Mirror the supervisor
                        // (crates/umbra-supervisor/src/events.rs) and answer the
                        // tracee directly — emulate the errno, install the
                        // registers, resume, mint no operation. A whiteout-hidden
                        // path (e.g. dirfd_rename looking up the removed name)
                        // now arrives here as `Deny`; genuinely-absent and
                        // non-NotFound refusals still arrive as `Err` above.
                        if let ResolvedAction::Deny(errno) = action {
                            let result = EmulatedResult {
                                outcome: OperationOutcome::Failure(errno),
                                memory_writes: vec![],
                            };
                            DarwinArm64Abi
                                .emulate_result(&mut registers, &result)
                                .unwrap();
                            tracer.set_registers(thread, &registers).unwrap();
                            tracer
                                .resume(ResumeCommand {
                                    thread,
                                    mode: ResumeMode::Syscall,
                                    signal: None,
                                })
                                .unwrap();
                            continue;
                        }
                        let prepared = overlay
                            .prepare(OperationId(Uuid::new_v4()), &action)
                            .unwrap();
                        // Emulated results never reach the kernel: the tracer
                        // steps the PC past the `svc` and synthesises the exit,
                        // so the same transaction bookkeeping still applies.
                        let physical = match &prepared.action {
                            ResolvedAction::Rewrite(physical) => physical,
                            ResolvedAction::Emulate(result) => {
                                for write in &result.memory_writes {
                                    tracer
                                        .write_memory(task, write.address, &write.bytes)
                                        .unwrap();
                                }
                                DarwinArm64Abi
                                    .emulate_result(&mut registers, result)
                                    .unwrap();
                                tracer.set_registers(thread, &registers).unwrap();
                                pending = Some((prepared, op));
                                tracer
                                    .resume(ResumeCommand {
                                        thread,
                                        mode: ResumeMode::Syscall,
                                        signal: None,
                                    })
                                    .unwrap();
                                continue;
                            }
                            other => panic!("MISSED {case}: {other:?}"),
                        };
                        let plan = tracer.prepare_physical(thread, physical.clone()).unwrap();
                        // Any two-operand syscall must rewrite both endpoints
                        // into separate buffers; one rewritten endpoint would
                        // mutate outside the shadow.
                        if plan.arguments.len() == 2 {
                            let slots = plan.arguments.iter().map(|a| a.index).collect::<Vec<_>>();
                            assert_eq!(
                                slots,
                                vec![1, 3],
                                "MISSED {case}: two-operand rewrite must use x1 and x3"
                            );
                            assert_ne!(
                                plan.arguments[0].value, plan.arguments[1].value,
                                "MISSED {case}: operands share a scratch buffer"
                            );
                            assert_eq!(plan.memory_writes.len(), 2);
                            for write in &plan.memory_writes {
                                assert!(
                                    write.bytes.starts_with(b"/") && write.bytes.ends_with(&[0]),
                                    "MISSED {case}: operand is not an absolute C string"
                                );
                            }
                        }
                        for write in &plan.memory_writes {
                            tracer
                                .write_memory(task, write.address, &write.bytes)
                                .unwrap();
                        }
                        DarwinArm64Abi.apply_rewrite(&mut registers, &plan).unwrap();
                        tracer.set_registers(thread, &registers).unwrap();
                        pending = Some((prepared, op));
                    }
                    // Startup traffic: left pointing at the host, unrewritten.
                    _ => {}
                }
                Some(thread)
            }
            TraceEvent::SyscallExit {
                thread, outcome, ..
            } => {
                if let Some((prepared, op)) = pending.take() {
                    overlay
                        .observe_result(prepared.operation_id, &outcome)
                        .unwrap();
                    match &outcome {
                        OperationOutcome::Success { return_value } => {
                            overlay.commit(prepared.operation_id).unwrap();
                            if let FsOp::Open {
                                dir, path, flags, ..
                            } = &op
                            {
                                if flags.directory {
                                    let path = logical(*dir, path, &process.fds);
                                    let anchored = overlay
                                        .resolve_path(&process, DirRef::Cwd, &path, false)
                                        .unwrap();
                                    let stat = overlay.stat(&anchored, true).unwrap();
                                    process.fds.insert(
                                        TracedFd(*return_value as i32),
                                        FdState {
                                            filesystem: None,
                                            object: stat.object_id,
                                            logical_path: Some(path),
                                            directory: true,
                                            flags: *flags,
                                            offset: 0,
                                        },
                                    );
                                }
                            }
                        }
                        OperationOutcome::Failure(errno) => {
                            // A refused lookup is a real outcome for this case:
                            // the fixture proves the renamed-away source is gone.
                            overlay
                                .abort(
                                    prepared.operation_id,
                                    &AbortReason::Failed(UmbraError::new(
                                        ErrorKind::NotFound,
                                        "dirfd-rename",
                                        format!("errno {}", errno.0),
                                    )),
                                )
                                .unwrap();
                        }
                    }
                }
                Some(thread)
            }
            TraceEvent::Exec { thread, .. } => Some(thread),
            TraceEvent::Exit { status, .. } => {
                assert_eq!(status, ExitStatus::Code(0));
                live -= 1;
                None
            }
            other => panic!("unexpected event {other:?}"),
        };
        if let Some(thread) = resume {
            tracer
                .resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                })
                .unwrap();
        }
    }
    tracer
        .terminate(handle, TerminationPolicy::Immediate)
        .unwrap();

    verify(
        &mut overlay,
        &process,
        &records.lock().unwrap(),
        &control_root,
        &observed,
    );
    assert!(
        !host_root.exists(),
        "MISSED {case}: the case touched the host"
    );
    assert_eq!(
        std::fs::read_dir(&base_root).unwrap().count(),
        0,
        "MISSED {case}: the immutable base changed"
    );
}

/// `renameat` across two directory descriptors, resolved and executed through
/// the overlay. Both path operands must be rewritten to distinct scratch
/// buffers holding shadow paths; the dirfd registers stay as the tracee set
/// them, because a qualified physical path is absolute and the kernel ignores
/// the anchor for an absolute path. The fixture prints `CAPTURED dirfd-rename`
/// once its own end-to-end reads agree.
#[test]
fn dirfd_rename() {
    overlay_fixture(
        "dirfd-rename",
        "--dirfd-rename",
        DIRFD_ROOT,
        |overlay, process, records, _control, observed| {
            assert_eq!(
                observed
                    .iter()
                    .filter(|op| matches!(op, FsOp::Rename { .. }))
                    .count(),
                2,
                "MISSED dirfd-rename: both rename legs must run"
            );
            let destination = BytePath::new([DIRFD_ROOT, b"/db/c"].concat()).unwrap();
            let anchored = overlay
                .resolve_path(process, DirRef::Cwd, &destination, false)
                .unwrap();
            let stat = overlay.stat(&anchored, true).unwrap();
            assert_eq!(stat.kind, ObjectKind::File);
            assert_eq!(stat.len, 6, "MISSED dirfd-rename: destination bytes");
            let source = BytePath::new([DIRFD_ROOT, b"/da/a"].concat()).unwrap();
            let absent = overlay
                .resolve_path(process, DirRef::Cwd, &source, false)
                .and_then(|p| overlay.stat(&p, true));
            assert!(
                absent.is_err(),
                "MISSED dirfd-rename: renamed source is still visible"
            );
            assert!(
                records.windows(3).any(|w| matches!(
                    w[0].payload,
                    JournalPayload::Prepare {
                        intent: JournalIntent::Rename { .. }
                    }
                ) && matches!(
                    w[1].payload,
                    JournalPayload::ObservedResult { .. }
                ) && matches!(w[2].payload, JournalPayload::Commit)),
                "MISSED dirfd-rename: no journaled rename transaction"
            );
        },
    )
}

/// Logical symlinks end to end: `symlink`/`symlinkat` create control metadata
/// rather than a filesystem symlink, `readlink`/`readlinkat` are answered from
/// that metadata with exact bytes and no NUL, a no-follow stat reports a link
/// rather than the stored placeholder, and a two-link loop exhausts the
/// expansion bound as ELOOP. The fixture prints `CAPTURED symlink-cycle` once
/// all of that agrees from inside the tracee.
#[test]
fn symlink_cycle() {
    overlay_fixture(
        "symlink-cycle",
        "--symlink-cycle",
        SYMLINK_ROOT,
        |_overlay, _process, records, control, observed| {
            let kinds =
                |mut f: Box<dyn FnMut(&FsOp) -> bool>| observed.iter().filter(|op| f(op)).count();
            // symlink(57) and symlinkat(474); readlink(58) and readlinkat(473).
            assert_eq!(
                kinds(Box::new(|op| matches!(op, FsOp::Symlink { .. }))),
                5,
                "MISSED symlink-cycle: both create forms must run"
            );
            assert_eq!(
                kinds(Box::new(|op| matches!(op, FsOp::ReadLink { .. }))),
                3,
                "MISSED symlink-cycle: both read forms must run"
            );
            assert_eq!(
                kinds(Box::new(|op| matches!(
                    op,
                    FsOp::Stat { follow: false, .. }
                ))),
                1,
                "MISSED symlink-cycle: the no-follow stat must run"
            );
            // Target metadata holds literal tracee-visible bytes. A
            // physicalized target would name the temporary shadow root, which
            // is not in this set; the absolute one is a logical path.
            let mut stored = std::fs::read_dir(control.join("symlinks/targets"))
                .unwrap()
                .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
                .collect::<Vec<_>>();
            stored.sort();
            let mut expected = vec![
                b"data-\xff".to_vec(),
                b"data".to_vec(),
                [SYMLINK_ROOT, b"/sl/data"].concat(),
                b"loop1".to_vec(),
                b"loop2".to_vec(),
            ];
            expected.sort();
            assert_eq!(
                stored, expected,
                "MISSED symlink-cycle: stored targets are not the literal bytes"
            );
            assert!(
                records.windows(3).any(|w| matches!(
                    w[0].payload,
                    JournalPayload::Prepare {
                        intent: JournalIntent::Symlink { .. }
                    }
                ) && matches!(
                    w[1].payload,
                    JournalPayload::ObservedResult { .. }
                ) && matches!(w[2].payload, JournalPayload::Commit)),
                "MISSED symlink-cycle: no journaled symlink transaction"
            );
        },
    )
}

// ---- #186 ordered teardown: timeout-path acceptance (cause-gate ruling R3.7) ----
//
// Normal refusals never take the timeout path, so they cannot validate it. These
// tests drive it on purpose: a tracer that never answers RSP `k` (stopped), and a
// tracer that is already dead. A third test pins the ordinary path's order.
//
// **Each body runs in a child of this test binary that leads a fresh session.**
// That is a non-exposed context wherever this suite runs, including the
// self-hosted runner, whose jobs live in launchd's session. The timeout path in
// an exposed context is the documented residual; it is not asserted here.

/// Re-run this one test in a child that leads a fresh session, and pass only
/// if the child passes. In the child, `UMBRA_TEARDOWN_CHILD` is set and `body`
/// runs instead.
fn in_fresh_session(test: &str, body: impl FnOnce()) {
    if std::env::var_os("UMBRA_TEARDOWN_CHILD").is_some() {
        body();
        return;
    }
    use std::os::unix::process::CommandExt;
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("UMBRA_TEARDOWN_CHILD", "1");
    // SAFETY: only async-signal-safe libc between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = command.output().expect("re-run in a fresh session");
    let stdout = String::from_utf8_lossy(&output.stdout);
    eprintln!("{stdout}{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "fresh-session child failed");
    assert!(
        stdout.contains("1 passed"),
        "the fresh-session child did not run {test}"
    );
}

/// Launch the fixture and stop at the attached, held root: the same state a
/// refusal leaves the tracee in. `None` (skip) without the fixture variables.
fn teardown_launch(case: &str) -> Option<(MacosTraceBackend, ProcessHandle, i32, i32)> {
    teardown_launch_with(case, |host| vec![b"open_libc".to_vec(), bytes(host)])
}

/// [`teardown_launch`] with the fixture arguments after argv[0] chosen by the
/// caller (given the case's host directory).
fn teardown_launch_with(
    case: &str,
    arguments: impl FnOnce(&Path) -> Vec<Vec<u8>>,
) -> Option<(MacosTraceBackend, ProcessHandle, i32, i32)> {
    let Some(fixture) = std::env::var_os("UMBRA_TEST_FIXTURE_PATH") else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH"
        );
        eprintln!("SKIP {case}: set UMBRA_TEST_FIXTURE_PATH");
        return None;
    };
    let fixture = PathBuf::from(fixture);
    let host = std::env::temp_dir().join(format!("umbra-teardown-{}-{case}", std::process::id()));
    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(25_000),
        ..Options::default()
    });
    let process = tracer
        .launch_experimental(LaunchSpec {
            executable: byte_path(&fixture),
            argv: std::iter::once(bytes(&fixture))
                .chain(arguments(&host))
                .collect(),
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::UnsandboxedExperiment,
        })
        .unwrap();
    let tracers = tracer.tracer_pids();
    assert_eq!(tracers.len(), 1, "one session, one tracer");
    Some((tracer, process, process.0 .0.native_id as i32, tracers[0]))
}

/// True once nothing is left at `pid`, not even a zombie: `kill(pid, 0)`
/// succeeds on a zombie and fails with ESRCH only once it is reaped.
fn gone(pid: i32) -> bool {
    // SAFETY: signal 0 delivers nothing.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

/// Where `pid` is now, for the record only (never asserted): its parent and
/// `p_stat`, or that nothing is left.
fn where_now(pid: i32) -> String {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        )
    };
    if got == size {
        format!("ppid={} p_stat={}", info.pbi_ppid, info.pbi_status)
    } else {
        "gone".into()
    }
}

/// The tracee's end state as `terminate` returns, read the way the barrier's
/// `lookup` reads it.
#[derive(Debug, PartialEq, Eq)]
enum EndState {
    /// ESRCH, a zombie still carrying the attach-time start identity, or a
    /// different process at the pid.
    PastExit,
    /// The attached process, not a zombie.
    Live,
    /// Any other lookup failure, a short record, or a process found with no
    /// attach identity to compare, which the barrier also leaves unconfirmed,
    /// zombie or not: evidence of neither.
    Unreadable(String),
}

fn end_state(pid: i32, identity: Option<(u64, u64)>) -> EndState {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is a writable buffer of exactly `size` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            1,
            &mut info as *mut _ as *mut libc::c_void,
            size,
        )
    };
    if got != size {
        let error = std::io::Error::last_os_error();
        return if got <= 0 && error.raw_os_error() == Some(libc::ESRCH) {
            EndState::PastExit
        } else if got <= 0 {
            EndState::Unreadable(error.to_string())
        } else {
            EndState::Unreadable(format!("short record: {got} of {size} bytes"))
        };
    }
    let start = (info.pbi_start_tvsec, info.pbi_start_tvusec);
    match identity {
        None => EndState::Unreadable("no attach identity".into()),
        Some(attached) if attached != start => EndState::PastExit,
        Some(_) if info.pbi_status == libc::SZOMB => EndState::PastExit,
        Some(_) => EndState::Live,
    }
}

/// The post-kill result must match the tracee's end state (C2-N1). A confirmed
/// result with the tracee still live is a false positive, and an unconfirmed
/// one with the tracee past its exit means the barrier missed a provable state.
/// The end state is read as `terminate` returns, after a post-kill barrier
/// that polls the whole 250 ms reap window; a released tracee was measured as a
/// zombie within 5 ms, so a tracee still live then is held, not mid-exit.
/// An end state the test cannot read fails the test: it is evidence for
/// neither outcome.
fn assert_outcome_matches_end_state(outcome: &str, end: &EndState) {
    match (outcome, end) {
        ("confirmed after tracer kill", EndState::PastExit)
        | ("still unconfirmed", EndState::Live) => {}
        _ => panic!("post-kill outcome {outcome:?} with tracee end state {end:?}"),
    }
}

/// No child of this process remains, live or zombie: nothing F1 owns leaked.
fn no_children_left() -> bool {
    // SAFETY: WNOHANG never blocks; the status pointer may be null.
    let rc = unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) };
    rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD)
}

fn step_index(report: &TeardownReport, wanted: impl Fn(&TeardownStep) -> bool) -> Option<usize> {
    report.steps.iter().position(wanted)
}

/// The ordinary path: `k`, a confirmed barrier, and only then the tracer kill.
/// No warning, nothing left behind, and `terminate` succeeds.
#[test]
fn teardown_confirms_exit_before_killing_tracer() {
    in_fresh_session("teardown_confirms_exit_before_killing_tracer", || {
        let since = zombies::now();
        let _serial = fixture_launch_lock();
        let Some((mut tracer, process, tracee, debugserver)) = teardown_launch("confirm") else {
            return;
        };
        tracer
            .terminate(process, TerminationPolicy::Immediate)
            .expect("ordinary teardown confirms the exit");
        let report = tracer.teardown_reports().last().unwrap().clone();
        eprintln!("teardown report: {report:?}");
        assert_eq!(report.pid, tracee);
        assert_eq!(report.tracer, debugserver);
        assert!(report.identity.is_some(), "identity read at attach");
        assert!(!report.timed_out);
        let confirmed = step_index(&report, |s| {
            matches!(s, TeardownStep::Barrier(BarrierReading::Confirmed(_)))
        })
        .expect("confirmed barrier");
        let killed = step_index(&report, |s| *s == TeardownStep::TracerKilled).unwrap();
        assert_eq!(
            step_index(&report, |s| *s == TeardownStep::KillSent),
            Some(0)
        );
        assert!(confirmed < killed, "the tracer died before the barrier");
        assert!(step_index(&report, |s| matches!(s, TeardownStep::Warning(_))).is_none());
        assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
        assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
        assert!(gone(tracee) && gone(debugserver));
        assert!(no_children_left());
        assert_no_launchd_zombie(since, &[(tracee, report.identity)]);
    });
}

/// Signals come to the program while its second thread stands at a stop (#633). A parent
/// whose children were ended first gets a `SIGCHLD` in this way. debugserver's `k` alone
/// never ended such a program: the barrier timed out, and after the tracer kill the
/// program stayed with launchd as a zombie.
fn teardown_with_waiting_signals(case: &str, signals: &[i32]) {
    let since = zombies::now();
    let _serial = fixture_launch_lock();
    let Some((mut tracer, process, tracee, debugserver)) =
        teardown_launch_with(case, |host| vec![b"--signal-threads".to_vec(), bytes(host)])
    else {
        return;
    };
    let bound = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut first = None;
    loop {
        assert!(
            std::time::Instant::now() < bound,
            "{case}: the worker made no call within 10 s"
        );
        let poll = tracer
            .poll_event(std::time::Duration::from_millis(100))
            .unwrap();
        let thread = match poll {
            umbra_platform::EventPoll::Idle => continue,
            umbra_platform::EventPoll::Event(TraceEvent::SyscallEntry { thread, .. })
                if first.is_some_and(|main| main != thread) =>
            {
                break;
            }
            umbra_platform::EventPoll::Event(
                TraceEvent::ThreadStarted { thread, .. }
                | TraceEvent::SyscallEntry { thread, .. }
                | TraceEvent::SyscallExit { thread, .. }
                | TraceEvent::Exec { thread, .. },
            ) => thread,
            other => panic!("unexpected event before the worker's call: {other:?}"),
        };
        first.get_or_insert(thread);
        tracer
            .resume(ResumeCommand {
                thread,
                mode: ResumeMode::Syscall,
                signal: None,
            })
            .unwrap();
    }
    for signal in signals {
        // SAFETY: plain libSystem call on this test's own stopped program.
        assert_eq!(unsafe { libc::kill(tracee, *signal) }, 0);
    }
    let result = tracer.terminate(process, TerminationPolicy::Immediate);
    let report = tracer.teardown_reports().last().unwrap().clone();
    eprintln!("teardown report: {report:?}");
    assert!(!report.timed_out, "the program did not end: {report:?}");
    result.expect("the teardown confirms the exit");
    assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
    // Every reply but the program's end is a stop with a signal. An error is none, and fails here.
    let mut reported = Vec::new();
    for step in &report.steps {
        let TeardownStep::Reply(r) = step else {
            continue;
        };
        if r.starts_with(['X', 'W']) {
            continue;
        }
        let number = r.strip_prefix(['T', 'S']).and_then(|r| r.get(..2));
        let number = number.and_then(|n| i32::from_str_radix(n, 16).ok());
        reported.push(number.unwrap_or_else(|| panic!("{r:?} is no stop: {report:?}")));
    }
    let mut expected = signals.to_vec();
    reported.sort_unstable();
    expected.sort_unstable();
    assert_eq!(
        reported, expected,
        "each waiting signal is reported once: {report:?}"
    );
    assert!(gone(tracee) && gone(debugserver));
    assert!(no_children_left());
    assert_no_launchd_zombie(since, &[(tracee, report.identity)]);
}

#[test]
fn teardown_takes_a_waiting_sigchld_first() {
    in_fresh_session("teardown_takes_a_waiting_sigchld_first", || {
        teardown_with_waiting_signals("sigchld", &[libc::SIGCHLD]);
    });
}

#[test]
fn teardown_takes_two_waiting_signals_first() {
    in_fresh_session("teardown_takes_two_waiting_signals_first", || {
        teardown_with_waiting_signals("two", &[libc::SIGCHLD, libc::SIGUSR1]);
    });
}

/// A tracer that is stopped when the teardown begins (#205 OD4 re-pin).
///
/// Before #205 this was the timeout path: the stopped debugserver never answered
/// `k`, the warning went out after the bound, and the tracer was killed while its
/// tracee was held at a breakpoint. The kernel then handed the tracee to launchd
/// as a zombie nobody collects (step 1 of #205 found two such zombies from this
/// test's crate-wide runs). The platform now continues its own debugserver before
/// `k`, so the stopped tracer answers, the barrier confirms before the tracer
/// kill, and nothing is left. The timeout path's own coverage is the dead-tracer
/// test below.
#[test]
fn teardown_times_out_on_unresponsive_tracer() {
    in_fresh_session("teardown_times_out_on_unresponsive_tracer", || {
        let since = zombies::now();
        let _serial = fixture_launch_lock();
        let Some((mut tracer, process, tracee, debugserver)) = teardown_launch("unresponsive")
        else {
            return;
        };
        let mut status = 0;
        // SAFETY: plain libSystem calls on our own child.
        unsafe {
            assert_eq!(libc::kill(debugserver, libc::SIGSTOP), 0);
            assert_eq!(
                libc::waitpid(debugserver, &mut status, libc::WUNTRACED),
                debugserver
            );
        }
        assert!(libc::WIFSTOPPED(status), "tracer did not stop");
        let started = std::time::Instant::now();
        let result = tracer.terminate(process, TerminationPolicy::Immediate);
        let elapsed = started.elapsed();
        let report = tracer.teardown_reports().last().unwrap().clone();
        eprintln!("teardown report ({elapsed:?}): {report:?}");
        eprintln!("tracee {tracee}: now {}", where_now(tracee));
        result.expect("a stopped tracer is continued, and its teardown confirms");
        assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
        let continued = step_index(&report, |s| *s == TeardownStep::TracerContinued)
            .expect("the stopped tracer was continued");
        let confirmed = step_index(&report, |s| {
            matches!(s, TeardownStep::Barrier(BarrierReading::Confirmed(_)))
        })
        .expect("confirmed barrier");
        let killed = step_index(&report, |s| *s == TeardownStep::TracerKilled).unwrap();
        assert!(
            continued < confirmed && confirmed < killed,
            "continue, then the confirmed barrier, then the tracer kill"
        );
        assert!(step_index(&report, |s| matches!(s, TeardownStep::Warning(_))).is_none());
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "teardown took {elapsed:?}: the bound was reached"
        );
        assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
        assert!(report.steps.contains(&TeardownStep::TraceeReaped(true)));
        assert!(gone(debugserver), "tracer left behind");
        assert!(gone(tracee), "tracee left behind");
        assert!(no_children_left(), "a child of this process leaked");
        assert_no_launchd_zombie(since, &[(tracee, report.identity)]);
    });
}

/// A tracer that is already dead: the closed connection is seen at once, so the
/// timeout path is taken without waiting for the bound (ruling R3.4).
///
/// **Reshaped for #205 (OD1).** The tracer used to be killed while the root was
/// held at its attached breakpoint. The kernel releases a held tracee when its
/// debugger dies, before the debugger's child walk; a breakpoint hold then traps
/// again and starts the tracee's exit, and the walk hands the half-exited tracee
/// to launchd as a zombie nobody collects. That is a kernel-determined leak with
/// no software fix, so every run of the old shape left a zombie. Now the root is
/// first run into a loop with no system calls (`--spin`) and **proved running**
/// (its CPU time advances) before its debugserver is killed. The kernel then
/// hands the live, traced root back to its original parent, this process, with a
/// SIGKILL, so the platform collects it. The dead-tracer reporting is unchanged,
/// and this test now carries the timeout path's coverage.
#[test]
fn teardown_reports_dead_tracer_without_waiting() {
    in_fresh_session("teardown_reports_dead_tracer_without_waiting", || {
        let since = zombies::now();
        let _serial = fixture_launch_lock();
        let Some((mut tracer, process, tracee, debugserver)) =
            teardown_launch_with("dead", |_| vec![b"--spin".to_vec(), b"unused".to_vec()])
        else {
            return;
        };
        run_until_spinning(&mut tracer, tracee);
        assert_running(tracee);
        // SAFETY: plain libSystem call on our own child.
        unsafe {
            assert_eq!(libc::kill(debugserver, libc::SIGKILL), 0);
        }
        // Wait for it to die (it stays our unreaped zombie for the backend).
        let dead = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
            // SAFETY: `info` is a writable buffer of exactly `size` bytes.
            let got = unsafe {
                libc::proc_pidinfo(
                    debugserver,
                    libc::PROC_PIDTBSDINFO,
                    1,
                    &mut info as *mut _ as *mut libc::c_void,
                    size,
                )
            };
            if got == size && info.pbi_status == libc::SZOMB {
                break;
            }
            assert!(std::time::Instant::now() < dead, "tracer did not die");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let started = std::time::Instant::now();
        let result = tracer.terminate(process, TerminationPolicy::Immediate);
        let elapsed = started.elapsed();
        let report = tracer.teardown_reports().last().unwrap().clone();
        let end = end_state(tracee, report.identity);
        eprintln!("teardown report ({elapsed:?}): {report:?}");
        assert!(report.timed_out);
        let outcome = post_kill_outcome(&report, &result);
        eprintln!("post-kill outcome: {outcome}; tracee end state: {end:?}");
        assert_outcome_matches_end_state(outcome, &end);
        assert!(
            elapsed < std::time::Duration::from_millis(1000),
            "waited {elapsed:?} for a dead tracer"
        );
        assert!(report.steps.iter().any(|s| matches!(
            s,
            TeardownStep::KillSendFailed(_) | TeardownStep::ConnectionClosed(_)
        )));
        let warning =
            step_index(&report, |s| matches!(s, TeardownStep::Warning(_))).expect("warning");
        let killed = step_index(&report, |s| *s == TeardownStep::TracerKilled).unwrap();
        assert!(warning < killed, "the warning must precede the tracer kill");
        assert!(report.steps.contains(&TeardownStep::TracerReaped(true)));
        assert!(gone(debugserver), "tracer left behind");
        eprintln!("tracee {tracee}: now {}", where_now(tracee));
        assert!(
            report.steps.contains(&TeardownStep::TraceeReaped(true)),
            "the running root was not handed back to the platform: {report:?}"
        );
        assert!(gone(tracee), "tracee left behind");
        assert!(no_children_left(), "a child of this process leaked");
        assert_no_launchd_zombie(since, &[(tracee, report.identity)]);
    });
}

/// Resume every event without rewrites until no event arrives for 300 ms: the
/// `--spin` root is then past every intercepted call, in its loop.
fn run_until_spinning(tracer: &mut MacosTraceBackend, tracee: i32) {
    let bound = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut quiet = 0;
    while quiet < 3 {
        assert!(
            std::time::Instant::now() < bound,
            "tracee {tracee} never settled into its loop"
        );
        match tracer
            .poll_event(std::time::Duration::from_millis(100))
            .unwrap()
        {
            umbra_platform::EventPoll::Idle => quiet += 1,
            umbra_platform::EventPoll::Event(event) => {
                quiet = 0;
                let thread = match event {
                    TraceEvent::ThreadStarted { thread, .. }
                    | TraceEvent::SyscallEntry { thread, .. }
                    | TraceEvent::SyscallExit { thread, .. }
                    | TraceEvent::Exec { thread, .. } => thread,
                    other => panic!("unexpected event before the loop: {other:?}"),
                };
                tracer
                    .resume(ResumeCommand {
                        thread,
                        mode: ResumeMode::Syscall,
                        signal: None,
                    })
                    .unwrap();
            }
        }
    }
}

/// The tracee is running, not held at a debugger stop: `p_stat` is SRUN and its
/// CPU time advances across two readings.
fn assert_running(pid: i32) {
    let cpu = || {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
        // SAFETY: `info` is a writable buffer of exactly `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                &mut info as *mut _ as *mut libc::c_void,
                size,
            )
        };
        assert_eq!(got, size, "task info of {pid}");
        info.pti_total_user + info.pti_total_system
    };
    let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `bsd` is a writable buffer of exactly `size` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            &mut bsd as *mut _ as *mut libc::c_void,
            size,
        )
    };
    assert_eq!(got, size, "bsd info of {pid}");
    assert_eq!(bsd.pbi_status, libc::SRUN, "tracee {pid} is not running");
    let first = cpu();
    std::thread::sleep(std::time::Duration::from_millis(100));
    let second = cpu();
    eprintln!("tracee {pid}: running, CPU time {first} -> {second} ns");
    assert!(second > first, "tracee {pid} is not making progress");
}

/// #205 per-test guard: no launchd-parented zombie of this fixture started in
/// this test's window, and none at a recorded (pid, start identity).
fn assert_no_launchd_zombie(since: (u64, u64), recorded: &[(i32, Option<(u64, u64)>)]) {
    let left = zombies::launchd_zombies(&["umbra-test-child"], since, recorded);
    assert!(left.is_empty(), "launchd-parented zombies left: {left:?}");
}

/// Review ruling 1 V3: after a timeout (warning, then the tracer kill), the
/// result records the one post-kill barrier. The failed ordered attempt
/// remains loud even if collection follows the kill. Either step comes
/// after `TracerKilled`. Returns which one the end state proved.
fn post_kill_outcome(report: &TeardownReport, result: &Result<()>) -> &'static str {
    let killed = step_index(report, |s| *s == TeardownStep::TracerKilled).unwrap();
    let confirmed = step_index(report, |s| {
        matches!(s, TeardownStep::ConfirmedAfterTracerKill(_))
    });
    let unconfirmed = step_index(report, |s| {
        matches!(s, TeardownStep::UnconfirmedAfterTracerKill(_))
    });
    match (confirmed, unconfirmed) {
        (Some(at), None) => {
            assert!(at > killed, "post-kill confirmation before the kill");
            assert!(report.unconfirmed);
            assert!(result.is_err(), "fallback must retain ordered failure");
            "confirmed after tracer kill"
        }
        (None, Some(at)) => {
            assert!(at > killed, "post-kill reading before the kill");
            assert!(report.unconfirmed);
            let error = result
                .as_ref()
                .expect_err("unconfirmed must fail terminate");
            assert!(
                error
                    .to_string()
                    .contains("tracee termination unconfirmed; tracer killed"),
                "{error}"
            );
            "still unconfirmed"
        }
        other => panic!("no single post-kill reading: {other:?} in {report:?}"),
    }
}

/// Launch `--mt-spawn` (a multithreaded root that spawns one traced child) and
/// resume every event without rewrites until `stop` says to stop. Returns the
/// child's pid, or `None` (skip) without the fixture variable.
fn mt_spawn_until(
    case: &str,
    stop: impl Fn(&TraceEvent, ProcessHandle) -> bool,
) -> Option<(MacosTraceBackend, ProcessHandle, i32)> {
    let Some(fixture) = std::env::var_os("UMBRA_TEST_FIXTURE_PATH") else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH"
        );
        eprintln!("SKIP {case}: set UMBRA_TEST_FIXTURE_PATH");
        return None;
    };
    let fixture = PathBuf::from(fixture);
    let host = std::env::temp_dir().join(format!("umbra-teardown-{}-{case}", std::process::id()));
    std::fs::create_dir_all(&host).unwrap();
    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(25_000),
        ..Options::default()
    });
    let process = tracer
        .launch_experimental(LaunchSpec {
            executable: byte_path(&fixture),
            argv: vec![
                bytes(&fixture),
                b"--mt-spawn".to_vec(),
                bytes(&host.join("a")),
                bytes(&host.join("b")),
            ],
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::UnsandboxedExperiment,
        })
        .unwrap();
    let mut child = 0;
    loop {
        let event = tracer.next_event().unwrap();
        eprintln!("{case}: {event:?}");
        if let TraceEvent::Child { child: c, .. } = &event {
            child = c.0 .0.native_id as i32;
        }
        if stop(&event, process) {
            break;
        }
        let resume = match event {
            TraceEvent::ThreadStarted { thread, .. }
            | TraceEvent::SyscallEntry { thread, .. }
            | TraceEvent::SyscallExit { thread, .. }
            | TraceEvent::Exec { thread, .. } => Some(thread),
            _ => None,
        };
        if let Some(thread) = resume {
            tracer
                .resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                })
                .unwrap();
        }
    }
    assert!(child > 0, "{case}: no child was spawned");
    Some((tracer, process, child))
}

/// Review ruling 1 V4, the P1/P3 shape: the root has exited and its traced
/// child is live when `terminate` runs (a failure path). The child's tracer
/// cannot hand it back, so the barrier needs the V1 proof or a zombie. The
/// first `k` draws only the child's queued stop reply, so `k` is re-sent
/// (V2). The teardown must end confirmed before the tracer kill, with no
/// warning, and `terminate` must succeed.
#[test]
fn teardown_confirms_a_live_orphaned_child_without_warning() {
    in_fresh_session(
        "teardown_confirms_a_live_orphaned_child_without_warning",
        || {
            let since = zombies::now();
            let _serial = fixture_launch_lock();
            let Some((mut tracer, process, child)) = mt_spawn_until(
                "orphan",
                |event, root| matches!(event, TraceEvent::Exit { task, .. } if *task == root.0),
            ) else {
                return;
            };
            let started = std::time::Instant::now();
            let result = tracer.terminate(process, TerminationPolicy::Immediate);
            let elapsed = started.elapsed();
            let reports = tracer.teardown_reports().to_vec();
            eprintln!("teardown ({elapsed:?}): {reports:?}");
            result.expect("a live orphaned child's teardown confirms");
            assert!(reports.iter().all(|r| !r.timed_out && !r.unconfirmed));
            let report = reports
                .iter()
                .find(|r| r.pid == child)
                .expect("child report");
            let confirmed = step_index(report, |s| {
                matches!(s, TeardownStep::Barrier(BarrierReading::Confirmed(_)))
            })
            .expect("confirmed barrier");
            let killed = step_index(report, |s| *s == TeardownStep::TracerKilled).unwrap();
            assert!(confirmed < killed, "the tracer died before the barrier");
            assert!(step_index(report, |s| matches!(s, TeardownStep::Warning(_))).is_none());
            // The answering stop authorizes the first terminate request.
            if let Some(stop) = step_index(
                report,
                |s| matches!(s, TeardownStep::Reply(r) if r.starts_with('T') || r.starts_with('S')),
            ) {
                assert_eq!(report.steps.get(stop + 1), Some(&TeardownStep::KillSent));
            }
            // The measured outcome is the V1 proof, `ReapedProven { Absent }`: the
            // child's own tracer reaps it with no handback. A barrier poll can also
            // land in the brief zombie window before that reap, which proves the
            // same passage. Anything else fails. The decision table pins V1 itself.
            eprintln!("orphan evidence: {:?}", report.steps[confirmed]);
            assert!(
                matches!(
                    &report.steps[confirmed],
                    TeardownStep::Barrier(BarrierReading::Confirmed(
                        BarrierEvidence::ReapedProven { .. } | BarrierEvidence::Zombie
                    ))
                ),
                "{:?}",
                report.steps[confirmed]
            );
            assert!(gone(child), "the orphaned child was left behind");
            assert!(no_children_left(), "a child of this process leaked");
            assert_no_launchd_zombie(
                since,
                &[(child, None), (process.0 .0.native_id as i32, None)],
            );
        },
    );
}

/// Review ruling 1 V4, the P2 control: the same fixture stopped at the child's
/// first event, with the root still alive. Both sessions confirm with no
/// warning and `terminate` succeeds.
#[test]
fn teardown_confirms_a_live_child_while_its_root_is_alive() {
    in_fresh_session(
        "teardown_confirms_a_live_child_while_its_root_is_alive",
        || {
            let since = zombies::now();
            let _serial = fixture_launch_lock();
            let Some((mut tracer, process, child)) = mt_spawn_until("rooted", |event, _| {
                matches!(event, TraceEvent::Child { .. })
            }) else {
                return;
            };
            let result = tracer.terminate(process, TerminationPolicy::Immediate);
            let reports = tracer.teardown_reports().to_vec();
            eprintln!("teardown: {reports:?}");
            result.expect("a live child with its root alive confirms");
            assert_eq!(reports.len(), 2, "child and root sessions");
            for report in &reports {
                assert!(!report.timed_out && !report.unconfirmed, "{report:?}");
                assert!(step_index(report, |s| matches!(s, TeardownStep::Warning(_))).is_none());
            }
            assert!(gone(child) && gone(process.0 .0.native_id as i32));
            assert!(no_children_left(), "a child of this process leaked");
            assert_no_launchd_zombie(
                since,
                &[(child, None), (process.0 .0.native_id as i32, None)],
            );
        },
    );
}

/// F7 (#205): the native control for the ordering the fix relies on, with no
/// umbra code. A debugger process holds a test program at an exception, as
/// debugserver does, and is ended only after it has answered (or with the
/// program at a plain stop and nothing pending). In every such ordering the
/// kernel hands the program back to its original parent, which collects it.
/// The orderings that leak (a pending exit or a breakpoint hold when the
/// debugger ends) were measured once during the design and are deliberately
/// not built into the fixture.
#[test]
fn native_debugger_last_hands_the_program_back() {
    let Some(probe) = std::env::var_os("UMBRA_FIX205_EXITWIN") else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_FIX205_EXITWIN"
        );
        eprintln!("SKIP native_debugger_last_hands_the_program_back: set UMBRA_FIX205_EXITWIN");
        return;
    };
    let since = zombies::now();
    for mode in [
        "exit-held-release",
        "kill-held-release",
        "term-held-release",
        "held-end",
    ] {
        let out = std::process::Command::new(&probe)
            .arg(mode)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        eprintln!(
            "===== {mode} ({}):\n{text}{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{mode}: {}", out.status);
        assert!(
            text.lines()
                .any(|l| l.contains(&format!("RESULT mode={mode} "))
                    && l.contains("collected by original parent M")),
            "{mode}: the program did not come back to its original parent"
        );
    }
    let left = zombies::launchd_zombies(&["umbra-fix-205-exitwin"], since, &[]);
    assert!(left.is_empty(), "launchd-parented zombies left: {left:?}");
}

/// F9 (#205 N3): `fchmodat` routed through the traced stub behaves as it does
/// natively. On macOS 27.2.1 the public `fchmodat` is a wrapper that calls the
/// raw `__fchmodat` stub, retrying with masked flags when the first call fails,
/// so the breakpoint sits under the wrapper and each retry is its own traced
/// call. The fixture records each case's result and the target's mode; the
/// traced run passes every call through unmodified, and must record exactly what
/// the native run recorded. Every case must also reach the traced stub
/// (syscall 467), whatever the decoder makes of it: today it refuses
/// `AT_SYMLINK_NOFOLLOW_ANY` as an unmodelled `*at` flag (fail closed), and a
/// routed run would refuse that call rather than give the host's answer.
#[test]
fn fchmodat_traced_matches_native() {
    let Some(fixture) = std::env::var_os("UMBRA_TEST_FIXTURE_PATH") else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH"
        );
        eprintln!("SKIP fchmodat_traced_matches_native: set UMBRA_TEST_FIXTURE_PATH");
        return;
    };
    let _serial = fixture_launch_lock();
    let since = zombies::now();
    let fixture = PathBuf::from(fixture);
    let base = std::env::temp_dir().join(format!("umbra-fchmodat-{}", std::process::id()));
    let native = base.join("native");
    let traced = base.join("traced");
    std::fs::create_dir_all(&native).unwrap();
    std::fs::create_dir_all(&traced).unwrap();
    let status = std::process::Command::new(&fixture)
        .arg("--fchmodat")
        .arg(&native)
        .status()
        .unwrap();
    assert!(status.success(), "native run: {status}");
    let expected = std::fs::read_to_string(native.join("fchmodat.txt")).unwrap();
    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(25_000),
        ..Options::default()
    });
    let process = tracer
        .launch_experimental(LaunchSpec {
            executable: byte_path(&fixture),
            argv: vec![bytes(&fixture), b"--fchmodat".to_vec(), bytes(&traced)],
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::UnsandboxedExperiment,
        })
        .unwrap();
    let mut chmods = Vec::new();
    loop {
        let event = tracer.next_event().unwrap();
        let thread = match event {
            TraceEvent::Exit { task, .. } if task == process.0 => break,
            TraceEvent::SyscallEntry {
                task,
                thread,
                ref registers,
            } => {
                if umbra_platform_macos::abi::get(registers, 16).unwrap() == 467 {
                    let decoded =
                        DarwinArm64Abi.decode_entry(registers, &mut Memory(&mut tracer, task));
                    chmods.push(match decoded {
                        Ok(Some(FsOp::Chmod { mode, follow, .. })) => {
                            format!("decoded mode={mode:o} follow={follow}")
                        }
                        other => format!("refused by the decoder: {other:?}"),
                    });
                }
                thread
            }
            TraceEvent::ThreadStarted { thread, .. }
            | TraceEvent::SyscallExit { thread, .. }
            | TraceEvent::Exec { thread, .. } => thread,
            other => panic!("unexpected event: {other:?}"),
        };
        tracer
            .resume(ResumeCommand {
                thread,
                mode: ResumeMode::Syscall,
                signal: None,
            })
            .unwrap();
    }
    tracer
        .terminate(process, TerminationPolicy::Immediate)
        .unwrap();
    let recorded = std::fs::read_to_string(traced.join("fchmodat.txt")).unwrap();
    eprintln!("native:\n{expected}traced:\n{recorded}traced chmod calls: {chmods:#?}");
    assert_eq!(recorded, expected, "the traced run diverged from native");
    assert!(
        chmods.len() >= 4,
        "every fchmodat case must reach the traced stub (467): {chmods:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
    assert_no_launchd_zombie(since, &[(process.0 .0.native_id as i32, None)]);
}

#[test]
fn twinsign_exec() {
    twinsign::check("exec", false, false);
}

#[test]
fn twinsign_spawn() {
    twinsign::check("spawn", false, false);
}

#[test]
fn twinsign_spawn_actions() {
    twinsign::check("action", false, false);
}

#[test]
fn twinsign_link() {
    twinsign::check("exec", true, false);
}

#[test]
fn twinsign_sh() {
    twinsign::compare("exec", "sh", false);
}

#[test]
fn twinsign_env() {
    twinsign::compare("exec", "env", false);
}

#[test]
fn twinsign_missing_interpreter() {
    twinsign::compare("exec", "missing", false);
}

#[test]
fn twinsign_text_exec() {
    twinsign::compare("exec", "text", false);
}

#[test]
fn twinsign_text_spawn() {
    twinsign::compare("spawn", "text", false);
}

#[test]
fn twinsign_denied_exec() {
    twinsign::compare("exec", "denied", false);
}

#[test]
fn twinsign_denied_spawn() {
    twinsign::compare("spawn", "denied", false);
}

#[test]
fn twinsign_run_edit() {
    twinsign::compare("edit", "changed", false);
}

#[test]
fn twinsign_run_replace() {
    twinsign::compare("replace", "changed", false);
}

#[test]
fn twinsign_nested_exec() {
    twinsign::compare("exec", "nested", false);
}
#[test]
fn twinsign_nested_spawn() {
    twinsign::compare("spawn", "nested", false);
}

#[test]
fn twinsign_round1_warm_exec() {
    twinsign::compare("exec", "warm", false);
}

#[test]
fn twinsign_round1_warm_spawn() {
    twinsign::compare("spawn", "warm", false);
}

#[test]
fn twinsign_round1_control() {
    twinsign::view("control", false);
}

#[test]
fn twinsign_round1_swap() {
    twinsign::view("swap", false);
}

#[test]
fn twinsign_round1_link() {
    twinsign::view("link", false);
}

#[test]
fn twinsign_round1_binary() {
    twinsign::view("binary", false);
}

#[test]
fn twinsign_round1_script() {
    twinsign::view("script", false);
}

#[test]
fn twinsign_round1_rebuild() {
    twinsign::view("rebuild", false);
}

#[test]
fn twinsign_round2_alias() {
    twinsign::view("alias", false);
}
#[test]
fn twinsign_round2_script_alias() {
    twinsign::view("script-alias", false);
}

#[test]
fn twinsign_round3_interp_control() {
    twinsign::view("interp-control", false);
}

#[test]
fn twinsign_round3_interp_edit() {
    twinsign::view("interp-edit", false);
}

#[test]
fn twinsign_round3_interp_only() {
    twinsign::view("interp-only", false);
}

#[test]
fn twinsign_round3_directory() {
    twinsign::view("directory", false);
}

#[cfg(feature = "test-park-order")]
#[path = "support/park.rs"]
mod park;

#[cfg(feature = "test-park-order")]
macro_rules! parked_waits {
    ($($name:ident),*) => { $(
        #[test]
        fn $name() { park::run(stringify!($name)); }
    )* };
}

#[cfg(feature = "test-park-order")]
parked_waits!(
    mt_park_wait4_pid,
    mt_park_owner_order,
    mt_park_sibling_reply,
    mt_park_mediated_sibling,
    mt_park_stub_contention,
    mt_park_child_first_call,
    mt_park_busy_wake,
    mt_park_competing,
    mt_park_many,
    mt_park_sigchld,
    mt_park_signal_resume,
    mt_park_edit,
    mt_park_absorbed_signal,
    mt_park_owner_loss,
    mt_park_quiesce_race,
    mt_park_failed_exec,
    mt_park_spawn,
    mt_park_exec,
    mt_park_exit,
    mt_park_opt_in_expiry,
    mt_fork_refused,
    mt_nonlocal_park_refused,
    mt_park_any_refused,
    mt_park_nocancel_refused,
    mt_park_quiesce_before_ready,
    mt_park_wire_order,
    mt_park_wrong_owner,
    single_thread_park_legal
);
