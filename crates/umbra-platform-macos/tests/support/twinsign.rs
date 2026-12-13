use serde_json::{json, Value};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    env, fs,
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::Path,
    process::Command,
};

fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

fn snapshot(path: &Path) -> (u64, u32, Vec<u8>, Vec<u8>, std::process::Output) {
    let m = path.symlink_metadata().unwrap();
    let attrs = Command::new("/usr/bin/xattr")
        .arg("-lsx")
        .arg(path)
        .output()
        .unwrap();
    assert!(attrs.status.success());
    let signature = Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(path)
        .output()
        .unwrap();
    (
        m.ino(),
        m.mode(),
        fs::read(path).unwrap(),
        attrs.stdout,
        signature,
    )
}

fn audit(cache: &Path, routed: bool) -> Vec<String> {
    let mut names = Vec::new();
    let mut interposed = false;
    for folder in fs::read_dir(cache).unwrap() {
        let folder = folder.unwrap().path();
        assert!(folder.symlink_metadata().unwrap().is_dir());
        if folder.ends_with("interpose") {
            let dirs = fs::read_dir(folder)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(dirs.len(), 1);
            assert!(dirs[0].file_type().unwrap().is_dir());
            let lib = dirs[0].path().join("libumbra_interpose.dylib");
            assert!(lib.symlink_metadata().unwrap().is_file());
            interposed = true;
            continue;
        }
        assert!(folder
            .file_name()
            .unwrap()
            .as_bytes()
            .starts_with(b"trace-v2-"));
        for item in fs::read_dir(folder).unwrap() {
            let item = item.unwrap();
            assert!(item.file_type().unwrap().is_file(), "stage left: {item:?}");
            let image = item.path();
            if image.extension().is_some_and(|s| s == "sha256") {
                assert!(image.with_extension("").is_file());
                continue;
            }
            names.push(item.file_name().into_string().unwrap());
            let hash = Command::new("/usr/bin/shasum")
                .args(["-a", "256"])
                .arg(&image)
                .output()
                .unwrap();
            assert!(hash.status.success());
            let digest = String::from_utf8(hash.stdout).unwrap();
            assert_eq!(
                fs::read_to_string(image.with_extension("sha256"))
                    .unwrap()
                    .trim(),
                format!("trace-v2 {}", digest.split_whitespace().next().unwrap())
            );
            assert!(Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict"])
                .arg(&image)
                .status()
                .unwrap()
                .success());
            let display = Command::new("/usr/bin/codesign")
                .args(["-d", "--verbose=4", "--entitlements", ":-"])
                .arg(&image)
                .output()
                .unwrap();
            assert!(display.status.success());
            let fields = String::from_utf8_lossy(&display.stderr);
            let flags = fields
                .split_whitespace()
                .find_map(|s| s.strip_prefix("flags=0x"))
                .unwrap();
            assert_eq!(
                u32::from_str_radix(flags.split('(').next().unwrap(), 16).unwrap() & !2,
                0
            );
            let plist = String::from_utf8_lossy(&display.stdout)
                .split_whitespace()
                .collect::<String>();
            for key in [
                "get-task-allow",
                "cs.allow-jit",
                "cs.allow-unsigned-executable-memory",
            ] {
                assert!(plist.contains(&format!("<key>com.apple.security.{key}</key><true/>")));
            }
        }
    }
    names.sort();
    println!("twinsign: verified {names:?} interposer={interposed}");
    assert_eq!(interposed, routed);
    names
}

fn provider(bin: &Path, name: &str, caps: &[&str], options: Option<Value>) -> Value {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(name)
        .join("provider.json");
    let mut desc: Value = serde_json::from_slice(&fs::read(manifest).unwrap()).unwrap();
    desc["executable"] = json!(bytes(&bin.join(name)));
    desc["capabilities"] = json!(caps);
    desc["options"] = json!(options
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default());
    desc
}

pub fn check(kind: &str, link: bool, routed: bool) {
    compare(kind, if link { "link" } else { "bash" }, routed);
}

pub fn compare(kind: &str, case: &str, routed: bool) {
    if env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        eprintln!("twinsign: requires the self-hosted integration job");
        return;
    }
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra-platform-macos"))
        .parent()
        .unwrap();
    println!("twinsign: fixture directory {}", bin.display());
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let work = root.join("work");
    let cache = tempfile::tempdir_in(&root).unwrap();
    let state = root.join("state");
    fs::create_dir(&work).unwrap();
    let launcher = bin.join("twinsign");
    let edit = matches!(kind, "edit" | "replace");
    let denied = root.join("twinsign");
    if case == "warm" {
        fs::copy(&launcher, &denied).unwrap();
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(fs::read(&denied).unwrap(), fs::read(&launcher).unwrap());
    }
    let source = match case {
        "bash" | "link" => bin.join("twinsign.sh"),
        _ => {
            let path = work.join("script");
            let warm = format!("#!{}\n", denied.display());
            let nested = format!("#!{}\n", bin.join("twinsign.sh").display());
            let line = match case {
                "warm" => warm.as_str(),
                "nested" => nested.as_str(),
                "sh" | "denied" | "changed" => "#!/bin/sh\n",
                "env" => "#!/usr/bin/env bash\n",
                "text" => "",
                "missing" => "#!/nonexistent-twinsign-interpreter\n",
                _ => panic!("unknown case"),
            };
            fs::write(&path, format!("{line}echo 'twinsign: sibling'\nexit 37\n")).unwrap();
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(if case == "denied" { 0o645 } else { 0o755 }),
            )
            .unwrap();
            path
        }
    };
    let script = if case == "link" {
        let alias = root.join("script link");
        symlink(&source, &alias).unwrap();
        alias
    } else {
        source.clone()
    };
    let args = [&launcher, Path::new(kind), &script, &work];
    let original = fs::read(&source).unwrap();
    let native = Command::new(&launcher)
        .current_dir(&work)
        .args(&args[1..])
        .output()
        .unwrap();
    if edit {
        fs::write(&source, original).unwrap();
    }
    let inputs = [&launcher, &source, &script];
    let before = inputs.map(|p| snapshot(p));
    let started = std::time::Instant::now();
    let actual = supervised(bin, &root, &work, &state, cache.path(), routed, args);
    println!("twinsign: elapsed {:?}", started.elapsed());
    for (layer, result) in [("native", &native), ("supervised", &actual)] {
        println!(
            "twinsign: {layer} {:?} stdout={:?} stderr={:?}",
            result.status.code(),
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let exec = kind == "exec" || edit;
    let request = format!("twinsign: request {kind} {}\n", script.display());
    assert_eq!(inputs.map(|p| snapshot(p)), before);
    assert_eq!(
        fs::read_dir(&work).unwrap().count(),
        usize::from(source.starts_with(&work))
    );
    assert_eq!(script.canonicalize().unwrap(), source);
    let errors = String::from_utf8_lossy(&actual.stderr);
    let names = audit(cache.path(), routed);
    if edit {
        let hash = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(&source)
            .output()
            .unwrap();
        assert!(hash.status.success());
        let text = String::from_utf8(hash.stdout).unwrap();
        let digest = text.split_whitespace().next().unwrap();
        let host_selected = cache.path().join(format!("trace-v2-{digest}")).exists();
        println!("twinsign: host script digest selected={host_selected}");
        assert!(!host_selected, "launch selected the unedited host script");
    }
    let errno = match case {
        "text" | "nested" => Some(libc::ENOEXEC),
        "denied" | "warm" => Some(libc::EACCES),
        "missing" => Some(libc::ENOENT),
        _ => None,
    };
    if let Some(errno) = errno {
        assert_eq!(
            native.stdout,
            format!("{request}twinsign: {kind} errno={errno}\n").as_bytes()
        );
        assert!(!errors.contains("missing twin entitlement"), "{errors}");
        assert_eq!(names, ["sandbox-exec", "twinsign"]);
        if case == "missing" {
            assert_eq!(actual.stdout, request.as_bytes());
            assert!(errors.contains(script.to_str().unwrap()));
            assert!(errors.contains("/nonexistent-twinsign-interpreter"));
        } else {
            assert_eq!(actual.stdout, native.stdout);
            assert!(errors.contains(&format!(
                "finished: Some(Code({}))",
                if exec { 81 } else { 83 }
            )));
        }
        return;
    }
    let mut expected = request.clone();
    if kind == "action" {
        expected.push_str("twinsign: fd7\n");
    }
    if edit {
        expected = format!("twinsign: reopened edited script\n{request}twinsign: edited\n");
    } else if matches!(case, "sh" | "env") {
        expected.push_str("twinsign: sibling\n");
    } else {
        expected.push_str(&format!(
            "twinsign: child {} {kind} env=twin cwd={}\n",
            script.display(),
            work.display()
        ));
    }
    if !exec {
        expected.push_str("twinsign: waited 37\n");
    }
    assert_eq!(native.stdout, expected.as_bytes());
    assert_eq!(native.status.code(), Some(if exec { 37 } else { 0 }));
    assert!(native.stderr.is_empty());
    assert!(!errors.contains("missing twin entitlement"), "{errors}");
    if edit {
        assert_eq!(actual.status.code(), Some(1));
        assert_eq!(
            actual.stdout,
            format!("twinsign: reopened edited script\n{request}").as_bytes()
        );
        assert!(
            errors.contains(&format!(
                "cannot supervise script {}: modified in run",
                script.display()
            )),
            "{errors}"
        );
        assert_eq!(names, ["sandbox-exec", "twinsign"]);
        return;
    }
    match case {
        "sh" => {
            let shell = fs::read_link("/private/var/select/sh").unwrap();
            let mut expected = [
                shell.file_name().unwrap().to_str().unwrap(),
                "sandbox-exec",
                "sh",
                "twinsign",
            ];
            expected.sort();
            assert_eq!(names, expected);
        }
        "env" => assert_eq!(names, ["bash", "env", "sandbox-exec", "twinsign"]),
        _ => assert_eq!(names, ["bash", "sandbox-exec", "twinsign"]),
    }
    if routed {
        // Qualified only up to the device refusal tracked in #368.
        assert_eq!(actual.stdout, request.as_bytes());
        assert_eq!(actual.status.code(), Some(1));
        assert!(errors.contains("UnsupportedCapability during base.stat: /dev/tty: special host entry (character device) is unsupported"));
    } else {
        assert_eq!(actual.stdout, native.stdout);
        assert_eq!(actual.status.code(), Some(i32::from(exec)));
        assert!(errors.contains(if exec {
            "finished: Some(Code(37)) after 1 process exits"
        } else {
            "finished: Some(Code(0)) after 2 process exits"
        }));
    }
}

fn supervised(
    bin: &Path,
    root: &Path,
    work: &Path,
    state: &Path,
    cache: &Path,
    routed: bool,
    args: [&Path; 4],
) -> std::process::Output {
    let mut run = Command::new(bin.join("umbra"));
    let registry = root.join("registry.json");
    run.arg("run")
        .arg("--registry")
        .arg(&registry)
        .arg("--workspace")
        .arg(work);
    let mut caps = vec![
        "sandboxed-stopped-launch-v1",
        "experimental-syscall-rewrite-v1",
    ];
    let storage = if routed {
        caps.push("experimental-userspace-interpose-v1");
        run.arg("--state-dir").arg(state);
        let endpoint = env::var("UMBRA_NFS_RAW_FIXTURE").unwrap();
        let (host, port) = endpoint.rsplit_once(':').unwrap();
        let config = json!({
            "host": host.as_bytes(), "port": port.parse::<u16>().unwrap(),
            "export": b"umbra", "run_parent": b"runs", "root_anchor": b"root",
            "control_anchor": b"control", "deadline": {"millis": 10000}
        });
        provider(
            bin,
            "umbra-storage-nfs-userspace",
            &["userspace-nfsv4-v1", "experimental-userspace-routing-v1"],
            Some(config),
        )
    } else {
        run.arg("--local-dev");
        provider(
            bin,
            "umbra-storage-local",
            &["local-development-v1", "experimental-open-rewrite-v1"],
            Some(json!(bytes(state))),
        )
    };
    let config = json!({
        "timeout_ms": if routed {14999} else {29999},
        "providers": {
            "platform": provider(bin, "umbra-platform-macos", &caps, Some(json!({"twin_cache": cache}))),
            "journal": provider(bin, "umbra-journal-file", &[], None),
            "storage": storage
        }
    });
    fs::write(&registry, config.to_string()).unwrap();
    run.args(["--experimental", "--"])
        .args(args)
        .output()
        .unwrap()
}

pub fn view(mode: &str, routed: bool) {
    if env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none() {
        return;
    }
    let bin = Path::new(env!("CARGO_BIN_EXE_umbra-platform-macos"))
        .parent()
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let cache = tempfile::tempdir_in(&root).unwrap();
    // The workspace admission scan rejects pre-existing symlinks.
    let target = if matches!(mode, "link" | "through-link") {
        root.join("program")
    } else {
        work.join("program")
    };
    let absent = matches!(
        mode,
        "binary" | "script" | "alias" | "script-alias" | "interp-only" | "directory"
    );
    let script = work.join("script");
    let interpreter = mode.starts_with("interp-");
    if interpreter {
        fs::write(&script, format!("#!{}\nexit 37\n", target.display())).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let original = interpreter.then(|| snapshot(&script));
    if mode == "script-alias" {
        let replacement = work.join("replacement");
        fs::write(&replacement, b"#!/bin/sh\nexit 37\n").unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o755)).unwrap();
    }
    if mode == "link" {
        let replacement = root.join("replacement");
        fs::write(&replacement, b"#!/bin/sh\nexit 37\n").unwrap();
        fs::set_permissions(&replacement, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("/usr/bin/true", &target).unwrap();
    } else if mode == "through-link" {
        let image = root.join("image");
        fs::copy("/usr/bin/true", &image).unwrap();
        symlink(&image, &target).unwrap();
    } else if !absent {
        fs::copy("/usr/bin/true", &target).unwrap();
    }
    let before = (!absent).then(|| snapshot(&target));
    let kind = format!("view-{mode}");
    let start = std::time::Instant::now();
    let out = supervised(
        bin,
        &root,
        &work,
        &root.join("state"),
        cache.path(),
        routed,
        [&bin.join("twinsign"), Path::new(&kind), &target, &work],
    );
    let errors = String::from_utf8_lossy(&out.stderr);
    println!(
        "twinsign: {mode} elapsed {:?} exit {:?} stdout={} stderr={errors}",
        start.elapsed(),
        out.status.code(),
        String::from_utf8_lossy(&out.stdout)
    );
    let names = audit(cache.path(), routed);
    assert_eq!(target.try_exists().unwrap(), !absent);
    assert_eq!(before, (!absent).then(|| snapshot(&target)));
    let seen = if matches!(
        mode,
        "control" | "interp-control" | "binary" | "rebuild" | "alias"
    ) {
        "binary"
    } else {
        "script"
    };
    let mut expected = format!("twinsign: {mode} sees {seen}\n");
    if interpreter {
        assert_eq!(original, Some(snapshot(&script)));
    }
    if mode == "directory" {
        expected = "twinsign: directory created\n".into();
    }
    let missing_binary = matches!(mode, "binary" | "alias" | "directory");
    if missing_binary && !routed {
        expected.push_str("twinsign: exec errno=2; continued\n");
    }
    assert_eq!(out.stdout, expected.as_bytes());
    if missing_binary && routed {
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            errors.lines().last(),
            Some("Io during twin source: No such file or directory (os error 2) (errno: None)")
        );
        assert!(!errors.contains("finished:"));
        assert_eq!(names, ["sandbox-exec", "twinsign"]);
    } else if matches!(mode, "control" | "interp-control") || missing_binary {
        assert!(out.status.success() && errors.contains("finished: Some(Code(0))"));
        assert_eq!(names.contains(&"program".to_string()), !missing_binary);
    } else {
        assert_eq!(out.status.code(), Some(1));
        assert!(
            errors.contains(&format!("{}: modified in run", target.display())),
            "{errors}"
        );
        if interpreter {
            assert!(errors.contains(script.to_str().unwrap()));
        } else {
            assert!(errors.contains(&format!(
                "cannot supervise script {}: modified in run",
                target.display()
            )));
        }
        assert_eq!(names, ["sandbox-exec", "twinsign"]);
    }
}
