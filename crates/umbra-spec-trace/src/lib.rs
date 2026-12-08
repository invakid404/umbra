//! Test-only protocol observations. Ordinary callers use a local no-op macro
//! and do not depend on this crate.

#[cfg(feature = "spec-trace")]
pub mod recorder;

#[cfg(feature = "spec-trace")]
mod sink;

#[cfg(feature = "spec-trace")]
pub mod context;

#[cfg(feature = "spec-trace")]
pub mod harness;

#[cfg(feature = "spec-trace")]
pub use serde_json::json;

#[cfg(feature = "spec-trace")]
static PROCESS: std::sync::OnceLock<recorder::Recorder> = std::sync::OnceLock::new();

#[cfg(feature = "spec-trace")]
static MISSING_SINK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Includes observations attempted before startup installed a sink.
#[cfg(feature = "spec-trace")]
pub fn capture_failures() -> u64 {
    u64::from(MISSING_SINK.load(std::sync::atomic::Ordering::Acquire))
        + PROCESS.get().map_or(0, recorder::Recorder::failures)
}

/// Install the harness-opened sink eagerly, before any instrumented work.
#[cfg(feature = "spec-trace")]
pub fn install(recorder: recorder::Recorder) -> Result<(), &'static str> {
    PROCESS
        .set(recorder)
        .map_err(|_| "trace recorder already installed")
}

/// Startup failure is reported to the harness, without altering product work.
#[cfg(feature = "spec-trace")]
pub fn start_from_env(role: &str) {
    let start = || -> Result<(), Box<dyn std::error::Error>> {
        let address = std::env::var("UMBRA_SPEC_TRACE_ADDR")?.parse()?;
        let run = std::env::var("UMBRA_SPEC_TRACE_RUN")?;
        let producer = std::env::var("UMBRA_SPEC_TRACE_PRODUCER")?;
        let recorder = recorder::Recorder::connect(address, run, producer, role.into())?;
        install(recorder)?;
        record("trace.Start", json!({"role": role}));
        Ok(())
    };
    if let Err(error) = start() {
        MISSING_SINK.store(true, std::sync::atomic::Ordering::Release);
        eprintln!("spec-trace startup failure: {error}");
    }
}

#[cfg(feature = "spec-trace")]
pub fn process() -> Option<&'static recorder::Recorder> {
    PROCESS.get()
}

#[cfg(feature = "spec-trace")]
pub fn record(name: &str, fields: serde_json::Value) {
    if let Some(recorder) = PROCESS.get() {
        recorder.record(name, fields);
    } else {
        MISSING_SINK.store(true, std::sync::atomic::Ordering::Release);
    }
}

/// Disabled observations do not evaluate or type-check their arguments.
#[cfg(not(feature = "spec-trace"))]
#[macro_export]
macro_rules! spec_event {
    ($($tokens:tt)*) => {};
}

#[cfg(feature = "spec-trace")]
#[macro_export]
macro_rules! spec_event {
    ($name:literal, $fields:expr) => {
        $crate::record($name, $fields)
    };
}

#[cfg(all(test, not(feature = "spec-trace")))]
mod tests {
    #[test]
    fn disabled_event_does_not_evaluate_or_resolve_arguments() {
        // These names deliberately do not exist.
        spec_event!(missing_recorder, "example.Action", missing_fields());
    }
}
