// A separate tree for each native control and routed case. No link is seeded:
// the link case creates its link after inventory, as the program would.
use std::os::unix::fs::MetadataExt as _;

#[derive(Debug, PartialEq, Eq, Clone)]
struct SpawnTreeEntry {
    inode: u64,
    mode: u32,
    modified: Option<std::time::SystemTime>,
    bytes: Vec<u8>,
}

type DirectoryManifest = std::collections::BTreeMap<PathBuf, SpawnTreeEntry>;

fn directory_manifest(root: &Path, times: bool) -> DirectoryManifest {
    let mut entries = DirectoryManifest::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(name) = pending.pop() {
        let path = root.join(&name);
        let stat = path.symlink_metadata().unwrap();
        let bytes = if stat.is_dir() {
            for entry in std::fs::read_dir(&path).unwrap() {
                pending.push(name.join(entry.unwrap().file_name()));
            }
            vec![]
        } else if stat.is_symlink() {
            std::fs::read_link(path)
                .unwrap()
                .as_os_str()
                .as_bytes()
                .to_vec()
        } else {
            assert!(stat.is_file());
            std::fs::read(path).unwrap()
        };
        entries.insert(
            name,
            SpawnTreeEntry {
                inode: stat.ino(),
                mode: stat.mode(),
                bytes,
                modified: times.then(|| stat.modified().unwrap()),
            },
        );
    }
    entries
}

#[derive(Clone)]
struct DirectoryTree {
    root: PathBuf,
    sibling: PathBuf,
    case: &'static str,
    native: bool,
    before: DirectoryManifest,
    expected: std::rc::Rc<std::cell::RefCell<DirectoryManifest>>,
}

impl DirectoryTree {
    fn seed(spawn: &SlateSpawn, case: &'static str, native: bool) -> Self {
        use std::fs::*;
        let id = uuid::Uuid::new_v4();
        let scratch = spawn.scratch.path().canonicalize().unwrap();
        let root = scratch.join(id.to_string());
        let sibling = scratch.join(format!("{id}-sibling"));
        create_dir_all(root.join("src")).unwrap();
        write(root.join("seed.txt"), b"ABCDEF").unwrap();
        write(root.join("marker"), b"decoy").unwrap();
        write(root.join("src/marker"), b"target").unwrap();
        if matches!(case, "no_search" | "no_search_dotdot") {
            create_dir(root.join("closed")).unwrap();
            set_permissions(root.join("closed"), Permissions::from_mode(0o600)).unwrap();
        }
        create_dir_all(sibling.join("old")).unwrap();
        set_permissions(sibling.join("old"), Permissions::from_mode(0o700)).unwrap();
        if case == "parent_renamed" {
            for (name, marker) in [("old", "target"), ("replacement", "wrong")] {
                let child = sibling.join(name).join("child");
                create_dir_all(&child).unwrap();
                write(child.join("marker"), marker).unwrap();
            }
        }
        let before = directory_manifest(&root, true);
        let expected =
            std::rc::Rc::new(std::cell::RefCell::new(directory_manifest(&sibling, false)));
        let tree = Self {
            root,
            sibling,
            case,
            native,
            before,
            expected,
        };
        tree.verify();
        tree
    }

    fn verify(&self) {
        assert_eq!(directory_manifest(&self.root, true), self.before);
        assert_eq!(
            directory_manifest(&self.sibling, false),
            *self.expected.borrow()
        );
        for suffix in ["", ".tmp"] {
            let path = format!("/{}{suffix}", self.leaf());
            assert_eq!(
                std::fs::symlink_metadata(path).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
    }

    fn leaf(&self) -> String {
        format!("mark-{}", self.root.file_name().unwrap().to_str().unwrap())
    }

    fn arm(&self, watch: &mut SlateWatch) {
        if !matches!(self.case, "parent_renamed" | "no_search_copied") {
            return;
        }
        let tree = self.clone();
        watch.directory_barrier = Some(Box::new(move || {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tree.transition()))
                .map_err(|_| "directory barrier failed".to_owned())
        }));
    }

    fn transition(&self) {
        use std::fs::*;
        let old = self.sibling.join("old");
        if self.native && self.case == "no_search_copied" {
            let actual = directory_manifest(&self.sibling, false);
            let warm = actual[Path::new("old/warm")].clone();
            assert_eq!(warm.bytes, b"W");
            // Only the native control puts this byte on the host. Return the
            // sibling to its empty initial state while it is still searchable.
            remove_file(old.join("warm")).unwrap();
        }
        self.verify();
        let mut next = DirectoryManifest::new();
        if self.case == "parent_renamed" {
            rename(&old, self.sibling.join("moved")).unwrap();
            rename(self.sibling.join("replacement"), &old).unwrap();
            for (name, entry) in self.expected.borrow().iter() {
                let dest = if let Ok(tail) = name.strip_prefix("old") {
                    Path::new("moved").join(tail)
                } else if let Ok(tail) = name.strip_prefix("replacement") {
                    Path::new("old").join(tail)
                } else {
                    name.clone()
                };
                next.insert(dest, entry.clone());
            }
            eprintln!(
                "routed: moved inode={} replacement={}",
                next[Path::new("moved")].inode,
                next[Path::new("old")].inode
            );
        } else {
            set_permissions(&old, Permissions::from_mode(0o600)).unwrap();
            next = self.expected.borrow().clone();
            let entry = next.get_mut(Path::new("old")).unwrap();
            entry.mode &= !0o100;
            eprintln!(
                "routed: copied parent inode={} mode={:o}",
                entry.inode, entry.mode
            );
        }
        *self.expected.borrow_mut() = next;
        self.verify();
    }

    fn targets(&self) -> Option<(PathBuf, PathBuf)> {
        let target = match self.case {
            "missing" | "file" | "no_search" | "no_search_created" | "no_search_copied"
            | "no_search_dotdot" | "chain_bad_fd" | "dup_before" | "dup_after" | "close_before"
            | "close_after" => return None,
            "parent_renamed" => self.sibling.join("moved/child"),
            "created" | "parent_exec" => self.root.join("made"),
            "accepts" | "accepts_late" => self.root.clone(),
            _ => self.root.join("src"),
        };
        let wrong = match self.case {
            "parent_renamed" => self.sibling.join("old/child"),
            "parent_exec" | "accepts" | "accepts_late" => self.root.join("src"),
            _ => self.root.clone(),
        };
        Some((target.join(self.leaf()), wrong.join(self.leaf())))
    }
}

fn directory_components(run: &Run, path: &Path) -> Vec<Vec<u8>> {
    let mut parts = shadow_path(run);
    parts.truncate(4);
    parts.extend(
        path.strip_prefix("/")
            .unwrap()
            .iter()
            .map(|p| p.as_bytes().to_vec()),
    );
    parts
}

fn directory_stored(routed: &SlateRouted, path: &Path, expected: &[u8]) {
    let parts = directory_components(&routed.run, path);
    let mut config = RawTransportConfig::loopback(routed.port);
    config.host.clone_from(&routed.host);
    let deadline = Deadline { millis: 10_000 };
    config.limits.default_deadline = deadline;
    let mut client = LibnfsRawTransport::connect(config).unwrap();
    let mut handle = client.root_filehandle(deadline).unwrap();
    for (i, part) in parts.iter().enumerate() {
        let name = ComponentName::new(part.clone()).unwrap();
        let (next, attrs) = client
            .lookup(&handle, &name, AttrMask::STAT, deadline)
            .unwrap();
        if i + 1 == parts.len() {
            assert_eq!(attrs.file_type, Some(Nfs4Type::Regular));
            assert_eq!(attrs.size, Some(expected.len() as u64));
        } else {
            assert_eq!(attrs.file_type, Some(Nfs4Type::Directory));
        }
        handle = next;
    }
    let bytes = read_whole_object_through_client(&routed.host, routed.port, &parts).unwrap();
    eprintln!("routed: store {} bytes={bytes:?}", path.display());
    assert_eq!(bytes, expected);
}

#[test]
fn routed_chdir_observation_errors() {
    use umbra_storage_nfs_userspace::error::{FacadeError, Nfs4Status};
    use umbra_storage_nfs_userspace::transport::OpCode;
    for index in [0, 1, 2] {
        let error = FacadeError::protocol(Nfs4Status::NOENT, OpCode::Lookup, index);
        assert_eq!(f302_missing_shadow_component(12, &error), index == 1);
        assert!(!f302_missing_shadow_component(3, &error));
    }
}

// Bare removal is not routed (#158). Only the fixture removes this scratch file.
fn remove_reopen_scratch(routed: &SlateRouted, path: &Path) {
    use umbra_storage_nfs_userspace::transport::{Compound, Nfs4Op, OpReply};

    let parts = directory_components(&routed.run, path);
    let (leaf, parents) = parts.split_last().unwrap();
    let mut config = RawTransportConfig::loopback(routed.port);
    config.host.clone_from(&routed.host);
    let deadline = Deadline { millis: 10_000 };
    config.limits.default_deadline = deadline;
    let mut client = LibnfsRawTransport::connect(config).unwrap();
    let mut parent = client.root_filehandle(deadline).unwrap();
    for part in parents {
        let name = ComponentName::new(part.clone()).unwrap();
        parent = client
            .lookup(&parent, &name, AttrMask::STAT, deadline)
            .unwrap()
            .0;
    }
    let name = ComponentName::new(leaf.clone()).unwrap();
    let call = Compound::new(
        *b"cleanup",
        vec![Nfs4Op::PutFh(parent), Nfs4Op::Remove { name }],
    );
    let reply = client.submit(call, deadline).unwrap();
    assert!(matches!(reply.expect(1).unwrap(), OpReply::Remove(_)));
    assert!(f302_shadow_is_absent(&routed.host, routed.port, &parts));
}

fn directory_case(case: &'static str) {
    let mode = format!("directory-{case}");
    let Some(spawn) = slate_spawn(&mode) else {
        return;
    };
    let native = DirectoryTree::seed(&spawn, case, true);
    let evidence = spawn.evidence.join("native");
    let mut watch = SlateWatch::new(spawn.scratch.path(), &evidence, false);
    native.arm(&mut watch);
    let control = slate_watched(
        Command::new(&spawn.program)
            .arg(&mode)
            .arg(&native.root)
            .arg(&spawn.helper),
        &evidence,
        &watch,
    );
    eprintln!(
        "routed: {case} native {} {} {}",
        control.status,
        String::from_utf8_lossy(&control.stdout),
        String::from_utf8_lossy(&control.stderr)
    );
    assert!(control.status.success());
    if let Some((target, wrong)) = native.targets() {
        assert_eq!(std::fs::read(&target).unwrap(), b"stored");
        if case == "relative_reopen" {
            assert_eq!(std::fs::read(target.with_extension("tmp")).unwrap(), b"x");
        }
        assert!(!wrong.try_exists().unwrap());
    }
    let tree = DirectoryTree::seed(&spawn, case, false);
    let routed = slate_spawn_with_tree(
        &spawn,
        &mode,
        &[],
        std::time::Duration::from_secs(60),
        Some(&tree),
    );
    eprintln!(
        "routed: {case} status={} {} {}",
        routed.output.status,
        String::from_utf8_lossy(&routed.output.stdout),
        routed.run.stderr
    );
    tree.verify();
    if case == "no_search_copied" {
        directory_stored(&routed, &tree.sibling.join("old/warm"), b"W");
    }
    let completed = journal_records_completion(&routed.run);
    if let Some((target, wrong)) = tree.targets() {
        let absent = f302_shadow_is_absent(
            &routed.host,
            routed.port,
            &directory_components(&routed.run, &wrong),
        );
        eprintln!(
            "routed: {} absent={absent} expected write={}",
            wrong.display(),
            target.display()
        );
        assert!(absent);
        if routed.output.status.success() {
            directory_stored(&routed, &target, b"stored");
            if case == "relative_reopen" {
                directory_stored(&routed, &target.with_extension("tmp"), b"x");
                assert!(f302_shadow_is_absent(
                    &routed.host,
                    routed.port,
                    &directory_components(&routed.run, &wrong.with_extension("tmp"))
                ));
            }
        }
    }
    slate_spawn_reopen_tree(&spawn, &routed, false, Some(&tree));
    assert!(
        routed.output.status.success() && completed,
        "{case}: {}",
        routed.run.stderr
    );
    if case == "relative_reopen" {
        let (target, _) = tree.targets().unwrap();
        remove_reopen_scratch(&routed, &target.with_extension("tmp"));
    }
    eprintln!("routed: directory-{case} verified");
}

macro_rules! directory_cases {
    ($($name:ident),* $(,)?) => {$(
        #[test]
        fn $name() {
            directory_case(stringify!($name).strip_prefix("routed_chdir_").unwrap());
        }
    )*};
}

directory_cases!(
    routed_chdir_git,
    routed_chdir_absolute,
    routed_chdir_relative,
    routed_chdir_created,
    routed_chdir_parent_exec,
    routed_chdir_chain_link,
    routed_chdir_missing,
    routed_chdir_file,
    routed_chdir_no_search,
    routed_chdir_dup_before,
    routed_chdir_dup_after,
    routed_chdir_close_before,
    routed_chdir_close_after,
    routed_chdir_valid_orders_dup_first,
    routed_chdir_valid_orders_close_first,
    routed_chdir_parent_renamed,
    routed_chdir_chain_bad_fd,
    routed_chdir_chain_reset,
    routed_chdir_relative_stat,
    routed_chdir_relative_reopen,
    routed_chdir_warm_base,
    routed_chdir_no_search_copied,
    routed_chdir_no_search_created,
    routed_chdir_no_search_dotdot,
);
