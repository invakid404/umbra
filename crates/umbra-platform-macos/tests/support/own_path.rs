// What a program finds from its own executable's location (#687). The same program runs
// natively and under Umbra, and prints each answer. `experiments/fixtures/umbra-own-path.sh`
// builds the installs.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::{env, fs};

pub fn skipped() -> bool {
    let skip = env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none();
    if skip {
        eprintln!("routed: own path tests need the self-hosted integration job");
    }
    skip
}

fn ready(ok: bool, what: &str) {
    assert!(ok, "precondition not met: {what}");
}

/// The installs, built once for a test process. No test changes them.
fn installs() -> &'static Path {
    static TOP: OnceLock<PathBuf> = OnceLock::new();
    TOP.get_or_init(|| {
        let top =
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("own-path-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../experiments/fixtures/umbra-own-path.sh");
        let built = Command::new("/bin/sh")
            .arg(script)
            .arg(&top)
            .output()
            .unwrap();
        ready(
            built.status.success(),
            &format!(
                "the fixture builds: {}",
                String::from_utf8_lossy(&built.stderr)
            ),
        );
        top.canonicalize().unwrap()
    })
}

pub struct Out {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}
impl Out {
    fn new(status: ExitStatus, stdout: &[u8], stderr: &[u8]) -> Self {
        Self {
            code: status.code(),
            stdout: String::from_utf8_lossy(stdout).into(),
            stderr: String::from_utf8_lossy(stderr).into(),
        }
    }
    /// The answers. The errno of a call that succeeded means nothing, and the parent's own
    /// process number is #312.
    fn answers(&self) -> Vec<String> {
        let failed = |l: &str| {
            l.contains("=-1")
                || l.contains("=NULL")
                || l.contains(": -1 ")
                || l.contains("proc_") && l.contains("=0 errno")
        };
        self.stdout
            .lines()
            .filter(|l| l.starts_with("routed:") && !l.contains("(#312)"))
            .map(|l| match l.split_once(" errno=") {
                Some((a, b)) if !failed(l) => {
                    format!("{a}{}", b.trim_start_matches(|c: char| c.is_ascii_digit()))
                }
                _ => l.to_string(),
            })
            .collect()
    }
    pub fn has(&self, text: &str) {
        assert!(
            self.stdout.contains(text),
            "missing {text:?}\n{}",
            self.both()
        );
    }
    pub fn lacks(&self, text: &str) {
        assert!(
            !self.stdout.contains(text),
            "unexpected {text:?}\n{}",
            self.both()
        );
    }
    pub fn exits(&self, code: i32) {
        assert_eq!(self.code, Some(code), "{}", self.both());
    }
    /// The run ended by name.
    pub fn refused(&self, message: &str) {
        self.exits(1);
        assert!(
            self.stderr.contains(message),
            "missing {message:?}\n{}",
            self.both()
        );
    }
    pub fn both(&self) -> String {
        format!("stdout:\n{}stderr:\n{}", self.stdout, self.stderr)
    }
}

/// One run's folders. Two runs can share the cache.
pub struct Place {
    root: tempfile::TempDir,
    pub cache: PathBuf,
    routed: bool,
    order: Option<&'static str>,
}
impl Place {
    pub fn new(routed: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().canonicalize().unwrap().join("cache");
        fs::create_dir(&cache).unwrap();
        fs::create_dir(root.path().join("home")).unwrap();
        Self {
            root,
            cache,
            routed,
            order: None,
        }
    }
    /// The same, with the signed copies of the earlier tests. Each run still has a
    /// store and a registry of its own.
    fn shared(routed: bool) -> Self {
        static CACHE: OnceLock<PathBuf> = OnceLock::new();
        let cache = CACHE.get_or_init(|| {
            let cache = installs().with_extension("cache");
            let _ = fs::remove_dir_all(&cache);
            fs::create_dir(&cache).unwrap();
            cache
        });
        Self {
            cache: cache.clone(),
            ..Self::new(routed)
        }
    }
    /// Force one order inside the platform. Only a build with `read-path-witness` can.
    #[allow(dead_code)]
    pub fn ordered(routed: bool, order: &'static str) -> Self {
        Self {
            order: Some(order),
            ..Self::new(routed)
        }
    }
    pub fn dir(&self) -> PathBuf {
        self.root.path().canonicalize().unwrap()
    }
    fn plain(&self, program: &Path) -> Command {
        let mut run = Command::new(program);
        self.environment(&mut run);
        run
    }
    fn environment(&self, run: &mut Command) {
        run.env_clear()
            .env("HOME", self.dir().join("home"))
            .env("PATH", "/usr/bin:/bin")
            .current_dir(self.dir());
    }
    fn supervised(&self, workspace: &Path, program: &Path) -> Command {
        let bin = env::var_os("UMBRA_OWN_PATH_BIN").map_or_else(
            || {
                Path::new(env!("CARGO_BIN_EXE_umbra-platform-macos"))
                    .parent()
                    .unwrap()
                    .to_path_buf()
            },
            PathBuf::from,
        );
        for name in ["umbra", "umbra-platform-macos", "umbra-journal-file"] {
            ready(bin.join(name).is_file(), &format!("{name} is built"));
        }
        // Every run has a store and a registry of its own.
        let own = tempfile::tempdir_in(self.dir()).unwrap().keep();
        let provider = |name: &str, caps: &[&str], options: Option<Value>| {
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(name)
                .join("provider.json");
            let mut d: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
            d["executable"] = json!(bin.join(name).as_os_str().as_bytes());
            d["capabilities"] = json!(caps);
            d["options"] = json!(options
                .map(|v| serde_json::to_vec(&v).unwrap())
                .unwrap_or_default());
            d
        };
        let mut run = Command::new(bin.join("umbra"));
        run.arg("run")
            .arg("--registry")
            .arg(own.join("registry.json"));
        run.arg("--workspace")
            .arg(workspace)
            .arg("--state-dir")
            .arg(own.join("state"));
        let mut caps = vec![
            "sandboxed-stopped-launch-v1",
            "experimental-syscall-rewrite-v1",
        ];
        let storage = if self.routed {
            caps.push("experimental-userspace-interpose-v1");
            let endpoint = env::var("UMBRA_NFS_RAW_FIXTURE").unwrap_or_default();
            ready(
                endpoint.contains(':'),
                "UMBRA_NFS_RAW_FIXTURE names the NFS fixture",
            );
            let (host, port) = endpoint.rsplit_once(':').unwrap();
            ready(
                host.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()),
                &format!("the NFS fixture is on this machine, not at {host}"),
            );
            provider(
                "umbra-storage-nfs-userspace",
                &["userspace-nfsv4-v1", "experimental-userspace-routing-v1"],
                Some(json!({
                    "host": host.as_bytes(), "port": port.parse::<u16>().unwrap(),
                    "export": b"umbra", "run_parent": b"runs", "root_anchor": b"root",
                    "control_anchor": b"control", "deadline": {"millis": 10000}
                })),
            )
        } else {
            run.arg("--local-dev");
            let store = own.join("store");
            fs::create_dir(&store).unwrap();
            provider(
                "umbra-storage-local",
                &["local-development-v1", "experimental-open-rewrite-v1"],
                Some(json!(store.as_os_str().as_bytes())),
            )
        };
        let registry = json!({
            "timeout_ms": if self.routed { 14999 } else { 29999 },
            "providers": {
                "platform": provider("umbra-platform-macos", &caps, Some(json!({"twin_cache": self.cache}))),
                "journal": provider("umbra-journal-file", &[], None),
                "storage": storage
            }
        });
        fs::write(own.join("registry.json"), registry.to_string()).unwrap();
        run.args([
            "--experimental",
            "--inherit-env",
            "HOME",
            "--inherit-env",
            "PATH",
            "--",
        ]);
        run.arg(program);
        self.environment(&mut run);
        if let Some(order) = self.order {
            run.env("UMBRA_OWN_PATH_ORDER", order);
        }
        run
    }
    /// The checked files that stand for programs, records apart.
    #[allow(dead_code)]
    pub fn twins(&self, name: &str) -> Vec<PathBuf> {
        let mut all: Vec<_> = fs::read_dir(&self.cache)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                let folder = p.file_name().unwrap().to_str().unwrap();
                folder.starts_with("trace-v2-") && !folder.ends_with(".records")
            })
            .map(|p| p.join(name))
            .filter(|p| p.is_file())
            .collect();
        all.sort();
        all
    }
}

fn output(mut run: Command, args: &[&str]) -> Out {
    let out = run.args(args).stdin(Stdio::null()).output().unwrap();
    Out::new(out.status, &out.stdout, &out.stderr)
}

#[allow(dead_code)]
pub fn natively(program: &str, case: &str) -> Out {
    output(Place::new(false).plain(&installs().join(program)), &[case])
}
/// Run a case whose input ends once the platform has printed `line`, and not before.
#[allow(dead_code)]
pub fn input_until(place: &Place, program: &str, case: &str, line: &str) -> Out {
    let mut run = place.supervised(&installs().join("ws"), &installs().join(program));
    run.arg(case).stdin(Stdio::piped());
    let mut child = run
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take();
    let mut errors = BufReader::new(child.stderr.take().unwrap());
    let mut stderr = String::new();
    while !stderr.contains(line) && errors.read_line(&mut stderr).unwrap() > 0 {}
    drop(input);
    errors.read_to_string(&mut stderr).unwrap();
    let out = child.wait_with_output().unwrap();
    let out = Out::new(out.status, &out.stdout, stderr.as_bytes());
    ready(
        out.stderr.contains(line),
        &format!("the line {line:?} came: {}", out.both()),
    );
    out
}
/// Run a case natively and under Umbra in the same install, and compare every answer.
pub fn parity(routed: bool, program: &str, args: &[&str]) -> Out {
    let place = Place::shared(routed);
    let out = parity_in(&place, program, args, |_| true);
    println!("routed: {program} {args:?} is as native");
    out
}
pub fn parity_in(place: &Place, program: &str, args: &[&str], keep: fn(&str) -> bool) -> Out {
    let path = installs().join(program);
    let native = output(place.plain(&path), args);
    ready(
        native.code == Some(0),
        &format!("the native run succeeds: {}", native.both()),
    );
    let ours = output(place.supervised(&installs().join("ws"), &path), args);
    let pick = |o: &Out| {
        o.answers()
            .into_iter()
            .filter(|l| keep(l))
            .collect::<Vec<_>>()
    };
    let (want, got) = (pick(&native), pick(&ours));
    assert!(!want.is_empty(), "{}", native.both());
    for i in 0..want.len().max(got.len()) {
        assert_eq!(
            got.get(i),
            want.get(i),
            "answer {i} differs\n{}",
            ours.both()
        );
    }
    ours.exits(0);
    ours
}

#[derive(PartialEq)]
enum Kept {
    Folder,
    File(Vec<u8>),
    Link(PathBuf),
    Other,
}
/// Everything below a folder. A name that is not there is not in the list.
fn contents(folder: &Path, all: &mut BTreeMap<PathBuf, Kept>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        let kept = if kind.is_dir() {
            contents(&path, all);
            Kept::Folder
        } else if kind.is_symlink() {
            Kept::Link(fs::read_link(&path).unwrap())
        } else if kind.is_file() {
            Kept::File(fs::read(&path).unwrap())
        } else {
            Kept::Other
        };
        all.insert(path, kept);
    }
}

/// Run a case that changes the run's view of the install inside the workspace.
/// The host's files must stay as they were. Cases about what the run sees of a file name
/// its folder, so that they do not depend on the program's own path.
pub fn in_run(routed: bool, case: &str) -> Out {
    in_run_at(&Place::shared(routed), case)
}
pub fn in_run_at(place: &Place, case: &str) -> Out {
    let ws = installs().join("ws");
    let files = || {
        let mut all = BTreeMap::new();
        contents(&ws, &mut all);
        contents(&installs().join("link"), &mut all);
        all
    };
    let before = files();
    for name in ["ws/pkg/sub/libsib.dylib", "ws/pkg/resources/data.txt"] {
        ready(
            matches!(before.get(&installs().join(name)), Some(Kept::File(_))),
            name,
        );
    }
    let folder = ws.join("pkg");
    let mut args = vec![case, folder.to_str().unwrap()];
    if ["lib-", "start-", "runnew", "runsib"]
        .iter()
        .any(|c| case.starts_with(c))
    {
        args.push("named");
    }
    let out = output(place.supervised(&ws, &folder.join("app")), &args);
    assert!(
        before == files(),
        "the host's files changed\n{}",
        out.both()
    );
    println!("routed: {case} {:?}", out.code);
    out
}
pub fn workspace_path(name: &str) -> String {
    installs().join("ws/pkg").join(name).display().to_string()
}

/// A program that has answered and waits for a line before it asks about itself.
pub struct Waiting {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    pub pid: i32,
    pub up: String,
}
impl Waiting {
    fn start(mut run: Command, case: &str) -> Self {
        run.arg(case)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = run.spawn().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut up = String::new();
        out.read_line(&mut up).unwrap();
        let pid = up
            .split("pid=")
            .nth(1)
            .and_then(|s| s.split_whitespace().next()?.parse().ok());
        let Some(pid) = pid else {
            let mut errors = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut errors)
                .unwrap();
            let _ = child.wait();
            panic!("the program did not start: {up:?}\n{errors}");
        };
        Self {
            child,
            out,
            pid,
            up,
        }
    }
    pub fn supervised(place: &Place, program: &Path, case: &str) -> Self {
        Self::start(place.supervised(&installs().join("ws"), program), case)
    }
    pub fn platform(&self) -> Vec<i32> {
        let mut found = vec![];
        let mut next = vec![self.child.id() as i32];
        while let Some(pid) = next.pop() {
            found.push(pid);
            let out = Command::new("/usr/bin/pgrep")
                .args(["-P", &pid.to_string()])
                .output()
                .unwrap();
            next.extend(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|l| l.parse::<i32>().ok()),
            );
        }
        found
    }
    pub fn release(mut self) -> Out {
        // A program that has ended takes no line. Its output says why.
        let sent = self.child.stdin.take().unwrap().write_all(b"go\n");
        let (mut stdout, mut stderr) = (vec![], vec![]);
        self.out.read_to_end(&mut stdout).unwrap();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut stderr)
            .unwrap();
        let out = Out::new(self.child.wait().unwrap(), &stdout, &stderr);
        ready(
            sent.is_ok(),
            &format!("the program took its line: {}{}", self.up, out.both()),
        );
        out
    }
}

/// The path the kernel gives for a process, asked from outside the run.
pub fn kernel_path(pid: i32) -> String {
    let mut b = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer has the given size.
    let n = unsafe { libc::proc_pidpath(pid, b.as_mut_ptr().cast(), b.len() as u32) };
    String::from_utf8_lossy(&b[..n.max(0) as usize]).into()
}

/// A private copy of the program that a test may change on the host.
fn copied(place: &Place, folder: &str) -> PathBuf {
    let dir = place.dir().join(folder);
    fs::create_dir(&dir).unwrap();
    for name in ["app", "libkeep.dylib"] {
        fs::copy(installs().join("plain").join(name), dir.join(name)).unwrap();
    }
    dir.join("app")
}

/// Something outside the run changes the program's file while it waits. The same is done
/// to a native run.
pub fn outside(routed: bool, change: fn(&Path)) -> Out {
    let place = Place::new(routed);
    let (theirs, ours) = (copied(&place, "native"), copied(&place, "in_run"));
    let native = Waiting::start(place.plain(&theirs), "wait");
    change(&theirs);
    let native = native.release();
    let run = Waiting::supervised(&place, &ours, "wait");
    // The running image is a twin, whatever the program is told.
    let image = kernel_path(run.pid);
    assert!(
        Path::new(&image).starts_with(&place.cache),
        "the kernel names {image}"
    );
    change(&ours);
    let out = run.release();
    // The one exception: after a removal the kernel looks for the file first, and Umbra
    // asks the kernel about the buffer first. Both calls fail.
    let gone = native
        .both()
        .contains("question path size=4096: -1 errno=2 ");
    let bad = "question path bad address: -1 errno=";
    native.has(&format!("{bad}{}\n", if gone { 2 } else { 14 }));
    out.has(&format!("{bad}14\n"));
    let pick = |o: &Out, dir: &str| {
        o.answers()
            .into_iter()
            .filter(|l| !(gone && l.contains("bad address")))
            .map(|l| l.replace(dir, "/folder/"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pick(&out, "/in_run/"),
        pick(&native, "/native/"),
        "{}",
        out.both()
    );
    out.exits(0);
    println!("routed: outside change is as native");
    out
}

/// The program makes a call of its own, and the instructions right after it have to run. In
/// two of the cases its file is gone when it asks for its path: something outside removed it,
/// or the run did. The third has calls that end with an error for another reason.
#[allow(dead_code)]
pub fn own_calls(routed: bool) {
    let place = Place::new(routed);
    let (theirs, ours) = (copied(&place, "native"), copied(&place, "in_run"));
    let native = Waiting::start(place.plain(&theirs), "next-wait");
    fs::remove_file(&theirs).unwrap();
    let native = native.release();
    let gone = "own call path: error 2, next=3\n";
    native.has(gone);
    let run = Waiting::supervised(&place, &ours, "next-wait");
    fs::remove_file(&ours).unwrap();
    let out = run.release();
    out.has(gone);
    out.exits(0);
    let out = in_run(routed, "next-gone");
    out.has(gone);
    out.exits(0);
    let out = parity(routed, "plain/app", &["next-entry"]);
    out.has("own call execve: error 2, next=3\n");
    out.has("own call path of process 0: error 3, next=3\n");
    out.has("own call path: answer 0, next=3\n");
}

/// The program enters a folder. Then something outside the run moves that folder's parent
/// and puts another one in its place, with another library of the same name. The program
/// then loads that name. The line it waits for is sent only after the change. The same is
/// done to a native run.
#[allow(dead_code)]
pub fn moved_folder(routed: bool) -> Out {
    let place = Place::new(routed);
    let library = |name: &str, folder: &Path| {
        fs::create_dir_all(folder).unwrap();
        fs::copy(
            installs().join("ws/pkg").join(name),
            folder.join("libsib.dylib"),
        )
        .unwrap();
    };
    let held = |name: &str| {
        let app = copied(&place, name);
        library("sub/libsib.dylib", &app.with_file_name("old/leaf"));
        app
    };
    let change = |app: &Path| {
        fs::rename(app.with_file_name("old"), app.with_file_name("new")).unwrap();
        library("libalt.dylib", &app.with_file_name("old/leaf"));
    };
    let (theirs, ours) = (held("native"), held("in_run"));
    let native = Waiting::start(place.plain(&theirs), "leafwait");
    change(&theirs);
    let native = native.release();
    native.has("library answers sub library of the host from ");
    let run = Waiting::supervised(&place, &ours, "leafwait");
    assert!(run.up.contains("chdir=0"), "{}", run.up);
    change(&ours);
    let out = run.release();
    let pick = |o: &Out, dir: &str| {
        o.answers()
            .into_iter()
            .map(|l| l.replace(dir, "/folder/"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pick(&out, "/in_run/"),
        pick(&native, "/native/"),
        "{}",
        out.both()
    );
    out.exits(0);
    out
}

/// Two installs with a library beside the program and another one in the folder below. The
/// case runs natively in the first and under Umbra in the second. What the run changed must
/// not reach the host.
#[allow(dead_code)]
pub fn two_libraries(routed: bool, case: &str) -> (Out, Out) {
    let place = Place::new(routed);
    let held = |name: &str| {
        let app = copied(&place, name);
        for folder in ["sub", "empty"] {
            fs::create_dir(app.with_file_name(folder)).unwrap();
        }
        for file in ["sib", "libsib.dylib", "libalt.dylib", "sub/libsib.dylib"] {
            fs::copy(
                installs().join("ws/pkg").join(file),
                app.with_file_name(file),
            )
            .unwrap();
        }
        app
    };
    let (theirs, ours) = (held("native"), held("in_run"));
    let args = |app: &Path| {
        let folder = app.parent().unwrap().to_str().unwrap().to_owned();
        [case.to_owned(), folder, "named".to_owned()]
    };
    let started = |run: Command, app: &Path| output(run, &args(app).each_ref().map(|a| &**a));
    let native = started(place.plain(&theirs), &theirs);
    native.exits(0);
    let mut before = BTreeMap::new();
    contents(ours.parent().unwrap(), &mut before);
    let out = started(place.supervised(&installs().join("ws"), &ours), &ours);
    let mut after = BTreeMap::new();
    contents(ours.parent().unwrap(), &mut after);
    assert!(
        before == after,
        "{case}: the host's files changed\n{}",
        out.both()
    );
    (native, out)
}
/// Every answer of the run is as native. The line about the other name's file is left out:
/// the run keeps its changes by name.
#[allow(dead_code)]
pub fn as_native(native: &Out, out: &Out) {
    let pick = |o: &Out, dir: &str| {
        o.answers()
            .into_iter()
            .filter(|l| !l.contains("the name asked: "))
            .map(|l| l.replace(dir, "/folder/"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        pick(out, "/in_run/"),
        pick(native, "/native/"),
        "{}",
        out.both()
    );
    out.exits(0);
}
/// The run gives the program's own name to another file, and the program asks for its path.
/// `case` says which name it uses for the file.
#[allow(dead_code)]
pub fn replaced(routed: bool, case: &str) {
    let (native, out) = two_libraries(routed, case);
    native.has("question path size=4096: 0 errno=0 ");
    native.has("/native/app\n");
    as_native(&native, &out);
}
/// The program removes a library from its working folder and then loads it by its plain
/// name. Its own folder has another one.
#[allow(dead_code)]
pub fn removed_library(routed: bool) {
    let (native, out) = two_libraries(routed, "lib-gone-leafbelow");
    native.has("library answers sib library of the host from ");
    as_native(&native, &out);
}
/// The program enters an empty folder and removes it, then loads a plain name.
#[allow(dead_code)]
pub fn removed_folder(routed: bool) {
    let (native, out) = two_libraries(routed, "foldergone-empty");
    native.has("library answers sib library of the host from ");
    as_native(&native, &out);
}
/// A file under its usual name and its name on the data volume. The run changes it under
/// one of them and asks for it under one of them. A removed library is missing under both,
/// as in a native run. A changed one ends the run by name. No case gets the host's file.
#[allow(dead_code)]
pub fn two_names(routed: bool) {
    for (how, form) in [
        ("gone", "plain"),
        ("gone", "full"),
        ("gone", "launch"),
        ("changed", "plain"),
        ("changed", "full"),
        ("changed", "launch"),
    ] {
        two_names_of(routed, how, form);
    }
}
/// The run removes the library under one of its names and makes it again under the same name
/// or under the other one.
#[allow(dead_code)]
pub fn two_names_made_again(routed: bool) {
    for how in ["same", "other"] {
        for form in ["plain", "full"] {
            two_names_of(routed, how, form);
        }
    }
}
#[allow(dead_code)]
fn two_names_of(routed: bool, how: &str, form: &str) {
    for (changed, asked) in [
        ("usual", "usual"),
        ("usual", "data"),
        ("data", "usual"),
        ("data", "data"),
    ] {
        let case = format!("volume-{how}-{form}-{changed}-{asked}");
        let (native, out) = two_libraries(routed, &case);
        println!("answer {case}\n{}", out.both());
        native.has(match (how, form) {
            ("gone", "launch") => "posix_spawn(app)=2 ",
            (_, "launch") => "posix_spawn(app)=0 ",
            ("gone", "full") => "sub/libsib.dylib)=NULL",
            ("gone", _) => "library answers sib library of the host from ",
            _ => "library answers library of the run from ",
        });
        if how == "same" && routed {
            // The server of these tests does not report a removal in one step, so the run ends
            // when it makes a removed name again, before it asks for the library.
            out.lacks("dlopen(");
            out.refused("the server did not report atomic change info for the REMOVE of .wh");
            continue;
        }
        // An ordinary call sees the change under the name it was made with.
        out.has(match how {
            "gone" => "the name changed: open=-1 errno=2 ",
            _ => "the name changed: open=ok errno=0 new bytes=1",
        });
        if how == "gone" && form != "launch" {
            as_native(&native, &out);
            continue;
        }
        for answer in ["dlopen(", "posix_spawn("] {
            out.lacks(answer);
        }
        if form == "launch" {
            // No program starts that the run removed or changed (#427).
            out.refused("/app: modified in run, and Umbra can start only ");
            if how == "changed" && changed != asked {
                out.refused("/app: the run changed it under its other name /");
            }
            continue;
        }
        // The name that has the run's file. A local run asks for a plain name in the kernel's
        // folder, which always has the usual name.
        let has = (changed == "usual") != (how == "other");
        let asks = asked == "usual" || form == "plain" && !routed;
        out.refused(if has == asks {
            "/sub/libsib.dylib: the run changed it, and Umbra cannot yet give "
        } else {
            "/sub/libsib.dylib: the run changed it under its other name /"
        });
    }
}

/// A program one of whose initializers waits for a line. Without the line it never
/// finishes, and the run has to end by itself: no limit here stands in for that. `launched` is the run's own program, and
/// otherwise a program of the run starts it.
#[allow(dead_code)]
pub fn initializer(routed: bool, launched: bool, line: bool) -> Out {
    let place = Place::shared(routed);
    let plain = installs().join("plain");
    let (program, case) = if launched {
        (plain.join("early"), "stay")
    } else {
        (plain.join("app"), "early-stay")
    };
    let mut run = place.supervised(&installs().join("ws"), &program);
    run.arg(case)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = run.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut text = String::new();
    while !text.contains("in an initializer\n") {
        if out.read_line(&mut text).unwrap() == 0 {
            break;
        }
    }
    // A program that has ended takes no line. Its output, below, says why.
    let sent = !line || input.write_all(b"go\n").is_ok();
    let (mut rest, mut errors) = (vec![], vec![]);
    out.read_to_end(&mut rest).unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut errors)
        .unwrap();
    // The input stays open until the run has ended.
    let status = child.wait().unwrap();
    drop(input);
    text.push_str(&String::from_utf8_lossy(&rest));
    ready(
        text.contains("in an initializer\n"),
        &format!(
            "the initializer began\n{text}{}",
            String::from_utf8_lossy(&errors)
        ),
    );
    ready(
        sent,
        &format!(
            "the initializer took its line\n{text}{}",
            String::from_utf8_lossy(&errors)
        ),
    );
    Out::new(status, text.as_bytes(), &errors)
}
#[allow(dead_code)]
pub fn installed(name: &str) -> String {
    installs().join(name).display().to_string()
}
/// A name with this many bytes for a program of the installs.
pub fn spelled(size: usize) -> String {
    let mut text = installs().join("plain").display().to_string();
    while size - text.len() >= 6 {
        text.push_str("/.");
    }
    text.push_str(if size - text.len() == 5 {
        "//app"
    } else {
        "/app"
    });
    assert_eq!(text.len(), size);
    text
}

/// Open copies of a file in the processes of a run.
pub fn open_copies(run: &Waiting, file: &Path) -> usize {
    let number = fs::metadata(file).unwrap().ino().to_string();
    let pids = run
        .platform()
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let out = Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "0-999", "-p", &pids])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.split_whitespace().any(|w| w == number))
        .count()
}

#[allow(dead_code)]
pub struct Twin {
    pub path: PathBuf,
    number: u64,
    bytes: Vec<u8>,
}
#[allow(dead_code)]
impl Twin {
    pub fn of(path: &Path) -> Self {
        let number = fs::metadata(path).unwrap().ino();
        Self {
            path: path.into(),
            number,
            bytes: fs::read(path).unwrap(),
        }
    }
    /// The same file with the same bytes and a valid signature.
    pub fn kept(&self) {
        let now = Self::of(&self.path);
        assert_eq!(
            now.number,
            self.number,
            "{} was replaced",
            self.path.display()
        );
        assert!(
            now.bytes == self.bytes,
            "{} has other bytes",
            self.path.display()
        );
        let check = Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict"])
            .arg(&self.path)
            .output()
            .unwrap();
        assert!(
            check.status.success(),
            "{}",
            String::from_utf8_lossy(&check.stderr)
        );
    }
}
#[allow(dead_code)]
pub fn record(twin: &Path) -> PathBuf {
    let (folder, name) = (
        twin.parent().unwrap(),
        twin.file_name().unwrap().to_str().unwrap(),
    );
    let apart =
        PathBuf::from(format!("{}.records", folder.display())).join(format!("{name}.sha256"));
    // Before #687 the record stood beside the program.
    if apart.exists() {
        apart
    } else {
        folder.join(format!("{name}.sha256"))
    }
}
pub fn program(place: &Place, name: &str) -> PathBuf {
    let app = copied(place, &format!("for-{name}"));
    let path = app.with_file_name(name);
    if name != "app" {
        fs::copy(&app, &path).unwrap();
    }
    path
}
#[allow(dead_code)]
pub fn once(place: &Place, program: &Path) -> Out {
    let out = output(place.supervised(&installs().join("ws"), program), &["none"]);
    println!(
        "routed: run of {:?} {:?}",
        program.file_name().unwrap(),
        out.code
    );
    out
}
/// Give a twin other bytes with a valid signature and a record that fits.
#[allow(dead_code)]
pub fn sign_again(twin: &Path) {
    let signed = Command::new("/usr/bin/codesign")
        .args([
            "-f",
            "-s",
            "-",
            "-i",
            "other.identity",
            "--preserve-metadata=entitlements",
            "--options",
            "0",
        ])
        .arg(twin)
        .output()
        .unwrap();
    ready(signed.status.success(), "codesign signs the twin again");
    fs::write(record(twin), format!("trace-v2 {}", digest(twin))).unwrap();
}
/// Leave other bytes in both folders that may hold a program's twin, without a record.
#[allow(dead_code)]
pub fn occupy_second_folder(twin: &Path) {
    let second = PathBuf::from(format!(
        "{}-{}",
        twin.parent().unwrap().display(),
        digest(twin)
    ));
    fs::create_dir(&second).unwrap();
    fs::remove_file(record(twin)).unwrap();
    for place in [twin.to_path_buf(), second.join(twin.file_name().unwrap())] {
        fs::write(&place, "other bytes").unwrap();
    }
}
fn digest(file: &Path) -> String {
    let out = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(file)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .into()
}
