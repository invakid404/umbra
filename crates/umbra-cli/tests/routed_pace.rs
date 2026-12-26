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

fn certificate_answers(case: &str) {
    let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
        assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
        return;
    };
    let (host, port) = target.rsplit_once(':').unwrap();
    assert_eq!(host, "127.0.0.1");
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let program = root.join("certificates");
    assert!(Command::new("cc")
        .arg(repository().join("experiments/fixtures/routed-certificates.c"))
        .args([
            "-framework",
            "Security",
            "-framework",
            "CoreFoundation",
            "-o"
        ])
        .arg(&program)
        .status()
        .unwrap()
        .success());
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let answers = |cmd: &mut Command| {
        let output = cmd.arg(case).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let lines: Vec<_> = stdout
            .lines()
            .filter(|l| l.starts_with("routed:"))
            .map(str::to_owned)
            .collect();
        println!("routed: {case} {} {lines:?}", output.status);
        assert!(output.status.success());
        lines
    };
    let expected = if case == "other" {
        vec!["routed: open -1 errno 1".to_owned()]
    } else {
        let native = answers(&mut Command::new(&program));
        if case == "counter" {
            assert_eq!(native, ["routed: open 0 errno 0"]);
        } else {
            assert_eq!(native.len(), 3);
        }
        native
    };
    let routed = answers(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(registry(&root, host, port.parse().unwrap()))
            .arg("--workspace")
            .arg(workspace)
            .arg("--state-dir")
            .arg(root.join("state"))
            .args(["--experimental", "--"])
            .arg(program),
    );
    assert_eq!(routed, expected);
}

#[test]
fn routed_certificate_counter() {
    certificate_answers("counter");
}

#[test]
fn routed_certificate_domains() {
    certificate_answers("domains");
}

#[test]
fn routed_certificate_other_name() {
    certificate_answers("other");
}

/// One run of a check program from `experiments/fixtures`, native or routed.
struct Checked {
    lines: Vec<String>,
    /// Each distinct refusal line on the run's stderr.
    refusals: Vec<String>,
    code: Option<i32>,
    stderr: String,
}

impl Checked {
    fn finished(&self) -> &[String] {
        assert_eq!(self.code, Some(0), "{}", self.stderr);
        assert!(self.refusals.is_empty(), "{:?}", self.refusals);
        let (last, lines) = self.lines.split_last().expect("no answers");
        assert_eq!(last, "routed: done");
        lines
    }
    /// The run ended at this refusal, before the call returned.
    fn refused(&self, refusal: &str) {
        assert_eq!(self.refusals, [refusal]);
        assert_eq!(self.code, Some(1), "{}", self.stderr);
        assert!(self.lines.is_empty(), "{:?}", self.lines);
    }
}

/// Every entry below `folder`: path, mode, and contents or link target.
fn snapshot(folder: &Path) -> Vec<(PathBuf, u32, Vec<u8>)> {
    use std::os::unix::fs::PermissionsExt;
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let contents = if meta.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                target.as_os_str().as_bytes().to_vec()
            } else if meta.is_dir() {
                folders.push(path.clone());
                vec![]
            } else {
                fs::read(&path).unwrap()
            };
            found.push((path, meta.permissions().mode(), contents));
        }
    }
    found.sort();
    found
}

/// A compiled check program. Each run gets a fresh host folder from `fill`, and
/// a routed run must leave that folder as it was.
struct Checks {
    root: tempfile::TempDir,
    program: PathBuf,
    host: String,
    port: u16,
}

impl Checks {
    fn new(source: &str, libraries: &[&str]) -> Option<Self> {
        let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
            assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
            return None;
        };
        let (host, port) = target.rsplit_once(':').unwrap();
        assert_eq!(host, "127.0.0.1");
        let root = tempfile::tempdir().unwrap();
        let program = root.path().canonicalize().unwrap().join("check");
        assert!(Command::new("cc")
            .arg(repository().join("experiments/fixtures").join(source))
            .args(libraries)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success());
        Some(Self {
            root,
            program,
            host: host.into(),
            port: port.parse().unwrap(),
        })
    }
    fn run(
        &self,
        routed: bool,
        fill: impl Fn(&Path),
        args: impl Fn(&Path) -> Vec<PathBuf>,
    ) -> Checked {
        let scratch = tempfile::tempdir_in(self.root.path()).unwrap();
        let scratch = scratch.path().canonicalize().unwrap();
        let folder = scratch.join("folder");
        let workspace = scratch.join("workspace");
        fs::create_dir(&folder).unwrap();
        fs::create_dir(&workspace).unwrap();
        fill(&folder);
        let before = snapshot(&folder);
        let mut command = if routed {
            let mut command = Command::new(binaries().join("umbra"));
            command
                .args(["run", "--registry"])
                .arg(registry(&scratch, &self.host, self.port))
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(scratch.join("state"))
                .args(["--experimental", "--"])
                .arg(&self.program);
            command
        } else {
            Command::new(&self.program)
        };
        let args = args(&folder);
        let output = command.args(&args).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let lines: Vec<_> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.starts_with("routed:"))
            .map(str::to_owned)
            .collect();
        let mut refusals: Vec<_> = stderr
            .lines()
            .filter(|line| line.contains(" during ") && line.contains("(errno: "))
            .map(str::to_owned)
            .collect();
        refusals.sort();
        refusals.dedup();
        println!(
            "routed: supervised={routed} {} {:?} {refusals:?}",
            output.status, args[0]
        );
        for line in &lines {
            println!("{line}");
        }
        if routed {
            assert_eq!(snapshot(&folder), before, "the host folder changed");
            assert_eq!(fs::read_dir(&workspace).unwrap().count(), 0);
        }
        Checked {
            lines,
            refusals,
            code: output.status.code(),
            stderr,
        }
    }
    fn exists(&self, routed: bool, case: &str) -> Checked {
        self.run(
            routed,
            |folder| {
                fs::write(folder.join("hostfile"), b"h").unwrap();
                fs::write(folder.join("gone"), b"g").unwrap();
                fs::create_dir(folder.join("hostdir")).unwrap();
                std::os::unix::fs::symlink("hostfile", folder.join("hostlink")).unwrap();
            },
            |folder| vec![case.into(), folder.into()],
        )
    }
    fn parent(&self, case: &str, parent: bool) -> Checked {
        let (form, prefix) = if parent {
            ("parent", "/..")
        } else {
            ("plain", "")
        };
        self.run(
            true,
            |folder| {
                fs::write(folder.join("host"), b"h").unwrap();
                for (name, target) in [("usr", "/usr"), ("null", "/dev/null"), ("fd", "/dev/fd/0")]
                {
                    std::os::unix::fs::symlink(format!("{prefix}{target}"), folder.join(name))
                        .unwrap();
                }
            },
            |folder| vec![case.into(), form.into(), folder.into()],
        )
    }
}

const NOT_A_FOLDER: &str =
    "InvalidPath during overlay: path component is not a directory (errno: None)";

#[test]
fn routed_exists_store() {
    let Some(checks) = Checks::new("routed-exists.c", &[]) else {
        return;
    };
    let native = checks.exists(false, "rows");
    let routed = checks.exists(true, "rows");
    assert_eq!(native.finished().len(), 48);
    assert_eq!(routed.finished(), native.finished());
    let masks = checks.exists(true, "masks");
    assert_eq!(masks.finished().len(), 42);
    for line in masks.finished() {
        assert!(line.ends_with(" rc=-1 errno=45"), "{line}");
    }
    println!("routed: routed_exists_store checked=1");
}

#[test]
fn routed_exists_root() {
    let Some(checks) = Checks::new("routed-exists.c", &[]) else {
        return;
    };
    let mut expected = Vec::new();
    for mask in 0..8 {
        let answer = if mask == 0 {
            "rc=0 errno=0"
        } else {
            "rc=-1 errno=45"
        };
        for flags in ["0x30", "0"] {
            expected.push(format!("routed: / mask={mask} flags={flags} {answer}"));
        }
    }
    assert_eq!(checks.exists(true, "root").finished(), expected);
    println!("routed: routed_exists_root checked=1");
}

#[test]
fn routed_exists_controls() {
    let Some(checks) = Checks::new("routed-exists.c", &[]) else {
        return;
    };
    let expected = [
        "routed: missing mask=0 flags=0x30 rc=-1 errno=2",
        "routed: missing mask=0 flags=0 rc=-1 errno=2",
        "routed: lm mask=0 flags=0x30 rc=0 errno=0",
        "routed: lm mask=0 flags=0 rc=-1 errno=2",
        "routed: gone mask=0 flags=0x30 rc=-1 errno=2",
        "routed: gone mask=0 flags=0 rc=-1 errno=2",
        "routed: hostdir mask=0 flags=0x30 rc=0 errno=0",
        "routed: hostdir mask=0 flags=0 rc=0 errno=0",
    ];
    for routed in [false, true] {
        assert_eq!(checks.exists(routed, "controls").finished(), expected);
    }
    // Natively both give ENOTDIR. A routed run ends in the walk instead.
    for case in ["below", "slash"] {
        checks.exists(true, case).refused(NOT_A_FOLDER);
    }
    println!("routed: routed_exists_controls checked=1");
}

#[test]
fn routed_climb_start() {
    let Some(checks) = Checks::new("routed-climb.c", &["-framework", "CoreFoundation"]) else {
        return;
    };
    // Storing one file puts its folder, and every folder above it, in the store.
    for from_parent in [false, true] {
        let climb = |routed| {
            checks.run(
                routed,
                |folder| fs::create_dir(folder.join("inner")).unwrap(),
                |folder| {
                    let inner = folder.join("inner");
                    let stored = inner.join("stored");
                    vec![stored, if from_parent { folder.into() } else { inner }]
                },
            )
        };
        let expected = [
            "routed: stored=1 errno=0",
            "routed: step=0 at-start=1 reachable=1 error=0",
            "routed: file reference made=1 error=0",
        ];
        assert_eq!(climb(false).finished(), expected);
        assert_eq!(climb(true).finished(), expected);
    }
    println!("routed: routed_climb_start checked=1");
}

#[test]
fn routed_parent_access_root() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    let mut expected = Vec::new();
    for flags in ["0", "0x30"] {
        for mask in 0..8 {
            let answer = if mask == 0 {
                "rc=0 errno=0"
            } else {
                "rc=-1 errno=45"
            };
            expected.push(format!(
                "routed: access / mask={mask} flags={flags} {answer}"
            ));
        }
    }
    assert_eq!(checks.parent("access", true).finished(), expected);
    assert_eq!(checks.parent("access", false).finished(), expected);
    println!("routed: routed_parent_access_root checked=1");
}

#[test]
fn routed_parent_answers() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    // The routed answers. ENOTSUP (45) stands for a call on a stored object that
    // a routed run does not answer yet.
    let expected = [
        "routed: stat / rc=-1 errno=45",
        "routed: stat usr rc=0 type=40000",
        "routed: stat missing rc=-1 errno=2",
        "routed: exists / rc=0 errno=0",
        "routed: exists usr rc=0 errno=0",
        "routed: exists missing rc=-1 errno=2",
        "routed: exists / rc=0 errno=0",
        "routed: exists usr rc=0 errno=0",
        "routed: exists missing rc=-1 errno=2",
        "routed: read host rc=1 byte=h",
        "routed: open / rc=0 errno=0",
        "routed: create / rc=-1 errno=17",
        "routed: mkdir / rc=-1 errno=17",
        "routed: symlink / rc=-1 errno=17",
        "routed: unlink host rc=0 errno=0",
        "routed: stat removed rc=-1 errno=2",
        "routed: exists removed rc=-1 errno=2",
        "routed: mkdir new rc=0 errno=0",
        "routed: create new rc=0 errno=0",
        "routed: stat stored rc=-1 errno=45",
        "routed: exists stored rc=0 errno=0",
        "routed: read mask stored rc=-1 errno=45",
        "routed: symlink new rc=0 errno=0",
        "routed: readlink stored rc=7 target=/../usr",
        "routed: exists through stored link rc=0 errno=0",
        "routed: chown stored rc=-1 errno=45",
        "routed: times stored rc=0 errno=0",
    ];
    for (case, expected) in [
        ("answers", &expected[..]),
        // Natively ENOENT; a routed mkdir makes the missing folder as well.
        ("prefix", &["routed: prefix rc=0 errno=0"]),
    ] {
        let parent = checks.parent(case, true);
        let plain = checks.parent(case, false);
        assert_eq!(parent.finished(), plain.finished());
        assert_eq!(plain.finished(), expected);
    }
    println!("routed: routed_parent_answers checked=1");
}

#[test]
fn routed_parent_starts() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    let expected = [
        "routed: open usr rc=0 errno=0",
        "routed: from descriptor rc=0 type=40000",
        "routed: followed link rc=0 type=40000",
        "routed: chdir rc=0 errno=0",
        "routed: cwd=/usr",
        "routed: from cwd rc=0 type=40000",
    ];
    assert_eq!(checks.parent("starts", true).finished(), expected);
    assert_eq!(checks.parent("starts", false).finished(), expected);
    println!("routed: routed_parent_starts checked=1");
}

#[test]
fn routed_parent_endings() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    let root = "Denied during overlay: cannot mutate namespace root (errno: None)";
    for (case, refusal) in [
        ("unlink", root),
        ("times", root),
        ("write", root),
        (
            "rename",
            "Denied during overlay: cannot replace root (errno: None)",
        ),
        ("below-file", NOT_A_FOLDER),
    ] {
        checks.parent(case, true).refused(refusal);
        checks.parent(case, false).refused(refusal);
    }
    println!("routed: routed_parent_endings checked=1");
}

const LITERAL_FD: &str = "UnsupportedCapability during overlay: \
    routed descriptor open requires literal /dev/fd/N (errno: None)";
const DEVICE_SUFFIX: &str =
    "UnsupportedCapability during overlay: routed device suffix (errno: None)";
const DEVICE_STAT: &str = "UnsupportedCapability during base.stat: /dev/null: \
    special host entry (character device) is unsupported (errno: None)";

#[test]
fn routed_parent_devices() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    for (case, answer) in [
        ("null", "rc=0 errno=0"),
        ("null-link", "rc=0 errno=0"),
        ("no-device", "rc=-1 errno=2"),
    ] {
        assert_eq!(
            checks.parent(case, true).finished(),
            [format!("routed: {case} {answer}")]
        );
    }
    // The spelling check comes first, so with `/..` in front every `/dev/fd` form
    // ends with the literal-name text, whatever its plain form does.
    for case in ["fd", "fd-zeros", "fd-directory", "fd-held", "fd-link"] {
        checks.parent(case, true).refused(LITERAL_FD);
    }
    checks.parent("suffix", true).refused(DEVICE_SUFFIX);
    for case in ["stat-device", "exists-device"] {
        checks.parent(case, true).refused(DEVICE_STAT);
    }
    println!("routed: routed_parent_devices checked=1");
}

#[test]
fn routed_parent_controls() {
    let Some(checks) = Checks::new("routed-parent.c", &[]) else {
        return;
    };
    assert_eq!(
        checks.parent("within", false).finished(),
        [
            "routed: stat usr rc=0 type=40000",
            "routed: stat within rc=0 type=40000",
            "routed: exists within rc=0 errno=0",
            "routed: symlink within rc=0 errno=0",
            "routed: stat link within rc=0 type=40000",
        ]
    );
    for case in ["null", "null-link", "fd"] {
        assert_eq!(
            checks.parent(case, false).finished(),
            [format!("routed: {case} rc=0 errno=0")]
        );
    }
    assert_eq!(
        checks.parent("no-device", false).finished(),
        ["routed: no-device rc=-1 errno=2"]
    );
    for (case, refusal) in [
        (
            "fd-zeros",
            "UnsupportedCapability during overlay: \
             routed descriptor open requires canonical decimal (errno: None)",
        ),
        (
            "fd-directory",
            "UnsupportedCapability during overlay: \
             routed descriptor openat requires AT_FDCWD (errno: None)",
        ),
        (
            "fd-held",
            "UnsupportedCapability during overlay: \
             cannot open a routed descriptor binding through /dev/fd (errno: None)",
        ),
        ("fd-link", LITERAL_FD),
        ("suffix", DEVICE_SUFFIX),
        ("stat-device", DEVICE_STAT),
        ("exists-device", DEVICE_STAT),
    ] {
        checks.parent(case, false).refused(refusal);
    }
    println!("routed: routed_parent_controls checked=1");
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
                // A protected page is refused as native refuses it. Here native also
                // leaves the whole prefix; `routed_channel_faults` has the alignments
                // where it leaves up to 15 bytes fewer.
                let expected = match case {
                    "cross" => "routed: n=-1 errno=14 prefix=2048 pos=1",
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

// Sequential reads by the path that answered them (#564). Each case pairs the
// program's answers with a count of reads per path, never with a time. The
// platform must be built with its own `read-path-witness` feature.
#[cfg(feature = "read-path-witness")]
mod read_path {
    use super::*;
    use std::collections::BTreeMap;

    pub type Counts = BTreeMap<String, u64>;
    pub struct Run {
        pub lines: Vec<String>,
        pub code: Option<i32>,
        pub stderr: String,
        /// Keyed by the session's index and its exec generation.
        pub images: BTreeMap<(usize, u64), Counts>,
    }
    impl Run {
        pub fn total(&self, name: &str) -> u64 {
            self.images.values().filter_map(|c| c.get(name)).sum()
        }
        pub fn exchanges(&self) -> u64 {
            let all = self.images.values().flatten();
            all.filter(|(k, _)| k.starts_with("exchange-"))
                .map(|(_, v)| v)
                .sum()
        }
        /// `served` reads used the channel and `stopped` took the stop path. Each
        /// stopped read queued one return, which is not a stop.
        pub fn paths(&self, served: u64, stopped: u64) {
            println!(
                "routed: served={} stopped={} returned={} exchanges={} images={:?}",
                self.total("served"),
                self.total("stopped"),
                self.total("returned"),
                self.exchanges(),
                self.images
            );
            assert_eq!(self.total("served"), served, "routed: channel reads");
            assert_eq!(self.total("stopped"), stopped, "routed: stopped reads");
            assert_eq!(self.total("returned"), stopped, "routed: queued returns");
        }
    }
    /// The byte at `i` of the file every case reads.
    pub fn contents() -> Vec<u8> {
        (0..1 << 17)
            .map(|i| (1 + (i * 7 + i / 251) % 200) as u8)
            .collect()
    }
    /// Run the fixture natively (`order` is None and `routed` false) or routed,
    /// with the named forced order. None when no NFS fixture is configured.
    pub fn run(args: &[&str], routed: bool, order: &str) -> Option<Run> {
        let Ok(target) = std::env::var("UMBRA_NFS_RAW_FIXTURE") else {
            assert!(std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none());
            return None;
        };
        let (host, port) = target.rsplit_once(':').unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let program = root.join("read-channel");
        assert!(Command::new("cc")
            .arg(repository().join("experiments/fixtures/routed-read-channel.c"))
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success());
        let workspace = root.join("workspace");
        let state = root.join("state");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&state).unwrap();
        fs::write(workspace.join("data"), contents()).unwrap();
        // No result depends on this alarm, which only ends a run that hangs.
        let mut cmd = Command::new("/usr/bin/perl");
        cmd.args(["-e", "alarm shift; exec @ARGV", "600"]);
        if routed {
            cmd.env("UMBRA_READ_PATH_CASE", order)
                .arg(binaries().join("umbra"))
                .args(["run", "--registry"])
                .arg(registry(&root, host, port.parse().unwrap()))
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"]);
        } else {
            cmd.current_dir(&workspace);
        }
        let output = cmd
            .arg(&program)
            .arg(args[0])
            .arg("data")
            .args(&args[1..])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let code = if routed {
            stderr
                .split("finished: Some(Code(")
                .nth(1)
                .and_then(|s| s.split(')').next()?.parse().ok())
        } else {
            output.status.code()
        };
        let mut images: BTreeMap<_, Counts> = BTreeMap::new();
        for line in stderr.lines() {
            let Some(rest) = line.strip_prefix("routed: reads image=") else {
                continue;
            };
            let mut words = rest.split(' ');
            let index = words.next().unwrap().parse().unwrap();
            let exec = words.next().unwrap().strip_prefix("exec=").unwrap();
            let counts = images.entry((index, exec.parse().unwrap())).or_default();
            for word in words {
                let (name, count) = word.split_once('=').unwrap();
                *counts.entry(name.into()).or_default() += count.parse::<u64>().unwrap();
            }
        }
        if routed {
            assert!(
                !images.is_empty(),
                "routed: no read counts; build the platform with read-path-witness: {stderr}"
            );
        }
        let lines = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| l.starts_with("routed:"))
            .map(str::to_owned)
            .collect();
        let run = Run {
            lines,
            code,
            stderr,
            images,
        };
        println!(
            "routed: {args:?} supervised={routed} order={order:?} code={:?}",
            run.code
        );
        for line in &run.lines {
            println!("{line}");
        }
        Some(run)
    }
    /// Native and routed runs with equal output and exit code.
    pub fn same(args: &[&str], order: &str) -> Option<Run> {
        let native = run(args, false, "")?;
        let routed = run(args, true, order)?;
        assert_eq!(
            routed.lines, native.lines,
            "routed: answers: {}",
            routed.stderr
        );
        assert_eq!(
            routed.code, native.code,
            "routed: exit code: {}",
            routed.stderr
        );
        Some(routed)
    }
}
#[cfg(feature = "read-path-witness")]
use read_path::{run as read_run, same as read_same};

/// Bytes, lengths, end of file, position and errno as native, on the channel.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_answers() {
    let Some(r) = read_same(&["answers"], "") else {
        return;
    };
    // The null destination is not a mapped buffer, so that one read is stopped.
    r.paths(8, 1);
    assert_eq!(r.total("unmapped"), 1);
    // The stop path sends the bytes over the task port: no memory-write packet
    // and no register read, only the answer's three registers.
    let r = read_same(&["answers"], "no-channel").unwrap();
    r.paths(0, 9);
    assert_eq!(r.total("exchange-M") + r.total("exchange-p"), 0);
    assert!(r.exchanges() <= 9 * 3, "routed: exchanges");
    println!("routed: routed_channel_answers checked=1");
}

/// Four readers never fall back. With a hundred, nothing is accepted until every
/// slot is taken and 36 reads have stopped, which the 36 readers without a slot make
/// in any order they run. Each read is then answered once.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_readers() {
    let Some(r) = read_same(&["readers", "4", "100"], "") else {
        return;
    };
    r.paths(400, 0);
    let r = read_same(&["readers", "100", "20"], "busy").unwrap();
    let busy = r.total("busy");
    assert_eq!(
        r.total("slots-full"),
        1,
        "routed: the order was not reached"
    );
    let forced = r.total("stopped-when-full");
    assert!(forced >= 36, "routed: accepted after {forced} stops");
    assert!(busy >= forced, "routed: busy={busy}");
    r.paths(2000 - busy, busy);
    println!("routed: routed_channel_readers checked=1");
}

/// A request published before a sibling's return window opens is held through it,
/// then served once.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_window_order() {
    let Some(r) = read_same(&["window"], "window") else {
        return;
    };
    r.paths(1, 0);
    assert_eq!(r.total("window-opened-with-request"), 1);
    assert!(r.total("held") > 0, "routed: the request was not held");
    assert_eq!(r.total("served-in-window"), 0);
    println!("routed: routed_channel_window_order checked=1");
}

/// Another process's path stat has its return window open with a child's request
/// published before it (`stat-before`) or during it (`stat-during`). The request
/// waits: nothing is accepted in the window, the stat keeps its answer, and each
/// read is then served once.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_other_process_window() {
    let Some(native) = read_run(&["stat"], false, "") else {
        return;
    };
    for (order, args) in [
        ("stat-before", &["stat"][..]),
        ("stat-during", &["stat", "held"][..]),
    ] {
        let r = read_run(args, true, order).unwrap();
        assert_eq!(r.total(order), 1, "routed: the order was not reached");
        assert!(r.total("held") > 0, "routed: no request met the window");
        assert_eq!(r.total("served-in-window"), 0);
        assert_eq!((&r.lines, r.code), (&native.lines, Some(0)), "{}", r.stderr);
        r.paths(400, 0);
    }
    println!("routed: routed_channel_other_process_window checked=1");
}

/// A handler's own read inside its thread's window never waits on the channel: it
/// takes the stop path and gets the refusal it has always had.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_window_owner_read() {
    let Some(r) = read_run(&["owner"], true, "owner") else {
        return;
    };
    assert_eq!(r.lines, ["routed: before wrong=0"]);
    assert!(r.stderr.contains("handler call outside the served set"));
    assert_eq!(r.total("owner"), 1, "routed: the order was not reached");
    assert_eq!(r.total("served"), 5, "routed: channel reads");
    assert_eq!(r.total("gated"), 1, "routed: the handler's read");
    println!("routed: routed_channel_window_owner_read checked=1");
}

/// Sibling reads during a held wait, and while its SIGCHLD handler runs.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_parked_wait() {
    let Some(r) = read_same(&["parked"], "") else {
        return;
    };
    assert!(
        r.total("served") >= 100,
        "routed: channel reads {:?}",
        r.images
    );
    assert!(r.total("served-while-parked") > 0);
    assert_eq!(r.total("stopped"), 0);
    assert_eq!((r.total("notified"), r.total("woken")), (0, 1));
    let native = read_run(&["notice"], false, "").unwrap();
    let r = read_run(&["notice", "held"], true, "notice").unwrap();
    assert_eq!((&r.lines, r.code), (&native.lines, Some(0)), "{}", r.stderr);
    assert_eq!(
        r.total("handler-with-request"),
        1,
        "routed: the order was not reached"
    );
    assert_eq!(r.total("served-in-window"), 0);
    // One notification, then one wake, in that order.
    assert_eq!((r.total("notified"), r.total("woken")), (1, 1));
    assert_eq!(r.total("woken-after-notice"), 1);
    // One digit for each resume, in order. 4: the handler starts with one step, so that the
    // platform sees it begin. 2: it runs to its end. 2: the thread is held at its wait again,
    // so it is asked which signals are pending on it. All three name the waiter alone. 3: the
    // other thread runs alone, and the waiting request is accepted before any further packet.
    assert_eq!(r.total("packets"), 4223, "routed: resumes {:?}", r.images);
    assert_eq!(r.total("stopped"), 0);
    println!("routed: routed_channel_parked_wait checked=1");
}

/// A child handler waits for another process's read, on a held waiter and in the
/// window of an ordinary call. That read takes the stop path, as it did before
/// there was a page, so the handler ends. Its slot goes straight from published to
/// retired: only the reads outside the window were ever accepted.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_handler_waits() {
    let ends = |r: &read_path::Run, served: u64| {
        assert!(
            r.lines[0].contains(" unanswered=0 "),
            "routed: {:?}",
            r.lines
        );
        assert_eq!(r.total("kept-in-handler"), 0);
        let slots = ["slot-2-3", "slot-2-5", "slot-3-5"].map(|name| r.total(name));
        assert_eq!(
            slots,
            [served, 1, 0],
            "routed: accepted, retired from each word"
        );
    };
    let Some(r) = read_same(&["handler"], "") else {
        return;
    };
    ends(&r, 100);
    assert_eq!((r.total("notified"), r.total("woken")), (1, 1));
    assert_eq!(r.total("served-in-window"), 0);
    r.paths(100, 1);
    // On a running thread the handler holds no window open, so the page serves the read.
    let r = read_same(&["handler", "running"], "").unwrap();
    assert!(
        r.lines[0].contains(" unanswered=0 "),
        "routed: {:?}",
        r.lines
    );
    assert_eq!(r.total("kept-in-handler"), 0);
    assert_eq!((r.total("notified"), r.total("woken")), (0, 1));
    assert_eq!(r.total("served-in-window"), 0);
    r.paths(101, 0);
    let r = read_same(&["handler", "call"], "owner").unwrap();
    ends(&r, 5);
    assert_eq!(r.total("owner"), 1, "routed: the signal was not sent there");
    assert_eq!(r.total("served-in-window"), 0);
    r.paths(5, 1);
    println!("routed: routed_channel_handler_waits checked=1");
}

/// A signal sent while the read is published, once it is accepted, and after its
/// effect: the handler runs once, when the read returns, and its own read follows on.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_signal_order() {
    for restart in ["0", "1"] {
        let Some(native) = read_run(&["signal", restart, "1"], false, "") else {
            return;
        };
        for order in ["signal-published", "signal-accepted", "signal-answered"] {
            let r = read_run(&["signal", restart, "0"], true, order).unwrap();
            assert_eq!(r.total(order), 1, "routed: the signal was not sent there");
            assert_eq!(r.lines, native.lines, "routed: {}", r.stderr);
            assert_eq!(r.code, Some(0));
            r.paths(2, 0);
        }
    }
    println!("routed: routed_channel_signal_order checked=1");
}

/// A forked child stops for each read. Every freshly armed image has its own page.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_images() {
    let Some(r) = read_same(&["images"], "") else {
        return;
    };
    r.paths(70, 10);
    let served: Vec<_> = r.images.values().filter_map(|c| c.get("served")).collect();
    assert_eq!(served, [&40, &15, &15], "routed: per image {:?}", r.images);
    println!("routed: routed_channel_images checked=1");
}

/// Children spawned, and an exec, while four siblings read.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_busy_images() {
    let Some(r) = read_same(&["busy"], "") else {
        return;
    };
    assert_eq!(r.code, Some(11));
    let images: Vec<_> = r
        .images
        .values()
        .filter(|c| c.contains_key("served"))
        .collect();
    assert_eq!(images.len(), 6, "routed: per image {:?}", r.images);
    println!("routed: routed_channel_busy_images checked=1");
}

/// The process ends while four requests wait: the program's own status stands.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_exit_pending() {
    let Some(native) = read_run(&["exit", "native"], false, "") else {
        return;
    };
    let r = read_run(&["exit"], true, "exit").unwrap();
    assert_eq!(r.total("waiting-at-close"), 4, "routed: {:?}", r.images);
    assert_eq!((native.code, r.code), (Some(6), Some(6)), "{}", r.stderr);
    assert!(r.total("served") >= 40);
    assert_eq!(r.total("stopped"), 0);
    println!("routed: routed_channel_exit_pending checked=1");
}

/// The numbers a program sees are those of a run without the channel.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_descriptors() {
    let Some(r) = read_run(&["numbers"], true, "") else {
        return;
    };
    let base = read_run(&["numbers"], true, "no-channel").unwrap();
    assert_eq!(r.lines, base.lines);
    assert_eq!(
        r.lines,
        [
            "routed: numbers open=4096 dup=3 pipe=4,5 next=4097",
            "routed: numbers dup2=4095 dup=3 pipe=4,5 next=4098 wrong=0"
        ]
    );
    assert_eq!((r.code, base.code), (Some(0), Some(0)));
    base.paths(0, 15);
    r.paths(15, 0);
    println!("routed: routed_channel_descriptors checked=1");
}

/// A channel that was never set up, or that closes with requests waiting: every
/// read is answered once, by one path.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_unavailable() {
    let args = ["readers", "4", "100"];
    let Some(r) = read_same(&args, "closed") else {
        return;
    };
    assert!(r.total("waiting-at-close") > 0, "routed: {:?}", r.images);
    r.paths(50, 350);
    for step in 0..9 {
        let r = read_same(&args, &format!("setup-{step}")).unwrap();
        assert_eq!(
            r.total("setup-failed"),
            1,
            "routed: step {step}: {}",
            r.stderr
        );
        assert_eq!(r.total("left-behind"), 0, "routed: step {step}");
        r.paths(0, 400);
    }
    // The helper itself refuses one of the optional writes, and the one that would
    // clear them. The page's address was never written, so the program runs.
    for order in ["write-names", "write-slots"] {
        let r = read_same(&args, order).unwrap();
        assert_eq!(r.total("left-behind"), 0, "routed: {order}");
        r.paths(0, 400);
    }
    println!("routed: routed_channel_unavailable checked=1");
}

/// Protected pages at several alignments. Native's errno and position are exact.
/// Native may leave up to 15 bytes fewer just before the protected page, because
/// of its own copy steps; those extra routed bytes are the file's. In the last run
/// the lookup that asks whether the process has gone fails, which is not an exit.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_faults() {
    let Some(native) = read_run(&["faults"], false, "") else {
        return;
    };
    for (order, served) in [("", 7), ("no-channel", 0), ("lookup", 7)] {
        let r = read_run(&["faults"], true, order).unwrap();
        assert_eq!(r.total("live-unanswered"), 0, "routed: a live reader waits");
        let failed = if order == "lookup" { 7 } else { 0 };
        assert_eq!(r.total("lookup-failed"), failed);
        assert_eq!((r.code, native.code), (Some(0), Some(0)), "{}", r.stderr);
        assert_eq!((r.lines.len(), native.lines.len()), (7, 7));
        let mut longer = 0;
        for (a, b) in r.lines.iter().zip(&native.lines) {
            let (a, ours) = a.rsplit_once("prefix=").unwrap();
            let (b, theirs) = b.rsplit_once("prefix=").unwrap();
            assert_eq!(a, b, "routed: errno, position or bytes past the page");
            let more = ours.parse::<usize>().unwrap() - theirs.parse::<usize>().unwrap();
            assert!(more <= 15, "routed: {more} bytes more than native");
            longer += usize::from(more > 0);
        }
        assert!(longer > 0, "routed: no case with a differing alignment");
        r.paths(served, 7 - served);
    }
    println!("routed: routed_channel_faults checked=1");
}

/// Three ways a destination can be missing: already unmapped, lost after the read
/// was accepted, and the whole task gone. For the first, only the helper's one write
/// is made, as before there was a page: another process that shares the buffer sees
/// no byte ahead of it. A task can go before the copy, after it, or with no copy.
#[cfg(feature = "read-path-witness")]
#[test]
fn routed_channel_lost_destination() {
    for (args, unmapped) in [(&["hole"][..], 1), (&["hole", "forked"][..], 0)] {
        let Some(r) = read_run(args, true, "hole") else {
            return;
        };
        assert_eq!(r.lines, ["routed: hole next"]);
        assert!(r.stderr.contains("rsp") && r.stderr.contains(": E"));
        assert_eq!((r.total("unmapped"), r.total("stopped")), (unmapped, 1));
        assert_eq!(r.total("served"), 0);
        assert_eq!((r.total("helper-write"), r.total("exchange-M")), (1, 1));
        assert_eq!(r.total("shared-before-write"), 0, "routed: {:?}", r.images);
    }
    let r = read_run(&["lost"], true, "lost").unwrap();
    assert_eq!(
        r.lines,
        ["routed: lost n=-1 errno=14 prefix=0 position=16384"]
    );
    assert_eq!((r.code, r.total("lost")), (Some(0), 1), "{}", r.stderr);
    r.paths(1, 0);
    // Only a failed copy tells that the process has gone. In the other two the read
    // is complete, and its answer goes to a page that nobody reads.
    for (args, order, served) in [
        (&["departed"][..], "departed", 0),
        (&["departed"][..], "departed-copied", 1),
        (&["departed", "end"][..], "departed", 1),
    ] {
        let r = read_run(args, true, order).unwrap();
        assert_eq!(
            (r.total("departed"), r.total("served"), r.total("stopped")),
            (1, served, 0),
            "{}",
            r.stderr
        );
        assert_eq!(r.total("live-unanswered"), 0);
        assert_eq!(r.code, Some(9), "{}", r.stderr);
    }
    println!("routed: routed_channel_lost_destination checked=1");
}
