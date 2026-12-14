#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "support/twinsign.rs"]
mod twinsign;

#[test]
fn twinsign_routed_exec() {
    twinsign::check("exec", false, true);
}

#[test]
fn twinsign_routed_spawn() {
    twinsign::check("spawn", false, true);
}

#[test]
fn twinsign_routed_actions() {
    twinsign::check("action", false, true);
}

#[test]
fn twinsign_routed_link() {
    twinsign::check("exec", true, true);
}

#[test]
fn twinsign_routed_round1_control() {
    twinsign::view("control", true);
}

#[test]
fn twinsign_routed_round1_swap() {
    twinsign::view("overwrite", true);
}

#[test]
fn twinsign_routed_round1_link() {
    twinsign::view("through-link", true);
}

#[test]
fn twinsign_routed_round2_binary() {
    twinsign::view("binary", true);
}

#[test]
fn twinsign_routed_round3_interp_control() {
    twinsign::view("interp-control", true);
}

#[test]
fn twinsign_routed_round3_interp_edit() {
    twinsign::view("interp-edit", true);
}

#[test]
fn twinsign_routed_round3_interp_only() {
    twinsign::view("interp-only", true);
}

#[test]
fn twinsign_routed_round3_directory() {
    twinsign::view("directory", true);
}
