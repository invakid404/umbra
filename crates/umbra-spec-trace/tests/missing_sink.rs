#![cfg(feature = "spec-trace")]

#[test]
fn missing_sink_and_invalid_startup_are_visible() {
    assert_eq!(umbra_spec_trace::capture_failures(), 0);
    umbra_spec_trace::record("example.Action", umbra_spec_trace::json!({}));
    assert!(umbra_spec_trace::capture_failures() > 0);
    // This test binary has no other tests or threads that inspect these values.
    std::env::set_var("UMBRA_SPEC_TRACE_ADDR", "invalid-address");
    umbra_spec_trace::start_from_env("Harness");
    assert!(umbra_spec_trace::process().is_none());
    assert!(umbra_spec_trace::capture_failures() > 0);
}
