//! Test-only order of a provider executable's exit against its owner's.
//!
//! The provider reports each step over a socket the test listens on, and a held
//! provider waits there for one reply. The test replies only once a group sample
//! shows the provider with parent PID 1. A provider that cannot report panics
//! with a line starting `exit order:`, which the test refuses.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::OnceLock;
use std::time::Duration;

/// Longest wait for the test's reply; after it the order counts as missed.
const LIMIT: Duration = Duration::from_secs(30);

struct Witness {
    stream: UnixStream,
    /// `<role>:exit` or `<role>:request`.
    hold: String,
}
static WITNESS: OnceLock<Witness> = OnceLock::new();

fn say(witness: &Witness, step: &str) {
    writeln!(&witness.stream, "{step}").expect("exit order: step not recorded");
}
/// Report `step`, then wait for the test's one reply. False when it never came.
fn hold(witness: &Witness, step: &str) -> bool {
    say(witness, step);
    let mut reply = String::new();
    let answered = BufReader::new(&witness.stream).read_line(&mut reply);
    if answered.is_ok() && reply == "sampled\n" {
        return true;
    }
    say(witness, "expired");
    false
}
fn chosen(role: &str, kind: &str) -> Option<&'static Witness> {
    WITNESS
        .get()
        .filter(|witness| witness.hold == format!("{role}:{kind}"))
}

/// Report this executable, its role, the hold it was given and its session.
pub fn started(role: &str) {
    let Some(path) = std::env::var_os("UMBRA_PROVIDER_EXIT_SOCKET") else {
        return;
    };
    let hold = std::env::var("UMBRA_PROVIDER_EXIT_HOLD").expect("exit order: no hold chosen");
    let stream = UnixStream::connect(path).expect("exit order: no listener");
    stream
        .set_read_timeout(Some(LIMIT))
        .expect("exit order: no bound");
    let witness = WITNESS.get_or_init(|| Witness { stream, hold });
    let program = std::env::current_exe().expect("exit order: no program path");
    let session = rustix::process::getsid(None).expect("exit order: no session");
    say(
        witness,
        &format!(
            "ready {role} {} {} {} {}",
            witness.hold,
            std::process::id(),
            session.as_raw_nonzero(),
            program.display()
        ),
    );
}
/// After serving: a chosen provider stays until a sample shows it without its owner.
pub fn ended(role: &str, failed: bool) {
    let Some(witness) = chosen(role, "exit") else {
        return;
    };
    if failed {
        hold(witness, "held");
    } else {
        say(witness, "finished");
    }
}
/// Before a chosen request runs: keep it pending until a sample shows its
/// provider without the owner that asked.
pub fn pending(role: &str) {
    if let Some(witness) = chosen(role, "request") {
        if hold(witness, "pending") {
            say(witness, "resumed");
        }
    }
}
/// The chosen request ran.
pub fn answered(role: &str) {
    if let Some(witness) = chosen(role, "request") {
        say(witness, "answered");
    }
}
