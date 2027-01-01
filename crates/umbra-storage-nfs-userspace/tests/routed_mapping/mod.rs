//! Mappings of routed files (#613).
//!
//! Every case first runs without umbra, in a folder of its own, and must pass
//! there. The run under umbra must then pass too, leave the host file alone, and
//! leave in the store the bytes the native run left in its file.
use super::*;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;

const PAGE: usize = 16384;

fn seed_bytes() -> Vec<u8> {
    let mut bytes = [[b'a'; PAGE], [b'b'; PAGE], [b'c'; PAGE]].concat();
    bytes.extend([b'd'; 100]);
    bytes
}

/// The first bytes of each page of a stored file, and its size.
fn stored(host: &str, port: u16, run: &Run) -> Option<(u64, Vec<Vec<u8>>)> {
    let path = shadow_seed(run);
    let size = stored_size_through_client(host, port, &path)?;
    let pages = (0..size).step_by(PAGE);
    let read = |at: u64| {
        let length = (size - at).min(128) as u32;
        read_range_through_client(host, port, &path, at, length).expect("the stored file")
    };
    Some((size, pages.map(read).collect()))
}

fn pages(bytes: &[u8]) -> (u64, Vec<Vec<u8>>) {
    let first = |page: &[u8]| page[..page.len().min(128)].to_vec();
    (bytes.len() as u64, bytes.chunks(PAGE).map(first).collect())
}

/// Run `command` with a socket as its standard input and output. When the program
/// says so, `act` runs, and then the program is told to go on.
pub(super) fn acknowledged(mut command: Command, act: impl FnOnce()) -> std::process::Output {
    let (mut here, there) = UnixStream::pair().unwrap();
    here.set_read_timeout(Some(std::time::Duration::from_secs(60)))
        .unwrap();
    let child = command
        .stdin(OwnedFd::from(there.try_clone().unwrap()))
        .stdout(OwnedFd::from(there))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(command);
    let mut said = [0];
    // A run that ends first closes the socket: its own text then says why.
    if matches!(here.read(&mut said), Ok(1)) {
        act();
        let _ = here.write_all(b"x");
    }
    drop(here);
    child.wait_with_output().unwrap()
}

/// What happens outside while the program waits.
pub(super) fn outside(case: &str, path: &Path) {
    if case.starts_with("outside_") {
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.write_all_at(b"O", PAGE as u64).unwrap();
    }
}

/// The program's sync was answered and its run goes on: the bytes are in the store.
pub(super) fn synced(case: &str, host: &str, port: u16, state: &Path, workspace: &Path) {
    let (page, byte) = match case {
        "msync_reader" => (0, b'W'),
        "msync_page" => (1, b'Y'),
        "fsync_other" => (1, b'F'),
        _ => return,
    };
    let names = std::fs::read_dir(state).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    let ids: Vec<_> = names
        .filter_map(|n| uuid::Uuid::parse_str(&n).ok())
        .collect();
    assert_eq!(ids.len(), 1, "one run in {}", state.display());
    let run = Run {
        run_id: RunId(ids[0]),
        status: None,
        stderr: String::new(),
        destination: workspace.join("out.txt"),
        state: state.to_owned(),
        workspace: workspace.to_owned(),
        registry: PathBuf::new(),
    };
    let (_, pages) = stored(host, port, &run).expect("the stored file");
    assert_eq!(
        pages[page][0], byte,
        "{case}: the store at the sync's answer"
    );
}

/// A volume of 8 MiB for the run's local state.
struct SmallDisk(PathBuf);
impl SmallDisk {
    fn at(root: &Path) -> Self {
        let (image, folder) = (root.join("small.dmg"), root.join("state"));
        std::fs::create_dir(&folder).unwrap();
        let hdiutil = |arguments: &[&str], path: &Path| {
            let output = Command::new("/usr/bin/hdiutil")
                .args(arguments)
                .arg(path)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "hdiutil {arguments:?}: {text}");
        };
        hdiutil(&["create", "-size", "8m", "-fs", "HFS+", "-quiet"], &image);
        let point = folder.to_str().unwrap();
        hdiutil(
            &["attach", "-nobrowse", "-quiet", "-mountpoint", point],
            &image,
        );
        Self(folder)
    }
}
impl Drop for SmallDisk {
    fn drop(&mut self) {
        let mut detach = Command::new("/usr/bin/hdiutil");
        let _ = detach
            .args(["detach", "-force", "-quiet"])
            .arg(&self.0)
            .status();
    }
}

fn check(case: &str) {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let binary = fixture_binary(root, "umbra-userspace-mapping", "UMBRA_MAPPING_PATH");
    let make = |folder: &str| {
        let folder = root.join(folder);
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        std::fs::write(folder.join("seed.txt"), seed_bytes()).unwrap();
        if case == "several_names" {
            std::fs::hard_link(folder.join("seed.txt"), folder.join("out.txt")).unwrap();
        }
        folder
    };

    let native = make("native");
    let path = native.join("seed.txt");
    let mut command = Command::new(&binary);
    command.arg(case).arg(&path).arg(native.join("out.txt"));
    let output = acknowledged(command, || outside(case, &path));
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "routed: native {case}: {text}");
    let expected = std::fs::read(&path).unwrap();

    let _disk = (case == "no_room").then(|| SmallDisk::at(root));
    let workspace = make("workspace");
    let path = workspace.join("seed.txt");
    assert_no_nfs_mount(&host, port, &[root], "before the mapping run");
    let leading = [case, path.to_str().unwrap()];
    let env = ["UMBRA_MAPPING_ROUTED=1"];
    let run = launch_seeded(root, &host, port, &binary, &leading, &env);
    eprintln!(
        "routed: mapping_{case} status {:?}: {}",
        run.status, run.stderr
    );
    assert_no_nfs_mount(&host, port, &[root], "after the mapping run");
    assert_host_write_root_empty(&run);

    let mut untouched = seed_bytes();
    if case.starts_with("outside_") {
        untouched[PAGE] = b'O';
    }
    assert!(
        std::fs::read(&path).unwrap() == untouched,
        "the host file changed"
    );
    if case == "no_room" {
        assert!(
            !run.stderr.contains(" 0 free"),
            "the unfinished copy is gone"
        );
    }
    let left = stored(&host, port, &run);
    let stop = match case {
        "several_names" => Some("the run's copy would change one name only (#685)"),
        "no_room" => Some("no room for Umbra's local copy: 33554432 bytes needed"),
        "lower_private" | "lower_shared" | "past_end" => Some("#684"),
        // The rule for every file the run changed. The mapped store is seen without a sync.
        "script_marker" => Some("modified in run"),
        _ => None,
    };
    if let Some(reason) = stop {
        assert_eq!(run.status, Some(1), "the run must stop");
        assert!(run.stderr.contains(reason), "the stop must name {reason}");
        if reason == "#684" || case == "no_room" {
            let first = format!("routed: {case} l");
            assert!(run.stderr.contains(&first), "what works before the stop");
        }
        if reason == "#684" {
            eprintln!("routed: mapping_{case} stops at #684");
            return;
        }
    } else {
        assert_eq!(run.child_exit(), 0, "the program's own checks");
        assert_eq!(run.status, Some(0));
        assert!(
            run.stderr.contains(" finished"),
            "the program ran to its end"
        );
        assert!(journal_records_completion(&run));
        match left {
            // The run changed the file after an outside change it could not see.
            Some(left) if case == "outside_after" => assert_eq!(left.1[1][0], b'b'),
            Some(left) => assert_eq!(left, pages(&expected), "the stored bytes"),
            None => assert!(expected == untouched, "the change is not in the store"),
        }
    }
    eprintln!("routed: mapping_{case} verified");
}

macro_rules! cases {
    ($($test:ident $case:literal)*) => { $(#[test] fn $test() { check($case); })* };
}
cases! {
    routed_mapping_both_types "both_types"
    routed_mapping_directory "directory"
    routed_mapping_directory_changed "directory_changed"
    routed_mapping_exec "exec"
    routed_mapping_extra_bits_private "extra_bits_private"
    routed_mapping_extra_bits_refused "extra_bits_refused"
    routed_mapping_fixed_private "fixed_private"
    routed_mapping_fixed_shared "fixed_shared"
    routed_mapping_flag_bits "flag_bits"
    routed_mapping_fork_then_write "fork_then_write"
    routed_mapping_fsync_other "fsync_other"
    routed_mapping_full_private_read "full_private_read"
    routed_mapping_full_shared_read "full_shared_read"
    routed_mapping_hard_limit "hard_limit"
    routed_mapping_length "length"
    routed_mapping_locale "locale"
    routed_mapping_lower_private "lower_private"
    routed_mapping_lower_shared "lower_shared"
    routed_mapping_many_threads "many_threads"
    routed_mapping_move_holders "move_holders"
    routed_mapping_msync_flags "msync_flags"
    routed_mapping_msync_page "msync_page"
    routed_mapping_msync_reader "msync_reader"
    routed_mapping_no_room "no_room"
    routed_mapping_outside_after "outside_after"
    routed_mapping_outside_before "outside_before"
    routed_mapping_outside_unchanged "outside_unchanged"
    routed_mapping_parked_wait "parked_wait"
    routed_mapping_past_end "past_end"
    routed_mapping_port_names "port_names"
    routed_mapping_private_final "private_final"
    routed_mapping_private_fork "private_fork"
    routed_mapping_private_hint "private_hint"
    routed_mapping_private_none_raised "private_none_raised"
    routed_mapping_private_read "private_read"
    routed_mapping_private_rights_ro "private_rights_ro"
    routed_mapping_private_rights_rw "private_rights_rw"
    routed_mapping_raise_denied "raise_denied"
    routed_mapping_raise_exit "raise_exit"
    routed_mapping_ranges "ranges"
    routed_mapping_read_changed "read_changed"
    routed_mapping_read_new "read_new"
    routed_mapping_read_then_write "read_then_write"
    routed_mapping_same_page_store_first "same_page_store_first"
    routed_mapping_same_page_write_first "same_page_write_first"
    routed_mapping_script_marker "script_marker"
    routed_mapping_second_thread "second_thread"
    routed_mapping_several_names "several_names"
    routed_mapping_shared_hint "shared_hint"
    routed_mapping_shared_rights_ro "shared_rights_ro"
    routed_mapping_shared_rights_rw "shared_rights_rw"
    routed_mapping_shared_two "shared_two"
    routed_mapping_store_exit "store_exit"
    routed_mapping_truncating_open "truncating_open"
    routed_mapping_unaligned_private "unaligned_private"
    routed_mapping_unaligned_shared "unaligned_shared"
    routed_mapping_unmap_then_write "unmap_then_write"
    routed_mapping_write_only "write_only"
    routed_mapping_zero_private "zero_private"
    routed_mapping_zero_shared "zero_shared"
}
