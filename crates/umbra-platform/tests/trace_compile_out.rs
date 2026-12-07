#[cfg(not(feature = "spec-trace"))]
#[test]
fn observation_arguments_are_erased() {
    umbra_core::spec_event!("example.Action", {"value": nonexistent_value()});
}
