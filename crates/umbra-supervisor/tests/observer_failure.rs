//! Preparation failure must release writer ownership and permit reopening.
#![cfg(target_os = "macos")]
use std::os::unix::ffi::OsStrExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use umbra_core::provider::{encode, ProviderDescriptor, ProviderRegistry};
use umbra_core::{BytePath, RunId, UmbraError};
use umbra_supervisor::run::{CommandLaunch, RunLaunch, RunSpec};
use umbra_supervisor::{ResumeSpec, RunObserver, RunOutcome, RunPersistence, Supervisor};

struct HostilePayload;
impl std::fmt::Display for HostilePayload {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        panic!("panic payload must not be formatted");
    }
}
impl Drop for HostilePayload {
    fn drop(&mut self) {
        panic!("panic payload must not be dropped");
    }
}

struct Observer {
    failure: u8,
    id: Arc<Mutex<Option<RunId>>>,
    callbacks: Arc<Mutex<Vec<&'static str>>>,
}
impl RunObserver for Observer {
    fn stdio_adopted(&mut self) -> umbra_core::Result<()> {
        match self.failure {
            7 => panic!("stdio adoption observer failure"),
            8 => std::panic::panic_any(HostilePayload),
            _ => Ok(()),
        }
    }
    fn prepared(&mut self, run_id: RunId) -> umbra_core::Result<()> {
        assert!(
            !matches!(self.failure, 7 | 8),
            "prepared after adoption failure"
        );
        *self.id.lock().unwrap() = Some(run_id);
        match self.failure {
            1 => panic!("observer failure"),
            2 | 4 | 5 | 6 => {
                return Err(umbra_core::UmbraError {
                    diagnostics: String::new(),
                    kind: umbra_core::ErrorKind::Io,
                    operation: "test.prepared".into(),
                    context: "observer rejected preparation".into(),
                    errno: None,
                    launch_tree_terminated: false,
                });
            }
            3 => std::panic::panic_any(HostilePayload),
            _ => {}
        }
        Ok(())
    }
    fn finished(&mut self, outcome: &RunOutcome) {
        let _ = outcome;
        self.callbacks.lock().unwrap().push("finished");
    }
    fn teardown_warning(&mut self, error: &UmbraError) {
        let _ = error;
        self.callbacks.lock().unwrap().push("teardown_warning");
    }
}
fn bin(name: &str) -> BytePath {
    let executable = std::env::current_exe().expect("test binary has a path");
    let parent = executable.parent().expect("test binary has a parent");
    // Cargo 1.100 uses <profile>/build/<package>/<hash>/out for tests.
    // Older Cargo versions put them directly under <profile>/deps.
    let path = if parent.ends_with("deps") {
        parent.parent().expect("deps has a profile directory")
    } else if parent.ends_with("out")
        && parent
            .ancestors()
            .nth(3)
            .is_some_and(|p| p.ends_with("build"))
    {
        parent
            .ancestors()
            .nth(4)
            .expect("build has a profile directory")
    } else {
        parent
    };
    let p = path.join(name);
    assert!(p.is_file(), "{}", p.display());
    BytePath::new(p.as_os_str().as_bytes().to_vec()).unwrap()
}
fn descriptor(
    id: &str,
    role: &str,
    exe: BytePath,
    caps: &[&str],
    options: Vec<u8>,
) -> ProviderDescriptor {
    ProviderDescriptor {
        id: id.into(),
        role: role.into(),
        protocol_version: umbra_core::provider::PROTOCOL_VERSION,
        executable: exe,
        capabilities: caps.iter().map(|c| c.to_string()).collect(),
        options,
    }
}
fn registry(root: &Path, platform: bool) -> ProviderRegistry {
    let store = BytePath::new(root.as_os_str().as_bytes().to_vec()).unwrap();
    let mut providers = std::collections::BTreeMap::new();
    providers.insert(
        "storage".to_owned(),
        descriptor(
            "local",
            "storage",
            bin("umbra-storage-local"),
            &["local-development-v1", "experimental-open-rewrite-v1"],
            encode(&store).unwrap(),
        ),
    );
    providers.insert(
        "journal".to_owned(),
        descriptor("file", "journal", bin("umbra-journal-file"), &[], vec![]),
    );
    if platform {
        providers.insert(
            "platform".to_owned(),
            descriptor(
                "macos",
                "platform",
                bin("umbra-platform-macos"),
                &[
                    "sandboxed-stopped-launch-v1",
                    "experimental-syscall-rewrite-v1",
                    "bounded-event-poll-v1",
                ],
                vec![],
            ),
        );
    }
    ProviderRegistry {
        providers,
        timeout_ms: 20_000,
    }
}
fn locks(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            locks(&e.path(), out)
        } else if e.file_name() == "writer.lock" {
            out.push(e.path())
        }
    }
}

#[test]
fn f284_same_process_overlap() {
    use std::os::unix::process::CommandExt;
    use std::sync::mpsc;
    if std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("SKIP qualified same-process signal overlap");
        return;
    }
    fn actions() -> Vec<(usize, i32, libc::sigset_t)> {
        [libc::SIGINT, libc::SIGPIPE, libc::SIGUSR1]
            .into_iter()
            .map(|sig| unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                assert_eq!(libc::sigaction(sig, std::ptr::null(), &mut action), 0);
                (action.sa_sigaction, action.sa_flags, action.sa_mask)
            })
            .collect()
    }
    struct Hold {
        ready: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        fault: u8,
        executable: PathBuf,
    }
    impl RunObserver for Hold {
        fn finished(&mut self, _: &RunOutcome) {}
        fn teardown_warning(&mut self, error: &UmbraError) {
            eprintln!("overlap teardown warning: {error}");
        }
        fn prepared(&mut self, _: RunId) -> umbra_core::Result<()> {
            self.ready.send(()).unwrap();
            self.release.recv().unwrap();
            if self.fault == 1 {
                std::fs::remove_file(&self.executable).unwrap();
            }
            if self.fault == 2 {
                panic!("planned overlap observer unwind");
            }
            Ok(())
        }
    }
    let host_actions = actions();
    let fixture = std::env::var_os("UMBRA_F284_SIGNALS").expect("compile signal fixture");
    for (first, fault) in [(0, 0), (1, 0), (0, 1), (0, 2)] {
        let scratch = tempfile::tempdir().unwrap();
        let mut releases = Vec::new();
        let mut results = Vec::new();
        let mut threads = Vec::new();
        for index in 0..2 {
            let root = scratch.path().join(index.to_string());
            std::fs::create_dir_all(&root).unwrap();
            let workspace = root.join("workspace");
            let store = root.join("store");
            std::fs::create_dir(&workspace).unwrap();
            std::fs::create_dir(&store).unwrap();
            let exe = root.join("signal-fixture");
            std::fs::copy(&fixture, &exe).unwrap();
            let (ready_tx, ready_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            releases.push(release_tx);
            results.push(done_rx);
            threads.push(std::thread::spawn(move || unsafe {
                let mut prior: libc::sigset_t = std::mem::zeroed();
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut prior),
                    0
                );
                struct Restore(libc::sigset_t);
                impl Drop for Restore {
                    fn drop(&mut self) {
                        unsafe {
                            assert_eq!(
                                libc::pthread_sigmask(
                                    libc::SIG_SETMASK,
                                    &self.0,
                                    std::ptr::null_mut()
                                ),
                                0
                            );
                        }
                    }
                }
                let _restore = Restore(prior);
                let mut desired = prior;
                if index == 0 {
                    libc::sigdelset(&mut desired, libc::SIGUSR2);
                } else {
                    libc::sigaddset(&mut desired, libc::SIGUSR2);
                }
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_SETMASK, &desired, std::ptr::null_mut()),
                    0
                );
                let before = actions();
                let mut native = std::process::Command::new(&exe);
                native.args(["mask-verify", &index.to_string()]);
                native.pre_exec(|| {
                    libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                    Ok(())
                });
                assert!(native.status().unwrap().success(), "native thread policy");
                let spec = RunSpec {
                    registry: registry(&store, true),
                    launch: RunLaunch::Command(CommandLaunch {
                        executable: BytePath::new(exe.as_os_str().as_bytes().to_vec()).unwrap(),
                        argv: vec![
                            b"signal-fixture".to_vec(),
                            b"mask-verify".to_vec(),
                            index.to_string().into_bytes(),
                        ],
                        environment: Vec::new(),
                        cwd: BytePath::new(workspace.as_os_str().as_bytes().to_vec()).unwrap(),
                    }),
                    workspace,
                    persistence: RunPersistence::LocalDevelopment,
                    experimental: true,
                    state_root: root.join("state"),
                    observer: Some(Box::new(Hold {
                        ready: ready_tx,
                        release: release_rx,
                        fault: if index == first { fault } else { 0 },
                        executable: exe,
                    })),
                };
                let outcome = catch_unwind(AssertUnwindSafe(|| umbra_supervisor::run(spec)));
                let ok = matches!(&outcome, Ok(Ok(_)));
                eprintln!("overlap first={first} fault={fault} thread={index}: {outcome:?}");
                assert_eq!(actions(), before);
                let mut after: libc::sigset_t = std::mem::zeroed();
                assert_eq!(
                    libc::pthread_sigmask(libc::SIG_SETMASK, std::ptr::null(), &mut after),
                    0
                );
                assert_eq!(after, desired);
                done_tx.send(ok).unwrap();
            }));
            ready_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("prepared barrier");
        }
        assert_eq!(actions(), host_actions);
        releases[first].send(()).unwrap();
        let first_ok = results[first]
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        assert_eq!(
            actions(),
            host_actions,
            "first completion altered live second call"
        );
        releases[1 - first].send(()).unwrap();
        let second_ok = results[1 - first]
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(first_ok, fault == 0);
        assert!(second_ok);
        assert_eq!(actions(), host_actions);
    }
}
fn scenario(label: &str, failure: u8) {
    if std::env::var_os("UMBRA_TEST_OBSERVER").is_none()
        && std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none()
    {
        eprintln!(
            "SKIP observer integration: set UMBRA_TEST_OBSERVER or UMBRA_INTEGRATION_REQUIRED"
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    let store = store.canonicalize().unwrap();
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("input.txt"), b"x").unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let id = Arc::new(Mutex::new(None));
    let callbacks = Arc::new(Mutex::new(Vec::new()));
    let journal_log = store.join("journal-observed.log");
    let mut observed_registry = registry(&store, true);
    let journal = observed_registry.providers.get_mut("journal").unwrap();
    journal.executable = bin("umbra-fix-227-journal");
    journal.options = format!(
        "{}\n{}",
        if failure == 4 {
            "fail-close"
        } else {
            "observe"
        },
        journal_log.display()
    )
    .into_bytes();
    let storage = observed_registry.providers.get_mut("storage").unwrap();
    storage.executable = bin("umbra-fix-227-storage");
    storage.options = format!(
        "{}\n{}\n{}",
        match failure {
            5 => "release",
            6 => "close-run",
            _ => "observe",
        },
        store.display(),
        journal_log.display()
    )
    .into_bytes();
    let platform_marker = dir.path().join("platform-started");
    if failure != 0 {
        let sentinel = dir.path().join("platform-sentinel");
        std::fs::copy(
            std::path::Path::new(std::ffi::OsStr::from_bytes(
                bin("umbra-fix-227-platform-sentinel").as_ref(),
            )),
            &sentinel,
        )
        .unwrap();
        observed_registry
            .providers
            .get_mut("platform")
            .unwrap()
            .executable = BytePath::new(sentinel.as_os_str().as_bytes().to_vec()).unwrap();
    }
    let spec = RunSpec {
        registry: observed_registry,
        launch: RunLaunch::Command(CommandLaunch {
            executable: BytePath::new(b"/bin/echo".to_vec()).unwrap(),
            argv: vec![b"echo".to_vec(), b"ok".to_vec()],
            environment: Vec::new(),
            cwd: BytePath::new(workspace.as_os_str().as_bytes().to_vec()).unwrap(),
        }),
        workspace: workspace.clone(),
        persistence: RunPersistence::LocalDevelopment,
        experimental: true,
        state_root: PathBuf::from("/nonexistent/umbra-state"),
        observer: Some(Box::new(Observer {
            failure,
            id: id.clone(),
            callbacks: callbacks.clone(),
        })),
    };
    let outcome =
        catch_unwind(AssertUnwindSafe(|| umbra_supervisor::run(spec))).map_err(std::mem::forget);
    match &outcome {
        Err(_) => eprintln!("PROBE {label}: run UNWOUND past run()"),
        Ok(r) => eprintln!("PROBE {label}: run returned {r:?}"),
    }
    let mut found = Vec::new();
    locks(&store, &mut found);
    eprintln!("PROBE {label}: writer.lock count={} {found:?}", found.len());
    let run_id = if matches!(failure, 7 | 8) {
        assert!(id.lock().unwrap().is_none(), "prepared must not run");
        let ids: Vec<_> = std::fs::read_dir(&store)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter_map(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.parse().ok())
                    .map(RunId)
            })
            .collect();
        assert_eq!(ids.len(), 1, "one run directory");
        ids[0]
    } else {
        id.lock().unwrap().expect("prepared reached")
    };
    assert!(
        !platform_marker.exists(),
        "prepared failure must not request a target launch"
    );
    if failure != 0 {
        assert_eq!(
            std::fs::read(dir.path().join("platform-mounts")).unwrap(),
            b"MountTable\n"
        );
        assert_eq!(
            std::fs::read(dir.path().join("platform-capabilities")).unwrap(),
            b"Capabilities\n"
        );
    }
    let journal_events = std::fs::read_to_string(&journal_log).unwrap();
    assert_eq!(
        journal_events
            .lines()
            .filter(|line| *line == "Close")
            .count(),
        1,
        "{journal_events}"
    );
    let terminal: Vec<_> = journal_events
        .lines()
        .filter(|line| ["Close", "Release", "CloseRun"].contains(line))
        .collect();
    assert_eq!(terminal, ["Close", "Release", "CloseRun"]);
    if failure != 0 {
        assert!(!journal_events.lines().any(|line| line == "Completed"));
    }
    let resumed = Supervisor::resume(ResumeSpec {
        registry: registry(&store, true),
        run_id,
        workspace,
        persistence: RunPersistence::LocalDevelopment,
        state_root: PathBuf::from("/nonexistent/umbra-state"),
    });
    eprintln!("{label}: resume -> {resumed:?}");
    assert!(outcome.is_ok(), "prepared panic escaped run");
    let outcome = outcome.unwrap();
    if failure != 0 {
        let error = outcome.expect_err("preparation failure must return an error");
        if failure == 5 {
            assert!(error.context.contains("injected writer release"), "{error}");
        }
        if failure == 6 {
            assert!(error.context.contains("injected storage close"), "{error}");
        }
        if failure == 4 {
            assert!(error.context.contains("injected journal close"), "{error}");
        }
        assert_eq!(
            error.operation,
            if matches!(failure, 2 | 4 | 5 | 6) {
                "test.prepared"
            } else {
                "run.observer"
            }
        );
        assert!(
            callbacks.lock().unwrap().is_empty(),
            "no callbacks after failed preparation"
        );
    } else {
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(*callbacks.lock().unwrap(), vec!["finished"]);
    }
    assert!(found.is_empty(), "writer ownership stranded: {found:?}");
    assert!(resumed.is_ok(), "run cannot reopen: {resumed:?}");
    let resumed = resumed.unwrap();
    assert!(!resumed.recovery_required);
    assert_eq!(resumed.unfinished, 0);
}
#[test]
fn prepared_success_releases_writer() {
    scenario("control", 0);
}
#[test]
fn prepared_panic_returns_error_and_releases_writer() {
    scenario("panic", 1);
}

#[test]
fn prepared_error_returns_error_and_releases_writer() {
    scenario("error", 2);
}
#[test]
fn prepared_hostile_panic_payload_cannot_prevent_cleanup() {
    scenario("hostile-payload", 3);
}

#[test]
fn prepared_error_preserves_journal_close_failure() {
    scenario("close-error", 4);
}

#[test]
fn prepared_error_preserves_writer_release_failure() {
    scenario("release-error", 5);
}
#[test]
fn prepared_error_preserves_storage_close_failure() {
    scenario("storage-close-error", 6);
}

#[test]
fn stdio_adopted_panic_returns_error_and_releases_writer() {
    scenario("stdio-panic", 7);
}

#[test]
fn stdio_adopted_hostile_panic_payload_cannot_prevent_cleanup() {
    scenario("stdio-hostile-payload", 8);
}
