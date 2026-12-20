//! Native and routed answers for sequential reads and directory refills.
#![cfg(all(target_os = "macos", target_arch = "aarch64"))]
use std::{
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};
const EXPORT: &[u8] = b"umbra";
const RUN_PARENT: &[u8] = b"runs";
fn binaries() -> PathBuf {
    std::env::var_os("UMBRA_BIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_BIN_EXE_umbra"))
                .parent()
                .unwrap()
                .to_owned()
        })
}
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root")
}
fn registry(scratch: &Path, host: &str, port: u16) -> PathBuf {
    let repository = repository();
    let binaries = binaries();
    let bytes =
        |path: &Path| -> serde_json::Value { serde_json::json!(path.as_os_str().as_bytes()) };
    let descriptor = |package: &str, capabilities: &[&str], options: Vec<u8>| {
        let mut value: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                repository
                    .join("crates")
                    .join(package)
                    .join("provider.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let executable = binaries.join(package);
        assert!(
            executable.is_file(),
            "build the workspace binaries first: {}",
            executable.display()
        );
        value["executable"] = bytes(&executable);
        value["capabilities"] = serde_json::json!(capabilities);
        value["options"] = serde_json::json!(options);
        value
    };
    let configuration = serde_json::json!({
        "host": host.as_bytes(),
        "port": port,
        "export": EXPORT,
        "run_parent": RUN_PARENT,
        "root_anchor": b"root",
        "control_anchor": b"control",
        "deadline": {"millis": 10_000},
    });
    let registry = serde_json::json!({"timeout_ms": 12_000, "providers": {
        "platform": descriptor(
            "umbra-platform-macos",
            &[
                "sandboxed-stopped-launch-v1",
                "experimental-syscall-rewrite-v1",
                "experimental-userspace-interpose-v1",
            ],
            vec![],
        ),
        "journal": descriptor("umbra-journal-file", &[], vec![]),
        "storage": descriptor(
            "umbra-storage-nfs-userspace",
            &["userspace-nfsv4-v1", "experimental-userspace-routing-v1"],
            serde_json::to_vec(&configuration).unwrap(),
        ),
    }});
    let path = scratch.join("registry.json");
    std::fs::write(&path, serde_json::to_vec(&registry).unwrap()).unwrap();
    path
}

fn compare(cases: &[&str], name: &str) {
    let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
        assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
        return;
    };
    let (host, port) = target.rsplit_once(':').unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let program = root.join("pace");
    let descriptors = name.starts_with("routed_descriptor_");
    let base_reads = name.starts_with("routed_base_read_");
    let source = if base_reads {
        "experiments/fixtures/routed-base-read.c"
    } else if descriptors {
        "experiments/fixtures/routed-descriptors.c"
    } else {
        "experiments/fixtures/routed-pace.c"
    };
    assert!(Command::new("cc")
        .arg(repository().join(source))
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let registry = registry(&root, host, port.parse().unwrap());
    #[cfg(feature = "descriptor-work")]
    let mut measurements = Vec::new();
    for &case in cases {
        let mut native = Vec::new();
        let control = case == "cont" && cfg!(feature = "descriptor-work");
        for (routed, cold) in [(false, false), (true, true), (true, false)] {
            if cold && !control {
                continue;
            }
            let scratch = tempfile::tempdir_in(&root).unwrap();
            let workspace = scratch.path().join("workspace");
            let state = scratch.path().join("state");
            fs::create_dir(&workspace).unwrap();
            fs::create_dir(&state).unwrap();
            let seed: Vec<u8> = (0..5000).map(|i| (i % 251) as u8).collect();
            fs::write(workspace.join("seed"), &seed).unwrap();
            let entries = workspace.join("entries");
            let work = case.starts_with("depth") || case.starts_with("piece-");
            let _base_files;
            let mut files = scratch.path().to_owned();
            if base_reads {
                fs::write(workspace.join("data"), b"abcdefghij").unwrap();
                if work {
                    // /private/tmp/<dir>/a/b/0 has six resolved components.
                    let outside = tempfile::tempdir_in("/private/tmp").unwrap();
                    // Match the piece reading's nine components (ten store requests).
                    files = outside.path().join(if case.starts_with("depth") {
                        "a/b"
                    } else {
                        "a/b/c/d/e"
                    });
                    fs::create_dir_all(&files).unwrap();
                    let size: usize = if case.starts_with("depth") { 26 } else { 2500 };
                    let contents: Vec<u8> = (0..size).map(|i| b'a' + (i % 26) as u8).collect();
                    for i in 0..16 {
                        let n = if size == 2500 && i < 2 { 2304 } else { size };
                        fs::write(files.join(i.to_string()), &contents[..n]).unwrap();
                    }
                    _base_files = outside;
                }
            }
            let listing = matches!(case, "markers" | "cont");
            if listing {
                for &n in if case == "markers" {
                    &[1, 16][..]
                } else {
                    &[128][..]
                } {
                    let dir = workspace.join(format!("base{n}"));
                    fs::create_dir(&dir).unwrap();
                    for i in 0..n {
                        fs::write(dir.join(format!("f{i:03}")), []).unwrap();
                    }
                }
            }
            if case == "pages" {
                fs::create_dir(&entries).unwrap();
                for i in 0..64 {
                    let path = entries.join(format!("e{i:03}"));
                    if i % 2 == 0 {
                        fs::write(path, b"base").unwrap();
                    } else {
                        fs::create_dir(path).unwrap();
                    }
                }
            }
            if descriptors {
                fs::create_dir(&entries).unwrap();
            }
            let trace = scratch.path().join("work");
            let mut cmd = if routed {
                let mut cmd = Command::new(binaries().join("umbra"));
                if base_reads || matches!(case, "work" | "markers" | "cont") {
                    fs::write(&trace, []).unwrap();
                    cmd.env("UMBRA_DESCRIPTOR_WORK", &trace);
                    if control {
                        cmd.env("UMBRA_PREFIX_CONTROL", if cold { "1" } else { "0" });
                    }
                }
                cmd.args(["run", "--registry"])
                    .arg(&registry)
                    .arg("--workspace")
                    .arg(&workspace)
                    .arg("--state-dir")
                    .arg(&state)
                    .args(["--experimental", "--"])
                    .arg(&program);
                cmd
            } else {
                let mut cmd = Command::new(&program);
                cmd.current_dir(&workspace);
                cmd
            };
            cmd.arg(case);
            if work {
                cmd.arg(&files);
            }
            if listing {
                cmd.arg(&workspace);
            }
            let output = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            println!(
                "routed: case={case} supervised={routed} status={} write_error={} success={}",
                output.status,
                stderr.contains("rsp") && stderr.contains(": E"),
                stderr.contains("finished: Some(Code(0))")
            );
            for line in stdout.lines().filter(|l| l.starts_with("routed:")) {
                println!("{line}");
            }
            if routed {
                assert_eq!(fs::read(workspace.join("seed")).unwrap(), seed);
                assert!(!workspace.join("created").exists());
                if case == "pages" {
                    assert_eq!(fs::read_dir(entries).unwrap().count(), 64);
                }
            }
            // The base ends the run at the failed write to an unmapped page.
            // No child answer is possible after that point.
            if routed && case == "missing" {
                assert_eq!(output.status.code(), Some(1));
                assert!(stderr.contains("rsp") && stderr.contains(": E"));
                assert!(stdout.lines().any(|l| l == "routed: destination=missing"));
                assert!(!stdout.contains("routed: n="));
                continue;
            }
            if base_reads {
                let lines: Vec<_> = stdout
                    .lines()
                    .filter(|l| l.starts_with("routed:"))
                    .map(str::to_owned)
                    .collect();
                assert_eq!(lines.len(), 1);
                if routed {
                    assert_eq!(lines, native);
                    assert_eq!(fs::read(workspace.join("data")).unwrap(), b"abcdefghij");
                    #[cfg(feature = "descriptor-work")]
                    if work || matches!(case, "writer" | "replace") {
                        let reads = read_work(&fs::read_to_string(&trace).unwrap());
                        if work {
                            let totals = reads.iter().fold([0usize; 5], |mut sum, row| {
                                for (total, count) in sum.iter_mut().zip(row) {
                                    *total += count;
                                }
                                sum
                            });
                            let calls = reads.len();
                            println!("routed: {case} reads={calls} pairs/store/nfs/frame/fetched={totals:?}");
                            measurements.push((calls, totals));
                        } else {
                            println!("routed: {case} {reads:?}");
                            assert_eq!(reads.len(), 3);
                            assert!(reads[0][1] > 0 && reads[2][1] > 0);
                            assert_eq!(reads[2][4], 3);
                            assert_eq!(
                                fs::read_to_string(&trace)
                                    .unwrap()
                                    .contains("fetched 3 store"),
                                case == "writer"
                            );
                        }
                    }
                } else {
                    native = lines;
                }
            } else if descriptors {
                let expected = if case == "handler" {
                    "routed: handler stat=5000 close=0 double=EBADF"
                } else {
                    "routed: matrix=8 double=EBADF alias=ab"
                };
                assert!(stdout.lines().any(|l| l == expected));
                if routed {
                    assert!(!workspace.join("directory").exists());
                }
            } else if !matches!(case, "read" | "pages" | "markers" | "cont") {
                let expected = match (routed, case) {
                    (true, _) => "routed: n=4097 errno=0 prefix=4097 pos=4098",
                    (false, "cross") => "routed: n=-1 errno=14 prefix=2048 pos=1",
                    _ => "routed: n=-1 errno=14 prefix=0 pos=1",
                };
                assert!(stdout.lines().any(|l| l == expected));
            }
            {
                assert!(
                    output.status.success()
                        && (!routed || stderr.contains("finished: Some(Code(0))"))
                );
            }
            #[cfg(feature = "descriptor-work")]
            if routed && matches!(case, "markers" | "cont") {
                let mut renewing = false;
                let mut count = 0usize;
                let mut counts = vec![];
                let mut active = false;
                for line in fs::read_to_string(&trace).unwrap().lines() {
                    match line {
                        "renew" => renewing = true,
                        "renewed" => renewing = false,
                        "binding" if case == "cont" => {
                            count = 0;
                            active = true;
                        }
                        "markers" => {
                            assert!(!active || counts.is_empty());
                            count = 0;
                            active = true;
                        }
                        "registration" if active && !renewing => count += 1,
                        "continuation" | "endmarkers" if active => {
                            counts.push(count);
                            active = false;
                        }
                        _ => {}
                    }
                }
                println!("routed: {case} {counts:?}");
                if case == "markers" {
                    assert_eq!(counts, [1, 16]);
                    assert_eq!(counts[1] - counts[0], 15, "marker delta {counts:?}");
                } else if cold {
                    let depth = workspace.components().count(); // replace leading slash with base128
                    let mut expected = [3 * depth + 2; 7];
                    expected[0] = 128;
                    assert_eq!(counts, expected);
                } else {
                    // The refill checks 128 child markers. On each continuation
                    // the base directory is checked again; only the root needs NFS.
                    assert_eq!(counts, [128, 1, 1, 1, 1, 1, 1]);
                }
            }
            #[cfg(feature = "descriptor-work")]
            if routed && case == "work" {
                check_work(&fs::read_to_string(trace).unwrap());
            }
        }
    }
    #[cfg(feature = "descriptor-work")]
    if name == "routed_base_read_work_live" {
        let mut ok = measurements.len() == 4;
        for (i, pair) in measurements.as_chunks::<2>().0.iter().enumerate() {
            let (n, control) = pair[0];
            let (m, seq) = pair[1];
            let (calls, bytes) = if i == 0 { (348, 79216) } else { (25, 25) };
            let ratios: Vec<_> = (0..4).map(|k| control[k] as f64 / seq[k] as f64).collect();
            println!("routed: case={i} pairs/store/nfs/frame ratios={ratios:?} returned={bytes}");
            ok &= n == calls
                && m == calls
                && control[4] == bytes
                && seq[4] == bytes
                && seq[..4].iter().all(|&x| x > 0)
                && (i != 0 || ratios[0] >= 2.)
                && ratios[1..].iter().all(|&x| x >= 8.);
        }
        assert!(ok, "routed read work");
    }
    println!("routed: {name} checked=1");
}
#[test]
fn routed_pace_directory_pages() {
    compare(&["pages"], "routed_pace_directory_pages");
}
#[test]
fn routed_pace_sequential_read() {
    compare(&["read"], "routed_pace_sequential_read");
}
#[test]
fn routed_pace_read_faults() {
    compare(
        &["missing", "protected", "cross"],
        "routed_pace_read_faults",
    );
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_descriptor_identity() {
    compare(&["identity", "handler"], "routed_descriptor_identity");
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_descriptor_work() {
    compare(&["work"], "routed_descriptor_work");
}

// The provider and supervisor append to the same file. Join the two stops
// by operation ID, leaving out writer renewals and work between stops.
#[cfg(feature = "descriptor-work")]
fn check_work(trace: &str) {
    let mut pending = std::collections::HashMap::new();
    let mut current = None;
    let mut renewing = false;
    let mut opens = Vec::new();
    let mut closes = Vec::new();
    let mut stable = Vec::new();
    for line in trace.lines() {
        let (mark, detail) = line.split_once(' ').unwrap_or((line, ""));
        match mark {
            "renew" => renewing = true,
            "renewed" => renewing = false,
            "entry" => current = Some((detail, 0usize, 0usize)),
            "registration" if !renewing => {
                if let Some((_, count, _)) = &mut current {
                    *count += 1;
                }
            }
            "walk" => current.as_mut().unwrap().2 += 1,
            "prepared" => {
                assert!(pending.insert(detail, current.take().unwrap()).is_none());
            }
            "exit" => current = pending.remove(detail),
            "commit" => {
                let Some((call, count, walks)) = current.take() else {
                    continue;
                };
                let (kind, number) = call.split_once(' ').unwrap();
                match kind {
                    "open" => opens.push(count),
                    "close" => closes.push((number, count)),
                    "stat" | "seek" | "read" if opens.len() < 10 => {
                        stable.push((kind, walks, count))
                    }
                    _ => (),
                }
            }
            _ => (),
        }
    }
    println!("routed: opens={opens:?} closes={closes:?}");
    println!("routed: stable={stable:?}");
    assert!(!renewing && pending.is_empty());
    assert_eq!(opens.len(), 10);
    assert!(opens.iter().all(|&n| n > 0));
    assert_eq!(closes.len(), 11);
    for (i, (number, _)) in closes.iter().enumerate() {
        assert_eq!(
            *number,
            if (5..9).contains(&i) {
                "399"
            } else {
                "interposer operation 4"
            }
        );
    }
    assert_eq!(stable.len(), 24);
    for group in stable.as_chunks::<6>().0 {
        for (i, (kind, walks, count)) in group.iter().enumerate() {
            assert_eq!(*kind, ["stat", "seek", "read"][i % 3]);
            assert!(*count > 0);
            assert_eq!(
                *walks,
                usize::from(i == 0),
                "{kind} repeated name resolution"
            );
        }
    }
    assert!(
        closes.iter().all(|&(_, count)| count == 0),
        "close submitted storage work"
    );
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_listing_marker_work() {
    compare(&["markers"], "routed_listing_marker_work");
}
#[cfg(feature = "descriptor-work")]
#[test]
fn routed_listing_continuation_work() {
    compare(&["cont"], "routed_listing_continuation_work");
}

// Join only the two events for this operation. Polls are outside the event
// marks; renewals can occur inside either event and belong to neither read.
#[cfg(feature = "descriptor-work")]
fn read_work(trace: &str) -> Vec<[usize; 5]> {
    let mut pending = std::collections::HashMap::new();
    let mut reads = Vec::new();
    let mut renewing = false;
    for event in trace.split("event\n").skip(1) {
        let event = event.split_once("event-end\n").unwrap().0;
        let mut row = [0usize; 5];
        let mut read = false;
        let mut prepared = None;
        let mut exit = None;
        let mut committed = false;
        for line in event.lines() {
            let (mark, detail) = line.split_once(' ').unwrap_or((line, ""));
            match mark {
                "renew" => renewing = true,
                "renewed" => renewing = false,
                _ if renewing => (),
                "entry" => read = detail.starts_with("read "),
                "prepared" => prepared = Some(detail),
                "exit" => exit = Some(detail),
                "commit" => committed = true,
                "sent" | "received" => {
                    let (size, role) = detail.split_once(' ').unwrap();
                    if mark == "sent" {
                        row[0] += 1;
                    }
                    if role == "storage provider" {
                        row[1] += usize::from(mark == "sent");
                        row[3] += size.parse::<usize>().unwrap();
                    }
                }
                "registration" => row[2] += 1,
                "fetched" => row[4] += detail.split_once(' ').unwrap().0.parse::<usize>().unwrap(),
                _ => (),
            }
        }
        if read {
            assert!(pending.insert(prepared.unwrap(), row).is_none());
        }
        if let Some(first) = exit.and_then(|id| pending.remove(id)) {
            assert!(committed);
            for (count, entry) in row.iter_mut().zip(first) {
                *count += entry;
            }
            reads.push(row);
        }
    }
    assert!(pending.is_empty() && !renewing);
    reads
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_base_read_work_live() {
    compare(
        &[
            "piece-control",
            "piece-sequential",
            "depth-control",
            "depth-sequential",
        ],
        "routed_base_read_work_live",
    );
}

#[cfg(feature = "descriptor-work")]
#[test]
fn routed_base_read_answers() {
    compare(
        &["pieces", "positions", "shared", "writer", "replace"],
        "routed_base_read_answers",
    );
}

// Count only entry through prepare. Require one matching exit and commit even
// when the trace interleaves calls. Transport marks include the length word.
#[cfg(feature = "descriptor-work")]
fn prefix_counts(trace: &str, base: &Path, kind: usize) -> Vec<[usize; 3]> {
    use std::collections::{HashMap, HashSet};
    let mut pending = HashMap::new();
    let mut seen = HashSet::new();
    let mut exiting = None;
    let mut current = None;
    let mut renewing = false;
    let mut opens = Vec::new();
    let mut listings = Vec::new();
    for line in trace.lines() {
        let (mark, detail) = line.split_once(' ').unwrap_or((line, ""));
        match mark {
            "renew" => renewing = true,
            "renewed" => renewing = false,
            _ if renewing => (),
            "entry" => {
                current = Some((
                    detail.starts_with("open ").then_some(""),
                    false,
                    [0usize; 3],
                ))
            }
            "open-path" => assert_eq!(current.as_mut().unwrap().0.replace(detail), Some("")),
            "binding" => current.as_mut().unwrap().1 = true,
            "sent" | "received" if current.is_some() => {
                let (size, role) = detail.split_once(' ').unwrap();
                if role == "storage provider" {
                    let row = &mut current.as_mut().unwrap().2;
                    row[0] += usize::from(mark == "sent");
                    row[2] += size.parse::<usize>().unwrap();
                }
            }
            "registration" if current.is_some() => current.as_mut().unwrap().2[1] += 1,
            "prepared" => {
                assert!(seen.insert(detail));
                pending.insert(detail, current.take().unwrap());
            }
            "exit" => {
                assert!(pending.contains_key(detail) && exiting.replace(detail).is_none());
            }
            "commit" => {
                assert_eq!(exiting.take(), Some(detail));
                let (open, listing, row) = pending.remove(detail).unwrap();
                if let Some(path) = open {
                    opens.push((path, row));
                }
                if listing {
                    listings.push(row);
                }
            }
            "event-end" => current = None,
            _ => (),
        }
    }
    assert!(pending.is_empty() && exiting.is_none() && !renewing);
    let deep = base.join("file");
    let pass = [
        Path::new("/bin/ls"),
        Path::new("/usr/share/zoneinfo/Etc/UTC"),
        &deep,
        base,
        Path::new("store"),
        Path::new("mixed"),
    ];
    let mut expected = pass.repeat(2);
    expected.push(Path::new("mixed/later"));
    expected.extend(pass);
    let calls = &opens[opens.len() - expected.len()..];
    for ((actual, _), path) in calls.iter().zip(expected) {
        assert_eq!(*actual, format!("{:?}", path.as_os_str().as_bytes()));
    }
    assert_eq!(listings.len(), 22);
    if kind == 0 {
        [0, 1, 2, 6, 7, 8, 13, 14, 15].map(|i| calls[i].1).to_vec()
    } else {
        listings
    }
}

#[cfg(feature = "descriptor-work")]
fn prefix_case(name: &str, kind: Option<usize>) {
    let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
        assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
        return;
    };
    let (host, port) = target.rsplit_once(':').unwrap();
    let tmp = tempfile::tempdir_in("/private/tmp").unwrap();
    let root = tmp.path();
    let program = root.join("prefix");
    assert!(Command::new("cc")
        .arg(repository().join("experiments/fixtures/routed-prefix.c"))
        .arg("-o")
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let registry = registry(root, host, port.parse().unwrap());
    let base = root.join("a/b/c/d/e");
    fs::create_dir_all(&base).unwrap();
    for file in ["file", "other", "third", "last"] {
        fs::write(base.join(file), b"x").unwrap();
    }
    let mut native = vec![];
    let mut control = vec![];
    let mut counts = vec![];
    for mode in ["native", "control", "enabled"] {
        let dir = root.join(if mode == "native" { "native" } else { "routed" });
        if mode == "enabled" {
            fs::remove_dir_all(&dir).unwrap();
        }
        let workspace = dir.join("workspace");
        fs::create_dir_all(workspace.join("mixed")).unwrap();
        fs::write(workspace.join("mixed/base"), b"x").unwrap();
        let state = dir.join("state");
        fs::create_dir(&state).unwrap();
        let trace = dir.join("work");
        fs::write(&trace, []).unwrap();
        let mut cmd = if mode == "native" {
            let mut cmd = Command::new(&program);
            cmd.current_dir(&workspace);
            cmd
        } else {
            let mut cmd = Command::new(binaries().join("umbra"));
            cmd.env("UMBRA_DESCRIPTOR_WORK", &trace)
                .env(
                    "UMBRA_PREFIX_CONTROL",
                    if mode == "control" { "1" } else { "0" },
                )
                .args(["run", "--registry"])
                .arg(&registry)
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"])
                .arg(&program);
            cmd
        };
        if kind.is_some() {
            cmd.arg(&base).arg(base.join("file"));
        }
        let output = cmd.output().unwrap();
        let lines: Vec<_> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| l.starts_with("routed:"))
            .map(str::to_owned)
            .collect();
        println!("routed: {mode} status={} {lines:?}", output.status);
        assert!(output.status.success());
        assert_eq!(lines.len(), if kind.is_some() { 9 } else { 12 });
        if mode == "native" {
            native = lines;
            continue;
        }
        assert!(String::from_utf8_lossy(&output.stderr).contains("finished: Some(Code(0))"));
        // APFS uses its own directory order; the overlay promises byte order.
        // Visibility compares every record in order on all three runs.
        if kind.is_none() {
            assert_eq!(lines, native);
        } else {
            for (actual, reference) in lines.iter().zip(&native) {
                let names = |line: &str| {
                    let mut names = line
                        .split_once(" calls=")
                        .unwrap()
                        .0
                        .split(',')
                        .map(str::to_owned)
                        .collect::<Vec<_>>();
                    names.sort();
                    names
                };
                assert_eq!(names(actual), names(reference));
            }
        }
        if mode == "control" {
            control = lines.clone();
        } else {
            assert_eq!(lines, control);
        }
        assert_eq!(fs::read_dir(workspace.join("mixed")).unwrap().count(), 1);
        if let Some(k) = kind {
            let pages = lines
                .iter()
                .map(|l| l.split_once(" calls=").unwrap().1.parse::<usize>().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(pages, [3, 2, 2, 3, 2, 2, 3, 2, 3]);
            counts.push(prefix_counts(&fs::read_to_string(trace).unwrap(), &base, k));
        }
    }
    if let Some(k) = kind {
        let totals = [&counts[0], &counts[1]].map(|rows| {
            std::array::from_fn::<_, 3, _>(|i| rows.iter().map(|row| row[i]).sum::<usize>())
        });
        println!("routed: {name} storage/nfs/bytes {totals:?} calls {counts:?}");
        let factor = if k == 0 { 1 } else { 2 };
        for i in 0..3 {
            assert!(totals[0][i] > 0 && totals[1][i] > 0);
            assert!(3 * totals[1][i] <= factor * totals[0][i]);
        }
        let ceiling = |index: usize, limit: [usize; 3]| {
            let row = counts[1][index];
            assert!(
                (0..3).all(|i| row[i] > 0 && row[i] <= limit[i]),
                "call {index}: {row:?} exceeds {limit:?}"
            );
        };
        if k == 0 {
            ceiling(5, [10, 30, 6534]);
        } else {
            for start in [0, 7, 14] {
                ceiling(start + 1, [5, 15, 3267]);
                ceiling(start + 2, [5, 15, 3267]);
                let store_end = start + 4;
                let mixed_end = if start == 14 { 21 } else { start + 6 };
                for end in [store_end, mixed_end] {
                    ceiling(end, counts[0][end]);
                }
            }
        }
    }
    println!("routed: {name} checked=1");
}
#[cfg(feature = "descriptor-work")]
#[test]
fn routed_open_prefix_work_live() {
    prefix_case("routed_open_prefix_work_live", Some(0));
}
#[cfg(feature = "descriptor-work")]
#[test]
fn routed_listing_prefix_work_live() {
    prefix_case("routed_listing_prefix_work_live", Some(1));
}
#[cfg(feature = "descriptor-work")]
#[test]
fn routed_prefix_visibility() {
    prefix_case("routed_prefix_visibility", None);
}
