//! Appends and descriptor copies on routed files (#161): one case of
//! `experiments/fixtures/umbra-routed-append.c` per test.
//!
//! `umbra-routed-append.expected` holds the lines each case prints, taken from
//! native runs, and names each case where a routed run is known to differ. A
//! test compares every line, the exit code, the completion record and the bytes
//! in the export. It prints the run's stderr when any of them is wrong. No test
//! here compares a time with a clock.
use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;

const EXPECTED: &str =
    include_str!("../../../../experiments/fixtures/umbra-routed-append.expected");
const HOST_FILE: &str = "hostfile.txt";
/// Access and modification time of the host's file before each run, in
/// nanoseconds.
const HOST_TIMES: (u64, u64) = (800_000_000_000_000_003, 900_000_000_000_000_001);

struct Expected {
    lines: Vec<&'static str>,
    /// The exit code, or the refusal that ends the run.
    end: Result<i32, &'static str>,
    /// After a refusal: a file and what the store holds of it.
    stored: Option<(&'static str, Vec<u8>)>,
}

fn expected(case: &str) -> Expected {
    let title = format!("[{case}] ");
    let mut section = EXPECTED
        .lines()
        .skip_while(|line| !line.starts_with(&title))
        .take_while(|line| !line.is_empty());
    let head = section.next().expect("a section for this case");
    let mut found = Expected {
        lines: Vec::new(),
        end: head
            .strip_prefix(&title)
            .and_then(|kind| kind.strip_prefix("refused: "))
            .map_or(Ok(i32::MIN), Err),
        stored: None,
    };
    for line in section {
        if let Some(code) = line.strip_prefix("exit ") {
            found.end = Ok(code.parse().unwrap());
        } else if let Some(stored) = line.strip_prefix("stored ") {
            let (name, bytes) = stored.split_once(' ').unwrap();
            found.stored = Some((name, bytes.replace('|', "\n").into_bytes()));
        } else if line.starts_with("routed: ") {
            found.lines.push(line);
        } else {
            assert!(line.starts_with("natively: "), "{line}");
        }
    }
    assert_ne!(found.end, Ok(i32::MIN), "{case}: no exit code");
    found
}

/// The components of one file of the run's folder, below the export root.
fn stored_path(run: &Run, name: &str) -> Vec<Vec<u8>> {
    let mut path = shadow_path(run);
    *path.last_mut().unwrap() = name.as_bytes().to_vec();
    path
}

const FNV_START: u64 = 1_469_598_103_934_665_603;
fn fnv(start: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(start, |sum, byte| {
        (sum ^ u64::from(*byte)).wrapping_mul(1_099_511_628_211)
    })
}

/// Whether the store holds exactly these bytes under this name. For a small file:
/// every byte is compared.
pub(super) fn stored_is(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
    bytes: &[u8],
) -> Result<(), String> {
    let mut got = Vec::new();
    let found = read_stored(host, port, components, |part| got.extend_from_slice(part))?;
    if found.is_some() && got == bytes {
        return Ok(());
    }
    Err(format!(
        "the store before the file is closed: {:?}, expected {:?}",
        found.map(|_| String::from_utf8_lossy(&got)),
        String::from_utf8_lossy(bytes)
    ))
}

/// Length and FNV-1a sum of a stored file. `None` is a name the store does not hold.
fn stored_sum(host: &str, port: u16, components: &[Vec<u8>]) -> Result<Option<(u64, u64)>, String> {
    let mut sum = FNV_START;
    let size = read_stored(host, port, components, |part| sum = fnv(sum, part))?;
    Ok(size.map(|size| (size, sum)))
}

/// Gives every byte of a stored file to `part`, over one connection, and answers
/// its length. `None` is a name the store does not hold; an error is a fixture
/// that did not answer.
fn read_stored(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
    mut part: impl FnMut(&[u8]),
) -> Result<Option<u64>, String> {
    let failed = |what: &str, error: &dyn std::fmt::Debug| format!("fixture: {what}: {error:?}");
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    let deadline = config.limits.default_deadline;
    let mut transport =
        LibnfsRawTransport::connect(config).map_err(|error| failed("connect", &error))?;
    let mut handle = transport
        .root_filehandle(deadline)
        .map_err(|error| failed("root", &error))?;
    let mut size = 0;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        let (next, found) = match transport.lookup(&handle, &name, AttrMask::STAT, deadline) {
            Ok(found) => found,
            Err(umbra_storage_nfs_userspace::error::FacadeError::Protocol(error))
                if error.status == umbra_storage_nfs_userspace::error::Nfs4Status::NOENT =>
            {
                return Ok(None)
            }
            Err(error) => return Err(failed("LOOKUP", &error)),
        };
        handle = next;
        size = found.size.unwrap_or(0);
    }
    let mut at = 0;
    while at < size {
        let bytes = transport
            .read(
                &handle,
                umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
                at,
                // Below the client's 1 MiB limit for one reply.
                (size - at).min(1 << 19) as u32,
                deadline,
            )
            .map_err(|error| failed("READ", &error))?
            .data;
        if bytes.is_empty() {
            return Err(format!("the store ended at {at} of {size}"));
        }
        part(&bytes);
        at += bytes.len() as u64;
    }
    Ok(Some(size))
}

/// The length and sum in the program's own last line, where it has one.
fn final_sum(lines: &[&str]) -> Option<(u64, u64)> {
    let line = lines.iter().find(|line| line.contains(" final len="))?;
    let field = |name: &str| {
        let rest = line.split_once(name).unwrap().1;
        rest.split(' ').next().unwrap()
    };
    Some((
        field("len=").parse().unwrap(),
        u64::from_str_radix(field("fnv="), 16).unwrap(),
    ))
}

/// Reads the store while the program waits, and says what is wrong with it. It
/// does not panic: the program is still running, and its own lines say more.
type Look<'a> = &'a dyn Fn(&Run) -> Result<(), String>;

struct Ended {
    run: Run,
    stdout: String,
    /// What the look at the store found, where there was to be one.
    looked: Result<(), String>,
}

/// A program, its case, the file the harness seeds, and the file the case uses.
struct Case<'a> {
    program: &'a Path,
    name: &'a str,
    seed: (&'a str, &'a [u8]),
    destination: &'a str,
    /// Whether the program takes the destination or its folder.
    by_file: bool,
}

/// One case of another fixture that connects to `UMBRA_STORED_PORT` after its
/// sync call. `look` reads the store before the program goes on.
pub(super) fn launch_stored(
    scratch: &Path,
    host: &str,
    port: u16,
    program: &Path,
    name: &str,
    look: Look,
) -> Run {
    let case = Case {
        program,
        name,
        seed: ("seed.txt", b"seed\n"),
        destination: "out.txt",
        by_file: true,
    };
    let Ended {
        run,
        stdout,
        looked,
    } = launch_case(scratch, host, port, &case, Some(look));
    if let Err(wrong) = looked {
        panic!("{name}: {wrong}\n{stdout}\nstderr:\n{}", run.stderr);
    }
    run
}

/// One supervised case. With `pause`, the program stops after its first fsync
/// until `pause` has looked at the store.
fn launch_case(scratch: &Path, host: &str, port: u16, case: &Case, pause: Option<Look>) -> Ended {
    let workspace = scratch.join("workspace");
    let state = scratch.join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(workspace.join(case.seed.0), case.seed.1).unwrap();
    let at = |nanos| std::time::UNIX_EPOCH + std::time::Duration::from_nanos(nanos);
    std::fs::File::options()
        .write(true)
        .open(workspace.join(case.seed.0))
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(at(HOST_TIMES.0))
                .set_modified(at(HOST_TIMES.1)),
        )
        .unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let registry = registry(scratch, host, port);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let meeting = listener.local_addr().unwrap();

    let destination = workspace.join(case.destination);
    let mut command = Command::new(binaries().join("umbra"));
    command
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental");
    if pause.is_some() {
        command
            .arg("--env")
            .arg(format!("UMBRA_STORED_PORT={}", meeting.port()));
    }
    let mut child = command
        .arg("--")
        .arg(case.program)
        .arg(case.name)
        .arg(if case.by_file {
            &destination
        } else {
            &workspace
        })
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("umbra run");
    let mut output = child.stdout.take().unwrap();
    let errors = child.stderr.take().unwrap();
    let (name, named) = mpsc::channel();
    let stdout = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        output.read_to_end(&mut bytes).unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let stderr = std::thread::spawn(move || {
        let mut text = String::new();
        for line in BufReader::new(errors).split(b'\n') {
            let line = String::from_utf8_lossy(&line.unwrap()).into_owned();
            if let Some(id) = line
                .strip_prefix("umbra: run ")
                .and_then(|line| line.strip_suffix(" prepared"))
            {
                let _ = name.send(RunId(uuid::Uuid::parse_str(id).unwrap()));
            }
            text.push_str(&line);
            text.push('\n');
        }
        text
    });
    let waiting = pause.is_some();
    let status = std::thread::spawn(move || {
        let status = child.wait().unwrap();
        // Ends the wait below when the program never got to its pause.
        if waiting {
            let _ = TcpStream::connect(meeting).and_then(|mut end| end.write_all(b"e"));
        }
        status.code()
    });
    let id = named.recv();
    let mut run = Run {
        run_id: id.unwrap_or(RunId(uuid::Uuid::nil())),
        status: None,
        stderr: String::new(),
        destination,
        state,
        workspace,
        registry,
    };
    let mut looked = Ok(());
    if let Some(look) = pause {
        looked = Err("the program ended before its pause".to_owned());
        let (mut peer, _) = listener.accept().unwrap();
        let mut kind = [0];
        if peer.read(&mut kind).is_ok_and(|n| n == 1) && kind == *b"s" {
            looked = look(&run);
            let _ = peer.write_all(b"g");
        }
    }
    run.status = status.join().unwrap();
    run.stderr = stderr.join().unwrap();
    let stdout = stdout.join().unwrap();
    assert!(
        !run.run_id.0.is_nil(),
        "{}: no run was prepared\n{stdout}\nstderr:\n{}",
        case.name,
        run.stderr
    );
    Ended {
        run,
        stdout,
        looked,
    }
}

/// The eight free writers: every record has its own place, and each writer's
/// records follow its own order.
fn check_records(lines: &[&str]) -> Result<(), String> {
    let mut ends = Vec::new();
    for line in lines
        .iter()
        .filter_map(|line| line.strip_prefix("routed: each record "))
    {
        let mut last = 0;
        for (turn, record) in line.split(' ').skip(1).enumerate() {
            let end = record
                .strip_prefix(&format!("{turn}:7/0@"))
                .and_then(|end| end.parse::<u64>().ok())
                .filter(|end| *end > last)
                .ok_or_else(|| line.to_owned())?;
            last = end;
            ends.push(end);
        }
    }
    ends.sort_unstable();
    let whole: Vec<u64> = (1..=80).map(|n| 5 + 7 * n).collect();
    (ends == whole).then_some(()).ok_or(format!("{ends:?}"))
}

/// Modification and access time as the fixture's own file system has them.
/// `None` is a name the store does not hold; an error is a fixture that did not
/// answer, or a `docker` that did not start.
fn stored_times(run: &Run, name: &str) -> Result<Option<String>, String> {
    let container = input("UMBRA_NFS_FIXTURE_CONTAINER").expect("the fixture's container");
    let path = stored_path(run, name)
        .iter()
        .map(|part| String::from_utf8(part.clone()).unwrap())
        .collect::<Vec<_>>()
        .join("/");
    let output = Command::new("docker")
        .arg("exec")
        .arg(container)
        .args(["stat", "-c", "m=%.9Y a=%.9X"])
        .arg(format!("/{path}"))
        .output()
        .map_err(|error| format!("precondition: docker did not start: {error}"))?;
    let said = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        let times = String::from_utf8(output.stdout).unwrap();
        Ok(Some(times.trim().to_owned()))
    } else if output.status.code() == Some(1) && said.contains("No such file") {
        Ok(None)
    } else {
        Err(format!(
            "precondition: the fixture's container did not answer: {said}"
        ))
    }
}

pub(super) fn check(case: &str) {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    // What the store holds after the call. A copy of a host file does not take its
    // access time along, so that half is not compared where the call leaves it out.
    let times = match case {
        "times-omit-m-host" => Some("m=900000000.000000001 a=1000000000.000000005"),
        "times-omit-a-host" => Some("m=1100000000.000000007 a="),
        "times-kept" | "times-kept-host" | "times-kept-rdonly" => {
            Some("m=1100000000.000000007 a=1000000000.000000005")
        }
        _ => None,
    };
    if times.is_some() && input("UMBRA_NFS_FIXTURE_CONTAINER").is_none() {
        return;
    }
    let want = expected(case);
    let name = if matches!(case, "hostfile" | "host-times")
        || (case.starts_with("times-") && case.ends_with("-host"))
    {
        HOST_FILE.to_owned()
    } else {
        format!("{case}.txt")
    };
    let last = final_sum(&want.lines);
    let scratch = tempfile::tempdir().unwrap();
    // After fsync answers, and before any later call, the store has every byte.
    let look = |run: &Run| {
        let got = stored_sum(&host, port, &stored_path(run, &name))?;
        if got != last {
            return Err(format!(
                "the store before the descriptor is used again: {got:?}, expected {last:?}"
            ));
        }
        // On its own line: the test runner's line has no end yet.
        println!("\nrouted: {case} stored before close");
        Ok(())
    };
    let pause = matches!(case, "sync" | "rdonly-sync" | "synced" | "plain-synced");
    let binary = fixture_binary(
        scratch.path(),
        "umbra-routed-append",
        "UMBRA_ROUTED_APPEND_PATH",
    );
    let Ended {
        run,
        stdout,
        looked,
    } = launch_case(
        scratch.path(),
        &host,
        port,
        &Case {
            program: &binary,
            name: case,
            seed: (HOST_FILE, b"base\n"),
            destination: &format!("{case}.txt"),
            by_file: false,
        },
        pause.then_some(&look as Look),
    );

    let all: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("routed: "))
        .collect();
    let lines: Vec<&str> = all
        .iter()
        .copied()
        .filter(|line| !line.starts_with("routed: each record"))
        .chain(
            all.iter()
                .copied()
                .filter(|line| line.starts_with("routed: each records-once")),
        )
        .collect();
    let mut wrong = Vec::new();
    for at in 0..lines.len().max(want.lines.len()) {
        let (got, wanted) = (lines.get(at), want.lines.get(at));
        if got != wanted {
            wrong.push(format!("line {at}: {got:?}, expected {wanted:?}"));
            break;
        }
    }
    wrong.extend(looked.err());
    let done = journal_records_completion(&run);
    let (code, finished) = match want.end {
        Ok(code) => (code, true),
        Err(reason) => {
            if !run.stderr.contains(reason) {
                wrong.push(format!("no refusal `{reason}`"));
            }
            (1, false)
        }
    };
    if (run.status, done) != (Some(code), finished) {
        wrong.push(format!(
            "exit {:?}, completed {done}; expected exit {code}, completed {finished}",
            run.status
        ));
    }
    if case == "each" {
        wrong.extend(check_records(&all).err());
    }
    if let Some((name, bytes)) = &want.stored {
        let got = read_through_client(&host, port, &stored_path(&run, name));
        if got.as_ref() != Some(bytes) {
            wrong.push(format!("stored {name}: {got:?}"));
        }
    } else if last.is_some() {
        let got = stored_sum(&host, port, &stored_path(&run, &name));
        if got != Ok(last) {
            wrong.push(format!("stored {name}: {got:?}, expected {last:?}"));
        }
    }
    if let Some(times) = times {
        match stored_times(&run, &name) {
            Ok(Some(got)) if got.starts_with(times) => {}
            Ok(Some(got)) => wrong.push(format!("stored times {got}, expected {times}")),
            Ok(None) => wrong.push(format!("the store has no {name}")),
            Err(unread) => wrong.push(unread),
        }
    }
    if std::fs::read(run.workspace.join(HOST_FILE)).unwrap() != b"base\n"
        || std::fs::read_dir(&run.workspace).unwrap().count() != 1
    {
        wrong.push("the host's folder changed".into());
    }
    if !wrong.is_empty() {
        println!("stdout:\n{stdout}\nstderr:\n{}", run.stderr);
        panic!("{case}: {}", wrong.join("; "));
    }
    // With `append`: other tests of this program print `routed: dup verified`, and
    // CI counts each case's line exactly once.
    println!("\nrouted: append {case} verified");
}
