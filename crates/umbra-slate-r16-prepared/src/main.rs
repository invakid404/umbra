//! Test-only CLI composition with native export preparation before tracee launch.
use clap::Parser;
use std::{
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};
use umbra_core::{RunId, UmbraError};
use umbra_supervisor::{RunObserver, RunOutcome};
fn seed_error(context: impl Into<String>) -> UmbraError {
    UmbraError::new(umbra_core::ErrorKind::Io, "fixture.seed", context)
}
struct Prepared {
    workspace: std::path::PathBuf,
}
impl RunObserver for Prepared {
    fn prepared(&mut self, run_id: RunId) -> umbra_core::Result<()> {
        // The UUID comes from the supervisor, never from arbitrary shell input.
        // Mirror the absolute logical workspace below the admitted run root.
        let path = std::path::PathBuf::from(format!("/umbra/runs/{}/root", run_id.0))
            .join(
                self.workspace
                    .strip_prefix("/")
                    .expect("absolute workspace"),
            )
            .join("dst");
        let path = path.to_str().expect("test workspace is UTF-8");
        let mut child = Command::new("docker")
            .args(["exec", "umbra-m1-transport-raw-ganesha", "sh", "-c",
                "set -eu; mkdir -m 777 -p \"${1%/*}\"; test ! -e \"$1\"; printf 'C16 incumbent must survive unchanged\\n' > \"$1\"; chmod 666 \"$1\"",
                "c16-seed", &path])
            .stdin(Stdio::null()).spawn().map_err(|e| seed_error(format!("native export seed spawn: {e}")))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| seed_error(format!("native seed wait: {e}")))?
            {
                if !status.success() {
                    return Err(seed_error(format!("native export seed failed: {status}")));
                }
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(seed_error(
                    "native export seed deadline; no tracee launched",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        eprintln!("C16 incumbent seeded before launch: {path}");
        eprintln!("umbra: run {} prepared", run_id.0);
        Ok(())
    }
    fn finished(&mut self, outcome: &RunOutcome) {
        eprintln!(
            "umbra: run {} finished: {:?} after {} process exits",
            outcome.run_id.0, outcome.root_status, outcome.processes_exited
        );
    }
    fn teardown_warning(&mut self, error: &UmbraError) {
        eprintln!("provider teardown warning: {error}");
    }
}
fn main() -> ExitCode {
    umbra_isolation::guardian_entry();
    let cli = umbra_cli::Cli::parse();
    assert!(cli.storage.storage_root.is_none());
    assert!(cli.starts_a_supervised_run());
    umbra_isolation::isolate_run();
    let umbra_cli::commands::Command::Run(args) = cli.command else {
        unreachable!()
    };
    assert!(args.agent.is_none());
    let workspace = std::fs::canonicalize(&args.workspace).expect("canonical workspace");
    let result = umbra_cli::composition::load_registry(&args.registry)
        .and_then(|registry| {
            umbra_cli::composition::run_spec(args, registry, Some(Box::new(Prepared { workspace })))
        })
        .and_then(umbra_supervisor::run);
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
