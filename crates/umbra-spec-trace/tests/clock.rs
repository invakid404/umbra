#![cfg(feature = "spec-trace")]

#[test]
fn cross_process_clock_spread() {
    let output = std::env::var("UMBRA_SPEC_TRACE_OUTPUT").expect("clock output required");
    let run = std::env::var("UMBRA_SPEC_TRACE_RUN").expect("clock run identity required");
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_spec-trace-clock"))
        .args([output, run])
        .status()
        .unwrap();
    assert!(status.success(), "clock qualification failed");
}
