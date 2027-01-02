#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
//! Qualification for the installed-sandbox launch boundary.
//!
//! Two things must both hold for `sandboxed-stopped-launch-v1` to be honest:
//! `launch` returns only once the target is stopped past the installer's exec,
//! and the policy is genuinely in force at that point. The second is proven the
//! only way it can be — by *not* rewriting a write and observing the kernel deny
//! it. A launch that merely fails would prove nothing, so the same fixture and
//! path are exercised in both directions.

mod support;

use std::{
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use umbra_core::*;
use umbra_platform::{SyscallAbi, TraceBackend, TraceControl, TraceMemory};
use umbra_platform_macos::{DarwinArm64Abi, MacosTraceBackend, Options};

fn byte_path(path: &Path) -> BytePath {
    BytePath::new(path.as_os_str().as_bytes().to_vec()).unwrap()
}

struct Memory<'a>(&'a mut MacosTraceBackend, TaskId);
impl TraceMemory for Memory<'_> {
    fn read(&mut self, address: u64, out: &mut [u8]) -> Result<()> {
        self.0.read_memory(self.1, address, out)
    }
}

/// The supervisor's policy shape: host reads, writes under one run root and to
/// devfs objects. Built here because a backend may not depend on the supervisor.
fn profile(write_root: &Path) -> SandboxProfile {
    let literal = format!(
        "\"{}\"",
        write_root
            .display()
            .to_string()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    );
    // Like the supervisor renderer, this test requires the shipped experiments template.
    let source = include_str!("../../../experiments/seatbelt/umbra.sb")
        .replace("{{UMBRA_RUN_ROOT}}", &literal);
    SandboxProfile::new(
        SEATBELT_PROFILE_FORMAT,
        source.into_bytes(),
        byte_path(write_root),
    )
    .unwrap()
}

struct Outcome {
    first_event_after_launch: TraceEvent,
    rewrites: usize,
    open_outcome: Option<OperationOutcome>,
    root_status: Option<ExitStatus>,
    host_exists: bool,
    shadow: Option<Vec<u8>>,
}

fn drive(case: &str, fixture: &Path, root: &Path, rewrite: bool) -> Outcome {
    let host_dir = std::env::temp_dir().join(format!(
        "umbra-sandbox-{}-{case}-{}-{}",
        std::process::id(),
        u32::from(rewrite),
        uuid::Uuid::new_v4()
    ));
    let _ = std::fs::remove_dir_all(&host_dir);
    std::fs::create_dir_all(&host_dir).unwrap();
    let host = host_dir.join("output");
    let shadow = root.join(host.strip_prefix("/").unwrap());
    let _ = std::fs::remove_file(&shadow);

    // Qualify handoff with a symlinked cache root: proc_pidpath resolves it.
    let cache = tempfile::tempdir().unwrap();
    let alias = cache.path().join("alias");
    std::os::unix::fs::symlink(cache.path(), &alias).unwrap();
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(alias),
        timeout_ms: Some(40_000),
        ..Options::default()
    });
    let process = tracer
        .launch(LaunchSpec {
            executable: byte_path(fixture),
            argv: vec![
                fixture.as_os_str().as_bytes().to_vec(),
                case.as_bytes().to_vec(),
                host.as_os_str().as_bytes().to_vec(),
            ],
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::NfsClientFsync,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                // Not a routed launch: no interposer, no descriptor fence.
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::Required(profile(root)),
        })
        .expect("sandboxed launch reaches the target exec boundary");

    let mut live = 1;
    let mut rewrites = 0;
    let mut pending_open = None;
    let mut open_outcome = None;
    let mut root_status = None;
    let mut first = None;
    while live > 0 {
        let event = tracer.next_event().expect("event");
        if first.is_none() {
            first = Some(event.clone());
        }
        let resume = match event {
            TraceEvent::ThreadStarted { thread, .. } => Some(thread),
            TraceEvent::Child { .. } => {
                live += 1;
                None
            }
            TraceEvent::Exec { thread, .. } => Some(thread),
            TraceEvent::SyscallEntry {
                task,
                thread,
                mut registers,
            } => {
                let decoded = DarwinArm64Abi
                    .decode_entry(&registers, &mut Memory(&mut tracer, task))
                    .expect("decode");
                if let Some(FsOp::Open {
                    ref path, flags, ..
                }) = decoded
                {
                    let write_intent =
                        flags.write || flags.append || flags.create || flags.truncate;
                    if path == &byte_path(&host) && write_intent {
                        pending_open = Some(thread);
                    }
                    if write_intent && rewrite {
                        assert!(
                            path.is_absolute(),
                            "fixture rewrite requires an absolute operand"
                        );
                        let physical = root.join(
                            Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()))
                                .strip_prefix("/")
                                .unwrap(),
                        );
                        std::fs::create_dir_all(physical.parent().unwrap()).unwrap();
                        let prepared = FsOp::Open {
                            dir: DirRef::Cwd,
                            path: path.clone(),
                            flags,
                            mode: 0o644,
                        };
                        let plan = tracer
                            .prepare_rewrite(thread, &byte_path(&physical), prepared)
                            .expect("prepare rewrite");
                        for write in &plan.memory_writes {
                            tracer
                                .write_memory(task, write.address, &write.bytes)
                                .unwrap();
                        }
                        DarwinArm64Abi.apply_rewrite(&mut registers, &plan).unwrap();
                        tracer.set_registers(thread, &registers).unwrap();
                        rewrites += 1;
                    }
                }
                Some(thread)
            }
            TraceEvent::SyscallExit {
                thread, outcome, ..
            } => {
                if pending_open == Some(thread) {
                    open_outcome = Some(outcome);
                    pending_open = None;
                }
                Some(thread)
            }
            TraceEvent::Exit { task, status } => {
                if task == process.0 {
                    root_status = Some(status);
                }
                live -= 1;
                None
            }
            TraceEvent::ThreadExited { .. } | TraceEvent::Signal { .. } => None,
            TraceEvent::ScriptLookup { path, .. } => {
                panic!("sandbox launch fixture unexpectedly requested launch lookup for {path:?}")
            }
            TraceEvent::SpawnPrepare { .. }
            | TraceEvent::SpawnChild { .. }
            | TraceEvent::SpawnAbort { .. } => {
                panic!("sandbox launch fixture unexpectedly requested packed spawn")
            }
        };
        if let Some(thread) = resume {
            tracer
                .resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                })
                .expect("resume");
        }
    }
    let _ = tracer.terminate(process, TerminationPolicy::Immediate);

    let outcome = Outcome {
        first_event_after_launch: first.expect("at least one event"),
        rewrites,
        open_outcome,
        root_status,
        host_exists: host.exists(),
        shadow: std::fs::read(&shadow).ok(),
    };
    let _ = std::fs::remove_file(&shadow);
    let _ = std::fs::remove_dir_all(&host_dir);
    outcome
}

fn inputs() -> Option<(PathBuf, PathBuf)> {
    let (Some(fixture), Some(root)) = (
        std::env::var_os("UMBRA_TEST_FIXTURE_PATH"),
        std::env::var_os("UMBRA_TEST_REDIRECT_ROOT"),
    ) else {
        assert!(
            std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
            "required integration needs UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT"
        );
        eprintln!("SKIP: set UMBRA_TEST_FIXTURE_PATH and UMBRA_TEST_REDIRECT_ROOT");
        return None;
    };
    let root = support::redirect_root(root);
    Some((PathBuf::from(fixture), root))
}

#[test]
fn launch_returns_with_the_target_stopped_past_the_installer_exec() {
    let Some((fixture, root)) = inputs() else {
        return;
    };
    let outcome = drive("open-libc", &fixture, &root, true);
    // The installer's own startup was consumed by the backend: the first event
    // the caller sees is the stopped target, not the bootstrap's syscalls.
    assert!(
        matches!(
            outcome.first_event_after_launch,
            TraceEvent::ThreadStarted { .. }
        ),
        "expected a stopped target, got {:?}",
        outcome.first_event_after_launch
    );
    assert_eq!(outcome.rewrites, 1);
    assert_eq!(outcome.root_status, Some(ExitStatus::Code(0)));
    assert!(
        !outcome.host_exists,
        "the host destination must stay absent"
    );
    assert_eq!(outcome.shadow.as_deref(), Some(b"libc\n".as_slice()));
}

/// What a program of a mounted run did: its end or the refusal, its answers, and all that
/// was written to standard error meanwhile.
struct Mounted {
    end: Result<ExitStatus>,
    told: String,
    errors: String,
}
impl Mounted {
    fn refused(&self, message: &str) {
        match &self.end {
            Err(e) if e.context == message => (),
            other => panic!("expected {message:?}, got {other:?}\n{}", self.errors),
        }
    }
}
/// Send standard error to a file, for this process and the ones it starts, until dropped.
/// It belongs to the whole process, so one test at a time holds it.
struct Errors {
    old: i32,
    _held: std::sync::MutexGuard<'static, ()>,
}
static ERRORS: std::sync::Mutex<()> = std::sync::Mutex::new(());
impl Errors {
    fn to(file: &Path) -> Self {
        use std::os::fd::AsRawFd;
        let _held = ERRORS.lock().unwrap_or_else(|e| e.into_inner());
        let file = std::fs::File::create(file).unwrap();
        // SAFETY: both descriptors are open.
        let old = unsafe { libc::dup(2) };
        assert!(old > 2 && unsafe { libc::dup2(file.as_raw_fd(), 2) } == 2);
        Self { old, _held }
    }
}
impl Drop for Errors {
    fn drop(&mut self) {
        // SAFETY: the saved descriptor is open and is not used again.
        unsafe {
            libc::dup2(self.old, 2);
            libc::close(self.old);
        }
    }
}
/// Run a program with the policy of a mounted run: the sandbox and no interposer. Nothing
/// is mounted. The test answers for the run's view, as the supervisor does.
fn mounted(folder: &Path, case: &str, view: impl Fn(&Path) -> ScriptView) -> Mounted {
    let (source, program) = (folder.join("told.c"), folder.join("told"));
    let (answers, errors) = (folder.join("answers"), folder.join("errors"));
    std::fs::write(&answers, "").unwrap();
    std::fs::write(
        &source,
        r#"#include <libproc.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
// A question about this process, from the program's own code and not through the library.
static long ask(char *path, long size) {
    register long x0 __asm__("x0") = 2, x1 __asm__("x1") = getpid(), x2 __asm__("x2") = 11, x3 __asm__("x3") = 0,
        x4 __asm__("x4") = (long)path, x5 __asm__("x5") = size, x16 __asm__("x16") = 336;
    __asm__ volatile("svc #0x80" : "+r"(x0), "+r"(x1) : "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x16) : "cc", "memory");
    return x0;
}
int main(int argc, char **argv) {
    char own[PATH_MAX], file[PROC_PIDPATHINFO_MAXSIZE] = "";
    uint32_t size = sizeof own;
    FILE *out = fopen(argv[2], "w");
    if (!out || _NSGetExecutablePath(own, &size)) return 1;
    if (!strcmp(argv[1], "direct")) {
        long n = ask(file, sizeof file);
        fprintf(out, "%ld %s\n", n, file);
    } else if (!strcmp(argv[1], "told")) {
        proc_pidpath(getpid(), file, sizeof file);
        fprintf(out, "%s\n%s\n%s\n%s\n", argv[0], own, file, _dyld_get_image_name(0));
    } else {
        char *next[] = {argv[1], "told", argv[2], 0};
        execv(argv[1], next);
        fprintf(out, "execv failed\n");
    }
    return fclose(out);
}
"#,
    )
    .unwrap();
    let built = std::process::Command::new("/usr/bin/clang")
        .args(["-arch", "arm64"])
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(folder.join("twins")),
        timeout_ms: Some(29_999),
        ..Options::default()
    });
    let held = Errors::to(&errors);
    let mut run = || -> Result<ExitStatus> {
        let process = tracer.launch(LaunchSpec {
            executable: byte_path(&program),
            argv: [program.as_os_str(), case.as_ref(), answers.as_os_str()]
                .map(|a| a.as_bytes().to_vec())
                .to_vec(),
            environment: vec![],
            cwd: byte_path(folder),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::NfsClientFsync,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::Required(profile(folder)),
        })?;
        let status = loop {
            let (thread, mode) = match tracer.next_event()? {
                TraceEvent::ThreadStarted { thread, .. }
                | TraceEvent::SyscallEntry { thread, .. }
                | TraceEvent::SyscallExit { thread, .. } => (thread, ResumeMode::Syscall),
                TraceEvent::ScriptLookup { thread, path, .. } => {
                    let path = Path::new(std::ffi::OsStr::from_bytes(path.as_bytes()));
                    (thread, ResumeMode::ScriptBase(view(path)))
                }
                TraceEvent::Exit { status, .. } => break status,
                _ => continue,
            };
            tracer.resume(ResumeCommand {
                thread,
                mode,
                signal: None,
            })?;
        };
        tracer.terminate(process, TerminationPolicy::Immediate)?;
        Ok(status)
    };
    let end = run();
    drop(tracer);
    drop(held);
    Mounted {
        end,
        told: std::fs::read_to_string(&answers).unwrap(),
        errors: std::fs::read_to_string(&errors).unwrap(),
    }
}
fn mounted_folder() -> Option<(tempfile::TempDir, PathBuf)> {
    std::env::var_os("UMBRA_INTEGRATION_REQUIRED")?;
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().canonicalize().unwrap();
    Some((root, folder))
}

/// A mounted run's program is told the path of the signed copy it runs from: native answers
/// there need a run with a mounted store to test them.
#[test]
fn a_mounted_launch_is_told_its_copy() {
    let Some((_root, folder)) = mounted_folder() else {
        return;
    };
    let run = mounted(&folder, "told", |_| ScriptView::Base);
    let (told, errors) = (&run.told, &run.errors);
    assert!(
        matches!(run.end, Ok(ExitStatus::Code(0))),
        "{:?}\n{errors}",
        run.end
    );
    assert_eq!(told.lines().count(), 4, "{told}\n{errors}");
    for path in told.lines() {
        assert!(
            Path::new(path).starts_with(folder.join("twins")),
            "{told}\n{errors}"
        );
    }
}

/// What a mounted run refuses, it refuses with the words it had before programs were told
/// their own path.
#[test]
fn a_mounted_run_refuses_as_before() {
    let Some((_root, folder)) = mounted_folder() else {
        return;
    };
    let program = folder.join("told");
    let (new, script) = (folder.join("new"), folder.join("script"));
    let name = |p: &Path| p.to_str().unwrap().to_owned();
    std::fs::write(&script, format!("#!{}\n", program.display())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    // Only the run has the program.
    let run = mounted(&folder, &name(&new), |_| ScriptView::ShadowNonScript);
    match &run.end {
        Err(e) if e.to_string().contains("twin source") => (),
        other => panic!("{other:?}\n{}", run.errors),
    }
    // The run changed or removed it.
    for view in [
        ScriptView::Modified,
        ScriptView::ShadowNonScript,
        ScriptView::Removed,
    ] {
        mounted(&folder, &name(&program), |_| view).refused(&format!(
            "cannot supervise program {}: modified in run",
            program.display()
        ));
    }
    // The run changed the program that a script names.
    mounted(&folder, &name(&script), |asked| {
        if asked == script {
            ScriptView::Base
        } else {
            ScriptView::Modified
        }
    })
    .refused(&format!(
        "cannot supervise script {}: interpreter {}: modified in run",
        script.display(),
        program.display()
    ));
    mounted(&folder, "./told", |_| ScriptView::Base).refused("relative exec/spawn path");
}

/// A question about a process that the program's own code asks is a call that a mounted run
/// does not know.
#[test]
fn a_mounted_run_refuses_a_direct_question() {
    let Some((_root, folder)) = mounted_folder() else {
        return;
    };
    let run = mounted(&folder, "direct", |_| ScriptView::Base);
    assert_eq!(run.told, "", "{}", run.errors);
    run.refused("intercepted raw syscall 336");
}

#[test]
fn a_symlinked_run_root_allows_rewritten_writes() {
    let Some((fixture, root)) = inputs() else {
        return;
    };
    let aliases = tempfile::tempdir().unwrap();
    let alias = aliases.path().join("redirect-root");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let resolved = support::redirect_root(&alias);
    assert_eq!(resolved, root);
    let outcome = drive("open-libc", &fixture, &resolved, true);
    assert_eq!(outcome.rewrites, 1);
    assert_eq!(outcome.root_status, Some(ExitStatus::Code(0)));
    assert!(
        !outcome.host_exists,
        "the host destination must stay absent"
    );
    assert_eq!(outcome.shadow.as_deref(), Some(b"libc\n".as_slice()));
}

#[test]
fn an_unrewritten_write_outside_the_run_root_is_denied_by_the_installed_policy() {
    let Some((fixture, root)) = inputs() else {
        return;
    };
    // Identical fixture and destination, with interception deliberately doing
    // nothing. Only the installed policy can stop this write.
    let outcome = drive("open-libc", &fixture, &root, false);
    assert_eq!(outcome.rewrites, 0);
    assert_eq!(
        outcome.open_outcome,
        Some(OperationOutcome::Failure(Errno(libc::EPERM)))
    );
    assert_eq!(
        outcome.root_status,
        Some(ExitStatus::Code(1)),
        "the fixture must fail because the kernel refused its open"
    );
    assert!(
        !outcome.host_exists,
        "the host destination must stay absent"
    );
    assert_eq!(outcome.shadow, None);
}

#[test]
fn failed_installer_reports_checked_reaping_evidence() {
    let Some((fixture, root)) = inputs() else {
        return;
    };
    let denied = String::from_utf8(profile(&root).source().to_vec())
        .unwrap()
        .replace("(allow process-exec)", "(deny process-exec)");
    let mut tracer = MacosTraceBackend::new(Options {
        timeout_ms: Some(40_000),
        ..Options::default()
    });
    let e = tracer
        .launch(LaunchSpec {
            executable: byte_path(&fixture),
            argv: vec![fixture.as_os_str().as_bytes().to_vec()],
            environment: vec![],
            cwd: byte_path(&std::env::current_dir().unwrap()),
            policy: LaunchPolicy {
                persistence: PersistencePolicy::LocalDevelopment,
                inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
                // Not a routed launch: no interposer, no descriptor fence.
                interpose: false,
                descriptor_limit: None,
            },
            sandbox: SandboxRequirement::Required(
                SandboxProfile::new(
                    SEATBELT_PROFILE_FORMAT,
                    denied.into_bytes(),
                    byte_path(&root),
                )
                .unwrap(),
            ),
        })
        .unwrap_err();
    assert!(
        e.launch_tree_terminated,
        "failed installer must report checked reaping: {e}"
    );
}

// Only attribute names and the signing flags line are recorded, never values.
fn record_twin_metadata(cache: &Path) {
    eprintln!("fresh test cache: {}", cache.display());
    if let Ok(entries) = std::fs::read_dir(cache) {
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                record_twin_metadata(&path);
            } else if path.file_name().is_some_and(|name| name == "hello") {
                let names = std::process::Command::new("/usr/bin/xattr")
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(names.status.success());
                eprintln!(
                    "twin attribute names: {}",
                    String::from_utf8_lossy(&names.stdout)
                );
                let signature = std::process::Command::new("/usr/bin/codesign")
                    .args(["-dv", "--verbose=4"])
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(signature.status.success());
                for line in String::from_utf8_lossy(&signature.stderr).lines() {
                    if line.starts_with("CodeDirectory ") {
                        eprintln!("twin signing flags: {line}");
                    }
                }
            }
        }
    }
}

#[test]
fn runtime_signed_program_returns_stopped_handle() {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("hello.c");
    let program = root.path().join("hello");
    std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
    assert!(std::process::Command::new("/usr/bin/clang")
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/codesign")
        .args(["--sign", "-", "--force", "--options", "runtime"])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(root.path().join("twins")),
        timeout_ms: Some(29_999),
        ..Options::default()
    });
    let launched = tracer.launch(LaunchSpec {
        executable: byte_path(&program),
        argv: vec![program.as_os_str().as_bytes().to_vec()],
        environment: vec![],
        cwd: byte_path(root.path()),
        policy: LaunchPolicy {
            persistence: PersistencePolicy::LocalDevelopment,
            inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
            interpose: false,
            descriptor_limit: None,
        },
        sandbox: SandboxRequirement::Required(profile(root.path())),
    });
    record_twin_metadata(&root.path().join("twins"));
    let process = launched.expect("runtime signed program returns a stopped handle");
    let first = tracer.next_event();
    tracer
        .terminate(process, TerminationPolicy::Immediate)
        .unwrap();
    assert!(matches!(first.unwrap(), TraceEvent::ThreadStarted { .. }));
}

#[test]
fn quarantined_program_returns_stopped_handle() {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("hello.c");
    let program = root.path().join("hello");
    std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
    assert!(std::process::Command::new("/usr/bin/clang")
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/codesign")
        .args(["--sign", "-", "--force", "--options", "0"])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/xattr")
        .args(["-w", "com.apple.quarantine", "0181;67500000;UmbraTest;"])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/xattr")
        .args(["-w", "com.umbra.test-metadata", "preserved"])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(root.path().join("twins")),
        timeout_ms: Some(29_999),
        ..Options::default()
    });
    let launched = tracer.launch(LaunchSpec {
        executable: byte_path(&program),
        argv: vec![program.as_os_str().as_bytes().to_vec()],
        environment: vec![],
        cwd: byte_path(root.path()),
        policy: LaunchPolicy {
            persistence: PersistencePolicy::LocalDevelopment,
            inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
            interpose: false,
            descriptor_limit: None,
        },
        sandbox: SandboxRequirement::Required(profile(root.path())),
    });
    record_twin_metadata(&root.path().join("twins"));
    let process = launched.expect("quarantined program returns a stopped handle");
    let first = tracer.next_event();
    tracer
        .terminate(process, TerminationPolicy::Immediate)
        .unwrap();
    assert!(matches!(first.unwrap(), TraceEvent::ThreadStarted { .. }));
    let original = std::process::Command::new("/usr/bin/xattr")
        .arg(&program)
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&original.stdout)
        .lines()
        .any(|name| name == "com.apple.quarantine"));
    let mut checked_twins = 0;
    for folder in std::fs::read_dir(root.path().join("twins")).unwrap() {
        let twin = folder.unwrap().path().join("hello");
        if !twin.is_file() {
            continue;
        }
        checked_twins += 1;
        let names = std::process::Command::new("/usr/bin/xattr")
            .arg(&twin)
            .output()
            .unwrap();
        assert!(names.status.success());
        assert!(!String::from_utf8_lossy(&names.stdout)
            .lines()
            .any(|name| name == "com.apple.quarantine"));
        let value = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.umbra.test-metadata"])
            .arg(&twin)
            .output()
            .unwrap();
        assert!(value.status.success());
        assert_eq!(String::from_utf8(value.stdout).unwrap().trim(), "preserved");
    }
    assert_eq!(checked_twins, 1);
}

#[test]
fn large_code_program_returns_stopped_handle() {
    large_code_launch(false);
}

#[cfg(feature = "test-native-cleanup-order")]
#[test]
fn code_scan_deadline_expires_across_chunk_boundary() {
    large_code_launch(true);
}

fn large_code_launch(expire: bool) {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("hello.c");
    let program = root.path().join("hello");
    std::fs::write(
        &source,
        "extern long late_syscall(void); int main(void) { return late_syscall() > 0 ? 0 : 1; }\n",
    )
    .unwrap();
    let assembly = root.path().join("large.S");
    std::fs::write(&assembly, ".section __TEXT,__text,regular,pure_instructions\n.p2align 2\n.space 17825792,0\n.globl _late_syscall\n_late_syscall:\nmov x0, #-1\nmov x16, #6\nsvc #0x80\nret\n").unwrap();
    assert!(std::process::Command::new("/usr/bin/clang")
        .arg(&source)
        .arg(&assembly)
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/codesign")
        .args(["--sign", "-", "--force", "--options", "0"])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(root.path().join("twins")),
        timeout_ms: Some(29_999),
        ..Options::default()
    });
    #[cfg(feature = "test-native-cleanup-order")]
    let _probe = expire.then(umbra_platform_macos::scan_deadline_probe::arm);
    let launched = tracer.launch(LaunchSpec {
        executable: byte_path(&program),
        argv: vec![program.as_os_str().as_bytes().to_vec()],
        environment: vec![],
        cwd: byte_path(root.path()),
        policy: LaunchPolicy {
            persistence: PersistencePolicy::LocalDevelopment,
            inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
            interpose: false,
            descriptor_limit: None,
        },
        sandbox: SandboxRequirement::Required(profile(root.path())),
    });
    record_twin_metadata(&root.path().join("twins"));
    if expire {
        let failure = launched.expect_err("scan must stop at the existing deadline");
        assert!(
            failure.to_string().contains("code scan deadline exceeded"),
            "{failure}"
        );
        #[cfg(feature = "test-native-cleanup-order")]
        assert!(umbra_platform_macos::scan_deadline_probe::fired());
        return;
    }
    let process = launched.expect("large code program returns a stopped handle");
    let mut intercepted = false;
    loop {
        let event = tracer.next_event().expect("large-code event");
        let thread = match event {
            TraceEvent::SyscallEntry {
                thread, registers, ..
            } => {
                // The assembly places this marker only at the close(-1) instruction
                // beyond the first scan chunk (and the former section cap).
                let bytes = registers.as_bytes();
                if u64::from_le_bytes(bytes[..8].try_into().unwrap()) == u64::MAX
                    && u64::from_le_bytes(bytes[128..136].try_into().unwrap()) == 6
                {
                    intercepted = true;
                }
                Some(thread)
            }
            TraceEvent::ThreadStarted { thread, .. }
            | TraceEvent::SyscallExit { thread, .. }
            | TraceEvent::Exec { thread, .. } => Some(thread),
            TraceEvent::Exit { task, .. } if task == process.0 => break,
            _ => None,
        };
        if let Some(thread) = thread {
            tracer
                .resume(ResumeCommand {
                    thread,
                    mode: ResumeMode::Syscall,
                    signal: None,
                })
                .unwrap();
        }
    }
    assert!(
        intercepted,
        "the syscall beyond the first chunk must be intercepted"
    );
}

#[test]
fn old_policy_cached_program_returns_stopped_handle() {
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("hello.c");
    let old_dir = root.path().join("twins/old-policy");
    std::fs::create_dir_all(&old_dir).unwrap();
    let program = old_dir.join("hello");
    let entitlements = root.path().join("ent.plist");
    std::fs::write(&entitlements, include_str!("../ent.plist")).unwrap();
    std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
    assert!(std::process::Command::new("/usr/bin/clang")
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/codesign")
        .args([
            "--sign",
            "-",
            "--force",
            "--options",
            "runtime",
            "--entitlements"
        ])
        .arg(&entitlements)
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let digest = std::process::Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&program)
        .output()
        .unwrap();
    assert!(digest.status.success());
    std::fs::write(
        old_dir.join("hello.sha256"),
        String::from_utf8(digest.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap(),
    )
    .unwrap();
    let mut tracer = MacosTraceBackend::new(Options {
        twin_cache: Some(root.path().join("twins")),
        timeout_ms: Some(29_999),
        ..Options::default()
    });
    let launched = tracer.launch(LaunchSpec {
        executable: byte_path(&program),
        argv: vec![program.as_os_str().as_bytes().to_vec()],
        environment: vec![],
        cwd: byte_path(root.path()),
        policy: LaunchPolicy {
            persistence: PersistencePolicy::LocalDevelopment,
            inherited_fds: vec![TracedFd(0), TracedFd(1), TracedFd(2)],
            interpose: false,
            descriptor_limit: None,
        },
        sandbox: SandboxRequirement::Required(profile(root.path())),
    });
    record_twin_metadata(&root.path().join("twins"));
    let process = launched.expect("old-policy cached program returns a stopped handle");
    let first = tracer.next_event();
    tracer
        .terminate(process, TerminationPolicy::Immediate)
        .unwrap();
    assert!(matches!(first.unwrap(), TraceEvent::ThreadStarted { .. }));
    let rebuilt: Vec<_> = std::fs::read_dir(root.path().join("twins"))
        .unwrap()
        .map(|entry| entry.unwrap().path().join("hello"))
        .filter(|path| path.is_file() && path != &program)
        .collect();
    assert_eq!(rebuilt.len(), 1, "old-policy twin must be rebuilt");
    let signature = std::process::Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(&rebuilt[0])
        .output()
        .unwrap();
    assert!(signature.status.success());
    assert!(String::from_utf8_lossy(&signature.stderr)
        .lines()
        .any(|line| line.starts_with("CodeDirectory ") && line.contains("flags=0x2(adhoc)")));
}
