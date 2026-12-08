#![cfg(feature = "spec-trace")]

#[test]
fn missing_sink_and_invalid_startup_are_visible() {
    let Ok(mode) = std::env::var("UMBRA_TRACE_FAILURE_CASE") else {
        for mode in ["record", "startup"] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "missing_sink_and_invalid_startup_are_visible",
                    "--nocapture",
                ])
                .env("UMBRA_TRACE_FAILURE_CASE", mode)
                .status()
                .unwrap();
            assert!(status.success(), "{mode} failure was not reported");
        }
        return;
    };
    assert_eq!(umbra_spec_trace::capture_failures(), 0);
    match mode.as_str() {
        "record" => umbra_spec_trace::record("example.Action", umbra_spec_trace::json!({})),
        "startup" => {
            std::env::set_var("UMBRA_SPEC_TRACE_ADDR", "invalid-address");
            umbra_spec_trace::start_from_env("Harness");
        }
        _ => panic!("unknown failure case"),
    }
    assert!(umbra_spec_trace::process().is_none());
    assert!(umbra_spec_trace::capture_failures() > 0);
}
