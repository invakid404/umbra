//! `umbra run` over the userspace NFSv4 client, end to end -- the toy program,
//! the edge and directory-listing fixtures, the Rust library-wrapper fixture,
//! the buffered-output pair, the three standard utilities, and the seven
//! mutation probes that prove the routing is load-bearing.
//!
//! **Six kinds of fixture, and two of them are not C.** Four of them --
//! `umbra-userspace-toy.c`, `-edges.c`, `-listing.c`, and the Apple binaries the
//! utility matrix launches -- reach the filesystem through bare syscalls or
//! through libc, so every transfer they make is one they sized themselves.
//! `umbra-userspace-rustio.rs` reaches it through `std::fs`'s own wrappers,
//! which take a capacity hint from a descriptor and complete their own short I/O
//! *inside the library*. `umbra-userspace-stdio.c` and
//! `umbra-userspace-buffered.rs` are a **pair**, and they exist for one
//! comparison: the first writes through C stdio, whose flush reaches the kernel
//! as `__write_nocancel`(397) -- a call with **no `TRACED_STUBS` row**, issued
//! from inside the dyld shared cache where interposition cannot rebind it -- and
//! the second writes through a Rust `BufWriter`, whose final `write` is compiled
//! into the executable where interposition does reach it. Breakpoints are not
//! the limitation: `fopen`'s 398 and `fclose`'s 399 fire from inside libsystem
//! on this very path, which is why the object is created and released cleanly
//! and only its bytes are lost. Both Rust fixtures are built by bare `rustc`
//! rather than cargo, because `experiments/` is not a workspace member; see
//! `rust_fixture_binary`.
//!
//! **Two cases here assert a defect rather than a fix, and they say so.** The
//! stdio fixture's `checked` and `ignored` cases characterize
//! [#127](https://github.com/invakid404/umbra/issues/127): buffered output to a
//! routed descriptor persists *nothing*, while the object itself is created and
//! released perfectly cleanly -- and the `ignored` shape does it at exit 0.
//! Neither is `#[ignore]`d. No step of this job passes `--include-ignored`, so
//! an ignored case would report green without ever running, which is the
//! skip-as-pass shape those two cases exist to catch. They assert today's wrong
//! answer positively instead; the fix to #127 turns both of them red on
//! purpose, and each one's doc comment says what to change when it does.
//!
//! # What these cases assert, and why here
//!
//! A supervised run whose storage is this provider has no kernel-visible path
//! anywhere: the tracee's `open`, `read`, `write` and `close` are serviced by
//! umbra through the overlay and this client, not by rewriting a syscall's path
//! operand. That is the whole behaviour change, and nothing below infers it --
//! every assertion is made against something observable outside the run.
//!
//! They live in this crate rather than beside `run_fixtures.rs` because the
//! read-back has to go **through the client**: the point of a userspace NFSv4
//! backend is that nothing is mounted, so "the bytes are in the export" can only
//! honestly be checked by speaking NFSv4 to the server. That needs
//! `transport-raw`, which is this crate's feature and is deliberately off in a
//! default build.
//!
//! # Running them
//!
//! **Eight separate invocations**, because the probes are compile-time and no
//! two may be enabled at once. Always rebuild the unmutated binaries
//! afterwards.
//!
//! ```text
//! # end to end: the toy and the Rust I/O fixture must exit 0, and the utility
//! # matrix must pass
//! cargo build --workspace --bins
//! cargo build -p umbra-cli --features probe-idle-renewal,probe-copy-swap
//! cargo test -p umbra-storage-nfs-userspace --features transport-raw --test userspace_run
//!
//! # probe A -- read routing broken; the toy must exit 8
//! cargo build -p umbra-cli --features mutation-probe-read
//! UMBRA_MUTATION_PROBE=read cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe B -- write routing broken; the toy must exit 7, and the raw and
//! #            BufWriter writers must keep exit 0 while their objects go empty
//! cargo build -p umbra-cli --features mutation-probe-write
//! UMBRA_MUTATION_PROBE=write cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe C -- fstat answers EBADF; `touch <absent>` must fail with its
//! #            empty file still in the export
//! cargo build -p umbra-cli --features mutation-probe-fstat
//! UMBRA_MUTATION_PROBE=fstat cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe D -- the mkdir(136) decode arm removed; the directory must appear
//! #            nowhere while `touch <absent>` still exits 0
//! # NOTE the crate: this probe is NOT on umbra-cli.
//! cargo build -p umbra-platform-macos --features mutation-probe-mkdir
//! UMBRA_MUTATION_PROBE=mkdir cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe E -- setattrlistat refused; `touch <existing>` must fail while
//! #            `touch <absent>` still exits 0
//! cargo build -p umbra-platform-macos --features mutation-probe-setattrlistat
//! UMBRA_MUTATION_PROBE=setattrlistat cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe F -- each directory entry's name reversed; the run must still exit 0
//! #            while the names read back are wrong
//! cargo build -p umbra-cli --features mutation-probe-readdir
//! UMBRA_MUTATION_PROBE=readdir cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//!
//! # probe G -- a closed descriptor's residual directory page is never
//! #            evicted; the second enumeration of a re-opened directory must
//! #            lose the names created since the first
//! cargo build -p umbra-cli --features mutation-probe-dircache
//! UMBRA_MUTATION_PROBE=dircache cargo test -p umbra-storage-nfs-userspace \
//!     --features transport-raw --test userspace_run
//! ```
//!
//! **The probes are not all on the same crate, and the build command differs
//! because of it.** A, B, C and G are features of `umbra-overlay`, and F is one
//! of `umbra-supervisor`; all five are forwarded to `umbra-cli`, so they go
//! into the `umbra`
//! binary. D and E are features of `umbra-platform-macos`, which is a provider
//! *executable* the registry names rather than a library `umbra` links -- so
//! they go into that binary, and `cargo build -p umbra-cli --features
//! mutation-probe-mkdir` is not merely useless, it does not exist as a feature
//! there. Each probe's `#[test]` doc names the crate to build.
//!
//! `UMBRA_MUTATION_PROBE` selects which case runs; it does **not** enable a
//! probe. A mismatch between the variable and the binaries fails the case
//! rather than passing it, and each probe carries its own reason why: A and B
//! assert an exact exit code from the toy, which only that mutation produces;
//! C, D and E assert that the utility they target exits **nonzero** -- Apple's
//! binaries exit 1 on any failure, so an exact code is not available -- paired
//! with a positive assertion that a *different* utility still succeeds and
//! still reaches the store. That pair is what makes them non-vacuous: probe D
//! originally had only the negative half and passed against a tree whose
//! tracer died before `main` for an unrelated reason.
#![cfg(all(
    feature = "transport-raw",
    target_os = "macos",
    target_arch = "aarch64"
))]

use std::ffi::OsString;
#[path = "deadline_capture/mod.rs"]
mod deadline_capture;
mod routed_startup;
#[path = "signals284/mod.rs"]
mod signals284;
#[path = "stdio201/mod.rs"]
mod stdio201;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use umbra_core::{
    BlobStat, BytePath, DirectoryEntry, JournalAccess, JournalControlBinding, JournalFormatPolicy,
    JournalLifecycle, JournalOpenRequest, JournalPayload, ObjectId, ObjectKind, PhysicalPath,
    RunId, Sequence,
};
use umbra_journal::Journal;
use umbra_journal_file::FileJournal;
// The *production* `getattrlistbulk` record encoder, as a dev-dependency. The
// pagination assertion calls it rather than transcribing its five-line record
// formula, so the case cannot quietly stop paginating when `dirents.rs`
// changes: a transcribed formula that drifts from the encoder makes the
// assertion pass while meaning nothing.
use umbra_platform::dirents;
use umbra_storage_nfs_userspace::transport::raw::{LibnfsRawTransport, RawTransportConfig};
use umbra_storage_nfs_userspace::transport::{
    AttrMask, ComponentName, Deadline, Nfs4Type, RawTransport,
};

/// Bytes the toy writes and reads back.
///
/// Must match `umbra-userspace-toy.c`, `umbra-userspace-stdio.c` and
/// `umbra-userspace-buffered.rs`. The last two share it with the toy on
/// purpose rather than by accident: the buffered-output comparison is only
/// exact if every case persisted the same payload, so one constant here is
/// what makes "the same bytes in every case" a property of the suite instead
/// of a convention nothing checks. It must also stay below 4096 bytes -- see
/// `umbra-userspace-stdio.c`'s header for the measured reason.
const PAYLOAD: &[u8] = b"umbra-userspace-nfs\n";

/// The export and run parent the fixture carries, matching the other live suites.
const EXPORT: &[u8] = b"umbra";
const RUN_PARENT: &[u8] = b"runs";

/// Two-tier fixture input, in the established style: skipped by default, and a
/// hard failure when `UMBRA_INTEGRATION_REQUIRED` says the environment provides
/// it.
fn input(name: &str) -> Option<OsString> {
    let value = std::env::var_os(name).filter(|value| !value.is_empty());
    assert!(
        value.is_some() || std::env::var_os("UMBRA_INTEGRATION_REQUIRED").is_none(),
        "required integration needs {name}"
    );
    if value.is_none() {
        eprintln!("SKIP: set {name}");
    }
    value
}

/// Which mutation probe the `umbra` binary under test was built with, as the
/// caller declares it. `None` means an unmutated binary.
fn declared_probe() -> Option<String> {
    std::env::var("UMBRA_MUTATION_PROBE")
        .ok()
        .filter(|value| !value.is_empty())
}

/// Where the built binaries are.
///
/// Locate the profile directory from either Cargo test artifact layout.
/// `UMBRA_BIN_DIR` overrides it for a layout this does not describe.
fn binaries() -> PathBuf {
    if let Some(explicit) = std::env::var_os("UMBRA_BIN_DIR") {
        return PathBuf::from(explicit);
    }
    let executable = std::env::current_exe().expect("test binary has a path");
    let parent = executable.parent().expect("test binary has a parent");
    // Cargo 1.100 uses <profile>/build/<package>/<hash>/out for tests.
    // Older Cargo versions put them directly under <profile>/deps.
    let path = if parent.ends_with("deps") {
        parent.parent().expect("deps has a profile directory")
    } else if parent.ends_with("out")
        && parent
            .ancestors()
            .nth(3)
            .is_some_and(|p| p.ends_with("build"))
    {
        parent
            .ancestors()
            .nth(4)
            .expect("build has a profile directory")
    } else {
        parent
    };
    path.to_path_buf()
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root")
}

/// `host:port` of the live Ganesha fixture.
fn fixture() -> Option<(String, u16)> {
    let target = input("UMBRA_NFS_RAW_FIXTURE")?;
    let target = target.to_string_lossy().into_owned();
    let (host, port) = target
        .rsplit_once(':')
        .expect("UMBRA_NFS_RAW_FIXTURE=host:port");
    Some((host.to_owned(), port.parse().expect("numeric port")))
}

/// The compiled toy. Built by CI beside the other C fixture; compiled here when
/// the environment did not provide one, so a local run needs no extra step.
fn toy(scratch: &Path) -> PathBuf {
    fixture_binary(scratch, "umbra-userspace-toy", "UMBRA_USERSPACE_TOY_PATH")
}

/// The compiled directory-listing fixture, which reads a directory through
/// `fts` exactly as `/bin/ls` does and writes the names it got into a file.
fn listing_fixture(scratch: &Path) -> PathBuf {
    fixture_binary(
        scratch,
        "umbra-userspace-listing",
        "UMBRA_USERSPACE_LISTING_PATH",
    )
}

/// The compiled project-tree listing fixture: the control's sibling, which
/// enumerates a directory **twice** over one reused descriptor number, and
/// records the number each enumeration started on. It writes nothing into the
/// directory it reads -- see `project_listing_run` for why that matters.
///
/// A separate `.c` file rather than an argv mode inside
/// `umbra-userspace-listing.c`, deliberately. The established pattern for a
/// multi-shape C fixture here is argv dispatch -- `umbra-userspace-edges.c`
/// carries about twenty `case_*` functions behind a `strcmp` -- and it would
/// have saved the ~15 duplicated lines of `emit` and `fts` boilerplate. The
/// design gate declined it anyway: the listing fixture is the *control* for
/// everything in this area, and the cheapest way to keep it a control is for
/// its file to stay byte-identical.
fn project_listing_fixture(scratch: &Path) -> PathBuf {
    fixture_binary(
        scratch,
        "umbra-userspace-listing-project",
        "UMBRA_USERSPACE_LISTING_PROJECT_PATH",
    )
}

/// Run the listing fixture over a routed workspace holding `names`, and return
/// the run together with the host path of the file it was told to write.
///
/// The directory being listed is a *subdirectory*, and the output file is at the
/// workspace root, deliberately: writing the output into the directory under
/// enumeration would race the enumeration itself, and whether the new name
/// appeared would depend on when the shadow observed it.
fn listing_run(scratch: &Path, host: &str, port: u16, names: &[&str]) -> (Run, PathBuf) {
    let workspace = scratch.join("listing-workspace");
    let state = scratch.join("listing-state");
    let entries = workspace.join("entries");
    std::fs::create_dir_all(&entries).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    for name in names {
        std::fs::write(entries.join(name), b"x").unwrap();
    }
    let workspace = workspace.canonicalize().unwrap();
    let entries = workspace.join("entries");
    let destination = workspace.join("listing.txt");
    let registry = registry(scratch, host, port);
    let program = listing_fixture(scratch);

    let output = Command::new(binaries().join("umbra"))
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental")
        .arg("--")
        .arg(&program)
        .arg(&entries)
        .arg(&destination)
        .stdin(Stdio::null())
        .output()
        .expect("umbra run");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let run_id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|line| line.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("no prepared run id in:\n{stderr}"));
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(run_id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: destination.clone(),
        state,
        workspace,
        registry,
    };
    (run, destination)
}

/// The names the listing fixture wrote, read back out of the store through the
/// userspace client, sorted so the assertion does not depend on enumeration
/// order.
fn listed_names(host: &str, port: u16, run: &Run, destination: &Path) -> Vec<String> {
    let stored = read_through_client(host, port, &utility_shadow(run, destination))
        .expect("the listing fixture's output file is not in the export");
    let mut names: Vec<String> = String::from_utf8(stored)
        .expect("the fixture writes names, and this fixture's names are UTF-8")
        .lines()
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

/// Refuse any change the listing run could have made to its host workspace.
///
/// `assert_workspace_pristine` cannot be reused: it pins the seeded workspace to
/// exactly `seed.txt`, and this one legitimately seeds a directory to enumerate
/// as well. The property is the same and is asserted at both levels -- the
/// workspace root holds what it was seeded with and nothing the run wrote, and
/// the enumerated directory still holds exactly the names it was given, so the
/// run neither created the listing file on the host nor disturbed what it read.
fn assert_listing_workspace_pristine(run: &Run, names: &[&str]) {
    let read = |path: &Path| -> Vec<String> {
        let mut found: Vec<String> = std::fs::read_dir(path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        found
    };
    assert_eq!(
        read(&run.workspace),
        ["entries", "seed.txt"],
        "the listing run changed its host workspace"
    );
    assert_eq!(
        read(&run.workspace.join("entries")),
        names,
        "the listing run changed the host directory it enumerated"
    );
}

/// The project-shaped core of the two-pass tree, seeded on the host as base
/// entries. Nine names, chosen for *record shapes* the control's three flat
/// ASCII files cannot produce: two hidden, four containing a space, one 2-byte
/// and one 3-byte UTF-8 name, and two directories -- whose records are 4 bytes
/// shorter than a file's, because a directory entry omits
/// `ATTR_FILE_LINKCOUNT` (`umbra-platform/src/dirents.rs:275-277`).
const PROJECT_CORE_FILES: &[&str] = &[
    ".gitignore",
    ".hidden config",
    "Cargo.toml",
    "README copy.md",
    "naïve café.txt",
    "two words.rs",
    "日本語ファイル.txt",
];

/// The two multibyte names in the core, called out because the assertions need
/// them by name: a reversed multibyte name is what makes `listed_lines` return
/// bytes, and both of these must land beyond the first reply for the
/// residual-page coverage to mean anything.
const PROJECT_CORE_UTF8_NAMES: &[&str] = &["naïve café.txt", "日本語ファイル.txt"];

/// Seeded, and deliberately never entered. The fixture keeps
/// `fts_set(FTS_SKIP)`; these exist for their directory *records*, not to be
/// descended. Recursive traversal is explicitly not claimed by this slice
/// (`README.md:688`) and nothing here changes that.
const PROJECT_CORE_DIRECTORIES: &[&str] = &["src", "test fixtures"];

/// Pagination ballast, and named as ballast rather than dressed up as project
/// files.
///
/// **Being honest about why it is here.** No realistic small project tree
/// reaches 32 KiB of encoded records -- that is roughly 200 entries at
/// 100-byte names, or 455 at 14 -- and pretending otherwise by inventing two
/// hundred plausible-looking source files would make the fixture lie about what
/// it is. The core above carries the semantic coverage; this carries the bytes.
///
/// 230 at a 100-byte name is the measured choice. 210 entries is the bare
/// minimum that clears the reply buffer, by 8 bytes, which is too fragile to be
/// worth having; 239 clears it by 4 648 (14 %). A 14-byte name would need 456
/// entries and roughly double the round trips `Overlay::merged` makes.
const PROJECT_BALLAST: usize = 230;

/// Bytes in each ballast name. Encoded record: `align8(48 + 4 + 100 + 1)` = 160.
const PROJECT_BALLAST_BYTES: usize = 100;

/// The `getattrlistbulk` buffer `fts` passes, every call.
///
/// Measured on this host rather than assumed: lldb on `getattrlistbulk` with a
/// probe using the shipped fixture's flags reads `x3 = 0x8000` under
/// `fts_build` -> `advance_directory`, and `x3` is the register
/// `umbra-platform-macos/src/abi.rs:559` reads as `max_bytes`. 32768 is far
/// below that path's 1 MiB clamp, so it arrives unmodified.
const FTS_REPLY_BYTES: u32 = 32768;

/// The ballast names, in the order the fixture's seeding produces them.
fn project_ballast_names() -> Vec<String> {
    (0..PROJECT_BALLAST)
        .map(|index| {
            let mut name = format!("ballast-{index:04}-");
            while name.len() < PROJECT_BALLAST_BYTES {
                name.push('p');
            }
            assert_eq!(
                name.len(),
                PROJECT_BALLAST_BYTES,
                "a ballast name must be exactly {PROJECT_BALLAST_BYTES} bytes or the measured \
                 pagination threshold no longer describes the tree"
            );
            name
        })
        .collect()
}

/// Every name **each** pass must report: the core, the directories and the
/// ballast. Both passes enumerate the same tree and nothing writes into it, so
/// one expectation serves both -- and pass 2 matching it *is* the eviction
/// proof, because a surviving residual page would answer the empty remainder
/// pass 1 left instead.
fn project_tree_names() -> Vec<Vec<u8>> {
    let mut names: Vec<Vec<u8>> = PROJECT_CORE_FILES
        .iter()
        .chain(PROJECT_CORE_DIRECTORIES.iter())
        .map(|name| name.as_bytes().to_vec())
        .chain(project_ballast_names().into_iter().map(String::into_bytes))
        .collect();
    names.sort();
    names
}

/// The tree as the production encoder sees it: byte-sorted `DirectoryEntry`
/// values, which is the order `Overlay::merged` returns and therefore the order
/// the reply pages are packed in.
///
/// Only `name` and `stat.kind` affect a record's size, which is what the
/// assertions here are about; the rest is filled with values a real entry could
/// carry.
fn project_directory_entries(names: &[Vec<u8>]) -> Vec<DirectoryEntry> {
    let directories: Vec<&[u8]> = PROJECT_CORE_DIRECTORIES
        .iter()
        .map(|name| name.as_bytes())
        .collect();
    names
        .iter()
        .enumerate()
        .map(|(index, name)| DirectoryEntry {
            name: BytePath::new(name.clone()).expect("a seeded name is a nonempty NUL-free byte"),
            stat: BlobStat {
                object_id: ObjectId(uuid::Uuid::from_u128(index as u128 + 1)),
                kind: if directories.contains(&name.as_slice()) {
                    ObjectKind::Directory
                } else {
                    ObjectKind::File
                },
                len: 1,
                link_count: 1,
                mode: 0o644,
                uid: 0,
                gid: 0,
                modified_nanos: 0,
            },
        })
        .collect()
}

/// Run the project-tree listing fixture over a routed workspace and return the
/// run together with the host path of the file it was told to write.
///
/// A sibling of `listing_run` rather than a generalisation of it. That helper is
/// shared by the control case and by the `readdir` probe case, and widening its
/// signature would put this change inside the control's own code path -- which
/// is the one thing the design gate held fixed.
///
/// The output file goes at the workspace root for `listing_run`'s documented
/// reason, which still holds -- and here it carries a second reason that is
/// load-bearing rather than tidy. **Nothing in this case writes into the
/// enumerated directory, and that is a precondition, not an accident.** A write
/// there materialises the directory into the shadow, and a routed `stat` by path
/// on a shadow object is refused `ENOTSUP` at `engine.rs:3023-3026` -- a
/// limitation the comment above it defers to a later slice. `fts` stats a root
/// entry before walking it, so pass 2 would report nothing for a reason that has
/// nothing to do with the directory cache this case exists to exercise.
///
/// **So the base-plus-shadow merge is deliberately NOT claimed here.** An earlier
/// draft created two files between the passes to prove it and measured exactly
/// that refusal; the claim moved to the slice that lifts the `Stat` limitation.
/// An edit that reintroduces a write into the enumerated directory -- including
/// moving the output file there -- silently returns this case to that path.
fn project_listing_run(scratch: &Path, host: &str, port: u16) -> (Run, PathBuf) {
    let workspace = scratch.join("project-listing-workspace");
    let state = scratch.join("project-listing-state");
    let entries = workspace.join("entries");
    std::fs::create_dir_all(&entries).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    for name in PROJECT_CORE_FILES {
        std::fs::write(entries.join(name), b"x").unwrap();
    }
    for name in PROJECT_CORE_DIRECTORIES {
        std::fs::create_dir(entries.join(name)).unwrap();
    }
    for name in project_ballast_names() {
        std::fs::write(entries.join(&name), b"x").unwrap();
    }
    let workspace = workspace.canonicalize().unwrap();
    let entries = workspace.join("entries");
    let destination = workspace.join("listing.txt");
    let registry = registry(scratch, host, port);
    let program = project_listing_fixture(scratch);

    let output = Command::new(binaries().join("umbra"))
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental")
        .arg("--")
        .arg(&program)
        .arg(&entries)
        .arg(&destination)
        .stdin(Stdio::null())
        .output()
        .expect("umbra run");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let run_id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|line| line.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("no prepared run id in:\n{stderr}"));
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(run_id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: destination.clone(),
        state,
        workspace,
        registry,
    };
    (run, destination)
}

/// The fixture's output read back through the client as **bytes**, one entry
/// per line, in the order the fixture wrote them.
///
/// Two differences from `listed_names`, both mandatory rather than stylistic:
///
/// **Bytes, not `String`.** `listed_names` unwraps `String::from_utf8`. This
/// tree carries multibyte UTF-8 names, and the `readdir` probe byte-reverses
/// each name (`umbra-supervisor/src/directory.rs:145-156`) -- byte-reversing
/// multibyte UTF-8 yields invalid UTF-8, so the probe case would panic inside
/// the helper instead of asserting.
///
/// **Unsorted.** `listed_names` sorts so the assertion does not depend on
/// enumeration order, which is right for a one-pass case. Here the order is
/// what separates pass 1 from pass 2, so sorting happens later, per pass.
fn listed_lines(host: &str, port: u16, run: &Run, destination: &Path) -> Vec<Vec<u8>> {
    let stored = read_whole_object_through_client(host, port, &utility_shadow(run, destination))
        .expect("the project listing fixture's output file is not in the export");
    stored
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// One object's **whole** contents, through the client, however many `READ`s
/// that takes.
///
/// A third sibling of `read_through_client` and `stored_size_through_client`,
/// and it exists because neither of those fits this case. The first caps its
/// `READ` at 4 KiB, which is right for the small payloads it checks and silently
/// wrong here: this fixture's output is about 48 KiB, so that helper returns the
/// first page and a listing assertion built on it would compare 45 lines against
/// 480 and fail for a reason that has nothing to do with the directory read.
/// Measured exactly that way before this helper existed. The second answers the
/// size without the bytes, which is what the 2 MiB case wants and not what a
/// line-by-line assertion can use.
///
/// `read_through_client` is deliberately left alone rather than generalised: it
/// is shared with the control case and with four others, and the 4 KiB cap is
/// load-bearing for the 2 MiB payload they have to not pull back.
fn read_whole_object_through_client(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
) -> Option<Vec<u8>> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("PUTROOTFH; GETFH");
    let mut attributes = None;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        let (next, found) = transport
            .lookup(&handle, &name, AttrMask::STAT, deadline)
            .ok()?;
        handle = next;
        attributes = Some(found);
    }
    let attributes = attributes.expect("at least one component");
    assert_eq!(
        attributes.file_type,
        Some(Nfs4Type::Regular),
        "the shadow object is not a regular file"
    );
    let length = attributes.size.unwrap_or(0);
    let mut bytes: Vec<u8> = Vec::with_capacity(length as usize);
    // A short `READ` reply is a real answer rather than an error, so this reads
    // until the server reports EOF or stops making progress -- not until one
    // call happens to return everything.
    while (bytes.len() as u64) < length {
        let want = (length - bytes.len() as u64).min(4096) as u32;
        let reply = transport
            .read(
                &handle,
                umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
                bytes.len() as u64,
                want,
                deadline,
            )
            .expect("READ with the anonymous stateid");
        let empty = reply.data.is_empty();
        bytes.extend_from_slice(&reply.data);
        if reply.eof || empty {
            break;
        }
    }
    assert_eq!(
        bytes.len() as u64,
        length,
        "the export reports a {length}-byte object but served {} bytes",
        bytes.len()
    );
    Some(bytes)
}

/// Split the fixture's output into its two passes.
///
/// The fixture emits `probe-fd=<n>` immediately before each `fts_open`, so that
/// line both carries the descriptor observation and delimits the pass that
/// follows it. Returns the recorded descriptor number and the sorted names, per
/// pass, and insists there are exactly two.
fn project_passes(lines: &[Vec<u8>]) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
    let mut passes: Vec<(Vec<u8>, Vec<Vec<u8>>)> = Vec::new();
    for line in lines {
        if let Some(number) = line.strip_prefix(b"probe-fd=".as_slice()) {
            passes.push((number.to_vec(), Vec::new()));
            continue;
        }
        passes
            .last_mut()
            .expect("the fixture emits probe-fd=<n> before the first name it reports")
            .1
            .push(line.clone());
    }
    assert_eq!(
        passes.len(),
        2,
        "the fixture enumerates twice and marks each pass with probe-fd=<n>; \
         got {} marker(s)",
        passes.len()
    );
    for pass in &mut passes {
        pass.1.sort();
    }
    passes
}

/// Refuse any change the project listing run could have made to its host
/// workspace.
///
/// `assert_listing_workspace_pristine` cannot be reused: it is shared with the
/// control case and takes the enumerated directory's exact contents as a
/// `&[&str]`, and this tree's contents are 239 generated names. The property
/// asserted is the same one, at both levels -- the workspace root holds what it
/// was seeded with, and the enumerated directory still holds exactly the tree it
/// was given, so the run neither created the listing file on the host nor
/// disturbed what it read.
///
/// It reads the host with `std::fs::read_dir`, as the sibling does, and that is
/// inside the guardrail: the rule the design gate ratified is no `read_dir` in
/// the *traced fixture*. This inspects host state, which is the one thing the
/// client cannot be asked about.
fn assert_project_workspace_pristine(run: &Run) {
    let read = |path: &Path| -> Vec<Vec<u8>> {
        let mut found: Vec<Vec<u8>> = std::fs::read_dir(path)
            .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
            .map(|entry| entry.unwrap().file_name().as_bytes().to_vec())
            .collect();
        found.sort();
        found
    };
    assert_eq!(
        read(&run.workspace),
        vec![b"entries".to_vec(), b"seed.txt".to_vec()],
        "the project listing run changed its host workspace"
    );
    assert_eq!(
        read(&run.workspace.join("entries")),
        project_tree_names(),
        "the project listing run changed the host directory it enumerated"
    );
}

/// One compiled C fixture from `experiments/fixtures/`.
fn fixture_binary(scratch: &Path, name: &str, variable: &str) -> PathBuf {
    if let Some(explicit) = std::env::var_os(variable) {
        let path = PathBuf::from(explicit);
        assert!(path.is_file(), "{variable}: {}", path.display());
        return path;
    }
    let source = repository().join(format!("experiments/fixtures/{name}.c"));
    let binary = scratch.join(name);
    let built = Command::new("clang")
        .args(["-arch", "arm64", "-O1"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("clang is part of the Command Line Tools this host already requires");
    assert!(
        built.status.success(),
        "compiling {}: {}",
        source.display(),
        String::from_utf8_lossy(&built.stderr)
    );
    binary
}

/// One compiled Rust fixture from `experiments/fixtures/`.
///
/// The sibling of `fixture_binary`, and a separate function rather than that one
/// parameterised by compiler: the source extension, the flags, and the reason
/// the file exists at all are different in each, and a `match` on a language tag
/// inside one function would be longer than the two functions are.
///
/// `rustc` is no new host requirement. `rust-toolchain.toml` pins the toolchain
/// the whole workspace is already built with, and CI builds the workspace before
/// every proof step in this job. No `--target` is passed, for the reason
/// `fixture_binary` passes `-arch arm64`: this file only compiles on
/// `aarch64-apple-darwin` and the host toolchain is native to it.
fn rust_fixture_binary(scratch: &Path, name: &str, variable: &str) -> PathBuf {
    if let Some(explicit) = std::env::var_os(variable) {
        let path = PathBuf::from(explicit);
        assert!(path.is_file(), "{variable}: {}", path.display());
        return path;
    }
    let source = repository().join(format!("experiments/fixtures/{name}.rs"));
    let binary = scratch.join(name);
    let built = Command::new("rustc")
        .args(["--edition", "2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("rustc is the toolchain this workspace is already built with");
    assert!(
        built.status.success(),
        "compiling {}: {}",
        source.display(),
        String::from_utf8_lossy(&built.stderr)
    );
    binary
}

/// A registry naming the built provider executables and this fixture's export.
///
/// `timeout_ms` is the authoritative per-request IPC deadline and it is bounded
/// from above by the writer lease: `check_renewal_budget` requires the renewal
/// interval plus this deadline to fit inside the 30 s lease, so anything at or
/// above 15 s is refused before the run starts. 12 s leaves the slowest live
/// COMPOUND ample headroom under that ceiling.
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

/// One completed `umbra run` and everything an assertion needs from it.
struct Run {
    run_id: RunId,
    status: Option<i32>,
    stderr: String,
    /// Host path the toy names, which must never be created.
    destination: PathBuf,
    /// The run's per-run host state root, holding the journal and the tracee's
    /// one host write allowance.
    state: PathBuf,
    workspace: PathBuf,
    registry: PathBuf,
}

/// Launch the toy under `umbra run` against the live fixture.
fn routed_run(scratch: &Path, host: &str, port: u16) -> Run {
    let toy = toy(scratch);
    launch(scratch, host, port, &toy, &[], &[])
}

#[test]
fn f302_nofollow_any_enforced_refusal() {
    let Some((host, port)) = fixture() else {
        return;
    };
    // The refusal and unchanged-state oracles also apply during routing probes.
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    for ancestor in root.ancestors() {
        assert!(!std::fs::symlink_metadata(ancestor)
            .unwrap()
            .file_type()
            .is_symlink());
    }
    let program = fixture_binary(&root, "umbra-fix-302-refusal", "UMBRA_FIX_302_PATH");
    let seed = b"f302 unchanged bytes\n";
    let native = root.join("native.txt");
    std::fs::write(&native, seed).unwrap();
    std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o644)).unwrap();
    let control = Command::new(&program).arg(&native).output().unwrap();
    eprintln!(
        "native raw control: status={:?}, {}, mode={:o}",
        control.status.code(),
        String::from_utf8_lossy(&control.stdout),
        std::fs::metadata(&native).unwrap().permissions().mode() & 0o777
    );
    assert_eq!(std::fs::read(&native).unwrap(), seed);
    assert!(control.status.success(), "{control:?}");
    assert_eq!(
        String::from_utf8_lossy(&control.stdout).trim(),
        "raw fchmodat rc=0 errno=0"
    );
    assert_eq!(
        std::fs::metadata(&native).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let operand = workspace.join("out.txt");
    std::fs::write(&operand, seed).unwrap();
    std::fs::set_permissions(&operand, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_no_nfs_mount(&host, port, &[&root], "before f302");
    let run = launch(&root, &host, port, &program, &[], &[]);
    assert_no_nfs_mount(&host, port, &[&root], "after f302");
    assert_ne!(run.status, Some(0), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("UnsupportedCapability during macos: *at flags 0x800"),
        "{}",
        run.stderr
    );
    assert!(!run.stderr.contains("finished:"), "{}", run.stderr);
    assert_eq!(std::fs::read(&operand).unwrap(), seed);
    assert_eq!(
        std::fs::metadata(&operand).unwrap().permissions().mode() & 0o777,
        0o644
    );
    // This is a base operand: refusal must not create a shadow override for
    // either its bytes or metadata. Check the remote root first so an absent
    // export cannot masquerade as an absent override.
    let shadow = utility_shadow(&run, &operand);
    assert!(
        f302_shadow_is_absent(&host, port, &shadow),
        "refused chmod created a shadow byte or metadata override"
    );
    assert_host_write_root_empty(&run);
}

// A failed observation is not absence. The run root must exist; only a
// LOOKUP NOENT below it proves that no byte or metadata override was created.
fn f302_shadow_is_absent(host: &str, port: u16, components: &[Vec<u8>]) -> bool {
    assert!(components.len() > 4);
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("read remote root");
    for (index, component) in components.iter().enumerate() {
        let name = ComponentName::new(component.clone()).expect("component");
        match transport.lookup(&handle, &name, AttrMask::STAT, deadline) {
            Ok((next, _)) => handle = next,
            Err(error) if f302_missing_shadow_component(index, &error) => return true,
            Err(error) => {
                panic!("shadow absence observation failed at component {index}: {error:?}")
            }
        }
    }
    false
}

fn f302_missing_shadow_component(
    index: usize,
    error: &umbra_storage_nfs_userspace::error::FacadeError,
) -> bool {
    use umbra_storage_nfs_userspace::error::{FacadeError, Nfs4Status};
    use umbra_storage_nfs_userspace::transport::OpCode;
    index >= 4
        && matches!(error, FacadeError::Protocol(error)
            if error.status == Nfs4Status::NOENT
                && error.op == OpCode::Lookup
                && error.index == 1)
}

#[test]
fn f302_absence_rejects_observation_errors() {
    use umbra_storage_nfs_userspace::error::{FacadeError, Nfs4Status, TransportError};
    use umbra_storage_nfs_userspace::transport::OpCode;

    let missing = FacadeError::protocol(Nfs4Status::NOENT, OpCode::Lookup, 1);
    assert!(f302_missing_shadow_component(4, &missing));
    assert!(f302_missing_shadow_component(5, &missing));
    for index in 0..4 {
        assert!(!f302_missing_shadow_component(index, &missing));
    }
    for error in [
        FacadeError::Transport(TransportError::Connect("unreachable".into())),
        FacadeError::protocol(Nfs4Status::ACCESS, OpCode::Lookup, 1),
        FacadeError::protocol(Nfs4Status::NOENT, OpCode::PutFh, 0),
        FacadeError::protocol(Nfs4Status::NOENT, OpCode::Lookup, 2),
    ] {
        assert!(!f302_missing_shadow_component(4, &error));
    }
}

/// The edge fixture again, copied to a basename of its own, for the cases whose
/// tracee `exec`s a **different image**.
///
/// The copy is what makes it different, and the mechanism is worth stating
/// because the case is worthless without it. umbra runs every tracee as a
/// resigned twin cached at `<sha256 of contents>/<basename>`, and the
/// interposer used to be armed only in the one twin path umbra named at launch.
/// A copy with the same basename resigns to *that same path* -- identical
/// contents, identical digest, identical name -- and would have been armed for
/// the wrong reason, reporting a pass against the defect it exists to catch. A
/// different basename resigns to a sibling path inside the same digest folder,
/// which is a different image to umbra and the same program to the fixture.
fn exec_helper(scratch: &Path) -> PathBuf {
    let source = fixture_binary(scratch, "umbra-userspace-edges", "UMBRA_EDGES_PATH");
    let helper = scratch.join("umbra-edge-exec-helper");
    std::fs::copy(&source, &helper).expect("copying the edge fixture to a helper basename");
    let mut mode = std::fs::metadata(&helper).unwrap().permissions();
    mode.set_mode(0o755);
    std::fs::set_permissions(&helper, mode).unwrap();
    helper
}

/// An image umbra will resign but the kernel will refuse to execute, for the
/// failed-`exec` case.
///
/// Both properties are load-bearing and the shape that has them is narrow.
/// umbra resigns every image a tracee execs *with its own entitlements* and
/// verifies they read back, before rewriting the operand to name the twin -- so
/// the file has to survive that. A dylib does not: it signs, but `codesign -d
/// --entitlements` reports nothing, and `cache::resign` fails
/// `missing twin entitlement` before the exec is reached, which is a different
/// (and safe) outcome that would not exercise R1 at all. Measured, not assumed.
///
/// What does work is an ordinary arm64 executable with its **execute bits
/// cleared**. `codesign` cares about the content, so signing and strict
/// verification both pass and the entitlements read back; `fs::copy` preserves
/// the mode into the twin, so the rewritten exec names an unexecutable file
/// too. Measured: `execv` on it fails `EACCES`(13).
///
/// That pair is exactly the state R1 is about: umbra has resigned a new image
/// and recorded it, while the tracee never left the old one.
fn unexecutable_image(scratch: &Path) -> PathBuf {
    let source = fixture_binary(scratch, "umbra-userspace-edges", "UMBRA_EDGES_PATH");
    let image = scratch.join("umbra-edge-unexecutable");
    std::fs::copy(&source, &image).expect("copying the edge fixture to an unexecutable image");
    std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o644))
        .expect("clearing the execute bits is what makes the exec fail");
    image
}

/// Launch one edge case whose tracee execs [`exec_helper`], naming it through
/// the environment so the fixture's own `argc == 3` contract is untouched.
fn routed_exec_edge(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let helper = exec_helper(scratch);
    let entry = format!("UMBRA_EDGE_HELPER={}", helper.display());
    routed_edge(scratch, host, port, case, &[&entry])
}

/// Launch one of the edge cases, which take a case name before the path.
fn routed_edge(scratch: &Path, host: &str, port: u16, case: &str, env: &[&str]) -> Run {
    let edges = fixture_binary(scratch, "umbra-userspace-edges", "UMBRA_EDGES_PATH");
    launch(scratch, host, port, &edges, &[case], env)
}

/// Launch the Rust I/O fixture, which takes a case name before the path exactly
/// as the edge fixture does.
///
/// `launch` is untouched and has to be: it already seeds `workspace/seed.txt`,
/// which *is* the existing source file the fixture's first leg reads, and it
/// already appends the destination after the leading arguments. So the fixture
/// receives `<case> <workspace>/out.txt` and derives every sibling it needs from
/// that path.
fn routed_rust_io(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-rustio", "UMBRA_RUSTIO_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Launch one of the no-follow walk fixture's cases.
///
/// `launch` is untouched, as it is for the Rust I/O fixture: the walk cases
/// build every tree they need **in-run**, under a subdirectory of the workspace
/// named for the case, so the one seeded `seed.txt` is irrelevant to them and
/// nothing has to be staged on the host. That is not a style choice -- the
/// workspace inventory scan refuses a seeded symlink outright and the run never
/// launches, so in-run is the only construction these cases have.
fn routed_nofollow(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-nofollow", "UMBRA_NOFOLLOW_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Launch one of the symlink-read fixture's cases.
///
/// `launch` is untouched, as it is for the walk fixture and for the same reason:
/// the cases build their trees **in-run**, so nothing is staged on the host and
/// the one seeded `seed.txt` is irrelevant to them.
///
/// `launch` captures the prepared run and its successful completion. The cases
/// create their trees in the shadow, check the readlink answer, and write a
/// completion sentinel. The returned `Run` supports independent shadow read-backs.
fn routed_metadata(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-metadata", "UMBRA_METADATA_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// The exec'd half of the lifecycle fixture's `execenv` case.
///
/// **A separate program rather than a copy under a new basename**, which is the
/// opposite of what [`exec_helper`] has to do and is worth stating because the
/// two sit next to each other. `exec_helper` copies the *edge* fixture, whose
/// exec'd half is a case of itself: identical contents and an identical
/// basename would resign to the same `<sha256>/<basename>` twin as the launch
/// target, so umbra would arm it for the wrong reason and the case would report
/// a pass against the defect it exists to catch. `umbra-userspace-envwriter.rs`
/// is a different program, so its contents hash differently and its twin is a
/// different image to umbra without any copying at all.
fn lifecycle_helper(scratch: &Path) -> PathBuf {
    rust_fixture_binary(scratch, "umbra-userspace-envwriter", "UMBRA_ENVWRITER_PATH")
}

/// Launch one of the process-lifecycle fixture's cases.
///
/// The helper image is named through the environment, exactly as
/// [`routed_exec_edge`] names the edge fixture's, so the fixture's own
/// `<case> <destination>` argv contract is untouched. `launch` is otherwise
/// unmodified: all three cases build what they need **in-run**, under names
/// derived from the destination, so the one seeded `seed.txt` is irrelevant to
/// them and nothing is staged on the host.
fn routed_lifecycle(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-lifecycle", "UMBRA_LIFECYCLE_PATH");
    let helper = lifecycle_helper(scratch);
    let entry = format!("UMBRA_LIFECYCLE_HELPER={}", helper.display());
    launch(scratch, host, port, &fixture, &[case], &[&entry])
}

/// Launch one of the stdio fixture's cases, which take a case name before the
/// path exactly as the edge fixture's do.
fn routed_stdio(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = fixture_binary(scratch, "umbra-userspace-stdio", "UMBRA_STDIO_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Launch the buffered Rust control, which takes the destination and nothing
/// else.
///
/// No case name, because the fixture has exactly one case and refuses a second
/// argument -- so `leading` is empty and `launch` appends the destination
/// alone, as it does for the toy. The fixture's own header records why a second
/// case was measured and then left out.
fn routed_buffered(scratch: &Path, host: &str, port: u16) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-buffered", "UMBRA_BUFFERED_PATH");
    launch(scratch, host, port, &fixture, &[], &[])
}

/// Launch one of the append fixture's cases, which take a case name before the
/// path exactly as the edge fixture's do.
fn routed_append(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = fixture_binary(scratch, "umbra-userspace-append", "UMBRA_APPEND_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Launch the Rust half of the append pair, which takes the same three case
/// names as the C half and derives the same targets from the same destination.
fn routed_append_std(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-appendstd", "UMBRA_APPENDSTD_PATH");
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Launch one of the descriptor fixture's cases, which take a case name before
/// the path exactly as the append fixture's do.
fn routed_descriptor(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = fixture_binary(
        scratch,
        "umbra-userspace-descriptor",
        "UMBRA_DESCRIPTOR_PATH",
    );
    launch(scratch, host, port, &fixture, &[case], &[])
}

#[test]
fn routed_dev_random() {
    check_device("dev_random");
}

#[test]
fn routed_dev_null() {
    check_device("dev_null");
}

#[test]
fn routed_dev_missing_parent() {
    check_device("dev_missing_parent");
}

fn check_device(case: &str) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    assert_no_nfs_mount(&host, port, &[root], "before the run");
    let binary = fixture_binary(root, "umbra-userspace-descriptor", "UMBRA_DESCRIPTOR_PATH");
    let native = Command::new(&binary)
        .arg(case)
        .arg(root.join("native"))
        .status()
        .unwrap();
    eprintln!("routed: {case} native {native}");
    assert!(native.success());
    let run = launch(root, &host, port, &binary, &[case], &[]);
    eprintln!("routed: {case} status {:?}: {}", run.status, run.stderr);
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    assert!(journal_records_completion(&run));
    let phases = ["live", "success", "failure", "after"];
    let mut writes = std::collections::HashSet::new();
    for phase in phases {
        let leaf = shadow_leaf(&run, format!(".{case}{phase}").as_bytes());
        let attr = attributes_through_client(&host, port, &leaf).unwrap();
        let identity = umbra_storage_nfs_userspace::handle::ObjectIdentity {
            fsid: attr.fsid.unwrap(),
            fileid: attr.fileid.unwrap(),
        };
        assert!(writes.insert(umbra_storage_nfs_userspace::identity::object_id(identity)));
        assert_eq!(
            read_through_client(&host, port, &leaf).as_deref(),
            Some(case.as_bytes())
        );
    }
    let mut created = std::collections::HashSet::new();
    for record in journal_records(&run).1 {
        if let JournalPayload::Prepare { intent } = record.payload {
            use umbra_core::JournalIntent;
            match intent {
                JournalIntent::Create { object, path, .. } => {
                    assert!(phases.iter().any(|phase| path
                        .as_bytes()
                        .ends_with(format!(".{case}{phase}").as_bytes())));
                    assert_eq!(object, ObjectId(record.operation_id.0));
                    assert!(created.insert(path));
                }
                JournalIntent::Write {
                    object,
                    offset: Some(0),
                    length,
                } => {
                    assert_eq!(length, case.len() as u64);
                    assert!(writes.remove(&object));
                }
                other => panic!("unexpected device run intent: {other:?}"),
            }
        }
    }
    assert_eq!(created.len(), phases.len());
    assert!(writes.is_empty());
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
    assert_no_nfs_mount(&host, port, &[root], "after the run");
    eprintln!("routed: {case} verified");
}

/// Launch the Rust half of the descriptor pair, which takes its own five case
/// names and derives the same targets from the same destination.
///
/// Five rather than the C half's seven, and the gap is a measurement rather
/// than an omission: `std` has no positional-I/O method on a `File` on this
/// platform without `FileExt`, so `pread`/`pwrite` have no Rust call site to
/// issue here. The fixture pair's headers record it.
fn routed_descriptor_std(scratch: &Path, host: &str, port: u16, case: &str) -> Run {
    let fixture = rust_fixture_binary(
        scratch,
        "umbra-userspace-descriptorstd",
        "UMBRA_DESCRIPTORSTD_PATH",
    );
    launch(scratch, host, port, &fixture, &[case], &[])
}

/// Run one supervised command against the live fixture and collect its verdict.
fn launch(
    scratch: &Path,
    host: &str,
    port: u16,
    program: &Path,
    leading: &[&str],
    env: &[&str],
) -> Run {
    let workspace = scratch.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    launch_seeded(scratch, host, port, program, leading, env)
}

// For callers that snapshot the seeded tree, including ctime, before launch.
fn launch_seeded(
    scratch: &Path,
    host: &str,
    port: u16,
    program: &Path,
    leading: &[&str],
    env: &[&str],
) -> Run {
    let workspace = scratch.join("workspace");
    let state = scratch.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let destination = workspace.join("out.txt");
    let registry = registry(scratch, host, port);

    let mut command = Command::new(binaries().join("umbra"));
    command
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental");
    for entry in env {
        command.arg("--env").arg(entry);
    }
    command
        .arg("--")
        .arg(program)
        .args(leading)
        .arg(&destination);
    if let ["copy_swap", _, source] | ["no_mapping", source] = leading {
        command.env("UMBRA_COPY_INPUT", source);
    }
    #[cfg(feature = "test-routed-park")]
    if let ["routed", case] = leading {
        if let Some(helper) = ["routed-park", "routed-waits", "routed-entries"]
            .iter()
            .find(|name| program.ends_with(name))
        {
            command
                .env("UMBRA_PARK_HELPER", helper)
                .env("UMBRA_PARK_TEST", case);
        }
    }
    let output =
        if matches!(leading, ["writer" | "before", _]) && program.ends_with("umbra-host-map") {
            mapping_barrier(command, Path::new(leading[1]))
        } else if leading.ends_with(&["handoff"]) {
            routed_startup::observe_handoff(command, &workspace)
        } else {
            command.stdin(Stdio::null()).output().expect("umbra run")
        };
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let run_id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|line| line.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("no prepared run id in:\n{stderr}"));
    Run {
        run_id: RunId(uuid::Uuid::parse_str(run_id).unwrap()),
        status: output.status.code(),
        stderr,
        destination,
        state,
        workspace,
        registry,
    }
}

impl Run {
    /// The toy's own exit code, as umbra reported it.
    ///
    /// umbra's exit status is its own, not the child's -- a nonzero child is
    /// `ProcessFailed` -- so the child's code is read from the status line umbra
    /// prints, which carries it verbatim.
    fn child_exit(&self) -> i32 {
        let marker = "finished: Some(Code(";
        let line = self
            .stderr
            .lines()
            .find(|line| line.contains(marker))
            .unwrap_or_else(|| panic!("no child status in:\n{}", self.stderr));
        let start = line.find(marker).unwrap() + marker.len();
        let rest = &line[start..];
        let end = rest.find(')').unwrap();
        rest[..end].parse().unwrap()
    }

    /// This run's host state directories.
    fn state_root(&self) -> PathBuf {
        self.state.join(self.run_id.0.to_string())
    }

    /// The logical path the toy wrote, as components below the run's root anchor.
    ///
    /// The overlay shadows an absolute logical path under `root/`, so the
    /// components are the destination's, minus its leading separator.
    fn shadow_components(&self) -> Vec<Vec<u8>> {
        self.destination
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    }
}

/// Read one object back **through the userspace client**, with nothing mounted.
///
/// Deliberately not through `NfsUserspaceStorage`: this is the independent half
/// of the assertion, so it speaks NFSv4 to the server itself -- `PUTROOTFH`,
/// `LOOKUP` per component, `READ` -- and shares no resolution code with the run
/// whose result it is checking. `None` means the name does not exist.
fn read_through_client(host: &str, port: u16, components: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("PUTROOTFH; GETFH");
    let mut attributes = None;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        // Only an explicit not-found means absent; any other error fails.
        let (next, found) = match transport.lookup(&handle, &name, AttrMask::STAT, deadline) {
            Ok(found) => found,
            Err(umbra_storage_nfs_userspace::error::FacadeError::Protocol(error))
                if error.status == umbra_storage_nfs_userspace::error::Nfs4Status::NOENT
                    && error.op == umbra_storage_nfs_userspace::transport::OpCode::Lookup =>
            {
                return None;
            }
            Err(error) => panic!("LOOKUP through the client failed: {error:?}"),
        };
        handle = next;
        attributes = Some(found);
    }
    let attributes = attributes.expect("at least one component");
    assert_eq!(
        attributes.file_type,
        Some(Nfs4Type::Regular),
        "the shadow object is not a regular file"
    );
    let length = attributes.size.unwrap_or(0);
    if length == 0 {
        return Some(Vec::new());
    }
    let read = transport
        .read(
            &handle,
            umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
            0,
            length.min(4096) as u32,
            deadline,
        )
        .expect("READ with the anonymous stateid");
    Some(read.data)
}

/// The **size** one object has in the export, through the client.
///
/// `read_through_client` caps its `READ` at 4 KiB, which is right for the small
/// payloads it checks and useless for the 2 MiB one. This asks the server for the
/// attribute instead, so a case whose claim is "every byte landed" can assert it
/// out of band without pulling two megabytes back over NFS. `None` means the name
/// does not exist.
fn stored_size_through_client(host: &str, port: u16, components: &[Vec<u8>]) -> Option<u64> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("PUTROOTFH; GETFH");
    let mut attributes = None;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        let (next, found) = transport
            .lookup(&handle, &name, AttrMask::STAT, deadline)
            .ok()?;
        handle = next;
        attributes = Some(found);
    }
    let attributes = attributes.expect("at least one component");
    assert_eq!(
        attributes.file_type,
        Some(Nfs4Type::Regular),
        "the shadow object is not a regular file"
    );
    attributes.size
}

/// One byte **range** of an object in the export, through the client.
///
/// Neither existing read-back can answer what a multi-chunk payload needs.
/// `read_through_client` caps its `READ` at 4 KiB, which is right for the small
/// objects it checks; `stored_size_through_client` asks for the size and nothing
/// else. What discriminates a library loop that finished its transfer from one
/// that completed a single remainder and stopped is the bytes *at* the chunk
/// boundaries, and this asks for exactly those -- without pulling three
/// megabytes back over NFS to get them.
///
/// A separate function rather than an offset parameter on the existing one, for
/// the reason `attributes_through_client` is separate: a caller that wants a
/// whole small object should not have to name a range to say so.
///
/// `count` must stay at or below the backend's 1 048 572-byte per-call bound, or
/// the read this performs is itself the thing under test. `None` means the name
/// does not exist.
fn read_range_through_client(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
    offset: u64,
    count: u32,
) -> Option<Vec<u8>> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("PUTROOTFH; GETFH");
    let mut attributes = None;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        let (next, found) = transport
            .lookup(&handle, &name, AttrMask::STAT, deadline)
            .ok()?;
        handle = next;
        attributes = Some(found);
    }
    let attributes = attributes.expect("at least one component");
    assert_eq!(
        attributes.file_type,
        Some(Nfs4Type::Regular),
        "the shadow object is not a regular file"
    );
    let read = transport
        .read(
            &handle,
            umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
            offset,
            count,
            deadline,
        )
        .expect("READ with the anonymous stateid");
    Some(read.data)
}

/// The components of one run's shadow object, below the export root.
fn shadow_path(run: &Run) -> Vec<Vec<u8>> {
    let mut components = vec![
        EXPORT.to_vec(),
        RUN_PARENT.to_vec(),
        run.run_id.0.to_string().into_bytes(),
        b"root".to_vec(),
    ];
    components.extend(run.shadow_components());
    components
}

/// Whether the run's journal records it as completed.
///
/// Opens the real `FileJournal` read-only and replays it, so the format header,
/// frame length, checksum and sequence ordering are all checked by the backend
/// before any payload is looked at. Every failure panics rather than answering
/// `false`: a log this cannot read is not a log without a completion record.
fn journal_records_completion(run: &Run) -> bool {
    let (recovery, records) = journal_records(run);
    if let Some(custody) = recovery.custody {
        // Complete custody also settles cleanup after logical failure. Only a
        // prepared observed root result records normal run completion.
        let observed_root = records.iter().any(|record| {
            matches!(&record.payload, JournalPayload::Custody(record)
                if matches!(record.state, umbra_core::CustodyPhase::FinishPrepared {
                    root_result, ..
                } if root_result != i32::MIN))
        });
        recovery.clean
            && observed_root
            && matches!(
                custody.record.state,
                umbra_core::CustodyPhase::Complete { .. }
            )
    } else {
        records.iter().any(|record| {
            matches!(
                record.payload,
                JournalPayload::Lifecycle(JournalLifecycle::RunCompleted { .. })
            )
        })
    }
}

fn journal_has_lifecycle(run: &Run, predicate: impl Fn(&JournalLifecycle) -> bool) -> bool {
    journal_records(run).1.iter().any(|record| {
        matches!(&record.payload,
        JournalPayload::Lifecycle(lifecycle) if predicate(lifecycle))
    })
}

fn journal_records(run: &Run) -> (umbra_core::RecoveryState, Vec<umbra_core::JournalRecord>) {
    let control = run.state_root().join("journal");
    let directory = PhysicalPath(BytePath::new(control.as_os_str().as_bytes().to_vec()).unwrap());
    let mut journal = FileJournal::new();
    let recovery = journal
        .open(&JournalOpenRequest {
            control: JournalControlBinding {
                run_id: run.run_id,
                directory,
            },
            access: JournalAccess::ReadOnly,
            format: JournalFormatPolicy {
                readable_versions: vec![1],
                write_version: 1,
            },
        })
        .unwrap_or_else(|e| panic!("opening {} read-only: {e}", control.display()));
    let records = journal
        .replay(Sequence(0))
        .unwrap_or_else(|e| panic!("replaying {}: {e}", control.display()))
        .map(|record| record.unwrap_or_else(|e| panic!("undecodable journal record: {e}")))
        .collect();
    (recovery, records)
}

/// Every NFS filesystem this host currently has mounted, as `(from, on)`.
///
/// `getmntinfo(MNT_NOWAIT)` rather than parsing `mount(8)`: it is the same list
/// the kernel answers `statfs` from, and it needs no output format to stay
/// stable. `MNT_NOWAIT` because a hung server must not hang the assertion.
fn nfs_mounts() -> Vec<(String, String)> {
    let mut found = Vec::new();
    // SAFETY: `getmntinfo` fills a pointer to a static buffer it owns and returns
    // its entry count; the entries are read, never written or freed, before any
    // further call. Each name is a NUL-terminated C string inside one entry.
    unsafe {
        let mut buffer: *mut libc::statfs = std::ptr::null_mut();
        let count = libc::getmntinfo(&mut buffer, libc::MNT_NOWAIT);
        for index in 0..count.max(0) as isize {
            let entry = &*buffer.offset(index);
            let kind = std::ffi::CStr::from_ptr(entry.f_fstypename.as_ptr())
                .to_string_lossy()
                .into_owned();
            if !kind.starts_with("nfs") {
                continue;
            }
            found.push((
                std::ffi::CStr::from_ptr(entry.f_mntfromname.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
                std::ffi::CStr::from_ptr(entry.f_mntonname.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
            ));
        }
    }
    found
}

/// Refuse the one thing that would make this whole proof an illusion.
///
/// The addendum ratified this as the structural assertion beside
/// `physical_path is None`: *"assert no NFS mount covers the run root, guarding
/// against a helpfully-mounted export making the result an illusion."* Without
/// it, a host that happened to have the fixture export mounted could satisfy
/// every other assertion here through the kernel client, and nothing would say
/// so.
///
/// Two checks, because there are two ways to be fooled. A mount **covering** any
/// path the run touches could serve the bytes; a mount **of the fixture itself**,
/// anywhere, could be how they got there. Called before and after the run, so it
/// covers the run's duration rather than an instant.
fn assert_no_nfs_mount(host: &str, port: u16, paths: &[&Path], when: &str) {
    let mounts = nfs_mounts();
    let endpoint = format!("{host}:{port}");
    for (from, on) in &mounts {
        for path in paths {
            assert!(
                !path.starts_with(on),
                "{when}: an NFS mount ({from} on {on}) covers {} -- the kernel client \
                 could be serving this run, so nothing below proves the userspace \
                 client did",
                path.display()
            );
        }
        // Matched on the parsed `<server>:<export>` rather than on a bare host
        // substring. `from.contains(host)` tripped on *any* mount whose source
        // named this address -- a second, unrelated loopback NFS export on a
        // different port would have failed a run it says nothing about -- and a
        // check that can fire for an unrelated reason is a check nobody trusts.
        // What actually matters is one of two things: the source names this
        // fixture's `host:port`, or it names this host together with the export
        // the fixture serves.
        let (server, export) = from.rsplit_once(':').unwrap_or((from.as_str(), ""));
        assert!(
            !from.contains(&endpoint)
                && !(server == host
                    && export
                        .trim_start_matches('/')
                        .as_bytes()
                        .starts_with(EXPORT)),
            "{when}: the fixture export is mounted ({from} on {on}); the read-back \
             could be answered through the kernel client"
        );
    }
}

/// Refuse anything under the tracee's one host write allowance.
///
/// The Seatbelt template carries exactly one write rule and it names a real
/// path; a routed run points it at an empty per-run directory rather than at the
/// store, which is not on this host. So this asserts **this run did not use its
/// one host write allowance** -- which is what it can assert. It is not a
/// detector for anything that escaped routing: an escaped write that names some
/// other path is refused by the profile and leaves nothing here to find. What
/// establishes that the bytes went to the store is `read_through_client`, and
/// what establishes they did not go to the host is the destination-absent and
/// workspace-pristine assertions beside it.
fn assert_host_write_root_empty(run: &Run) {
    let host = run.state_root().join("host");
    let entries: Vec<_> = std::fs::read_dir(&host)
        .unwrap_or_else(|e| panic!("reading {}: {e}", host.display()))
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        entries.is_empty(),
        "the tracee's host write allowance is not empty: {entries:?} -- an operation \
         escaped routing and reached the host"
    );
}

/// Refuse any change to the seeded workspace.
fn assert_workspace_pristine(run: &Run) {
    let mut names: Vec<_> = std::fs::read_dir(&run.workspace)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [std::ffi::OsString::from("seed.txt")],
        "the workspace changed"
    );
}

#[test]
fn a_routed_run_creates_writes_reopens_reads_and_compares_end_to_end() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    // 0. Nothing is mounted. Checked before the run so a pre-existing mount
    //    cannot have served it, and again after so one appearing mid-run cannot
    //    either. Every assertion below is only worth what this one is.
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_run(scratch.path(), &host, port);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    // 1. The toy's own verdict. It wrote, closed, reopened, read and compared;
    //    exit zero is the comparison succeeding, which no unrouted or
    //    half-routed path can produce -- the host destination does not exist, so
    //    an unrouted reopen would have failed with exit 6.
    assert_eq!(
        run.status,
        Some(0),
        "umbra run failed (child exit {:?}):\n{}",
        run.stderr
            .lines()
            .find(|line| line.contains("finished:"))
            .unwrap_or("<no status line>"),
        run.stderr
    );

    // 2. The bytes are in the Ganesha export, read back **through the client**
    //    with nothing mounted, over a connection this test opened itself.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored, PAYLOAD,
        "the export does not hold the bytes the toy wrote"
    );

    // 3. The host path the toy named was never created, and the workspace is
    //    byte-identical to the one preparation approved.
    assert!(
        !run.destination.exists(),
        "the host destination {} was created",
        run.destination.display()
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);

    // 4. The run is journalled complete, in the log beside this state root.
    assert!(
        journal_records_completion(&run),
        "no RunCompleted record in the run's journal"
    );

    // 5. The writer lease was released. Asserted behaviourally rather than by
    //    looking for a marker file: this backend cannot unlink one -- the frozen
    //    `Nfs4Op` set carries no REMOVE -- so it records the release *in* the
    //    marker, and a test reading the file would be asserting its private
    //    format. A reopen acquires with `TakeoverPolicy::Refuse`, so it succeeds
    //    only against a run whose previous writer provably let go.
    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&run.state)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("umbra resume");
    let reopen_stderr = String::from_utf8_lossy(&reopened.stderr);
    assert!(
        reopened.status.success(),
        "the run could not be reopened, so the writer lease was not released:\n{reopen_stderr}"
    );
    assert!(
        reopen_stderr.contains("requires no reconciliation"),
        "a cleanly finished run reopened as needing recovery:\n{reopen_stderr}"
    );
}

#[test]
fn a_reopen_without_the_run_s_own_journal_refuses_rather_than_reporting_it_healthy() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_run(scratch.path(), &host, port);
    assert_eq!(run.status, Some(0), "{}", run.stderr);

    // A routed run's journal lives outside its store, so reopening it needs both
    // halves. A writer `journal.open` against an empty directory would establish
    // a FRESH log, which has nothing pending, which would make the reopen report
    // `recovery_required: false` for a run it never classified. That is the
    // fail-open the nonce fence exists to remove, and this is the case that pins
    // it: the store is reachable, the log is not, and the answer must be a
    // refusal rather than a clean verdict.
    let elsewhere = scratch.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&elsewhere)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("umbra resume");
    let stderr = String::from_utf8_lossy(&reopened.stderr);
    assert!(
        !reopened.status.success(),
        "a reopen with no journal evidence succeeded:\n{stderr}"
    );
    assert!(
        stderr.contains("journal evidence was not found"),
        "the refusal does not name the missing evidence:\n{stderr}"
    );
    assert!(
        !stderr.contains("requires no reconciliation"),
        "a missing-evidence reopen reported a clean verdict:\n{stderr}"
    );
}

#[test]
fn mutation_probe_read_makes_the_toy_reject_the_bytes_it_read() {
    if declared_probe().as_deref() != Some("read") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=read with a binary built with \
                   --features mutation-probe-read"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_run(scratch.path(), &host, port);

    // The toy compared what it read against what it wrote and rejected the
    // mismatch. Exit 8 is its comparison arm and nothing else reaches it.
    assert_eq!(
        run.child_exit(),
        8,
        "breaking read routing did not make the comparison fail:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );

    // The discriminator, and the reason this cannot pass by breaking the write
    // direction instead: the export still holds exactly the bytes the toy wrote.
    // Only the bytes handed *back* were corrupted.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored, PAYLOAD,
        "the read probe also changed what reached the store, so it is not isolated \
         to the read direction"
    );
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
}

#[test]
fn mutation_probe_write_makes_the_read_back_come_up_short() {
    if declared_probe().as_deref() != Some("write") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=write with a binary built with \
                   --features mutation-probe-write"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_run(scratch.path(), &host, port);

    // A different arm of the toy from probe A's, on purpose: the write was
    // reported successful, so the failure surfaces at the read-back's byte count.
    // Exit 7 and exit 8 cannot stand in for one another.
    assert_eq!(
        run.child_exit(),
        7,
        "breaking write routing did not make the read-back come up short:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );

    // The discriminator. A short read-back alone could be explained by a read
    // fault; an object in the export that is absent or empty could not.
    match read_through_client(&host, port, &shadow_path(&run)) {
        None => {}
        Some(stored) => assert!(
            stored.is_empty(),
            "the write probe left {} bytes in the export",
            stored.len()
        ),
    }
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
}

// ---------------------------------------------------------------------------
// Regressions for round 1. Each of these was a dead run, a wrong errno, or a
// launch that could not start; each is now an ordinary answer. They share the
// e2e case's fixture gate and its mutated-binary skip, because a mutated binary
// breaks routing on purpose and would fail them for the wrong reason.
// ---------------------------------------------------------------------------

/// A routed operation the overlay refuses with `NotFound` answers **ENOENT**.
///
/// It answered `ENOSYS` (78): the supervisor resumed the tracee's own syscall on
/// a non-mutating `NotFound`, and for a routed operation the tracee's own
/// syscall is umbra's reserved trap, which Darwin's `nosys` answers. `ENOENT` is
/// the most common file-operation failure there is and programs branch on it.
#[test]
fn a_routed_open_of_an_absent_path_answers_enoent_rather_than_enosys() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "notfound", &[]);
    assert_eq!(
        run.child_exit(),
        2,
        "a routed open of an absent path did not answer ENOENT:\n{}",
        run.stderr
    );
}

/// A routed transfer with a bad buffer pointer answers **EFAULT**.
///
/// It used to end the run: `io_buffer` knew the errno but the binding is built
/// before `resolve`, and `resolve` is the only producer of a tracee-visible
/// refusal, so the errno had nowhere to go. `read(fd, NULL, 4)` is an ordinary
/// program bug.
#[test]
fn a_routed_read_with_a_null_buffer_answers_efault_rather_than_killing_the_run() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "efault", &[]);
    assert_eq!(
        run.child_exit(),
        14,
        "a routed read with a null buffer did not answer EFAULT:\n{}",
        run.stderr
    );
    // The run reached its own teardown rather than aborting, which is the other
    // half of the finding: the failure belongs to the call, not to the run.
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
}

/// A routed transfer larger than the backend's per-call bound answers **short**.
///
/// Both clamps used the *contract* ceiling (1 MiB); `read_at`/`write_at` enforce
/// the run's own `max_io_bytes`, 1 048 572 for `LibnfsRawTransport`. Every
/// request above that was clamped to a value the backend refused with an error,
/// and the run ended. The fixture writes and reads 2 MiB in one call each,
/// requires the first call to answer short rather than fail, finishes the
/// remainder, and compares.
#[test]
fn a_routed_transfer_past_the_backend_bound_is_short_rather_than_fatal() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "bigio", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "a 2 MiB round trip through routed short I/O failed:\n{}",
        run.stderr
    );
    assert_eq!(run.status, Some(0));

    // **Out of band, because the fixture's own compare runs inside the tracee.**
    // Exit zero now proves the first transfer in each direction was *short* (the
    // fixture rejects a complete one), which is the clamp this case is named for;
    // it does not by itself prove the remaining bytes reached the store. The
    // object's size in the export does. Asked as an attribute rather than read
    // back, because two megabytes over NFS would prove the same thing slower.
    assert_eq!(
        stored_size_through_client(&host, port, &shadow_path(&run)),
        Some(2 * 1024 * 1024),
        "the export does not hold all 2 MiB the fixture wrote, so the short-I/O \
         loop did not finish what the clamp started"
    );

    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
}

/// A program whose library initializer touches a file **starts**.
///
/// umbra can only learn the interposer's load address after dyld has mapped it,
/// which means running the tracee to its entry point, which means every
/// initializer has already run. A library that armed itself from its own
/// constructor was therefore live with no breakpoint on its trap for that whole
/// window: measured, the first `open` from an initializer took `SIGSYS` and the
/// launch died before `main` with an undecoded debugger packet and a
/// recovery-required run. umbra now arms the library itself, after planting the
/// breakpoints, so the window is a passthrough.
#[test]
fn a_file_touching_library_initializer_no_longer_kills_the_launch() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "ctor", &["UMBRA_EDGE_CTOR=1"]);
    assert_eq!(
        run.status,
        Some(0),
        "a file-touching library initializer failed the launch:\n{}",
        run.stderr
    );
    assert_eq!(run.child_exit(), 0);
}

/// Removing **the log alone** makes a reopen refuse.
///
/// The fence used to compare the store's nonce against a `journal-id` file
/// sitting *beside* the log, which a vanished log leaves untouched. Measured,
/// before this: the reopen established a fresh journal -- nothing pending, so
/// `bind` did not poison -- and reported "requires no reconciliation", exit 0,
/// for a run whose evidence was gone. The nonce now lives in the log's own first
/// record, which a fresh log does not have.
#[test]
fn a_reopen_whose_log_alone_was_removed_refuses() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_run(scratch.path(), &host, port);
    assert_eq!(run.status, Some(0), "{}", run.stderr);

    // The backend appends `journal` to the control directory it is handed, so the
    // log is one level below this run's journal directory.
    let log = run.state_root().join("journal").join("journal").join("log");
    assert!(log.is_file(), "no log at {}", log.display());
    std::fs::remove_file(&log).unwrap();

    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&run.state)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("umbra resume");
    let stderr = String::from_utf8_lossy(&reopened.stderr);
    assert!(
        !reopened.status.success(),
        "a reopen whose log was removed succeeded:\n{stderr}"
    );
    assert!(
        stderr.contains("journal evidence was not found"),
        "the refusal does not name the missing evidence:\n{stderr}"
    );
    assert!(
        !stderr.contains("requires no reconciliation"),
        "a run whose log was removed reopened as healthy:\n{stderr}"
    );
}

/// A declined reopen leaves the state root exactly as it found it.
///
/// `resume` used to create `<state>/<run-id>/{journal,host}` before verifying,
/// so a refusal left two empty directories behind -- including the very empty
/// journal directory whose existence-without-a-log the fence exists to refuse.
#[test]
fn a_declined_reopen_creates_nothing_under_the_state_root() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_run(scratch.path(), &host, port);
    assert_eq!(run.status, Some(0), "{}", run.stderr);

    let elsewhere = scratch.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&elsewhere)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .expect("umbra resume");
    let stderr = String::from_utf8_lossy(&reopened.stderr);
    assert!(
        !reopened.status.success(),
        "the reopen succeeded:\n{stderr}"
    );
    // Named, not merely unsuccessful. A reopen that failed for some *other*
    // reason -- an unreadable registry, a crash before it looked at anything --
    // would also leave the state root empty, and this case would have reported
    // that as the property it is about.
    assert!(
        stderr.contains("journal evidence was not found"),
        "the reopen failed for a different reason than the declined verdict:\n{stderr}"
    );
    let left: Vec<_> = std::fs::read_dir(&elsewhere)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        left.is_empty(),
        "a declined reopen left {left:?} behind under the state root"
    );
}

/// A routed `O_TRUNC` open of a non-empty object shortens it.
///
/// The only case that reaches `StorageOperation::Truncate` through the userspace
/// client. The plain toy never does: its one `O_TRUNC` open *creates* the object,
/// so the engine's `length != 0` guard skips the arm every time. Round 1 found
/// that arm working but pinned by nothing, and it is the one place a routed open
/// has to perform by itself what the kernel would have done for a rewritten one.
#[test]
fn a_routed_o_trunc_open_shortens_a_non_empty_object() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "trunc", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "a routed O_TRUNC open did not shorten the object:\n{}",
        run.stderr
    );

    // Through the client, independently: the export holds the two bytes the
    // second open wrote and nothing of the ten the first did.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored, b"ab",
        "the export still holds the pre-truncate bytes"
    );
}

/// A path operation this slice cannot route is **refused to the tracee**, and
/// the run finishes.
///
/// `rewrite` needs a kernel path, and this backend has none — so every
/// intercepted path operation other than `open` reaching an object the run
/// created or copied up used to end the run with an internal
/// `UnsupportedCapability`, where the identical program on `local` exits 0.
/// That is reachable by `create a file, then stat it`, which is what `cp`,
/// `install` and both the Rust and Go standard libraries do.
///
/// Path `Stat` on a stored file is still unsupported — routing it means answering `Stat`
/// through an ABI encoder, a larger slice than the toy this one claims — but it
/// is now a visible `ENOTSUP`, which is the discipline every other unsupported
/// routed operation already holds.
#[test]
fn an_unroutable_path_operation_is_refused_to_the_tracee_and_the_run_finishes() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    // Both arms of the decoder reach the same refusal, by different routes.
    for case in ["statat", "accessat"] {
        let scratch = tempfile::tempdir().unwrap();
        let run = routed_edge(scratch.path(), &host, port, case, &[]);
        assert_eq!(
            run.child_exit(),
            45,
            "{case}: a path operation on a run-created object did not answer \
             ENOTSUP:\n{}",
            run.stderr
        );
        // The other half, and the one that makes this a fix rather than a
        // rename: the run reached its own teardown. An internal error would have
        // stopped it before any status line.
        assert!(
            run.stderr.contains("finished:"),
            "{case}: the run did not finish:\n{}",
            run.stderr
        );
        assert_host_write_root_empty(&run);
    }
}

/// A forked child of a routed tracee is mediated, and mediated from its first
/// instruction.
///
/// `fork` copies the address space, so the child starts with the interposer
/// mapped and **already armed** -- its routing traps are live before umbra has
/// attached a single breakpoint to the new session. umbra used to answer that by
/// re-running the load-address search, which resumes the tracee to `main`; a
/// forked child is past `main` and never reaches it again, so it ran unmediated
/// until its first routed call became an `svc` the kernel does not know, took
/// `SIGSYS`, and ended the run. CodeRabbit found it on PR #116 (item 3) and the
/// unmediated window was the serious half.
///
/// The fixture's child does a whole create/write/close/reopen/read/compare on a
/// path of its own, so a pass means the child's routing actually worked rather
/// than merely not crashing, and the parent writes afterwards, so a pass also
/// means the fork did not cost the parent its own mediation. **Both objects are
/// then read back out of the export through the client**, because the fixture's
/// own compare happens inside the tracee and cannot distinguish a write that
/// reached the store from one that never left the process.
#[test]
fn a_forked_child_of_a_routed_tracee_is_mediated_and_the_run_finishes() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "fork", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "a forked child did not complete a routed round trip:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );

    // **Both writes read back out of the export, through the client.** The
    // fixture's own compare runs inside the tracee, so on its own it cannot tell
    // a routed write from one the interposer answered without reaching the store.
    // These two assertions are what make the claim out-of-band, and they are
    // separate objects so neither half can borrow the other's evidence.
    let mut child_object = shadow_path(&run);
    let leaf = child_object.last_mut().expect("the shadow path has a leaf");
    leaf.extend_from_slice(b".child");
    assert_eq!(
        read_through_client(&host, port, &child_object)
            .expect("the forked child's object exists in the export")
            .as_slice(),
        b"fork",
        "the forked child's write did not reach the store"
    );
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run))
            .expect("the parent's object exists in the export")
            .as_slice(),
        b"parent",
        "the parent stopped routing after the fork"
    );

    // Neither process reached the host: the whole point is that the child was
    // mediated, not that it was refused.
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
}

/// The other half of the fork story: a routed descriptor **survives** the fork,
/// offset included, and the child's write through it reaches the store.
///
/// Written to check the opposite. A routed descriptor is virtual, so there is
/// nothing for the kernel to inherit, and the plausible reading of
/// `routed_binding` -- a per-process table the child starts empty -- predicts
/// `EBADF`. Measured, that is wrong: the supervisor inherits the descriptor
/// table across a fork (`Fork preserves every inherited descriptor`, which until
/// now meant kernel descriptors only), and the routed entries come with it
/// carrying their offsets. So this is a capability rather than a limit, and it is
/// asserted **through the client** rather than from the tracee's exit status,
/// because the exit alone cannot tell a real write from a discarded one.
#[test]
fn a_routed_descriptor_survives_a_fork_and_the_child_s_write_reaches_the_store() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "forkfd", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "the child's write through an inherited routed descriptor failed:\n{}",
        run.stderr
    );
    // The load-bearing assertion, and the reason the exit status is not enough:
    // `seed` from the parent, `child` from the forked child, in that order, which
    // is only possible if the descriptor's *offset* was inherited too.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored,
        b"seedchild",
        "the inherited descriptor did not continue the parent's write: {:?}",
        String::from_utf8_lossy(&stored)
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert_host_write_root_empty(&run);
}

/// The third half of the fork story, and the one that was broken: a forked child
/// that **`exec`s a different binary** is mediated in the new image too.
///
/// `exec` is not `fork`. `fork` copies the address space, so the interposer
/// arrives in the child already armed and umbra must *not* re-arm it. `exec`
/// replaces the address space. This caller passes the insertion setting;
/// ordinary routed exec also restores a missing one. The library starts inert, with its
/// `__DATA,__umbra_arm` control block back to zeroes. umbra has to arm it again,
/// exactly as it arms the launch target's.
///
/// It used to arm only the one image named at launch. `install()` compared the
/// running image against a `target` assigned once, at launch, and never
/// reassigned, so a child that exec'd anything else took the "this run routes
/// nothing" arm and no control block was written. **Silently** -- no refusal,
/// no diagnostic, no event.
///
/// **What the tracee actually saw is narrower than "unmediated", and the
/// narrow version is the measured one.** Only the *interposer* was un-armed.
/// The tracer's own work is unconditional: `install()` re-plants every
/// `TRACED_STUBS` breakpoint after an exec, so the exec'd child's `open` was
/// still routed at the libc stub and still returned a **virtual descriptor**.
/// But `write` and `close` reach umbra through the interposer and nowhere else,
/// so they went to libc carrying a descriptor number the kernel does not own,
/// and the kernel answered **`EBADF`**. The object was therefore **created and
/// left empty** in the export. Nothing reached the host; Seatbelt refused
/// nothing. An earlier draft of this comment said the opposite -- that reads
/// reached the host and the write failed closed, so the object never appeared
/// -- and a review mutation disproved it by reading `[]` back through the
/// client.
///
/// **What each assertion below is worth, since they are not interchangeable.**
/// The exit status is checked first because it is the most legible failure, and
/// for *this* defect it does discriminate -- measured on the unfixed tree, the
/// exec'd child exited 9 (`EBADF`) where a fixed one exits 0, and that is the
/// assertion that fires first. What it cannot do is establish the claim this
/// case is named for: a tracee's own exit tells nobody whether the bytes reached
/// the store, only that its own calls returned what it expected. That is why the
/// object is read back **through the client**, out of band.
///
/// And it is read back for its **bytes**, not its mere presence, because the
/// broken tree leaves a name here too -- an empty one. Presence alone would
/// pass against the defect.
#[test]
fn a_forked_child_that_execs_a_different_binary_is_mediated_in_the_new_image() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_exec_edge(scratch.path(), &host, port, "forkexec");
    assert_eq!(
        run.child_exit(),
        0,
        "a forked child's exec'd image did not complete a routed write:\n{}",
        run.stderr
    );

    // The load-bearing assertion. The exec'd image's own write, read back out of
    // the export by a client that shares no resolution code with the run.
    let mut exec_object = shadow_path(&run);
    exec_object
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".exec");
    assert_eq!(
        read_through_client(&host, port, &exec_object)
            .expect("the exec'd child's object exists in the export")
            .as_slice(),
        b"execchild",
        "the exec'd child's write did not reach the store"
    );
    // And the fork did not cost the parent its own mediation, which is the
    // control: without it a tree that stopped routing entirely would satisfy
    // nothing above but would also not be distinguished from one that recovered.
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run))
            .expect("the parent's object exists in the export")
            .as_slice(),
        b"parent",
        "the parent stopped routing after its child exec'd"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
}

/// A **failed** `exec` must not move umbra's record of which image a session is
/// running, because the next `fork` hands that record to the child.
///
/// The regression test for a defect this slice introduced and review round 1
/// found. `intercept` used to write the resigned image into `Session::twin` at
/// the syscall **entry**, while the tracee was still sitting on the `svc`. A
/// successful `execve` never returns, so that was harmless for the case it was
/// written for. A **failed** `execve` does return -- to `finish_return`'s
/// `ReturnKind::Exec` arm, which is the failed-exec return by construction --
/// and nothing put the old value back.
///
/// **Why that became fatal only with this slice.** Before the interposer
/// requirement followed `twin`, a stale value had no consumer that cared. Now
/// `attach_child` points the child's requirement at it. A wrong image means
/// `install()` matches nothing and takes the "this run routes nothing" arm, so
/// **no trap site is breakpointed** -- while the control block the child
/// inherited through `fork` is **armed**, because `fork` copied it. The child's
/// first routed call then issues `svc #0x80` with `UMBRA_TRAP_NUMBER` in `x16`
/// and no breakpoint covers it: `SIGSYS`, and the run dies on an undecoded
/// exception with no diagnosis. That is the #116 defect shape, which the
/// ratification record names as the one thing not to reopen, reached from a
/// direction the guardrail does not cover.
///
/// The trigger is an arm64 executable with its execute bits cleared: umbra's
/// resign succeeds on it, so a new image path really does enter umbra's
/// records, and the kernel refuses to run it, so the tracee carries on in the
/// image it already had. See [`unexecutable_image`].
///
/// Both writes are read back **through the client**, because the run merely
/// surviving is necessary and not sufficient -- a run whose child routed
/// nothing at all would still exit 0 here.
#[test]
fn a_failed_exec_does_not_leave_a_later_fork_pointed_at_an_image_the_tracee_never_ran() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let image = unexecutable_image(scratch.path());
    let entry = format!("UMBRA_EDGE_NOEXEC={}", image.display());
    let run = routed_edge(scratch.path(), &host, port, "failedexec", &[&entry]);
    assert_eq!(
        run.child_exit(),
        0,
        "a fork after a failed exec did not complete a routed write:\n{}",
        run.stderr
    );

    // The load-bearing assertion: the child forked *after* the failed exec was
    // mediated. Before the fix this run did not get here at all -- it died with
    // an undecoded SIGSYS and `child_exit` found no status line to read.
    let mut child_object = shadow_path(&run);
    child_object
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".child");
    assert_eq!(
        read_through_client(&host, port, &child_object)
            .expect("the child forked after a failed exec has its object in the export")
            .as_slice(),
        b"failedexec",
        "the child forked after a failed exec did not route"
    );
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run))
            .expect("the parent's object exists in the export")
            .as_slice(),
        b"parent",
        "the parent stopped routing after its own exec failed"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert_host_write_root_empty(&run);
}

/// `chdir`(12) moves the **logical** working directory, so a relative write in
/// an exec'd child lands where the program said rather than where it started.
///
/// This is #121's escalation and it is asserted on the **entry name**, in both
/// directions, because a wrong anchor does not lose the write -- it puts it
/// somewhere else. `ProcessContext::cwd` is what `DirRef::Cwd` resolution is
/// anchored against, and until now exactly one thing moved it after launch: a
/// routed `fchdir`. `chdir`(12) was declared and inert -- nothing decoded the
/// number -- so an unintercepted `chdir` reached the kernel, moved the *host*
/// working directory, and left umbra's logical copy at the launch directory.
/// The relative `open` that followed then resolved against the workspace root.
///
/// So the failure this pins is `leaf.txt` appearing beside the workspace root
/// instead of inside `out.txt.d`, and both halves are checked: the right name
/// holds the bytes, and the wrong name does not exist at all. Asserting only the
/// first would pass against an implementation that wrote to both.
///
/// The directory is created **through routing**, so it exists only in the run's
/// shadow. There is deliberately nothing on the host for a stray `chdir` to land
/// in, which is what stops the case passing for a reason it did not test.
#[test]
fn a_chdir_in_an_exec_d_child_moves_the_logical_cwd_its_relative_write_resolves_against() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_exec_edge(scratch.path(), &host, port, "chdirchild");
    assert_eq!(
        run.child_exit(),
        0,
        "the exec'd child's chdir-then-relative-write failed:\n{}",
        run.stderr
    );

    // The right entry name: inside the directory the child moved into.
    let mut moved = shadow_path(&run);
    moved
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".d");
    moved.push(b"leaf.txt".to_vec());
    assert_eq!(
        read_through_client(&host, port, &moved)
            .expect("the relative write landed in the directory the child chdir'd into")
            .as_slice(),
        b"chdirchild",
        "the relative write did not resolve against the moved working directory"
    );

    // The wrong entry name: beside the workspace root, where a stale logical cwd
    // would have anchored it. This is the half that makes the assertion
    // discriminating rather than merely satisfiable.
    let mut stale = shadow_path(&run);
    stale.pop();
    stale.push(b"leaf.txt".to_vec());
    assert!(
        read_through_client(&host, port, &stale).is_none(),
        "the relative write also landed at the launch directory, so the logical \
         working directory did not move"
    );
    assert_host_write_root_empty(&run);
}

/// The three `chdir` operand shapes `chdirchild` does not reach: a name that
/// does not resolve, a name that is not a directory, and a **relative** one.
///
/// `chdirchild` exercises exactly one shape -- an absolute operand naming a
/// directory that exists -- which leaves the branch a real shell uses most
/// (`cd sub`) uncovered, along with both refusals. The refusals matter for a
/// reason particular to a routed run: umbra cannot fall back to resuming the
/// tracee's own syscall, because for a routed operation that syscall is umbra's
/// reserved trap, which Darwin's `nosys` answers `ENOSYS`(78) while posting
/// `SIGSYS`. So `ENOENT` and `ENOTDIR` have to be *produced* by the namespace,
/// and a case that never asks for them cannot tell a correct refusal from a
/// dead run.
///
/// The fixture checks both errnos itself, since an errno is the whole of each
/// answer. What it cannot check from inside the tracee is where the relative
/// write landed, so that is asserted here, **through the client, on the entry
/// name** -- and two relative moves are chained precisely so the assertion is
/// not satisfiable by one: `leaf.txt` can only be two directories deep if the
/// first `chdir` moved the anchor the second was resolved against.
#[test]
fn a_chdir_answers_enoent_and_enotdir_to_the_tracee_and_anchors_a_relative_operand() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "chdirshapes", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "a chdir refusal or a relative chdir did not behave:\n{}",
        run.stderr
    );

    // Two directories deep, which only the chained relative moves can reach.
    let mut nested = shadow_path(&run);
    nested
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".outer");
    nested.push(b"inner".to_vec());
    nested.push(b"leaf.txt".to_vec());
    assert_eq!(
        read_through_client(&host, port, &nested)
            .expect("the relative write landed two directories down")
            .as_slice(),
        b"chdirshapes",
        "a relative chdir did not anchor against the working directory umbra held"
    );

    // And not at the launch directory, which is where a relative operand that
    // was resolved against a stale anchor would have put it.
    let mut stale = shadow_path(&run);
    stale.pop();
    stale.push(b"leaf.txt".to_vec());
    assert!(
        read_through_client(&host, port, &stale).is_none(),
        "the relative write also landed at the launch directory"
    );
    assert_host_write_root_empty(&run);
}

/// Two generations deep: a grandchild of a routed tracee routes too.
///
/// Each process is discovered from its own parent's syscall return -- the
/// `fork` breakpoint fires, the return gate reports the new pid, and umbra opens
/// a fresh RSP connection to it -- so a grandchild is reachable only if that
/// discovery *composes*. The intermediate child has to be mediated closely
/// enough for its own `fork` breakpoint to fire, which a child that merely
/// survived its parent's fork would not be.
///
/// All three writes are read back through the client, and they are three
/// separate objects so no generation can borrow another's evidence.
#[test]
fn a_grandchild_of_a_routed_tracee_routes_and_so_does_every_generation_above_it() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "grandchild", &[]);
    assert_eq!(
        run.child_exit(),
        0,
        "a grandchild of a routed tracee did not complete a routed write:\n{}",
        run.stderr
    );
    for (suffix, expected) in [
        (&b".grand"[..], &b"grandchild"[..]),
        (&b".mid"[..], &b"middle"[..]),
    ] {
        let mut object = shadow_path(&run);
        object
            .last_mut()
            .expect("the shadow path has a leaf")
            .extend_from_slice(suffix);
        assert_eq!(
            read_through_client(&host, port, &object)
                .unwrap_or_else(|| panic!(
                    "the object for {} is not in the export",
                    String::from_utf8_lossy(suffix)
                ))
                .as_slice(),
            expected,
            "the write for {} did not reach the store",
            String::from_utf8_lossy(suffix)
        );
    }
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run))
            .expect("the parent's object exists in the export")
            .as_slice(),
        b"parent",
        "the parent stopped routing after two generations forked below it"
    );
    assert_host_write_root_empty(&run);
}

/// A forked child's writes belong to the **parent's run**, so a run that never
/// completes covers them.
///
/// What this can assert is bounded by what umbra actually implements, and the
/// bound is worth stating rather than papering over. There is no run-level
/// rollback surface: `umbra stop` and `umbra checkpoint` are
/// `not_implemented`, and `abort` is explicitly documented as
/// reconcile-or-abandon that **does not claim arbitrary writes were undone**. So
/// "the child's writes are gone" is not a promise this codebase makes, and a
/// test asserting it would be pinning a behaviour that does not exist.
///
/// What *is* claimed, and what this pins, is the structural half: there is one
/// `NamespaceSession` per **run**, not per process, and `track_process` clones
/// the parent's context into the child rather than opening a transaction of its
/// own. So no per-process transaction exists that could commit independently of
/// the parent's, and the run's terminal evidence speaks for every process in it.
/// The parent stops the run after reaping the child -- an `O_APPEND` routed open,
/// which the namespace refuses as unsupported because there is no atomic
/// append-at-end storage operation behind it -- and the journal is then read for
/// its `RunCompleted` record, which a failed run must not have.
///
/// The child's object is read back through the client as well, and its presence
/// is the point rather than an embarrassment: it establishes that the child
/// really did write into the parent's shadow, which is what makes the missing
/// completion record cover it.
#[test]
fn a_forked_child_s_writes_are_scoped_to_the_parent_s_run_and_its_terminal_evidence() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "rollbackchild", &[]);

    // The run failed, and `umbra` says so rather than reporting a tidy exit.
    //
    // **Three assertions, and they carry different claims. Which one carries
    // which is worth stating, because an earlier version of this comment got it
    // wrong.**
    //
    // This first one is the weakest and proves the least: the fixture returns 71
    // if the `O_APPEND` open unexpectedly *succeeds*, and a nonzero tracee exit
    // is also reported as a failed run, so it holds either way. What tells those
    // apart is the **journal** assertion at the end -- a run that merely ended
    // with a nonzero child still reaches `finish_run` and still records
    // `RunCompleted`, while one stopped by a refused operation does not. So the
    // journal pins *that the refusal fired*.
    //
    // Neither of those is the structural claim this case exists for. That one is
    // carried by the **middle** assertion: the child's object read back at
    // `shadow_path(&run)` -- the *parent's* shadow -- which would answer `None`
    // if the child had a shadow or a transaction of its own to commit into.
    assert_ne!(
        run.status,
        Some(0),
        "the refused O_APPEND open did not stop the run:\n{}",
        run.stderr
    );

    // The child wrote into the parent's shadow. One run, one shadow: this is the
    // premise the assertion below depends on, so it is measured rather than
    // assumed.
    let mut child_object = shadow_path(&run);
    child_object
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".child");
    assert_eq!(
        read_through_client(&host, port, &child_object)
            .expect("the forked child's object is in the parent run's shadow")
            .as_slice(),
        b"rollbackchild",
        "the child did not write into the parent's run shadow"
    );

    // And the run carries no terminal completion record, so nothing in it --
    // the child's writes included -- is a completed run's output.
    assert!(
        !journal_records_completion(&run),
        "a run stopped by a refused operation still recorded RunCompleted"
    );
    assert_host_write_root_empty(&run);
}

/// The refusal above covers only what it has to: a path operation on an object
/// the run never touched still resolves through the read-only base and is
/// answered exactly as before.
///
/// Without this, the ENOTSUP arm could have been a blanket refusal of every path
/// operation on a routed run and every assertion above would still pass.
#[test]
fn a_path_operation_on_an_untouched_base_object_still_succeeds() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_edge(scratch.path(), &host, port, "statbase", &[]);
    assert_eq!(
        run.status,
        Some(0),
        "a stat of a host file the run never touched was refused:\n{}",
        run.stderr
    );
    assert_eq!(run.child_exit(), 0);
}

// ---------------------------------------------------------------------------
// Recoverable application errors on a routed run, each paired with a liveness
// sentinel.
//
// Exclusive-create and mkdir collisions answer EEXIST and permit post-collision
// sentinels. Missing-parent creation also returns. Non-empty removal still ends
// the run (Refs #81), so only that case uses the absent completion record and
// a sentinel written before the refusal to characterize the current behavior.
// ---------------------------------------------------------------------------

/// **A creating `open` under an ancestor that is not there succeeds, and its
/// bytes land in the export** --
/// [#67](https://github.com/invakid404/umbra/issues/67), end to end on a routed
/// run.
///
/// POSIX answers `ENOENT` for `open("a/b", O_CREAT)` when `a` does not exist.
/// The routed namespace takes `create_parents` from `flags.create`, swallows the
/// absent non-final component during the walk, and materializes the ancestor as
/// a directory -- so the `open` succeeds. This asserts that, positively,
/// because it is what happens today. When #67 is fixed this case goes red on
/// purpose: invert it to require a nonzero child exit and to assert the nested
/// object is absent from the export.
///
/// **That inversion is not complete on the Rust side alone -- the fixture's
/// sentinel has to move with it.** The sentinel sits *after* the characterized
/// `open`, so a fixed #67 makes the `open` fail, `case_missingparent` returns
/// `errno` before it ever reaches `sentinel()`, and the sentinel object is never
/// written -- which fails the sentinel assertion below too, for a reason that
/// has nothing to do with liveness. Measured unrouted, where the `open` already
/// fails today: the case exits 2 and writes nothing at all, sentinel included.
/// So on the fix, move the sentinel **before** the `open`, where the three
/// run-fatal cases already place theirs, and the liveness evidence survives the
/// inversion.
///
/// **What is new here is the routed half alone, and the distinction is worth
/// keeping straight.** Whether the divergence is real was already settled before
/// this case existed, by two passing `umbra-overlay` tests that execute it
/// in-process against `LocalStorage`. Neither says anything about a routed run,
/// where three things differ and none of them had been measured: the ancestor is
/// created through `NfsUserspaceStorage` and the NFSv4 client rather than by
/// `mkdir`(2), the shadow is an export over a read-only host base rather than a
/// local directory, and the `open` arrives through the breakpoint path rather
/// than as a direct `FsOp`. This is the first evidence that the divergence
/// survives all three.
///
/// The sentinel is placed **after** the operation, which only this one of the
/// four cases can do: its bytes prove the tracee was resumed *past* the `open`
/// rather than merely alive before it. `child_exit()` is available for the same
/// reason, and is unavailable in the three cases below.
#[test]
fn a_creating_open_under_an_absent_parent_succeeds_against_live_ganesha_67() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_edge(scratch.path(), &host, port, "missingparent", &[]);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    // The fixture's own verdict: the `open` returned a descriptor, the write and
    // close both worked, and the sentinel after them did too. A nonzero exit
    // here is this case's own diagnosis that #67 no longer reproduces.
    assert_eq!(
        run.child_exit(),
        0,
        "a creating open under an absent parent did not succeed -- see this \
         case's doc comment before changing anything:\n{}",
        run.stderr
    );
    assert_eq!(
        run.status,
        Some(0),
        "the run did not finish cleanly:\n{}",
        run.stderr
    );

    // The claim, read back through the client with nothing mounted: nothing ever
    // created `<destination>.mp`, and the object under it is in the export
    // anyway.
    assert_eq!(
        read_through_client(&host, port, &rustio_sibling(&run, b".mp", Some(b"file")))
            .expect("the object under the absent ancestor is in the export")
            .as_slice(),
        b"missingparent",
        "the nested object does not hold the bytes the fixture wrote"
    );

    // The sentinel, which ran *after* the characterized `open`.
    assert_eq!(
        read_through_client(
            &host,
            port,
            &rustio_sibling(&run, b".missingparentlive", None)
        )
        .expect("the liveness sentinel is in the export")
        .as_slice(),
        b"missingparent",
        "the sentinel's bytes are not this case's own"
    );

    assert!(
        journal_records_completion(&run),
        "a run that finished cleanly recorded no RunCompleted"
    );
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
}

/// An exclusive create collision answers EEXIST and permits a later write.
/// The original object survives, and the completed journal has no collision intent.
#[test]
fn an_exclusive_create_collision_answers_eexist() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_edge(scratch.path(), &host, port, "exclcollide", &[]);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_eq!(run.child_exit(), 17, "{}", run.stderr);

    // The sentinel was written before the collision, so these bytes say the run
    // was alive up to it -- and they name this case, so a cross-wired read-back
    // cannot satisfy the assertion.
    assert_eq!(
        read_through_client(
            &host,
            port,
            &rustio_sibling(&run, b".exclcollidelive", None)
        )
        .expect("the liveness sentinel is in the run's shadow")
        .as_slice(),
        b"exclcollide",
        "the sentinel's bytes are not this case's own"
    );

    // And the first exclusive create's own object, the one the collision was
    // against, is still in the export with its bytes.
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run))
            .expect("the first exclusive create's object is in the run's shadow")
            .as_slice(),
        b"exclcollide",
        "the collision took the bytes written before it"
    );

    assert_eq!(
        read_through_client(&host, port, &rustio_sibling(&run, b".exclafterlive", None)).unwrap(),
        b"exclafter"
    );
    assert_collision_history(&run, b"out.txt");
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run)).unwrap(),
        b"exclcollide"
    );
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
}

/// Mkdir on an existing directory answers EEXIST and permits a later write.
/// The original object survives, and the completed journal has no collision intent.
#[test]
fn a_mkdir_on_an_existing_directory_answers_eexist() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_edge(scratch.path(), &host, port, "mkdirexists", &[]);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_eq!(run.child_exit(), 17, "{}", run.stderr);

    assert_eq!(
        read_through_client(
            &host,
            port,
            &rustio_sibling(&run, b".mkdirexistslive", None)
        )
        .expect("the liveness sentinel is in the run's shadow")
        .as_slice(),
        b"mkdirexists",
        "the sentinel's bytes are not this case's own"
    );

    // The directory the first `mkdir` created is still there, and it is a
    // directory rather than whatever the lookup chain happened to resolve to.
    // `attributes_through_client` rather than `read_through_client`, which
    // requires a regular file before it reads a byte.
    assert_eq!(
        attributes_through_client(&host, port, &rustio_sibling(&run, b".me", None))
            .expect("the first mkdir's directory is in the run's shadow")
            .file_type,
        Some(Nfs4Type::Directory),
        "the first mkdir did not leave a directory behind"
    );

    assert_eq!(
        read_through_client(&host, port, &rustio_sibling(&run, b".mkdirafterlive", None)).unwrap(),
        b"mkdirafter"
    );
    assert_collision_history(&run, b"out.txt.me");
    assert_eq!(
        attributes_through_client(&host, port, &rustio_sibling(&run, b".me", None))
            .unwrap()
            .file_type,
        Some(Nfs4Type::Directory)
    );
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
}

/// **Removing a directory that is not empty ends the run** rather than
/// answering the tracee `ENOTEMPTY` --
/// [#81](https://github.com/invakid404/umbra/issues/81).
///
/// `resolve` enumerates the merged directory and returns
/// `Err(ErrorKind::Denied, "rmdir target is not empty")`, which propagates and
/// poisons the run. The overlay's own unit test for this refusal asserts
/// `!poisoned` on the `Overlay` object and that nothing was journaled; neither
/// contradicts this. Those say the *session* is reusable. The `Err` still
/// reaches `handle_event`, which poisons the *run* and sets
/// `RunLifecycle::RecoveryRequired`, and that is the half only an end-to-end
/// case can observe.
///
/// **The fixture uses `unlinkat(AT_FDCWD, dir, AT_REMOVEDIR)` and the choice is
/// load-bearing.** Bare `rmdir`(2) has no `TRACED_STUBS` row and is not one of
/// the interposer's entries, so it is intercepted by neither mechanism: it
/// reaches the kernel against a path whose shadow object has no host existence
/// and answers `ENOENT`. A case written that way would look like an ordinary
/// error and would measure nothing at all about this refusal. The fixture's own
/// comment pins it so a later simplification cannot void the case quietly.
///
/// Sentinel **before**, `child_exit()` not called, journal record absent. When
/// #81 lands its `Deny(ENOTEMPTY)` this case returns 71; rewrite it to require
/// `child_exit() == 66` -- `ENOTEMPTY` is 66 on Darwin -- and drop the journal
/// assertion, which also needs the matching fixture change `case_rmdirfull`
/// names, reporting the `unlinkat`'s `errno` instead of reaching 71.
#[test]
fn a_non_empty_directory_removal_ends_the_run_rather_than_answering_enotempty_81() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_edge(scratch.path(), &host, port, "rmdirfull", &[]);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_ne!(
        run.status,
        Some(0),
        "the refused non-empty removal did not stop the run:\n{}",
        run.stderr
    );

    assert_eq!(
        read_through_client(&host, port, &rustio_sibling(&run, b".rmdirfulllive", None))
            .expect("the liveness sentinel is in the run's shadow")
            .as_slice(),
        b"rmdirfull",
        "the sentinel's bytes are not this case's own"
    );

    // The directory survived the refusal, which is what makes "not empty" the
    // reason it was refused rather than a guess.
    assert_eq!(
        attributes_through_client(&host, port, &rustio_sibling(&run, b".rf", None))
            .expect("the directory is in the run's shadow")
            .file_type,
        Some(Nfs4Type::Directory),
        "the refused removal took the directory anyway"
    );

    // And so did the child that made it non-empty, with its bytes.
    assert_eq!(
        read_through_client(&host, port, &rustio_sibling(&run, b".rf", Some(b"child")))
            .expect("the directory's child is in the run's shadow")
            .as_slice(),
        b"rmdirfull",
        "the entry that made the directory non-empty is not in the export"
    );

    assert!(
        !journal_records_completion(&run),
        "a run stopped by a refused non-empty removal still recorded RunCompleted"
    );
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
}

// ---------------------------------------------------------------------------
// Standard utilities over the userspace client.
//
// `crates/umbra-cli/tests/run_fixtures.rs` already has a `local_utility_matrix`
// and an `nfs_utility_matrix`, and both are rewrite-backed: the shadow is a host
// path, so a case can read it with `std::fs`. This is the third matrix, on the
// **userspace** registry, and it lives here rather than beside those two for the
// reason this file's header states -- nothing is mounted, so "the object is in
// the store" can only honestly be checked by speaking NFSv4 to the server, which
// needs `transport-raw` and therefore this crate.
//
// The cases are `/bin/mkdir`, `/usr/bin/touch` and `/bin/cat`: Apple's own
// binaries, not a fixture this repository compiled. `/bin/ls` is deliberately
// absent and is not claimed -- directory reads are unrouted in every form (see
// LIMITS item 6 in `umbra_interpose.c`), and a partial `ls` lists correct names
// while exiting 1, which is a dishonest exit code rather than a cheap `ls`.
//
// **What is not asserted here: printed stdout.** These utility controls retain
// their filesystem/status contract. Exact inherited-stream bytes are covered by
// `stdio201`; the directory fixture below separately checks decoded entries.
// ---------------------------------------------------------------------------

/// What one standard utility must leave behind after one routed `umbra run`.
enum Utility {
    /// A directory at the operand, in the store, with the host untouched.
    Directory,
    /// An empty regular file at the operand, in the store, host untouched.
    ///
    /// Exit zero is the `fstat` proof and is the reason this case exists.
    /// Measured before `fstat`(339) was routed: `touch <absent>` *did* create
    /// the file and then exited **1** with `touch: <path>: Bad file
    /// descriptor`, because its `fstat` on the virtual descriptor reached a
    /// kernel that does not know the number. Creating the file was never the
    /// hard part; reporting honestly that it had been created was.
    EmptyFile,
    /// The seeded file, copied up with its bytes intact and its modification
    /// time moved into this run's window.
    ///
    /// **The bound is a sanity check, not the discriminator, and saying so is
    /// the point.** Copy-up does not carry the base object's times, so a shadow
    /// copy made by copy-up alone would also carry a time inside the window --
    /// this case cannot tell that apart from a time `setattrlistat` set. What
    /// can, and does, is `mutation_probe_setattrlistat_makes_touch_on_an_\
    /// existing_file_fail`: with the decode refused, this exact case exits
    /// nonzero while the `EmptyFile` case still passes.
    TimesAdvanced,
    /// The utility read an operand that exists, exited zero, and left the host
    /// workspace byte-identical.
    ReadOnly,
    /// The operand does not exist, so the utility fails and names it on stderr.
    Diagnoses,
}

/// One `umbra run` of one standard utility against a fresh, seeded workspace.
///
/// A run is a single launch, so the utilities cannot be chained: each case gets
/// its own workspace, its own state directory and its own run.
fn utility_run(
    scratch: &Path,
    host: &str,
    port: u16,
    index: usize,
    program: &str,
    relative: &str,
) -> (Run, PathBuf) {
    let workspace = scratch.join(format!("utility-{index}"));
    let state = scratch.join(format!("utility-state-{index}"));
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let operand = workspace.join(relative);
    let registry = registry(scratch, host, port);

    let output = Command::new(binaries().join("umbra"))
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental")
        .arg("--")
        .arg(program)
        .arg(&operand)
        .stdin(Stdio::null())
        .output()
        .expect("umbra run");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let run_id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|line| line.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("no prepared run id in:\n{stderr}"));
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(run_id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: operand.clone(),
        state,
        workspace,
        registry,
    };
    (run, operand)
}

/// One object's attributes in the export, through the client, with nothing
/// mounted. `None` means the name does not exist.
///
/// The sibling of `read_through_client`, split out rather than folded into it
/// because that function asserts the object is a regular file before it reads:
/// a `mkdir` case has to be able to ask what kind of object is there, and a
/// `touch` case has to read a time, neither of which is a byte of content.
fn attributes_through_client(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
) -> Option<umbra_storage_nfs_userspace::transport::Attributes> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("connect to the fixture");
    let mut handle = transport
        .root_filehandle(deadline)
        .expect("PUTROOTFH; GETFH");
    let mut attributes = None;
    for component in components {
        let name = ComponentName::new(component.clone()).expect("component");
        let (next, found) = transport
            .lookup(&handle, &name, AttrMask::STAT, deadline)
            .ok()?;
        handle = next;
        attributes = Some(found);
    }
    Some(attributes.expect("at least one component"))
}

/// The components of one run's shadow object for an arbitrary operand.
fn utility_shadow(run: &Run, operand: &Path) -> Vec<Vec<u8>> {
    let mut components = vec![
        EXPORT.to_vec(),
        RUN_PARENT.to_vec(),
        run.run_id.0.to_string().into_bytes(),
        b"root".to_vec(),
    ];
    components.extend(
        operand
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/')
            .filter(|part| !part.is_empty())
            .map(<[u8]>::to_vec),
    );
    components
}

/// Seconds since the epoch, for bounding a modification time against the window
/// the run actually occupied.
fn epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs() as i64
}

/// The matrix itself. Returns the cases so each probe can name the one it breaks.
const UTILITY_CASES: &[(&str, &str, Utility)] = &[
    ("/bin/mkdir", "bar", Utility::Directory),
    ("/usr/bin/touch", "foo", Utility::EmptyFile),
    ("/usr/bin/touch", "seed.txt", Utility::TimesAdvanced),
    ("/bin/cat", "seed.txt", Utility::ReadOnly),
    ("/bin/cat", "absent.txt", Utility::Diagnoses),
    // `/bin/ls` on the workspace root. It carried `Expect::ReadOnly` in the
    // rewrite-backed matrix long before this slice and passed there, because a
    // rewrite-backed descriptor is a kernel descriptor and every directory
    // syscall reaches the kernel. On *this* registry the descriptor is virtual,
    // and until directory reads were routed the run did not merely fail -- it
    // stopped, at the routed `open`, with `routed open of a directory`, for
    // every operand shape including a plain file and an absent path (`fts` opens
    // `"."` before it looks at the operand).
    //
    // **What this row proves is exit 0 and an untouched host, not the listing.**
    // Decoded entries are independently proven by
    // `a_directory_listing_through_fts_reaches_the_tracee_over_the_userspace_client`
    // below, which drives the same `libsystem_c` `fts` code through the same
    // routed calls and writes what it read where the client can read it back.
    ("/bin/ls", "", Utility::ReadOnly),
];

/// Run one case and assert everything it claims. `before` is the epoch second
/// read immediately ahead of the launch.
fn assert_utility_case(
    host: &str,
    port: u16,
    run: &Run,
    operand: &Path,
    case: &str,
    expect: &Utility,
    before: i64,
) {
    let shadow = utility_shadow(run, operand);
    match expect {
        Utility::Directory | Utility::EmptyFile | Utility::TimesAdvanced | Utility::ReadOnly => {
            assert_eq!(
                run.status,
                Some(0),
                "{case}: umbra run failed (child {:?}):\n{}",
                run.stderr
                    .lines()
                    .find(|line| line.contains("finished:"))
                    .unwrap_or("<no status line>"),
                run.stderr
            );
        }
        Utility::Diagnoses => {
            assert_ne!(run.status, Some(0), "{case}: {}", run.stderr);
            let reported = format!(
                "{}: {}: No such file or directory",
                Path::new("/bin/cat").file_name().unwrap().to_string_lossy(),
                operand.display()
            );
            assert!(
                run.stderr.contains(&reported),
                "{case}: expected {reported:?} on the tracee's stderr:\n{}",
                run.stderr
            );
        }
    }
    match expect {
        Utility::Directory => {
            let found = attributes_through_client(host, port, &shadow)
                .unwrap_or_else(|| panic!("{case}: the operand is not in the export"));
            assert_eq!(
                found.file_type,
                Some(Nfs4Type::Directory),
                "{case}: the store holds {:?}, not a directory",
                found.file_type
            );
        }
        Utility::EmptyFile => {
            let stored = read_through_client(host, port, &shadow)
                .unwrap_or_else(|| panic!("{case}: the operand is not in the export"));
            assert!(
                stored.is_empty(),
                "{case}: touch left {} bytes in the export",
                stored.len()
            );
        }
        Utility::TimesAdvanced => {
            let stored = read_through_client(host, port, &shadow)
                .unwrap_or_else(|| panic!("{case}: the operand is not in the export"));
            assert_eq!(stored, b"seed\n", "{case}: the copy-up lost the bytes");
            let found = attributes_through_client(host, port, &shadow)
                .unwrap_or_else(|| panic!("{case}: the operand is not in the export"));
            let modified = found
                .time_modify
                .unwrap_or_else(|| panic!("{case}: the server returned no TIME_MODIFY"));
            // A second of slack on the lower bound only, for a server whose
            // clock is a tick behind this process's. The upper bound is read
            // after the run, so no slack is owed there.
            assert!(
                modified.seconds >= before - 1 && modified.seconds <= epoch_seconds() + 1,
                "{case}: the shadow's mtime {} is outside this run's window [{before}, {}]",
                modified.seconds,
                epoch_seconds()
            );
        }
        Utility::ReadOnly | Utility::Diagnoses => {}
    }
    // The host, in both the places the operation could have escaped to.
    if !matches!(expect, Utility::TimesAdvanced) {
        assert!(
            !operand.exists() || matches!(expect, Utility::ReadOnly),
            "{case}: the host operand {} was created",
            operand.display()
        );
    }
    assert_workspace_pristine(run);
    assert_host_write_root_empty(run);
    assert!(
        journal_records_completion(run) || !matches!(run.status, Some(0)),
        "{case}: a successful run with no RunCompleted record"
    );
}

#[test]
fn standard_utilities_run_over_the_userspace_client() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    // The same provisioning switch the rewrite-backed matrices use -- the
    // `UMBRA_TEST_FIXTURE_PATH` gate at the head of `run_fixtures.rs`'s
    // `utilities()`: it is the suite's existing signal for "this host has
    // workspace binaries built and debugger permission granted", which is
    // exactly what a real traced launch of an Apple binary needs. A second
    // switch is not invented for it. The endpoint gate below is this file's own
    // and is not a second provisioning switch either -- without a live server
    // there is no userspace registry to point at.
    //
    // **Read as a signal, not a path.** This case never launches what the
    // variable points at; the programs it runs are Apple's own. The userspace
    // job points it at the toy it already builds, which is why that is not a
    // category error.
    //
    // **Through `input()` rather than a bare `var_os`, and that is the fix for
    // a real failure.** A bare check skips silently. This case shipped that
    // way, the CI job that could run it never set the variable, and the job
    // reported `ok` while proving nothing -- under a job name that claims the
    // utilities work over the userspace client. `input()` asserts when
    // `UMBRA_INTEGRATION_REQUIRED` is set, which that job sets for the whole
    // run, so an unwired proof is now a red job rather than a quiet pass. A
    // developer without the fixture still gets a skip.
    let Some(_signal) = input("UMBRA_TEST_FIXTURE_PATH") else {
        return;
    };
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the utility matrix");
    for (index, (program, relative, expect)) in UTILITY_CASES.iter().enumerate() {
        let case = format!("{program} <workspace>/{relative}");
        let before = epoch_seconds();
        let (run, operand) = utility_run(scratch.path(), &host, port, index, program, relative);
        assert_utility_case(&host, port, &run, &operand, &case, expect, before);
        eprintln!("PASS userspace {case}: store holds it, host untouched");
    }
    assert_no_nfs_mount(&host, port, &paths, "after the utility matrix");
}

/// Every probe this file defines is actually wired into the job that can run
/// it.
///
/// **This is the guard for the failure that produced it.** All six probes and
/// the utility matrix were written, merged and reported green while the
/// `Userspace-routed run over the live NFSv4 client` job ran none of them: it
/// carried #116's three proof steps and never set `UMBRA_MUTATION_PROBE` to
/// `fstat`, `mkdir` or `setattrlistat`, nor rebuilt `umbra-platform-macos` with
/// the two features that live there. Each probe dutifully skipped and reported
/// `ok`. The job name says the utilities are proven over the userspace client;
/// nothing had run.
///
/// The matrix's own gate is hard-failed under `UMBRA_INTEGRATION_REQUIRED` now,
/// which closes that half. A probe cannot be hard-failed the same way -- seven
/// probes across eight invocations means six or seven legitimately skip every
/// time -- so the property is checked here instead: for each probe, the
/// workflow must both select it and build the crate that carries it.
///
/// **What this does not cover**, said plainly because overclaiming a remedy is
/// how the last two rounds went wrong: it reads the workflow as text. It does
/// not prove the job runs, that the runner exists, that the steps are ordered
/// so no two probes are live at once, or that a step's `cargo test` selector
/// reaches this file. It proves that a probe named here is named there too,
/// which is exactly the link that was missing.
#[test]
fn every_mutation_probe_is_wired_into_the_userspace_job() {
    let workflow = include_str!("../../../.github/workflows/ci.yml");
    let job = workflow
        .split_once("native-userspace-routing:")
        .expect("the userspace-routing job is defined in ci.yml")
        .1;
    // The crate whose cargo feature carries each probe. `read`/`write`/`fstat`
    // are `umbra-overlay` features reaching `target/debug/umbra` through
    // `umbra-cli`; `mkdir`/`setattrlistat` are `umbra-platform-macos`
    // features reaching that provider executable, which `umbra-cli` does not
    // link and so cannot forward.
    for (probe, package) in [
        ("read", "umbra-cli"),
        ("write", "umbra-cli"),
        ("fstat", "umbra-cli"),
        ("mkdir", "umbra-platform-macos"),
        ("setattrlistat", "umbra-platform-macos"),
        // `readdir` breaks the production `DirectoryEncoder`, which is a
        // `umbra-supervisor` type reaching `target/debug/umbra` through
        // `umbra-cli` -- so it is built like the first three, not like the two
        // provider-executable probes.
        ("readdir", "umbra-cli"),
        // `dircache` removes `Engine::commit`'s eviction of a closed
        // descriptor's residual directory page. An `umbra-overlay` feature like
        // the first three, so it reaches the same binary the same way.
        ("dircache", "umbra-cli"),
    ] {
        assert!(
            job.contains(&format!("UMBRA_MUTATION_PROBE: {probe}")),
            "probe {probe} is defined in this file but the userspace job never              selects it, so it skips and reports ok"
        );
        assert!(
            job.contains(&format!(
                "cargo build -p {package} --features mutation-probe-{probe}"
            )),
            "probe {probe} is selected by the userspace job but the job never              builds {package} with it, so the run is unmutated and the case              fails for the wrong reason"
        );
    }
    // The no-follow walk fixture needs no probe either; it needs to be BUILT.
    // Checked here, in a test named for probes, because this is the one place
    // that reads the workflow as text and the failure mode is the same one the
    // test exists for: the suite's cases would compile the fixture themselves
    // from source on every one of the eight invocations, so a dropped build line
    // costs eight `rustc` runs rather than failing, and nothing would say so.
    // The env export is the half that matters -- a build whose path is never
    // exported is dead weight -- so both are asserted.
    assert!(
        job.contains("experiments/fixtures/umbra-userspace-nofollow.rs"),
        "the userspace job does not build the no-follow walk fixture, so its          nine cases each recompile it from source on every invocation"
    );
    assert!(
        job.contains("UMBRA_NOFOLLOW_PATH="),
        "the userspace job builds the no-follow walk fixture but never exports          UMBRA_NOFOLLOW_PATH, so the suite ignores the build and compiles its          own copy"
    );
    // The symlink-read fixture needs both its build and exported path. Without
    // them, `rust_fixture_binary` recompiles from source on each invocation,
    // so the routed cases alone would not detect missing CI build wiring.
    assert!(
        job.contains("experiments/fixtures/umbra-userspace-metadata.rs"),
        "the userspace job does not build the symlink-read fixture, so its \
         cases each recompile it from source on every invocation"
    );
    assert!(
        job.contains("UMBRA_METADATA_PATH="),
        "the userspace job builds the symlink-read fixture but never exports \
         UMBRA_METADATA_PATH, so the suite ignores the build and compiles its \
         own copy"
    );
    // The process-lifecycle fixture, by the same pair -- and its exec'd half,
    // which is why this is four assertions rather than two. The `execenv` case
    // cannot run at all without the helper binary: the fixture reads its path
    // from `UMBRA_LIFECYCLE_HELPER`, which the harness sets from
    // `UMBRA_ENVWRITER_PATH`, so a dropped export there makes the case exit 171
    // on a missing helper rather than measuring anything. The other two cases
    // would silently recompile from source on each of the eight invocations,
    // the no-follow fixture's failure mode.
    for (source, variable, what) in [
        (
            "experiments/fixtures/umbra-userspace-lifecycle.rs",
            "UMBRA_LIFECYCLE_PATH=",
            "the process-lifecycle fixture",
        ),
        (
            "experiments/fixtures/umbra-userspace-envwriter.rs",
            "UMBRA_ENVWRITER_PATH=",
            "the lifecycle fixture's exec'd half",
        ),
    ] {
        assert!(
            job.contains(source),
            "the userspace job does not build {what}, so its cases each \
             recompile it from source on every invocation"
        );
        assert!(
            job.contains(variable),
            "the userspace job builds {what} but never exports {variable} so \
             the suite ignores the build and compiles its own copy"
        );
    }
    // The matrix needs no probe; it needs its provisioning signal.
    assert!(
        job.contains("UMBRA_TEST_FIXTURE_PATH="),
        "the userspace job does not set UMBRA_TEST_FIXTURE_PATH, so          `standard_utilities_run_over_the_userspace_client` cannot run there"
    );
    // Both mutated binaries must be restored: this runner is persistent.
    let restore = job
        .split_once("Restore unmutated binaries")
        .expect("the job restores unmutated binaries")
        .1;
    for package in ["umbra-cli", "umbra-platform-macos"] {
        assert!(
            restore.contains(&format!("cargo build -p {package}
")),
            "the restore step does not rebuild an unmutated {package}, leaving a              probe in target/debug for whatever runs on this runner next"
        );
    }
}

/// **The entry proof: a directory read on a virtual descriptor returns the
/// shadow's merged names, through the same `fts` that `/bin/ls` runs.**
///
/// This is the case the whole slice exists for, and it asserts on *names*
/// because nothing else can. The design gate recorded the measurement: nine
/// errnos swept through `getattrlistbulk` all leave `ls` on exit 1, and so do
/// the shipped mutation probes, so **the exit code cannot discriminate** a
/// served directory read from a refused one. Worse, it cannot discriminate a
/// correct listing from an *empty* one -- a `getattrlistbulk` that answers "zero
/// entries" means end-of-directory, and `ls` then prints nothing and exits 0.
/// Measured, during this slice: with the encoder wired but the descriptor's
/// object kind still reported as a non-directory, the run exited 0 having listed
/// nothing at all.
///
/// **Why a fixture rather than an exit-status assertion.** The fixture writes
/// the names into the routed workspace, which this test reads back through the
/// userspace NFSv4 client. This checks decoded entries and routed persistence;
/// inherited stdout delivery has separate exact-byte controls in `stdio201`.
///
/// **It is not a re-implementation of `ls`.** It calls `fts_open`/`fts_read`/
/// `fts_children` with `FTS_PHYSICAL | FTS_NOSTAT` and `FTS_NAMEONLY` -- the
/// flags plain `ls` passes -- so the consumer of umbra's encoded records is
/// Apple's own `fts` inside `libsystem_c.dylib`, the same code `/bin/ls` runs.
/// Calling `getattrlistbulk` directly would only check umbra's encoder against
/// umbra's own idea of the format.
///
/// What it therefore proves together: the routed directory `open` is no longer
/// refused, `getattrlistbulk`(461) is decoded and answered from the merged view,
/// the reply is a record layout `fts` accepts, `fchdir`(13) on a virtual
/// descriptor succeeds, `__close_nocancel`(399) releases it, and the names that
/// come out are the shadow's.
#[test]
fn a_directory_listing_through_fts_reaches_the_tracee_over_the_userspace_client() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let names = ["alpha.txt", "beta.txt", "gamma.txt"];
    let (run, destination) = listing_run(scratch.path(), &host, port, &names);
    assert_eq!(
        run.status,
        Some(0),
        "the listing fixture failed over the userspace client:\n{}",
        run.stderr
    );
    assert_eq!(
        listed_names(&host, port, &run, &destination),
        names,
        "the names read back through the client are not the shadow's entries"
    );
    // The host keeps none of it: not the listing the fixture wrote, and not the
    // directory it read.
    assert!(
        !destination.exists(),
        "the listing escaped to the host at {}",
        destination.display()
    );
    assert_listing_workspace_pristine(&run, &names);
    assert_host_write_root_empty(&run);
}

/// Probe F -- the directory reply's names are corrupted.
///
/// **The probe the design gate ratified in place of a distinct exit code**, and
/// the reason it asserts the way it does is the reason that substitution was
/// needed. Every refusal of a directory read, at every errno, leaves the tracee
/// on exit 1, and the three shipped `umbra-cli` probes land there too; an empty
/// listing leaves it on exit 0. So the status says nothing, and only the names
/// can tell the difference.
///
/// The probe reverses each name and changes nothing else: every record length,
/// name reference and alignment is what the encoder would have written, the
/// reply still walks, and the tracee still exits 0. So the negative half here is
/// not "the run broke" -- it is that the *names are wrong* while everything
/// around them still works.
///
/// **The positive half is load-bearing**, for the reason probe D's doc records:
/// a probe that passes for a cause outside its own mutation certifies exactly
/// what it cannot detect. So this also requires the run to still exit 0 and to
/// still have produced a file of the right shape -- one line per entry, the
/// right number of them, each one a *permutation* of a real name. Nothing
/// upstream of the encoding can satisfy that and still get the names wrong: a
/// broken open, a refused `getattrlistbulk`, a dead `fchdir` or an unrouted
/// `close` all fail to produce the file at all.
#[test]
fn mutation_probe_readdir_makes_the_listed_names_wrong() {
    if declared_probe().as_deref() != Some("readdir") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=readdir with a binary built with \
                   --features mutation-probe-readdir"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    // Deliberately not palindromes: the probe reverses each name, so a
    // palindromic one would come back correct and weaken the assertion.
    let names = ["alpha.txt", "beta.txt", "gamma.txt"];
    let (run, destination) = listing_run(scratch.path(), &host, port, &names);
    // Positive half: the probe breaks the names and nothing else.
    assert_eq!(
        run.status,
        Some(0),
        "the probe was meant to corrupt names, not to break the run:\n{}",
        run.stderr
    );
    let listed = listed_names(&host, port, &run, &destination);
    assert_eq!(
        listed.len(),
        names.len(),
        "the probe changed how many entries were reported, so it is not isolated \
         to the encoded names: {listed:?}"
    );
    for name in &listed {
        let restored: String = name.chars().rev().collect();
        assert!(
            names.contains(&restored.as_str()),
            "{name:?} is not a reversal of any real entry, so something other \
             than the probe changed the reply"
        );
    }
    // Negative half, and the whole point: the names are wrong.
    assert_ne!(
        listed, names,
        "breaking the encoded names did not change what the client reads back, \
         so this proof never depended on the directory encoding at all"
    );
    assert!(!destination.exists());
    assert_listing_workspace_pristine(&run, &names);
    assert_host_write_root_empty(&run);
}

/// **A project-shaped directory, enumerated twice over one reused descriptor
/// number, paginating both times.** The regression guard the control cannot be.
///
/// **What it guards is live and was un-exercised.** The residual-page cache is
/// keyed on the descriptor *number* (`umbra-overlay/src/engine.rs`'s
/// `DirectoryKey`), a routed `close` marks the descriptor closed, and
/// `Engine::commit` evicts the key. That eviction works -- and until this case
/// nothing ran it, because every shipped fixture reads each directory once.
/// `crates/umbra-storage-nfs-userspace/README.md:688` records what that costs:
/// an earlier defect here was first mis-diagnosed as a recursion problem, and
/// *"fixtures that read each directory once, which is how this was first
/// checked, could not have shown either the defect or the fix."* This is that
/// fixture, and the `dircache` probe below is what proves the assertion is not
/// vacuous.
///
/// What the control proves and this adds, item by item:
///
/// - **Pagination.** The control's three names encode to 192 bytes, one reply.
///   This tree encodes to 37 416, so at least two replies carry entries and
///   every page after the first comes from the cached remainder. The assertion
///   calls the production encoder to establish that rather than hard-coding a
///   count, so editing a name or the ballast count cannot silently turn the
///   case back into a one-reply one while it keeps passing.
/// - **Record shapes.** Two hidden names, four with spaces, a 2-byte and a
///   3-byte UTF-8 name, and two directory records -- which are 4 bytes shorter
///   than a file's. Under byte-sorted packing every one of those except the two
///   leading hidden names falls on the *second* reply, so they are served from
///   the cache-hit path rather than the first `merged` call.
/// - **Descriptor reuse, and why it is not assumed.** umbra allocates the
///   lowest free number at or above the run's floor, so close-then-reopen
///   reuses it without `dup2`. The fixture records the number
///   it is handed immediately before each `fts_open`, and the two must match --
///   which is what makes the cache key collide, and therefore what makes pass 2
///   a test of eviction rather than of a fresh key.
/// - **Eviction.** Pass 2 reporting the same 239 names is the proof. Nothing is
///   written between the passes, so the only thing that can make the second
///   enumeration differ is what umbra did with the first one's leftovers: a
///   surviving residual page answers the empty remainder a completed
///   enumeration leaves, which `fts` reads as end-of-directory. The failure
///   this catches is therefore 0 names against 239, with exit 0 either way --
///   which is why it asserts on names and not on status.
/// - **Pagination does not contaminate the reuse.** The two properties are
///   asserted together on purpose: a tree that pages leaves a *different* cache
///   state behind than one that fits a single reply, and this is the only case
///   that shows the second enumeration is clean after a paged first one.
///
/// **What it deliberately does not claim.** The base-plus-shadow merge. An
/// earlier draft created two files in the enumerated directory between the
/// passes to prove it; measured, that write materialises the directory into the
/// shadow, and a routed `stat` by path on a shadow object is refused `ENOTSUP`
/// at `engine.rs:3023-3026` -- a limitation the comment above it already
/// defers. `fts` stats a root before walking it, so pass 2 reported nothing for
/// a reason unrelated to the cache. That claim belongs to the slice that lifts
/// the `Stat` limitation.
#[test]
fn a_project_tree_listing_paginates_and_survives_a_reused_descriptor_number() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let began = std::time::Instant::now();
    let (run, destination) = project_listing_run(scratch.path(), &host, port);
    let elapsed = began.elapsed();
    // `Overlay::merged` re-looks-up every entry, so 239 entries is several
    // hundred NFSv4 round trips per enumeration and this case is materially
    // slower than the control's three names. The registry's 12 s deadline is
    // per *request*, so no single call is at risk; the total is worth printing
    // so a slow runner is diagnosable rather than mysterious.
    eprintln!(
        "PASS userspace project listing: two passes over {} entries in {:.1}s",
        PROJECT_BALLAST + PROJECT_CORE_FILES.len() + PROJECT_CORE_DIRECTORIES.len(),
        elapsed.as_secs_f64()
    );
    assert_eq!(
        run.status,
        Some(0),
        "the project listing fixture failed over the userspace client:\n{}",
        run.stderr
    );

    let passes = project_passes(&listed_lines(&host, port, &run, &destination));
    let expected = project_tree_names();

    // Pass 1: the seeded tree, byte for byte.
    assert_eq!(
        passes[0].1, expected,
        "the first enumeration's names are not the shadow's entries"
    );

    // Pass 2: the same tree again, and this is the eviction proof. Nothing was
    // written between the passes, so the only thing that can make the second
    // enumeration differ from the first is what umbra did with the first one's
    // leftovers. A residual page that outlived its descriptor answers the empty
    // remainder a completed enumeration leaves behind, which `fts` reads as
    // end-of-directory -- so the failure this catches is 0 names against 239,
    // with the run still exiting 0.
    assert_eq!(
        passes[1].1, expected,
        "the second enumeration did not re-read the directory, so the residual \
         page outlived the descriptor that produced it"
    );

    // The pagination claim, asserted against the production encoder rather than
    // a transcribed formula: if one whole reply cannot hold the tree, at least
    // two replies carry entries and the second one came from the cache.
    let entries = project_directory_entries(&expected);
    let (_, consumed) = dirents::encode(&entries, FTS_REPLY_BYTES)
        .expect("the production encoder serves this tree's records");
    assert!(
        consumed < entries.len(),
        "the whole {}-entry tree fits in one {FTS_REPLY_BYTES}-byte reply \
         ({consumed} consumed), so this case no longer paginates and the \
         residual-page path it exists to cover is unexercised",
        entries.len()
    );

    // The residual page's *contents*, which is the part worth pinning as the
    // fixture is maintained.
    //
    // **What this can and cannot assert, stated precisely.** The output file is a
    // flat list of names with no reply boundaries in it, so which reply carried a
    // given name is **not observable from it at all** -- that was measured by
    // instrumenting `resolve_directory`, not by reading this file. Asserting that
    // a residual name "came back" would also be vacuous: the pass-1 equality
    // above already pins every name, and `residual` is a subslice of the same
    // expectation.
    //
    // What is *not* vacuous is the encoder's own split. Both UTF-8 names and both
    // directory records -- the record shapes that differ from the control's flat
    // ASCII files, a directory record being 4 bytes shorter for want of
    // `ATTR_FILE_LINKCOUNT` -- must fall beyond reply 1, because being served
    // from the cache-hit path rather than the first `merged` call is the whole
    // reason they are in the tree. An edit to a name or to the ballast count that
    // slid them onto reply 1 would leave every other assertion here passing while
    // quietly ending that coverage.
    let residual = &expected[consumed..];
    assert!(
        residual.len() > 1,
        "the model puts only {} entry on the second reply, which is too thin to \
         carry the record shapes this case exists to exercise",
        residual.len()
    );
    for shape in PROJECT_CORE_DIRECTORIES
        .iter()
        .chain(PROJECT_CORE_UTF8_NAMES.iter())
    {
        assert!(
            residual.contains(&shape.as_bytes().to_vec()),
            "{shape:?} is one of the record shapes this case exists to serve from \
             the cached residual page, and the production encoder now packs it \
             into the first reply ({consumed} of {} entries), so that coverage is \
             gone",
            expected.len()
        );
    }

    // The descriptor number was reused, which is what made the cache key
    // collide. Precisely: this proves the allocator's free-slot state was
    // identical at the start of both passes. Combined with lowest-free
    // allocation -- a property of `allocate_descriptor`'s source, not of this
    // measurement -- `fts` received the same number both times.
    assert_eq!(
        passes[0].0, passes[1].0,
        "the two enumerations started from different descriptor numbers, so the \
         cache key never collided and the second pass proves nothing about \
         eviction"
    );

    // The host keeps none of it: not the listing the fixture wrote, and not the
    // tree it read.
    assert!(
        !destination.exists(),
        "the listing escaped to the host at {}",
        destination.display()
    );
    assert_project_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert!(
        journal_records_completion(&run),
        "the run's journal does not record completion"
    );
}

/// Probe F again, now across a paginated listing and a reused descriptor.
///
/// **What this adds over `mutation_probe_readdir_makes_the_listed_names_wrong`,
/// which is the only reason a second case for one probe is worth having.** That
/// one exercises a single reply of three short ASCII names. Nothing in it shows
/// that the *second* reply of an enumeration, or the *second* enumeration on a
/// reused descriptor, is produced by `AbiDirectoryEncoder::encode` at all rather
/// than fabricated somewhere else -- the residual page is served from a cached
/// entry list, and a reader is entitled to ask whether that path re-encodes.
/// Under this probe it must, in all four places, or the names come back right.
///
/// It follows the sibling's five-part shape, in **bytes**: the probe reverses
/// each name bytewise, and a reversed multibyte UTF-8 name is not valid UTF-8,
/// so `listed_names` would panic inside the helper rather than assert. That is
/// what `listed_lines` exists for.
#[test]
fn mutation_probe_readdir_corrupts_a_paginated_listing_across_a_descriptor_reuse() {
    if declared_probe().as_deref() != Some("readdir") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=readdir with a binary built with \
                   --features mutation-probe-readdir"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let (run, destination) = project_listing_run(scratch.path(), &host, port);
    // Positive half: the probe breaks the names and nothing else. None of this
    // tree's names is a palindrome -- the ballast names end in a run of `p` and
    // begin `ballast-`, and no core name reads the same backwards -- so a
    // reversal is always observable.
    assert_eq!(
        run.status,
        Some(0),
        "the probe was meant to corrupt names, not to break the run:\n{}",
        run.stderr
    );
    let passes = project_passes(&listed_lines(&host, port, &run, &destination));
    let expected = project_tree_names();

    // Positive: the counts are untouched, on both pages of both passes. A probe
    // that changed how many entries were reported would not be isolated to the
    // encoded names.
    assert_eq!(
        passes[0].1.len(),
        expected.len(),
        "the probe changed how many entries the first enumeration reported"
    );
    assert_eq!(
        passes[1].1.len(),
        expected.len(),
        "the probe changed how many entries the second enumeration reported"
    );

    // Positive: every name is a byte reversal of a real one, so what came back
    // is a permutation of the real reply and not some other failure's output.
    // Nothing upstream of the encoding can satisfy this and still get the names
    // wrong: a broken open, a refused `getattrlistbulk`, a dead `fchdir` or an
    // unrouted `close` all fail to produce the file at all.
    for pass in [&passes[0].1, &passes[1].1] {
        for name in pass {
            let restored: Vec<u8> = name.iter().rev().copied().collect();
            assert!(
                expected.contains(&restored),
                "{:?} is not a byte reversal of any real entry, so something \
                 other than the probe changed the reply",
                String::from_utf8_lossy(name)
            );
        }
    }

    // Positive: the descriptor was still reused, so the corruption is being
    // observed on the same key collision the unmutated case establishes rather
    // than on a different one.
    assert_eq!(
        passes[0].0, passes[1].0,
        "the two enumerations started from different descriptor numbers"
    );

    // Negative half, and the whole point: the names are wrong -- in the first
    // reply, in the cached residual page, and after the reuse.
    assert_ne!(
        passes[0].1, expected,
        "breaking the encoded names did not change what the first enumeration \
         reads back, so this proof never depended on the directory encoding"
    );
    assert_ne!(
        passes[1].1, expected,
        "breaking the encoded names did not change what the second enumeration \
         reads back, so the post-reuse reply is not encoder-produced"
    );

    assert!(!destination.exists());
    assert_project_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
}

/// Probe G -- the residual-page cache is never evicted on `close`.
///
/// **The probe that makes the eviction a live mutation instead of a historical
/// counterfactual.** The eviction is live on master and nothing exercised it,
/// so without this probe the arc's own second pass would be the only thing
/// asserting it -- and a test whose subject is never broken on purpose is a
/// test nobody has checked. It deletes exactly the `retain` in `Engine::commit`
/// and nothing else, so the insert still happens, the `close` is still routed
/// and journalled, and the tracee still sees success.
///
/// **The discriminator cannot be an exit code, and that is the point.** The
/// behaviour it restores leaves the tracee on *exit 0* -- the first
/// enumeration's names, then nothing. A completed enumeration leaves the cache
/// entry holding an **empty remainder**, `resolve_directory` prefers that cache
/// over `merged`, and an empty `getattrlistbulk` reply means end-of-directory --
/// so `fts` stops, the fixture writes what it has, and the run completes
/// normally. So this asserts on the second enumeration's *names and bytes*: it
/// must come back **empty** where the unmutated run reports all 239.
///
/// The positive half is load-bearing for the reason probe D's doc records -- a
/// probe that passes for a cause outside its own mutation certifies exactly what
/// it cannot detect. So the run must still exit 0, the *first* pass must still
/// report the full tree byte for byte, and the descriptor must still have been
/// reused. Those three together exclude every failure that is not this
/// mutation: a broken open, a refused directory read or a dead `fchdir` would
/// cost pass 1 its names, and a different descriptor number would mean pass 2
/// read a fresh key rather than a surviving one.
///
/// **One precondition this case relies on and does not assert.** The signature
/// it checks -- exit 0, pass 1 full, descriptor reused, pass 2 empty -- is
/// *also* exactly what a routed `stat` refused `ENOTSUP` produces: `fts` stats a
/// root before walking it, gets `FTS_NS`, and reports nothing while still
/// exiting 0 (measured; see `project_listing_run`'s doc and
/// `engine.rs:3012-3021`). That path is unreachable here only because the
/// fixture writes nothing into the enumerated directory, so the directory is
/// never materialised into the shadow. An edit that reintroduces such a write --
/// including moving the output file out of the workspace root and into the
/// enumerated directory -- would leave this probe **passing for the wrong
/// reason**, which is the one failure mode a mutation probe must not have.
/// Deliberately a note and not an assertion: distinguishing the two causes needs
/// reply-level observability the output file does not carry, and the non-vacuity
/// this probe does rest on is the ON/OFF pair, which is checked by running the
/// unmutated case against both feature states.
#[test]
fn mutation_probe_dircache_lets_a_closed_descriptors_page_outlive_it() {
    if declared_probe().as_deref() != Some("dircache") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=dircache with a binary built with \
                   --features mutation-probe-dircache"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let (run, destination) = project_listing_run(scratch.path(), &host, port);
    // Positive half: the probe breaks the second enumeration and nothing else.
    assert_eq!(
        run.status,
        Some(0),
        "the probe was meant to strand a cached page, not to break the run:\n{}",
        run.stderr
    );
    let passes = project_passes(&listed_lines(&host, port, &run, &destination));
    let expected = project_tree_names();

    // Positive: pass 1 is untouched, byte for byte. The mutation is on `close`,
    // so the first enumeration cannot be affected by it -- and if it were, the
    // negative half below would be satisfiable by a plain broken listing.
    assert_eq!(
        passes[0].1, expected,
        "the probe changed the first enumeration, so it is not isolated to the \
         eviction and the negative half proves nothing"
    );

    // Positive: the descriptor number was still reused, so pass 2 really did
    // reproduce pass 1's cache key. Without this the absence below could just
    // be a fresh key answering from a different entry.
    assert_eq!(
        passes[0].0, passes[1].0,
        "the two enumerations started from different descriptor numbers, so pass \
         2 did not read the page this probe stranded"
    );

    // Negative half, on names and bytes: the second enumeration did not re-read
    // the directory, because it was answered from the page the closed descriptor
    // left behind.
    assert_ne!(
        passes[1].1, expected,
        "the second enumeration still reported the tree with the eviction \
         removed, so this proof never depended on the eviction at all"
    );
    // And specifically the shape the stranded page produces: a completed
    // enumeration's remainder is empty, so pass 2 reports nothing at all. This
    // is the bytes half of the assertion -- not "different names" but "no
    // names", which no other probe in this file can produce.
    assert!(
        passes[1].1.is_empty(),
        "the stranded page should have answered end-of-directory, but the second \
         enumeration reported {} names: {:?}",
        passes[1].1.len(),
        passes[1]
            .1
            .iter()
            .take(4)
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .collect::<Vec<_>>()
    );

    assert!(!destination.exists());
    assert_project_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
}

/// Probe C -- `fstat` on a virtual descriptor answers `EBADF`.
///
/// Its discriminator is a *pair*, and no other probe here can produce it:
/// `touch <absent>` exits nonzero **and the empty file is still in the export**.
/// The creation never depended on the reply; only the honest exit code did.
#[test]
fn mutation_probe_fstat_makes_touch_fail_while_still_creating_the_file() {
    if declared_probe().as_deref() != Some("fstat") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=fstat with a binary built with \
                   --features mutation-probe-fstat"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let (run, operand) = utility_run(scratch.path(), &host, port, 0, "/usr/bin/touch", "foo");
    assert_ne!(
        run.status,
        Some(0),
        "breaking fstat routing did not make touch fail:\n{}",
        run.stderr
    );
    let stored = read_through_client(host.as_str(), port, &utility_shadow(&run, &operand))
        .expect("the probe breaks the fstat reply, not the create");
    assert!(
        stored.is_empty(),
        "the probe changed what reached the store, so it is not isolated to the \
         fstat reply: {} bytes",
        stored.len()
    );
    assert!(!operand.exists());
    assert_host_write_root_empty(&run);
}

/// Probe D -- the `mkdir`(136) decode arm is removed.
///
/// Its negative half is that the directory exists **nowhere**: not on the host,
/// and not in the export. With the arm gone, 136 reaches the decoder's
/// "unclassified Darwin syscall" refusal, which `syscall_entry` propagates and
/// which stops the run -- so nothing is ever captured. (That is *not* the
/// pre-#114 `RefusedByEnforcement` behaviour, and this doc used to say it was:
/// before the arm existed, 136 was not breakpointed at all, so it never reached
/// the decoder. The probe creates a third state.)
///
/// **The positive half is load-bearing and was added in round 1.** With only
/// the negative assertions, this case passed against a tree whose *second*
/// admission gate never learned 136/189/339/524: `/bin/mkdir` died before
/// `main` on `intercepted raw syscall 339`, which satisfies "exits nonzero" and
/// "nothing anywhere" without saying a word about the decode arm. A probe that
/// passes for a cause outside its own mutation certifies exactly what it cannot
/// detect, which inverts the discipline the probes exist for. So this case now
/// also requires `touch <absent>` to still exit 0 with its empty file in the
/// export, in the same probe binary — which no common cause upstream of the
/// decode arm can satisfy. Probes C and E already had such a half; D did not,
/// and it was the only one that could pass vacuously.
#[test]
fn mutation_probe_mkdir_makes_the_directory_appear_nowhere() {
    if declared_probe().as_deref() != Some("mkdir") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=mkdir with umbra-platform-macos built \
                   with --features mutation-probe-mkdir"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let (run, operand) = utility_run(scratch.path(), &host, port, 0, "/bin/mkdir", "bar");
    assert_ne!(
        run.status,
        Some(0),
        "removing the mkdir decode arm did not make mkdir fail:\n{}",
        run.stderr
    );
    assert!(
        attributes_through_client(&host, port, &utility_shadow(&run, &operand)).is_none(),
        "a refused mkdir was captured in the export"
    );
    assert!(!operand.exists(), "a refused mkdir reached the host");
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);

    // The positive half. Everything above is satisfied by any failure that
    // stops `/bin/mkdir` for any reason; this is the assertion that is not.
    let (touched, file) = utility_run(scratch.path(), &host, port, 1, "/usr/bin/touch", "foo");
    assert_eq!(
        touched.status,
        Some(0),
        "the probe broke more than the mkdir decode arm, so this case proves \
         nothing about it:\n{}",
        touched.stderr
    );
    let stored = read_through_client(host.as_str(), port, &utility_shadow(&touched, &file))
        .expect("the create path is untouched by this probe");
    assert!(stored.is_empty());
}

/// Probe E -- `setattrlistat`(524) is refused at the decode.
///
/// Its discriminator is the pair no other probe reproduces: `touch <existing>`
/// fails while `touch <absent>` still succeeds and still leaves its empty file
/// in the export, because the create path never reaches this syscall at all.
/// Both halves are asserted here rather than one, so a probe that broke `touch`
/// outright could not satisfy it.
///
/// **How it fails is not how an unrouted `setattrlistat` failed**, and the
/// assertion is written for what the probe does rather than for what it might
/// be imagined to restore. Refusing at the decode stops the *run*: measured on
/// `--local-dev`, the mutated binary emits `UnsupportedCapability during macos:
/// mutation probe: setattrlistat is refused` with no tracee message and no
/// child status, where the unmutated one answers the tracee `Operation not
/// supported` and finishes. `assert_ne!(status, Some(0))` covers both, which is
/// why it is written that way and not against a child exit code.
#[test]
fn mutation_probe_setattrlistat_makes_touch_on_an_existing_file_fail() {
    if declared_probe().as_deref() != Some("setattrlistat") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=setattrlistat with umbra-platform-macos \
                   built with --features mutation-probe-setattrlistat"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let (existing, _) = utility_run(scratch.path(), &host, port, 0, "/usr/bin/touch", "seed.txt");
    assert_ne!(
        existing.status,
        Some(0),
        "refusing setattrlistat did not make touch-on-existing fail:\n{}",
        existing.stderr
    );
    assert_workspace_pristine(&existing);
    assert_host_write_root_empty(&existing);

    let (absent, operand) = utility_run(scratch.path(), &host, port, 1, "/usr/bin/touch", "foo");
    assert_eq!(
        absent.status,
        Some(0),
        "the probe also broke touch's create path, so it is not isolated to \
         setattrlistat:\n{}",
        absent.stderr
    );
    let stored = read_through_client(host.as_str(), port, &utility_shadow(&absent, &operand))
        .expect("the create path is untouched by this probe");
    assert!(stored.is_empty());
}

// ---------------------------------------------------------------------------
// Codex slate rank 1 -- a small-file edit and read-back through `std::fs`'s own
// wrappers rather than through bare syscalls.
//
// Every fixture above this line issues `open`/`read`/`write`/`close` itself, so
// every transfer it makes is one it sized and looped by hand. The library
// wrappers codex's synchronous exec-server core is built from do neither: they
// take a capacity hint from a descriptor's metadata and they complete their own
// short I/O *inside std*, invisibly to the program. Whether they are routed,
// whether those internal loops finish, and whether the sizes they read back are
// exact is the gap these cases close.
//
// The four probe cases below reuse the four shipped probes -- `read`, `write`,
// `fstat`, `mkdir` -- and add no cargo feature, which is why
// `every_mutation_probe_is_wired_into_the_userspace_job` is byte-identical to
// what it was before this slice.
//
// **KNOWN COVERAGE LIMIT, AND IT FALLS ON THE HEADLINE LEG.** None of those four
// probes reaches leg vi, and since leg vi moved into its own case `big` that is
// now structural rather than incidental: the probe cases launch `edit`, which does
// not contain leg vi at all. Even within `edit` each probe breaks the earliest leg
// that uses its mechanism and the run stops there -- `read` and `fstat` in leg i,
// `write` in leg iii, `mkdir` in leg iv. So leg vi has **no mutation backstop**. Its assertions are
// positive-only: the stored size, the bytes at both chunk boundaries, and the two
// read wrappers agreeing. If routing for a multi-chunk transfer regressed in a way
// that still satisfied all three, nothing here would fail.
//
// This is **not** the claim that nothing above covers a multi-chunk transfer --
// the `bigio` control does, at the same size, and it is mutation-covered by the
// shipped `read` and `write` probes through the toy. What no probe reaches is
// this leg's own subject: that *std's* loops, the ones the program cannot see,
// finish such a transfer. `bigio` cannot stand in for that, because its loop is
// hand-written in the fixture and asserts its own shortness.
//
// That is a deliberate consequence of reusing the shipped probes rather than an
// oversight. A probe that stopped at leg vi would have to be a new cargo feature
// on a production crate, which is what the design gate refused: it would add a
// seventh probe, a seventh CI proof step, and a row in the wiring test above --
// whose byte-identity is the evidence that refusal was honoured. Recorded here so
// the gap is read off the file rather than rediscovered.
// ---------------------------------------------------------------------------

/// Bytes the Rust I/O fixture leaves behind, which must match the constants of
/// the same shape in `experiments/fixtures/umbra-userspace-rustio.rs`; nothing
/// but these assertions checks that they agree, exactly as `PAYLOAD` above is
/// the only thing pinning the toy's own message.
///
/// The fixture's `MODIFIED` has no constant here on purpose: leg v overwrites it
/// before the run ends, so it is never observable through the client and the
/// harness would be declaring a value it cannot check.
const RUSTIO_SHORT: &[u8] = b"short\n";
const RUSTIO_LEAF: &[u8] = b"leaf under a routed directory\n";

/// Leg vi's payload size, matching `BIG` in the fixture, which carries the full
/// reasoning. In short: it is the **smallest** size that crosses the backend's
/// 1 048 572-byte per-call bound more than once -- 8 bytes past two bounds -- and
/// leg vi moves it three times. Its historical sizing used the former default
/// session watchdog: 2 621 440 expired that watchdog with four competing CPU
/// workers on a ten-core host while this size did not. The registry's
/// `timeout_ms` bounds each IPC request, not the session. The platform lifetime
/// is now opt-in; this payload remains the same chunk-boundary oracle.
const RUSTIO_BIG: u64 = 2_097_152;

/// `LibnfsRawTransport`'s per-call bound, and therefore where leg vi's chunk
/// boundaries fall.
const RUSTIO_BOUND: u64 = 1_048_572;

/// Leg vi's payload byte at `index`, which must match `big_payload` in the
/// fixture.
///
/// The payload is position-dependent for one reason: a constant fill cannot tell
/// a correct read from one that returned the right *number* of bytes from the
/// wrong offset, and the offsets this suite asks about are the chunk boundaries,
/// where an offset error is exactly what a broken loop would produce.
fn rustio_big_byte(index: u64) -> u8 {
    (index as usize).wrapping_mul(31).wrapping_add(7) as u8
}

/// Eight payload bytes starting at `offset`, as the fixture would have written
/// them.
fn rustio_big_range(offset: u64) -> Vec<u8> {
    (offset..offset + 8).map(rustio_big_byte).collect()
}

/// The shadow components of one sibling of the run's destination.
///
/// The fixture derives `<path>.d/leaf.txt` and `<path>.big` from the one path the
/// harness gave it, so the harness derives the same names the same way rather
/// than hard-coding `out.txt`.
///
/// Shared with the edge fixture's four recoverable-error cases, which derive
/// their operands and their liveness sentinels the same way. The `rustio_`
/// prefix is where it was first needed, not a restriction on who may call it.
fn rustio_sibling(run: &Run, suffix: &[u8], leaf: Option<&[u8]>) -> Vec<Vec<u8>> {
    let mut components = shadow_path(run);
    components
        .last_mut()
        .expect("the destination has at least one component")
        .extend_from_slice(suffix);
    if let Some(leaf) = leaf {
        components.push(leaf.to_vec());
    }
    components
}

/// **The slate's own case: read an existing file with its metadata, write a
/// modified version, close, reopen and compare -- all of it through `std::fs`.**
///
/// Six legs across **two routed runs**. Case `edit` carries five of them and the
/// order inside it is load-bearing rather than incidental: legs i, ii, iii and v
/// act on `<path>` and leg iv on `<path>.d/leaf.txt`, so each of the four probe
/// cases below can point at an object an *earlier* leg already put in the export
/// as positive evidence that the run was alive when its own leg broke. Case `big`
/// carries leg vi by itself, because the watchdog is per session rather than per
/// call and leg vi is the leg that spends it; `RUSTIO_BIG` has the measurement
/// and states what the separation does and does not buy.
///
/// What this asserts that no case above it does:
///
/// * **A library wrapper's own completion loop finishes a routed transfer.**
///   `bigio` proves the backend answers a over-bound transfer short and that a
///   loop *the fixture wrote* finishes it. `write_all` and `default_read_to_end`
///   loop inside std where the program cannot see them, and leg vi's payload
///   crosses the bound twice so a loop that completes one remainder and stops is
///   caught.
/// * **A size taken from a descriptor is exact.** Nothing above compares
///   `fstat`'s `st_size` against what was written. Codex's read and write paths
///   both branch on `file.metadata()?`, so a routed `fstat` that answered a
///   plausible wrong size would satisfy every shipped case.
/// * **Truncation to a shorter non-empty length through a library wrapper.**
///   `trunc` pins 10 bytes to 2 by hand; leg v reaches the same arm through
///   `File::create` and requires both the exact new length and the absence of
///   the old tail.
/// * **`std::fs::read` and `File::read_to_end` agree.** They take different
///   routed paths -- only the second asks `stream_position()`, which is
///   served by public `lseek`. Compare the bytes to check both paths.
#[test]
fn a_rust_library_write_reopen_and_compare_crosses_the_std_fs_wrappers() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    // Keep leg vi's `big` case in its own run, preserving the measured fixture
    // arrangement. The historical default-watchdog sizing is recorded at
    // RUSTIO_BIG; registry timeout_ms is a per-request budget.
    //
    // **Separate scratch directories, deliberately.** `launch` derives
    // `workspace`, `state` and `registry.json` from `scratch`, and
    // `rust_fixture_binary` compiles the fixture to `scratch/<name>`. One shared
    // scratch would work -- shadows are keyed by run id and every per-run
    // assertion below is per-run -- but it would also rewrite the very executable
    // the first run just launched, which is the `ETXTBSY` class this repository
    // already had to remove from another test. Two directories cost one extra
    // `rustc` invocation locally, nothing at all in CI where `UMBRA_RUSTIO_PATH`
    // is set, and leave no question to answer.
    let scratch = tempfile::tempdir().unwrap();
    let big_scratch = tempfile::tempdir().unwrap();
    // Nothing is mounted, checked before and after for the reason every case
    // here checks it: a helpfully-mounted export would satisfy everything below
    // through the kernel client and nothing would say so. Both scratch roots are
    // covered, because both hold a run.
    let paths: Vec<&Path> = vec![scratch.path(), big_scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the runs");
    let run = routed_rust_io(scratch.path(), &host, port, "edit");
    let big_run = routed_rust_io(big_scratch.path(), &host, port, "big");
    assert_no_nfs_mount(&host, port, &paths, "after the runs");

    // 1. Each fixture's own verdict. Exit zero is every leg of that case
    //    agreeing, and each leg has its own exit code, so a nonzero status names
    //    the step that failed rather than the run.
    assert_eq!(
        run.child_exit(),
        0,
        "a std::fs edit/read-back round trip over the userspace client failed:\n{}",
        run.stderr
    );
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert_eq!(
        big_run.child_exit(),
        0,
        "the multi-chunk write and its two read-backs failed:\n{}",
        big_run.stderr
    );
    assert_eq!(big_run.status, Some(0), "{}", big_run.stderr);

    // 2. Legs ii, iii and v, out of band: the destination in the export holds
    //    exactly the shorter replacement. Its *size* is asserted beside its
    //    bytes because they are different claims -- the bytes could be right
    //    with a stale tail behind them, and `trunc` above cannot see that
    //    because it reads the whole object back in one 4 KiB `READ`.
    let destination = shadow_path(&run);
    assert_eq!(
        read_through_client(&host, port, &destination).as_deref(),
        Some(RUSTIO_SHORT),
        "the export does not hold the shorter replacement leg v wrote"
    );
    assert_eq!(
        stored_size_through_client(&host, port, &destination),
        Some(RUSTIO_SHORT.len() as u64),
        "the shorter replacement left the object's old length behind it"
    );

    // 3. Leg iv: a file named absolutely inside a directory the same `edit` run
    //    created, which is codex's `create_directory` then `write_file`
    //    sequence and which no case above performs.
    let leaf = rustio_sibling(&run, b".d", Some(b"leaf.txt"));
    assert_eq!(
        read_through_client(&host, port, &leaf).as_deref(),
        Some(RUSTIO_LEAF),
        "the export does not hold the file leg iv wrote under the directory the \
         same run made"
    );

    // 4. Leg vi, out of the **second** run. The size proves std's `write_all`
    //    finished a transfer that crossed the per-call bound twice; the ranged
    //    reads prove it finished it
    //    *in order*. Asked at both boundaries and at both ends, because a loop
    //    that completed one remainder and stopped, or one that repeated a chunk,
    //    would leave the right number of bytes with the wrong ones at a seam --
    //    which is invisible to a size and invisible to a constant fill.
    //
    //    **This payload is the same 2 MiB the `bigio` control uses, and the
    //    overlap is in the number only.** `bigio`'s loop is written in the
    //    fixture and asserts its own shortness, and its read-back is a size;
    //    here the loops are std's own and invisible to the program, the bytes are
    //    position-dependent so a seam can be probed, the boundaries are read back
    //    through the client from both sides, and the same object is read twice
    //    through two wrappers that take different routed paths. The size is
    //    where it is because a watchdog put it there (`RUSTIO_BIG`), not because
    //    2 MiB is the interesting quantity.
    let big = rustio_sibling(&big_run, b".big", None);
    assert_eq!(
        stored_size_through_client(&host, port, &big),
        Some(RUSTIO_BIG),
        "the export does not hold all {RUSTIO_BIG} bytes std's write_all was given \
         in one call"
    );
    // Both sides of both chunk boundaries, plus the start. At this payload
    // `2 * RUSTIO_BOUND` is also `RUSTIO_BIG - 8`, so the last probe covers the
    // final 8-byte chunk and the second boundary at once -- which is why the
    // list names it once rather than twice.
    for offset in [
        0,
        RUSTIO_BOUND - 8,
        RUSTIO_BOUND,
        2 * RUSTIO_BOUND - 8,
        2 * RUSTIO_BOUND,
    ] {
        assert_eq!(
            read_range_through_client(&host, port, &big, offset, 8),
            Some(rustio_big_range(offset)),
            "the eight bytes at offset {offset} are not the ones the fixture \
             wrote there, so the transfer landed out of order or short"
        );
    }

    // 5. None of it reached the host, for **either** run. Between them the two
    //    fixtures named four paths and created none of them here: each workspace
    //    still holds exactly its seed.
    for (label, each) in [("edit", &run), ("big", &big_run)] {
        assert!(
            !each.destination.exists(),
            "{label}: the host destination {} was created",
            each.destination.display()
        );
        assert_workspace_pristine(each);
        assert_host_write_root_empty(each);

        // 6. And each run is journalled complete rather than merely quiet.
        assert!(
            journal_records_completion(each),
            "{label}: no RunCompleted record in the run's journal"
        );
    }
}

/// Probe A against the Rust fixture -- a routed `read` hands back bytes that are
/// not what the store holds.
///
/// **The exit code is 93, not leg vi's 106, and the reason is the probe's own
/// shape rather than a choice.** The mutation XORs the first byte of *every*
/// routed read reply (`engine.rs:1896-1900`), so the first leg that reads is the
/// leg that breaks -- and that is leg i, which reads the seeded source and
/// compares it. Measured: `finished: Some(Code(93))`. No ordering of the legs
/// avoids this, because a mutation on a whole direction breaks the earliest user
/// of that direction by construction.
///
/// **The discriminating half, stated for exactly what it supports and no more.**
/// Because the run stops in leg i, there is no later object in the export to
/// point at, so this case cannot use the surviving-object discriminator the
/// `mkdir` case below uses. What it has instead is the *code*, and what the code
/// rules out is narrower than "the read direction":
///
/// * 93 is reached only after `File::open` answered -- otherwise 91 -- and only
///   after the descriptor's own `metadata()` answered for a regular file --
///   otherwise 92. The `fstat` case below measures 92 on this same fixture, so
///   that second exclusion is observed rather than argued.
/// * 93 covers **two** arms of leg i and does not separate them: `read_to_end`
///   returning `Err`, and bytes that are not the seed. On the first arm the
///   length comparison is never reached, so 93 does **not** imply that the
///   descriptor's reported length agreed with the bytes -- only the second arm
///   establishes that, because a disagreement there returns 92.
/// * So what this case establishes is narrower than "the read direction": the
///   routed open and the routed fd metadata both answered, and the routed read
///   still did not deliver the seed. It does not, on its own, prove the bytes
///   were corrupted rather than the call refused.
///
/// That the shipped mutation corrupts bytes while leaving the count and the
/// mechanism alone is a property of the probe's own code
/// (`engine.rs:1896-1900`), not something this assertion establishes.
#[test]
fn mutation_probe_read_makes_the_rust_wrapper_read_back_reject() {
    if declared_probe().as_deref() != Some("read") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=read with a binary built with \
                   --features mutation-probe-read"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_rust_io(scratch.path(), &host, port, "edit");

    assert_eq!(
        run.child_exit(),
        93,
        "breaking read routing did not make the library read-back reject the \
         bytes:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );
    // The failure belongs to the call, not to the run.
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    // Leg i rejected before leg ii ever wrote, so the destination is not in the
    // export at all. Asserted rather than assumed: if it *were* there, this
    // probe would have let a write through and the exit code would be describing
    // something other than the read direction.
    assert!(
        read_through_client(&host, port, &shadow_path(&run)).is_none(),
        "the run wrote the destination before rejecting its own source read, so \
         exit 93 is not describing leg i"
    );
    assert!(!run.destination.exists());
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
}

/// Probe B against the Rust fixture -- a routed `write` reports success and
/// stores nothing, and the library's own reopen catches it by *size*.
///
/// **The exit code is 97, not leg vi's 105.** The mutation drops the storage
/// writes while keeping the success `resolve` planned (`engine.rs:3775-3776`), so
/// the tracee is told its write landed and the first leg that reads back is the
/// leg that notices. That is leg iii, whose size check runs before its byte
/// check precisely so this has one code rather than two. Measured:
/// `finished: Some(Code(97))`.
///
/// **This is the case that pins `fstat`'s size against what was written**, which
/// nothing in this file did before: `EmptyFile` proves `touch` can report
/// honestly, and no other case compares a descriptor's `st_size` to a byte count
/// it chose. Codex's read and write paths both branch on `file.metadata()?`
/// (`no_follow/unix.rs:107`, `:135`), so a routed `fstat` answering a plausible
/// wrong size is exactly the defect this catches.
///
/// **The discriminating half** is the pair the shipped `write` probe uses and no
/// read fault can reproduce: the object in the export is absent or empty. And
/// unlike the read case above, this one also carries a genuine positive -- exit
/// 97 rather than 93 means leg i read the seed back correctly through the same
/// routing in the same run, so the read direction is intact and only the write
/// direction is not.
#[test]
fn mutation_probe_write_makes_the_rust_reopen_disagree_on_size() {
    if declared_probe().as_deref() != Some("write") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=write with a binary built with \
                   --features mutation-probe-write"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_rust_io(scratch.path(), &host, port, "edit");

    assert_eq!(
        run.child_exit(),
        97,
        "breaking write routing did not make the library's reopen disagree about \
         the size:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );
    // The discriminator. A wrong size alone could be explained by a broken
    // `fstat`; an object in the export that is absent or empty could not, and the
    // case above measures 92 for a broken `fstat` rather than 97.
    match read_through_client(&host, port, &shadow_path(&run)) {
        None => {}
        Some(stored) => assert!(
            stored.is_empty(),
            "the write probe left {} bytes in the export, so the run's own \
             size complaint is not about a write that vanished",
            stored.len()
        ),
    }
    assert!(!run.destination.exists());
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
}

/// Probe C against the Rust fixture -- `fstat` on a virtual descriptor answers
/// `EBADF`, and the leg that notices is the one codex actually wrote.
///
/// **This is the highest-value probe here and it took reading std to place.**
/// `std::fs::read` asks for its capacity hint with `.ok()`
/// (`library/std/src/fs.rs:343`), so a routed `fstat` answering EBADF costs it a
/// hint and changes nothing observable -- the read still completes by probing. A
/// fixture built only out of `fs::read` would pass this probe while proving
/// nothing about `fstat` at all, which is the #134 failure shape exactly. The leg
/// that does break is the one that propagates, `file.metadata()?.is_file()`
/// (`no_follow/unix.rs:107`), which is why `descriptor_length` in the fixture
/// returns `None` on `Err` instead of defaulting. Measured:
/// `finished: Some(Code(92))`.
///
/// **The discriminating half**: 92 rather than 91 means the routed `open` of the
/// base object answered in this same run, so the mutation is isolated to the
/// descriptor's metadata reply -- the same "this breaks the reply and nothing
/// else" claim the shipped `touch` case makes, asserted here against a library
/// wrapper instead of an Apple binary.
#[test]
fn mutation_probe_fstat_makes_the_rust_metadata_check_fail() {
    if declared_probe().as_deref() != Some("fstat") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=fstat with a binary built with \
                   --features mutation-probe-fstat"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_rust_io(scratch.path(), &host, port, "edit");

    assert_eq!(
        run.child_exit(),
        92,
        "breaking fstat routing did not make the propagating metadata check \
         fail:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    // Nothing was written: the metadata check is the first thing leg i does after
    // the open, so a destination in the export would mean the run got further
    // than exit 92 claims.
    assert!(
        read_through_client(&host, port, &shadow_path(&run)).is_none(),
        "the run reached its write legs, so exit 92 is not describing leg i's \
         metadata check"
    );
    assert!(!run.destination.exists());
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
}

/// Probe D against the Rust fixture -- the `mkdir`(136) decode arm is removed and
/// `std::fs::create_dir` reaches nothing.
///
/// **There is no child exit code to assert, and that is measured rather than
/// assumed.** With the arm gone, 136 reaches the decoder's "unclassified Darwin
/// syscall" refusal, which `syscall_entry` propagates and which stops the *run*:
/// measured, umbra emits `UnsupportedCapability during macos: unclassified
/// Darwin syscall 136` with no status line at all, so `child_exit()` would find
/// nothing to parse. This case therefore asserts `status != Some(0)`, exactly as
/// the shipped `/bin/mkdir` case does and for the same reason.
///
/// **This is the one case here whose discriminator is a surviving object, and it
/// is the strongest of the four.** Legs i, ii, iii and v all complete before leg
/// iv is reached -- that is what the fixture's execution order is *for* -- so the
/// destination is in the export holding the shorter replacement, byte for byte,
/// while the directory and the file under it exist nowhere. No common cause
/// upstream of the decode arm satisfies that pair: a broken open, a broken read,
/// a broken write or a broken `fstat` each stop the fixture in leg i or leg iii
/// with a child exit code, which is a state this case would reject.
#[test]
fn mutation_probe_mkdir_makes_the_rust_new_file_appear_nowhere() {
    if declared_probe().as_deref() != Some("mkdir") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=mkdir with umbra-platform-macos built \
                   with --features mutation-probe-mkdir"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_rust_io(scratch.path(), &host, port, "edit");

    assert_ne!(
        run.status,
        Some(0),
        "removing the mkdir decode arm did not stop the run:\n{}",
        run.stderr
    );
    // The negative half: neither the directory nor the file the fixture would
    // have put inside it is anywhere.
    let leaf = rustio_sibling(&run, b".d", Some(b"leaf.txt"));
    assert!(
        attributes_through_client(&host, port, &leaf).is_none(),
        "a refused mkdir still captured the file underneath it"
    );
    assert!(
        attributes_through_client(&host, port, &rustio_sibling(&run, b".d", None)).is_none(),
        "a refused mkdir was captured in the export"
    );
    assert!(
        !run.destination.exists(),
        "the run reached the host destination"
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);

    // The positive half, and everything above is satisfiable by any failure that
    // stops the run early -- this is the assertion that is not. The destination
    // carries leg v's shorter replacement, so the routed open, write, close,
    // reopen, `fstat` and truncate all worked in this same mutated binary and
    // only the directory leg broke.
    assert_eq!(
        read_through_client(&host, port, &shadow_path(&run)).as_deref(),
        Some(RUSTIO_SHORT),
        "the destination the legs before mkdir wrote is not in the export with \
         its bytes, so this case proves nothing about the mkdir decode arm"
    );
}

/// The buffered-output positive control: bare `write(2)` on a routed
/// descriptor, from the executable's own call site.
///
/// **This case is what makes the two #127 characterizations below worth
/// anything.** They assert `Some(vec![])` -- an object that exists in the
/// export and holds no bytes -- and a `read_through_client` that always
/// returned an empty vector would satisfy them while measuring nothing. This
/// case puts the same call, against the same export, in the same slice, and
/// requires the full payload and its exact size back. That pairing is the
/// non-vacuity argument for cases 2 and 3; no shipped mutation probe supplies
/// one, because #127 already produces the `write` probe's effect on those two
/// shapes.
///
/// It is also the half of the comparison that localises the defect. The same
/// bytes, the same destination, the same run shape -- the only difference is
/// whether the final `write` instruction lives in the executable or inside the
/// dyld shared cache. Measured: `finished: Some(Code(0))` and 20 bytes.
#[test]
fn a_raw_write_to_a_routed_descriptor_persists_every_byte() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    // Nothing is mounted, before and after, for the reason every case here
    // checks it: a helpfully-mounted export would satisfy the read-back through
    // the kernel client and nothing below would say so.
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_stdio(scratch.path(), &host, port, "raw");
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_eq!(
        run.child_exit(),
        0,
        "the raw write did not report success:\n{}",
        run.stderr
    );
    assert_eq!(run.status, Some(0), "umbra run failed:\n{}", run.stderr);

    let components = shadow_path(&run);
    let stored = read_through_client(&host, port, &components)
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored, PAYLOAD,
        "the export does not hold the bytes the raw case wrote"
    );
    // The size attribute as well as the bytes: `read_through_client` caps its
    // READ, so a longer object that happened to start with the payload would
    // satisfy the comparison above on its own.
    assert_eq!(
        stored_size_through_client(&host, port, &components),
        Some(PAYLOAD.len() as u64),
        "the export's size attribute disagrees with the bytes the raw case wrote"
    );

    assert!(
        !run.destination.exists(),
        "the host destination {} was created",
        run.destination.display()
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert!(
        journal_records_completion(&run),
        "no RunCompleted record in the run's journal"
    );
}

/// **Characterization of [#127](https://github.com/invakid404/umbra/issues/127),
/// not a passing behaviour.** Buffered stdio output to a routed descriptor
/// persists nothing, and this is the shape in which the program is at least
/// told.
///
/// What is asserted is today's wrong answer, stated positively: exit 126, and
/// an object in the export that **exists** and holds **zero** bytes. The fix to
/// #127 will make this case red, and that is intended -- when it goes red, the
/// assertions to change are the exit code (to 0) and the byte comparison (to
/// `PAYLOAD`, as in the raw case above). Do not reach for `#[ignore]` instead:
/// no step of this job passes `--include-ignored`, so an ignored case reports
/// green without running.
///
/// **Why 126 and not some other arm.** The fixture gives `fflush` and `fclose`
/// separate exit codes precisely so the status says which one reported first.
/// Measured: `fflush` returns -1 with `errno` EBADF and `ferror` already set,
/// so `fclose`'s own code (129) is never reached. The chain underneath is
/// `__sflush` -> `_swrite` -> `__swrite` -> `__write_nocancel`(397), which is in
/// neither `abi::TRACED_STUBS` nor anything `DYLD_INTERPOSE` can rebind. Public
/// `write`(4) is never entered on this path, whatever #127's own text says, so
/// routing `write` alone would leave this case unchanged.
///
/// **Why the object is not simply missing.** `fopen`'s `__open_nocancel`(398)
/// and `fclose`'s `__close_nocancel`(399) *are* breakpointed, so creation and
/// release route normally. Only the bytes are lost. `read_through_client`
/// distinguishes the two outcomes -- `None` for an absent name, `Some(vec![])`
/// for an empty object -- and this case needs the second, because an absent
/// object would be a different and much louder defect.
#[test]
fn a_checked_buffered_write_to_a_routed_descriptor_fails_observably_127() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_stdio(scratch.path(), &host, port, "checked");
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_eq!(
        run.child_exit(),
        126,
        "the checked buffered write did not fail at the flush arm; #127 may be \
         fixed, in which case this characterization is the thing to update:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported a failed run as success"
    );

    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists even though no byte of the payload reached it");
    assert!(
        stored.is_empty(),
        "the export holds {} bytes, so buffered stdio output now reaches a \
         routed descriptor and this characterization of #127 is stale",
        stored.len()
    );

    assert!(
        !run.destination.exists(),
        "the host destination {} was created",
        run.destination.display()
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    // The run itself completed normally. The tracee failed; the supervisor did
    // not, and a case that could not tell those apart would not be measuring
    // #127.
    assert!(
        journal_records_completion(&run),
        "no RunCompleted record in the run's journal"
    );
}

/// **Characterization of [#127](https://github.com/invakid404/umbra/issues/127)
/// in its silent shape -- the one this slice exists for.** The same buffered
/// write as above, with `fclose`'s result discarded, which is what a great many
/// programs do. The process exits **0**, umbra reports success, and the export
/// holds an object that exists with **zero bytes** in it. Nothing anywhere
/// reports a problem.
///
/// **The two assertions have to be made together or the case is worthless.**
/// Exit 0 alone is what a correct run looks like. An empty object alone could be
/// a run that died. Exit 0 *and* an empty object is the wrong answer that looks
/// like a right one, and it is the only combination that distinguishes this
/// defect from both of its neighbours.
///
/// **Why the payload has to stay small, which is a constraint on `PAYLOAD` and
/// not on this case.** stdio sizes its buffer from the descriptor's
/// `st_blksize`, which this backend reports as 4096. Measured sweep: at 4095
/// bytes `fprintf` returns the full count with `ferror` clear, and the export
/// holds nothing -- silent. At 4096 the buffer spills during the `fprintf`
/// itself, which returns -1, and the fixture exits 125 instead: the defect stops
/// being silent and this case stops testing it.
///
/// The fix to #127 turns this case red, on purpose. When it does, the assertion
/// to change is the byte comparison -- to `PAYLOAD` -- while the exit code stays
/// 0. As rank 4 of the slate puts it: do not label a current defect acceptable
/// permanent behaviour just to get a green test. This case is green because it
/// asserts the defect, and it is the reason the defect cannot now change shape
/// unnoticed.
#[test]
fn a_buffered_write_whose_fclose_is_ignored_exits_zero_with_an_empty_object_127() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_stdio(scratch.path(), &host, port, "ignored");
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    // Half one: everything the program and the supervisor can see says success.
    assert_eq!(
        run.child_exit(),
        0,
        "the ignored-fclose case did not exit zero, so it is no longer the \
         silent shape of #127:\n{}",
        run.stderr
    );
    assert_eq!(
        run.status,
        Some(0),
        "umbra run failed, which is a different defect from the silent one this \
         case characterizes:\n{}",
        run.stderr
    );

    // Half two: and the file is empty. The export is the only place this is
    // visible, which is exactly why "inspect it independently through the NFS
    // client" is a requirement of the experiment and not decoration.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export, empty, rather than being absent");
    assert!(
        stored.is_empty(),
        "the export holds {} bytes, so buffered stdio output now persists and \
         this characterization of #127 is stale",
        stored.len()
    );

    assert!(
        !run.destination.exists(),
        "the host destination {} was created",
        run.destination.display()
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert!(
        journal_records_completion(&run),
        "no RunCompleted record in the run's journal"
    );
}

/// The control that **passes**: a Rust `BufWriter` with an explicit, checked
/// flush persists every byte over the same routed destination the stdio cases
/// lose theirs on.
///
/// **This is the case that says what #127 is actually about.** Buffering is not
/// the fault line. `std`'s final `write` is compiled into the executable, which
/// puts it at exactly the call sites `DYLD_INTERPOSE` rebinds, so a buffered
/// Rust write routes and lands. C stdio's is inside the dyld shared cache, where
/// interposition cannot reach and no `TRACED_STUBS` row covers it. Without this
/// case, #127 reads as "buffered writes are broken" and the next person to work
/// on it looks in the wrong place.
///
/// So this is a control and not a second defect case: it exits 0 with all 20
/// bytes in the export on master, and if it ever goes red that is a regression
/// in routing rather than a known-unfixed shape.
///
/// Measured: `finished: Some(Code(0))`, 20 bytes. The fixture's own header
/// records the second case that was measured and then deliberately left out --
/// `BufWriter` + `drop` lands the same bytes here and the same zero bytes under
/// the `write` probe, so it could never fail differently from this one.
#[test]
fn a_rust_bufwriter_with_an_explicit_flush_persists_every_byte() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let paths: Vec<&Path> = vec![scratch.path()];
    assert_no_nfs_mount(&host, port, &paths, "before the run");
    let run = routed_buffered(scratch.path(), &host, port);
    assert_no_nfs_mount(&host, port, &paths, "after the run");

    assert_eq!(
        run.child_exit(),
        0,
        "the BufWriter control failed; 113 is its explicit flush, which is the \
         arm C stdio fails on:\n{}",
        run.stderr
    );
    assert_eq!(run.status, Some(0), "umbra run failed:\n{}", run.stderr);

    let components = shadow_path(&run);
    let stored = read_through_client(&host, port, &components)
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored, PAYLOAD,
        "the export does not hold the bytes the BufWriter flushed"
    );
    assert_eq!(
        stored_size_through_client(&host, port, &components),
        Some(PAYLOAD.len() as u64),
        "the export's size attribute disagrees with the bytes the BufWriter flushed"
    );

    assert!(
        !run.destination.exists(),
        "the host destination {} was created",
        run.destination.display()
    );
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert!(
        journal_records_completion(&run),
        "no RunCompleted record in the run's journal"
    );
}

/// Probe B against both writers that are supposed to work -- and the reason the
/// two cases that *do* work are not asserting their exit codes alone.
///
/// **The discriminator is the byte count, and nothing else.** Under
/// `mutation-probe-write` the overlay drops the bytes and still reports the
/// success the transaction planned, so the tracee is told its write landed.
/// Measured, both writers, both worlds: exit **0** with no probe and exit **0**
/// under the probe, while the export goes from the full payload to empty. A
/// case resting on the exit code would therefore pass in both worlds and mean
/// nothing; the two cases above rest on the bytes, and this is the measurement
/// that proves they had to.
///
/// **Why this probe and no new one.** `write` is shipped, and a new probe is not
/// a local edit: it needs a cargo feature on a production crate, a `#[cfg]` in
/// production source, a ninth proof step in `ci.yml` and a row in
/// `every_mutation_probe_is_wired_into_the_userspace_job`. Reusing `write` costs
/// none of that.
///
/// **And it is honestly vacuous on the two stdio cases, which is why they are
/// not here.** #127 already produces this probe's exact effect on them -- exit
/// code unchanged, zero bytes -- so a probe case over `checked` or `ignored`
/// would assert the same state in both worlds. Their non-vacuity comes from
/// pairing with the raw control instead, which is what
/// `a_raw_write_to_a_routed_descriptor_persists_every_byte` is for.
#[test]
fn mutation_probe_write_empties_both_routed_writers_while_leaving_their_exit_codes_zero() {
    if declared_probe().as_deref() != Some("write") {
        eprintln!(
            "SKIP: set UMBRA_MUTATION_PROBE=write with a binary built with \
                   --features mutation-probe-write"
        );
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    // **Two runs, and two scratch directories.** `launch` derives `workspace`,
    // `state` and `registry.json` from `scratch`, and the fixture helpers
    // compile into `scratch/<name>`. One shared scratch would also work here --
    // the two fixtures have different basenames and every assertion below is
    // per-run -- but it would rewrite files beside an executable a previous run
    // just launched, which is the `ETXTBSY` class this repository already had to
    // remove from another test. Two directories cost one extra compile locally
    // and nothing at all in CI, where both `UMBRA_*_PATH` variables are set.
    let raw_scratch = tempfile::tempdir().unwrap();
    let buffered_scratch = tempfile::tempdir().unwrap();
    let raw = routed_stdio(raw_scratch.path(), &host, port, "raw");
    let buffered = routed_buffered(buffered_scratch.path(), &host, port);

    for (run, writer) in [
        (&raw, "the raw write(2)"),
        (&buffered, "the Rust BufWriter"),
    ] {
        // The half that must *not* move. This is the whole claim: breaking write
        // routing is invisible in the status.
        assert_eq!(
            run.child_exit(),
            0,
            "{writer} noticed the dropped bytes in its own exit code, so this \
             probe is no longer the silent one this case rests on:\n{}",
            run.stderr
        );
        assert_eq!(
            run.status,
            Some(0),
            "umbra reported {writer}'s run as failed under the write probe:\n{}",
            run.stderr
        );

        // The half that must: the object **exists** and holds **nothing**.
        //
        // Both halves are required, and requiring the first is the point.
        // Measured: this probe drops the bytes inside the write path and does
        // not touch the `open(O_CREAT)` that created the object, so under the
        // probe both writers leave an object that is *present* and empty --
        // never absent. An assertion that also accepted absence would admit a
        // state no measurement has produced, and would stop discriminating a
        // probe that silently stopped creating objects at all, or a read-back
        // that never works.
        //
        // **This diverges from the two shipped `write`-probe cases on purpose**,
        // and the divergence is not an oversight.
        // `mutation_probe_write_makes_the_read_back_come_up_short` and
        // `mutation_probe_write_makes_the_rust_reopen_disagree_on_size` both
        // still tolerate absence: they predate the measurement above, and
        // tightening them would edit shipped controls that other proofs rest
        // on, which this slice does not do. So the looser form stays where it
        // is and the tighter form is used here, where the measurement is in
        // hand.
        let Some(stored) = read_through_client(&host, port, &shadow_path(run)) else {
            panic!(
                "the export holds no object at all for {writer}; the write probe \
                 drops bytes but leaves the object the O_CREAT open made, so an \
                 absent name means something other than this probe emptied it"
            )
        };
        assert!(
            stored.is_empty(),
            "the write probe left {} bytes in the export for {writer}, so \
             routing its write is not what put them there",
            stored.len()
        );

        assert!(
            !run.destination.exists(),
            "the host destination {} was created",
            run.destination.display()
        );
        assert_workspace_pristine(run);
        assert_host_write_root_empty(run);
    }
}

// ---------------------------------------------------------------------------
// The routed `O_APPEND` refusal -- issue #161, characterized in both languages.
//
// https://github.com/invakid404/umbra/issues/161 -- "overlay: O_APPEND is
// deliberately refused with `Err(UnsupportedCapability)`, ending the run".
//
// Six cases over the `umbra-userspace-append.c` / `umbra-userspace-appendstd.rs`
// pair, measured against live Ganesha before any assertion below was written.
// Four reach the append check and are stopped by it; two do not reach it at all
// and are the **ordering controls** that say so.
//
// The ordering is the part that is easy to get wrong, and it is why there are
// six cases rather than four. `Overlay::resolve` answers an absent target
// first: a target that does not resolve, opened without `O_CREAT`, is `ENOENT`
// from name resolution, decided before the `O_APPEND` test is reached. So a
// *bare* append to an absent path is not an append measurement at all -- it is
// `notfound` with extra flags, and the tracee gets an ordinary errno while the
// run survives. Adding `O_CREAT` is what carries the call past that first test
// and into the refusal.
//
// A change that moved the append test above the absent test would silently
// convert the two controls from a tracee `ENOENT` into a run stop, and nothing
// else in this file would notice. That is what they are here to catch.
//
// Measured, and identical in both languages: the four that reach the check are
// stopped with `UnsupportedCapability during overlay: routed open with
// O_APPEND: ... (errno: None)` and the tracee is never resumed -- there is no
// `finished:` line at all, so it receives no answer, not even a failure. The
// C half and the Rust half produce byte-identical refusal text, which is the
// pair's own finding: `OpenOptions::append(true)` is not an emulation, it sets
// the same flag bit and arrives at the same decision point.
// ---------------------------------------------------------------------------

/// The four shared assertions for a shape whose routed `O_APPEND` stopped the
/// run, with the sentinel read that makes the absence assertions mean
/// something.
///
/// A helper rather than four transcriptions, because these four claims have to
/// stay identical across the pair for the C-against-Rust comparison to be
/// exact; four copies would be four places for one of them to drift.
///
/// **Which assertion carries which claim**, following the discipline
/// `a_forked_child_s_writes_are_scoped_to_the_parent_s_run_and_its_terminal_evidence`
/// states for the same refusal:
///
/// * `status != Some(0)` is the weakest and proves the least -- a merely
///   nonzero tracee also produces it. It is here for the diagnostic, not the
///   claim.
/// * The **absent `finished:` line** is the tracee-visible half: umbra prints
///   that line with the child's code whenever the child was resumed and exited,
///   and the controls below do produce one. Its absence is how "the tracee got
///   no answer at all" is observed rather than inferred.
/// * The **journal** is what pins that *the refusal fired*: a run that ended
///   with a nonzero child still reaches `finish_run` and still records
///   `RunCompleted`; one stopped by a refused operation does not.
/// * The **sentinel** read is what makes every *absence* assertion at the call
///   sites non-vacuous. It is written before the refusal, so reading it back
///   through the client proves the run's shadow directory exists and was being
///   routed into right up to the refused open -- without it, a `None` for the
///   append target could just as well mean the shadow was never created and the
///   case would be asserting nothing.
fn assert_append_refusal_stopped_the_run(run: &Run, host: &str, port: u16, case: &str) {
    assert_ne!(
        run.status,
        Some(0),
        "the refused O_APPEND open did not fail the run:\n{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("routed open with O_APPEND"),
        "the run did not stop on the O_APPEND refusal:\n{}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("finished:"),
        "the tracee was resumed and reported a status, so the refusal was \
         answered to it rather than stopping the run:\n{}",
        run.stderr
    );
    assert!(
        !journal_records_completion(run),
        "a run stopped by the O_APPEND refusal still recorded RunCompleted"
    );

    let mut live = shadow_path(run);
    live.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(format!(".{case}live").as_bytes());
    assert_eq!(
        read_through_client(host, port, &live)
            .expect("the pre-refusal sentinel is in the run's shadow")
            .as_slice(),
        case.as_bytes(),
        "the run was not routing into its shadow before the refused open, so \
         nothing below about what the shadow does *not* hold means anything"
    );

    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// One shadow object of this run, named by a suffix on the destination's leaf.
fn shadow_leaf(run: &Run, suffix: &[u8]) -> Vec<Vec<u8>> {
    let mut components = shadow_path(run);
    components
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(suffix);
    components
}

/// The run's shadow sibling of the harness's pre-seeded `seed.txt`.
fn shadow_seed(run: &Run) -> Vec<Vec<u8>> {
    let mut components = shadow_path(run);
    components.pop();
    components.push(b"seed.txt".to_vec());
    components
}

/// Assert the base `seed.txt` survived a refused append **byte for byte**.
///
/// This is the half of the slate's invariant that nothing in this file covered
/// before. `assert_workspace_pristine` compares directory entry *names* only,
/// so a truncation of `seed.txt` -- which is exactly what a mishandled append
/// open would produce, since `O_APPEND`'s neighbour `O_TRUNC` is honoured on
/// this path -- passes it in silence. Reading the bytes is what catches that.
///
/// The shadow read beside it is the other half: the base file must not have
/// been copied up either. The refusal returns from `resolve`, which runs before
/// `prepare` mints an `OperationId` and before any copy-up, so nothing should
/// exist at that name -- and the sentinel assertion above is what makes this
/// `None` evidence rather than an accident of a missing shadow.
fn assert_seed_untouched(run: &Run, host: &str, port: u16) {
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).expect("the seeded base file"),
        b"seed\n",
        "the refused append changed the base file's bytes"
    );
    assert_eq!(
        read_through_client(host, port, &shadow_seed(run)),
        None,
        "the refused append copied the base file up into the run's shadow"
    );
}

/// A routed **bare** `O_APPEND` on a file that exists and is **not empty**
/// stops the run -- #161.
///
/// MEASURED, not predicted. `open(seed.txt, O_WRONLY | O_APPEND)` -- flag word
/// `0x9` on Darwin -- resolves, reaches the append check and is refused with
/// `UnsupportedCapability during overlay: routed open with O_APPEND: no atomic
/// append-at-end storage operation exists, and stat-then-write is wrong for a
/// second writer (errno: None)`. umbra exits non-zero, the journal carries no
/// `RunCompleted`, and there is **no `finished:` line**: the tracee is never
/// resumed, so it receives no answer at all -- not an errno, not a short write.
/// A program cannot branch on this the way it branches on `ENOENT`.
///
/// This is the shape that matters most of the six, and `seed.txt` is why: it is
/// the only target here that **has content to append to**, so it is the only
/// one where "append" has an observable meaning beyond "create". That makes it
/// the case that pins the no-truncation half of the invariant -- the bytes are
/// still `seed\n` afterwards, which `assert_workspace_pristine` cannot see
/// because it compares entry names only.
///
/// WHAT REPLACES THIS WHEN APPEND IS ADMITTED. #161 carries two candidate
/// remedies and one of them lifts the refusal. On that day the fixture's open
/// succeeds, it exits `131`, and this case fails on the `finished:` assertion
/// -- deliberately, rather than passing vacuously. What to write in its place
/// is the **positive invariant**, which is expressible here and in
/// `a_rust_openoptions_append_to_a_non_empty_file_stops_the_run_161` and nowhere
/// else in this set: *each successful write extends the existing content*. Keep
/// the `seed.txt` read and change what it expects -- `seed\n` followed by the
/// appended bytes, not the appended bytes alone, which is what a silent
/// truncate-and-write would leave. The other remedy, answering `Deny(ENOTSUP)`,
/// turns this into a tracee-errno case shaped like the two controls below.
#[test]
fn a_routed_bare_append_to_a_non_empty_file_stops_the_run_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append(scratch.path(), &host, port, "bare-existing");

    assert_append_refusal_stopped_the_run(&run, &host, port, "bare-existing");
    assert_seed_untouched(&run, &host, port);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// A routed `O_CREAT | O_WRONLY | O_APPEND` on an **absent** path stops the run
/// and creates **nothing** -- #161.
///
/// MEASURED. `O_CREAT` is what carries this past the absent test that answers
/// the control below, so the call reaches the append check and is refused with
/// the same `UnsupportedCapability` and the same missing `finished:` line as
/// the bare case above. Flag word `0x209`.
///
/// This is the **E4 shape**: a persistence layer that opens its log
/// append-mode-and-create-if-needed issues exactly this, which is why the
/// create-absent pair exists at all rather than only the two bare cases.
///
/// `umbra-userspace-edges.c::case_rollbackchild` already issues this same flag
/// combination and its test already asserts the run-stop disposition, so the
/// *disposition* is not what this adds. What it adds is that the refused open
/// left **nothing behind**: no object at the target in the run's shadow.
/// `rollbackchild`'s subject is run-scoping and it asserts nothing about
/// creation, so this is net-new coverage rather than a second copy of it.
///
/// WHAT REPLACES THIS WHEN APPEND IS ADMITTED. The fixture's open succeeds and
/// it exits `131`, failing this case on purpose. The replacement is not the
/// positive append invariant -- there is no prior content here to extend, so
/// this case cannot express it -- but the creation half: the target now exists
/// in the shadow holding exactly the bytes written. Invert the
/// `read_through_client` assertion below rather than deleting it.
#[test]
fn a_routed_creating_append_to_an_absent_path_stops_the_run_and_creates_nothing_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append(scratch.path(), &host, port, "create-absent");

    assert_append_refusal_stopped_the_run(&run, &host, port, "create-absent");
    assert_eq!(
        read_through_client(&host, port, &shadow_leaf(&run, b".ap")),
        None,
        "the refused creating append left an object behind in the run's shadow"
    );
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// Rust's `OpenOptions::append(true)` on a non-empty file stops the run exactly
/// as the C bare case does -- #161.
///
/// MEASURED, and the measurement is the point of the pair. `std` does not
/// emulate append: it sets `O_APPEND` in the flag word it hands to `open`,
/// which is a traced stub, so this arrives at the same decision point and is
/// refused with **byte-identical** text to
/// `a_routed_bare_append_to_a_non_empty_file_stops_the_run_161`. Same missing
/// `finished:` line, same absent `RunCompleted`.
///
/// That the two languages agree is not a foregone conclusion in this tree, and
/// that is why the pair exists rather than one fixture. One slice over,
/// `umbra-userspace-stdio.c` and `umbra-userspace-buffered.rs` measured the
/// opposite answer to the same question: C stdio's buffered write escapes
/// routing entirely through `__write_nocancel`(397) while Rust's does not,
/// because std's write is compiled into the executable where `DYLD_INTERPOSE`
/// reaches it. "Both languages do the same thing here" had to be measured.
///
/// This is the **E3 shape**. The fixture opens with `.read(true).append(true)`
/// because the persistence code it transcribes does; the append bit alone
/// decides the refusal, so the read bit is fidelity rather than mechanism.
///
/// WHAT REPLACES THIS WHEN APPEND IS ADMITTED. The same replacement as its C
/// twin, and it should be made to both in one change or the pair stops being a
/// comparison: the positive invariant, *each successful write extends the
/// existing content* -- `seed\n` followed by the appended bytes.
#[test]
fn a_rust_openoptions_append_to_a_non_empty_file_stops_the_run_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append_std(scratch.path(), &host, port, "bare-existing");

    assert_append_refusal_stopped_the_run(&run, &host, port, "bare-existing");
    assert_seed_untouched(&run, &host, port);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// Rust's `.append(true).create(true)` on an absent path stops the run and
/// creates nothing -- #161.
///
/// MEASURED. The Rust half of the **E4 shape**, and the same refusal text as
/// its C twin. `create(true)` plays the role `O_CREAT` plays there: it carries
/// the call past the absent test and into the append check.
///
/// WHAT REPLACES THIS WHEN APPEND IS ADMITTED. As with the C twin: no prior
/// content, so no positive append invariant to state -- invert the shadow
/// assertion to require the created object instead of its absence.
#[test]
fn a_rust_openoptions_creating_append_to_an_absent_path_stops_the_run_and_creates_nothing_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append_std(scratch.path(), &host, port, "create-absent");

    assert_append_refusal_stopped_the_run(&run, &host, port, "create-absent");
    assert_eq!(
        read_through_client(&host, port, &shadow_leaf(&run, b".ap")),
        None,
        "the refused creating append left an object behind in the run's shadow"
    );
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **Ordering control.** A routed *bare* `O_APPEND` on an absent path answers
/// the tracee `ENOENT` and the run survives -- it never reaches the append
/// check at all.
///
/// MEASURED, and it is the opposite disposition to all four cases above:
/// `child_exit()` is `2`, umbra prints its `finished: Some(Code(2))` line, and
/// the journal **does** record `RunCompleted`. Nothing in the run's stderr
/// mentions `O_APPEND`.
///
/// This case is not an append measurement and must not be read as one. Without
/// `O_CREAT` the target does not resolve and name resolution answers first, so
/// what it actually measures is `notfound` reached through a path carrying the
/// append bit. It is here for one reason: a change that moved the append test
/// above the absent test would convert this from a tracee errno into a run
/// stop, and every other case in this set would keep passing. It is the
/// positive half whose absence `umbra-userspace-edges.c`'s header records probe
/// D as having had.
///
/// Its sentinel is written **after** the refused open rather than before, per
/// `missingparent`: the refusal here is non-fatal, so the run is still alive to
/// write it, and that it lands is the second half of the claim -- the run kept
/// routing past the refused call rather than merely surviving it.
///
/// WHAT CHANGES WHEN APPEND IS ADMITTED: nothing. This case does not reach the
/// append check, so lifting the refusal leaves it exactly as it is -- which is
/// what makes it a control. If it *does* change, the ordering changed with it,
/// and that is the regression it exists to report.
#[test]
fn a_routed_bare_append_to_an_absent_path_answers_enoent_before_the_append_check_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append(scratch.path(), &host, port, "bare-absent");

    assert_control_answered_enoent(&run, &host, port, "bare-absent");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **Ordering control**, the Rust half: `OpenOptions::append(true)` with no
/// `create` on an absent path answers `ENOENT` and the run survives.
///
/// MEASURED, and identical to the C control -- `child_exit()` `2`, a
/// `finished:` line, a recorded `RunCompleted`. `std` reports it as
/// `ErrorKind::NotFound` with `raw_os_error() == Some(2)`, and the fixture
/// returns that errno verbatim rather than a code of its own, so the `2`
/// asserted here is the tracee's own answer rather than a fixture convention.
///
/// Both halves of the pair are controlled because the ordering claim has to
/// hold for both call paths: `std` could have chosen to pre-`stat`, or to add
/// `O_CREAT` under some condition, and then this would not be the same
/// measurement as its C twin. It is.
///
/// WHAT CHANGES WHEN APPEND IS ADMITTED: nothing, for the C control's reason.
#[test]
fn a_rust_openoptions_append_to_an_absent_path_answers_enoent_before_the_append_check_161() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_append_std(scratch.path(), &host, port, "bare-absent");

    assert_control_answered_enoent(&run, &host, port, "bare-absent");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// The shared assertions for the two ordering controls.
///
/// The mirror image of `assert_append_refusal_stopped_the_run`, and worth
/// reading against it: every claim is inverted. The tracee *does* get an answer
/// and it is `ENOENT`; the run *does* record `RunCompleted`; the stderr does
/// **not** mention `O_APPEND`. That last one is the ordering claim stated
/// directly -- if the append check had fired, its message would be there.
///
/// The sentinel is read for the same reason as in the stop case, but it proves
/// something slightly different here: written *after* the refused open, its
/// presence says the run kept routing past the refusal rather than limping to
/// an exit.
fn assert_control_answered_enoent(run: &Run, host: &str, port: u16, case: &str) {
    assert_eq!(
        run.child_exit(),
        2,
        "a bare routed append to an absent path did not answer ENOENT:\n{}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("O_APPEND"),
        "the append check fired on a path that should have been answered by \
         name resolution first -- the ordering changed:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(run),
        "a run whose refusal was answered to the tracee recorded no \
         RunCompleted, so it was stopped rather than answered"
    );
    let mut live = shadow_path(run);
    live.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(format!(".{case}live").as_bytes());
    assert_eq!(
        read_through_client(host, port, &live)
            .expect("the post-refusal sentinel is in the run's shadow")
            .as_slice(),
        case.as_bytes(),
        "the run did not keep routing after the refused open"
    );
    assert_eq!(
        read_through_client(host, port, &shadow_leaf(run, b".ab")),
        None,
        "the refused bare append created the object it could not open"
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// The shared assertions for the seven descriptor-primitive refusals.
///
/// `assert_control_answered_enoent`'s shape rather than
/// `assert_append_refusal_stopped_the_run`'s, and the choice is a measurement
/// rather than a preference. The append refusal is *propagated*: the run stops
/// inside the open, the tracee is never resumed, and there is no `finished:`
/// line and no `RunCompleted` to read. This refusal is **answered**: every one
/// of the seven produces `finished: Some(Code(9))`, a recorded `RunCompleted`,
/// and `umbra` exiting non-zero only because `ProcessFailed` wraps a nonzero
/// child. Transcribing the stop-shaped helper here would have asserted the
/// opposite of what happens.
///
/// Nine claims, and the order is the order they become readable:
///
/// 1. **`child_exit() == 9`.** The tracee's own answer, `EBADF`, read from the
///    status line umbra prints. A program *can* branch on this, which is what
///    separates this disposition from the append pair's.
/// 2. **umbra itself failed.** `ProcessFailed` wrapping a nonzero child, so a
///    green `umbra` exit here would mean the fixture reported success.
/// 3. **No `UnsupportedCapability` in the stderr.** The P1 claim stated
///    directly: if this refusal were propagated the way `O_APPEND`'s is, that
///    diagnostic would be there and there would be no exit code above to read.
/// 4. **`RunCompleted` is recorded.** The journal half of the same claim. A run
///    stopped by a refused operation never reaches `finish_run`.
/// 5. **The pre-sentinel reads back as the case name.** Written before the
///    primitive, so it proves the run was alive and routing into its shadow
///    right up to the refusal -- this file's standing discipline, where an
///    absence assertion is never allowed to stand alone.
/// 6. **The post-sentinel reads back as the case name.** Written after the
///    refusal, so it proves routing *survived* it. Five and six together are
///    the slate's boundedness invariant, asserted on bytes through the client
///    rather than inferred from the exit code. The fixture also read this
///    object back in-process, through routing, before exiting; this read comes
///    over NFSv4 from the server instead, so the claim is made twice by two
///    paths that share no code.
/// 7. **The host `seed.txt` is still `seed\n`.** `assert_workspace_pristine`
///    compares entry *names* only, so a truncation of the base file -- exactly
///    what a mishandled `ftruncate` or `pwrite` would produce -- passes it in
///    silence. Reading the bytes is what catches that.
/// 8. **The shadow `seed.txt` is `Some(b"seed\n")` -- present and byte-identical.**
///    This is the one place `assert_seed_untouched` must **not** be copied, and
///    the reason is measured. That helper asserts the shadow object is `None`,
///    on the correct ground that an append refusal returns from `resolve`
///    before any copy-up. Here the open must *succeed* to produce a descriptor
///    at all, and MEASURED: it copies the base file up, in all seven cases. So
///    the assertion is the stronger one -- the object exists and its bytes are
///    unchanged -- and transcribing the `None` would have failed every case for
///    the wrong reason.
/// 9. **Host negative space.** No host write allowance was spent and the
///    workspace holds exactly `seed.txt`.
fn assert_descriptor_refusal_answered_ebadf(run: &Run, host: &str, port: u16, case: &str) {
    assert_eq!(
        run.child_exit(),
        9,
        "the refused descriptor primitive did not answer EBADF to the tracee:\n{}",
        run.stderr
    );
    assert_ne!(
        run.status,
        Some(0),
        "umbra reported success for a run whose child failed:\n{}",
        run.stderr
    );
    assert!(
        !run.stderr.contains("UnsupportedCapability"),
        "the refusal was propagated as an unsupported capability instead of \
         being answered to the tracee -- the disposition changed:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(run),
        "a run whose refusal was answered to the tracee recorded no \
         RunCompleted, so it was stopped rather than answered"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}live").as_bytes())
        )
        .expect("the pre-refusal sentinel is in the run's shadow")
        .as_slice(),
        case.as_bytes(),
        "the run was not routing into its shadow before the refused primitive, \
         so nothing else here means anything"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}after").as_bytes())
        )
        .expect("the post-refusal sentinel is in the run's shadow")
        .as_slice(),
        case.as_bytes(),
        "the run did not keep routing after the refused primitive, so the \
         refusal was not bounded"
    );
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).expect("the seeded base file"),
        b"seed\n",
        "the refused primitive changed the base file's bytes"
    );
    assert_eq!(
        read_through_client(host, port, &shadow_seed(run)).as_deref(),
        Some(&b"seed\n"[..]),
        "the routed open's copy-up of the base file is missing or no longer \
         byte-identical, so the refusal was not without effect"
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// The shared assertions for the two served-member controls.
///
/// The mirror image of the helper above, and worth reading against it: the
/// primitive **succeeds** on the very descriptor the seven are refused on, so the
/// fixture exits `141` rather than an errno, and the post-sentinel it would
/// have written on a refusal is **absent**.
///
/// That absence is the sharpest claim here and it is non-vacuous for a reason
/// the file already relies on elsewhere: the pre-sentinel is read back in the
/// same breath, so the shadow demonstrably exists and was being routed into.
/// A `None` for the post-sentinel therefore means the fixture never reached its
/// refusal path, which is the same statement as "the primitive was served" made
/// on bytes instead of on an exit code.
///
/// **Why this is the slice's non-vacuity mechanism.** Ten `EBADF`s on their own
/// are consistent with a duller claim than the one being made -- that
/// descriptor-relative calls simply do not work on a routed descriptor, or that
/// the open never routed. `fstat` and `File::metadata` are descriptor-relative,
/// are issued on the same descriptor at the same point in the same run, and are
/// answered. That makes the seven refusals a statement about `TRACED_STUBS`
/// *membership* -- these calls have no row -- rather than about descriptors.
/// It is stronger than a mutation probe would be here, because it runs in the
/// **unmutated** job.
fn assert_descriptor_control_was_served(run: &Run, host: &str, port: u16, case: &str) {
    assert_eq!(
        run.child_exit(),
        141,
        "a served member was not served on the routed descriptor -- the \
         membership claim the seven refusals rest on has changed:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(run),
        "the control run recorded no RunCompleted"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}live").as_bytes())
        )
        .expect("the control's sentinel is in the run's shadow")
        .as_slice(),
        case.as_bytes(),
        "the control was not routing into its shadow, so the absence below \
         would be asserting nothing"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}after").as_bytes())
        ),
        None,
        "the control wrote its post-refusal sentinel, so it took the refusal \
         path after all"
    );
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).expect("the seeded base file"),
        b"seed\n",
        "the served primitive changed the base file's bytes"
    );
    assert_eq!(
        read_through_client(host, port, &shadow_seed(run)).as_deref(),
        Some(&b"seed\n"[..]),
        "the routed open's copy-up of the base file is missing or no longer \
         byte-identical"
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

fn check_position(case: &str) {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    assert_no_nfs_mount(&host, port, &[root], "before descriptor run");
    let seed = if case == "chunks" {
        (0..2_097_154).map(|i| (i % 251) as u8).collect::<Vec<_>>()
    } else {
        b"seed\n".to_vec()
    };
    let run = match case {
        "dirbulk" | "direxec" => {
            let binary =
                fixture_binary(root, "umbra-userspace-descriptor", "UMBRA_DESCRIPTOR_PATH");
            launch(
                root,
                &host,
                port,
                &binary,
                &[case, binary.to_str().unwrap()],
                &[],
            )
        }
        "seek" => routed_descriptor_std(root, &host, port, case),
        "chunks" | "dirseek" | "dirpread" => {
            let workspace = root.join("workspace");
            std::fs::create_dir(&workspace).unwrap();
            if case != "chunks" {
                std::fs::create_dir(workspace.join("base")).unwrap();
            }
            std::fs::write(workspace.join("seed.txt"), &seed).unwrap();
            let binary =
                fixture_binary(root, "umbra-userspace-descriptor", "UMBRA_DESCRIPTOR_PATH");
            launch_seeded(root, &host, port, &binary, &[case], &[])
        }
        _ => routed_descriptor(root, &host, port, case),
    };
    eprintln!("routed: {case} status {:?}: {}", run.status, run.stderr);
    assert_no_nfs_mount(&host, port, &[root], "after descriptor run");
    assert_host_write_root_empty(&run);
    if matches!(case, "dirseek" | "dirpread") {
        assert_eq!(std::fs::read_dir(&run.workspace).unwrap().count(), 2);
        assert_eq!(
            std::fs::read_dir(run.workspace.join("base"))
                .unwrap()
                .count(),
            0
        );
        let mut child = shadow_path(&run);
        child.pop();
        child.push(b"base".to_vec());
        child.push(b"child".to_vec());
        assert_eq!(read_through_client(&host, port, &child), Some(vec![b'x']));
    } else {
        assert_workspace_pristine(&run);
    }
    assert!(std::fs::read(run.workspace.join("seed.txt")).unwrap() == seed);
    let sentinel = |phase: &str| {
        read_through_client(
            &host,
            port,
            &shadow_leaf(&run, format!(".{case}{phase}").as_bytes()),
        )
    };
    assert_eq!(sentinel("live").as_deref(), Some(case.as_bytes()));
    if case == "aliasclose" {
        assert_eq!(run.status, Some(1));
        assert!(run
            .stderr
            .contains("routed: aliasclose before internal close"));
        assert!(run.stderr.contains("internal close of routed low alias"));
        assert!(!run.stderr.contains("routed: aliasclose kernel reuse"));
        assert!(!journal_records_completion(&run));
        assert!(f302_shadow_is_absent(
            &host,
            port,
            &shadow_leaf(&run, format!(".{case}after").as_bytes())
        ));
    } else if matches!(case, "mapshared" | "mapwrite") {
        let refusal = if case == "mapshared" {
            "shared mapping of routed file"
        } else {
            "writable mapping of routed file"
        };
        assert_eq!(run.status, Some(1));
        assert!(run.stderr.contains(&format!("routed: {case} before mmap")));
        assert!(run.stderr.contains(refusal));
        assert!(!run.stderr.contains(&format!("routed: {case} returned")));
        assert!(!journal_records_completion(&run));
        assert!(f302_shadow_is_absent(
            &host,
            port,
            &shadow_leaf(&run, format!(".{case}after").as_bytes())
        ));
        assert_eq!(
            read_through_client(&host, port, &shadow_seed(&run)).as_deref(),
            Some(&seed[..])
        );
    } else if case == "whiteout" {
        assert_eq!(run.status, Some(1));
        assert!(run.stderr.contains("routed: whiteout before END"));
        assert!(run.stderr.contains("removed while open"));
        assert!(!run.stderr.contains("routed: whiteout returned"));
        assert!(!journal_records_completion(&run));
        assert!(f302_shadow_is_absent(
            &host,
            port,
            &shadow_leaf(&run, format!(".{case}after").as_bytes())
        ));
    } else {
        assert_eq!(run.child_exit(), 0);
        assert_eq!(run.status, Some(0));
        assert!(run
            .stderr
            .lines()
            .any(|line| line == format!("routed: {case} position checked")));
        assert!(!run.stderr.contains("UnsupportedCapability"));
        assert!(journal_records_completion(&run));
        assert_eq!(sentinel("after").as_deref(), Some(case.as_bytes()));
        if case != "chunks" {
            let expected: &[u8] = match case {
                "copy" => b"Xeed\n!",
                "redirect" => b"Xeed\n",
                _ => b"seed\n",
            };
            assert_eq!(
                read_through_client(&host, port, &shadow_seed(&run)).as_deref(),
                Some(expected)
            );
        }
        if case == "lseek" {
            assert_eq!(
                read_through_client(&host, port, &shadow_leaf(&run, b".grow")).unwrap(),
                b"abXYZ\0\0\0!"
            );
        }
    }
    eprintln!("routed: {case} verified");
}

#[test]
fn routed_app_start_fchmod() {
    check_chmod("routed_app_start_fchmod", "chmod_new");
}

#[test]
fn routed_fchmod_existing() {
    check_chmod("routed_fchmod_existing", "chmod_existing");
}

#[test]
fn routed_fchmod_entry() {
    check_chmod("routed_fchmod_entry", "chmod");
}

#[test]
fn routed_fchmod_regular_tag() {
    check_chmod("routed_fchmod_regular_tag", "chmod_regular_tag");
}

#[test]
fn routed_fchmod_directory_tag() {
    check_chmod("routed_fchmod_directory_tag", "chmod_directory_tag");
}

#[test]
fn routed_fchmod_mode_limits() {
    check_chmod("routed_fchmod_mode_limits", "chmod_special");
}

fn check_chmod(name: &str, case: &str) {
    use std::os::unix::fs::PermissionsExt;
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    assert_no_nfs_mount(&host, port, &[root], "before fchmod");
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let path = workspace.join("out.txt");
    let seed = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let existing = case != "chmod_new";
    let tagged = matches!(case, "chmod_regular_tag" | "chmod_directory_tag");
    let source_mode = if tagged { 0o600 } else { 0o644 };
    if existing {
        std::fs::write(&path, seed).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(source_mode)).unwrap();
    }
    let binary = if case == "chmod" {
        rust_fixture_binary(
            root,
            "umbra-userspace-descriptorstd",
            "UMBRA_DESCRIPTORSTD_PATH",
        )
    } else {
        fixture_binary(root, "umbra-userspace-descriptor", "UMBRA_DESCRIPTOR_PATH")
    };
    let run = launch_seeded(root, &host, port, &binary, &[case], &[]);
    eprintln!("routed: {name} status {:?}: {}", run.status, run.stderr);
    let refusal = "fchmod special bits are unsupported";
    if tagged && run.status == Some(1) && run.stderr.contains(refusal) {
        eprintln!("routed: {name} base failure observed: {refusal}");
    }
    let shadow = shadow_path(&run);
    let mode = attributes_through_client(&host, port, &shadow).and_then(|a| a.mode);
    let stored = read_through_client(&host, port, &shadow);
    let host_mode = path
        .metadata()
        .ok()
        .map(|m| m.permissions().mode() & 0o7777);
    let host_bytes = std::fs::read(&path).ok();
    eprintln!("routed: {name} store mode={mode:?} bytes={stored:?} host mode={host_mode:?} bytes={host_bytes:?}");
    if run.stderr.contains("finished: Some(Code(9))") && run.stderr.contains("fchmod fd=") {
        eprintln!("routed: {name} base failure observed");
    }
    assert_no_nfs_mount(&host, port, &[root], "after fchmod");
    assert_host_write_root_empty(&run);
    assert_eq!(host_mode, existing.then_some(source_mode));
    assert_eq!(host_bytes.as_deref(), existing.then_some(seed.as_slice()));
    assert_eq!(stored.as_deref(), Some(seed.as_slice()));
    if case == "chmod_special" {
        assert_eq!(run.status, Some(1));
        assert!(run
            .stderr
            .contains("fchmod special bits 04000 are unsupported"));
        assert_eq!(mode, Some(0o744));
    } else {
        assert_eq!(run.child_exit(), 0);
        assert_eq!(run.status, Some(0));
        let expected = match case {
            "chmod" => 0o755,
            "chmod_regular_tag" | "chmod_directory_tag" => 0o600,
            _ => 0o644,
        };
        assert_eq!(mode, Some(expected));
        check_map_resume(&run);
    }
    eprintln!("routed: {name} verified");
}

#[test]
fn routed_getlk_reports_unlocked() {
    check_position("getlk");
}

#[test]
fn routed_getpath_returns_logical_name() {
    check_position("getpath");
}

#[test]
fn routed_private_readonly_mapping() {
    check_position("map");
}

// The parent keeps the original inode open across replacement. The child
// signals either after open or after its first load, and waits for the write.
fn mapping_barrier(mut command: Command, path: &Path) -> std::process::Output {
    use std::io::{Read, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    let (mut host, caller) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    let mut original = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    let child = command
        .stdin(OwnedFd::from(caller.try_clone().unwrap()))
        .stdout(OwnedFd::from(caller))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(command);
    let mut marker = [0];
    if let Err(e) = host.read_exact(&mut marker) {
        eprintln!("routed: mapping barrier marker read failed: {e}");
    } else {
        assert_eq!(marker, *b"A");
        std::fs::rename(path, path.with_extension("old")).unwrap();
        std::fs::write(path, b"X").unwrap();
        original.write_all(b"B").unwrap();
        host.write_all(b"B").unwrap();
    }
    drop(host);
    child.wait_with_output().unwrap()
}

fn check_map_resume(run: &Run) {
    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&run.state)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&reopened.stderr);
    assert!(
        reopened.status.success() && log.contains("requires no reconciliation"),
        "{log}"
    );
}

#[test]
fn routed_host_map_no_mapping() {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir_in("/tmp").unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let binary = fixture_binary(&root, "umbra-host-map", "UMBRA_HOST_MAP_PATH");
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let source = workspace.join("seed.txt");
    let seed = b"ordinary host copy";
    std::fs::write(&source, seed).unwrap();
    // Arm the same probe as copy_swap, but leave the socket absent. Staging
    // even the first chunk would fail the open. The ordinary copy must finish.
    let run = launch_seeded(
        &root,
        &host,
        port,
        &binary,
        &["no_mapping", source.to_str().unwrap()],
        &[],
    );
    eprintln!("routed: no_mapping: {}", run.stderr);
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    assert!(run
        .stderr
        .contains("routed: write-open without mapping succeeded"));
    assert_eq!(
        read_through_client(&host, port, &shadow_seed(&run)).as_deref(),
        Some(&seed[..])
    );
    assert_eq!(std::fs::read(source).unwrap(), seed);
    assert!(journal_records_completion(&run));
    eprintln!("routed: host_map_no_mapping verified");
}

#[test]
fn routed_host_map_copy_swap() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    use std::time::Duration;
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    // Outside resume inventory, with a short Unix socket name.
    let scratch = tempfile::tempdir_in("/tmp").unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let binary = fixture_binary(&root, "umbra-host-map", "UMBRA_HOST_MAP_PATH");
    std::fs::create_dir(root.join("workspace")).unwrap();
    let mapped = root.join("mapped");
    let source = root.join("source");
    let size = umbra_core::MAX_IO_BYTES + 1;
    std::fs::write(&mapped, vec![b'A'; size]).unwrap();
    std::fs::write(&source, vec![b'B'; size]).unwrap();
    let listener = UnixListener::bind(source.with_extension("sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let run = std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            launch_seeded(
                &root,
                &host,
                port,
                &binary,
                &[
                    "copy_swap",
                    mapped.to_str().unwrap(),
                    source.to_str().unwrap(),
                ],
                &[],
            )
        });
        let mut ready = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one live pollfd for the listener held through accept.
        let swapped = unsafe { libc::poll(&mut ready, 1, 60_000) } == 1;
        if swapped {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            assert_eq!(byte, *b"R");
            std::fs::hard_link(&mapped, root.join("replacement")).unwrap();
            std::fs::rename(root.join("replacement"), &source).unwrap();
            stream.write_all(b"K").unwrap();
        }
        let run = worker.join().unwrap();
        eprintln!(
            "routed: swapped after first chunk={swapped}: {}",
            run.stderr
        );
        assert!(swapped);
        run
    });
    assert!(run.stderr.contains("routed: copy_swap loaded A"));
    assert_eq!(run.status, Some(1));
    assert!(run.stderr.contains("shadow of shared mapped file"));
    assert!(!run.stderr.contains("mutation returned"));
    assert!(!journal_records(&run)
        .1
        .iter()
        .any(|r| matches!(r.payload, JournalPayload::Prepare { .. })));
    let mut parent = shadow_path(&run);
    parent.truncate(parent.len() - 2);
    for leaf in [b"mapped", b"source"] {
        parent.push(leaf.to_vec());
        assert!(f302_shadow_is_absent(&host, port, &parent));
        parent.pop();
    }
    check_map_resume(&run);
    eprintln!("routed: host_map_copy_swap verified");
}

#[test]
fn routed_host_map_unlinkat() {
    check_host_map("unlinkat");
}

fn check_host_map(case: &str) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let binary = fixture_binary(root, "umbra-host-map", "UMBRA_HOST_MAP_PATH");
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    // Resume re-inventories the workspace. Replace a host file outside that
    // inventory so it can also prove a clean reopen after the binding refusal.
    let path = if case == "before" {
        workspace.parent().unwrap().join("seed.txt")
    } else {
        workspace.join("seed.txt")
    };
    let other = workspace.join("out.txt");
    // SAFETY: sysconf takes a constant and no pointers.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
    let mut data = vec![0; page + 3];
    data[0] = b'A';
    data[page] = b'P';
    data[page + 2] = b'Z';
    std::fs::write(&path, &data).unwrap();
    if case == "alias" {
        std::fs::hard_link(&path, &other).unwrap();
    } else {
        std::fs::write(&other, b"X").unwrap();
    }
    let barrier = matches!(case, "writer" | "before");
    let refusal = match case {
        "read" | "writer" | "offset" | "partial" | "reuse" | "closed" | "unlinkat" => None,
        "before" => Some("shared mapping binding changed"),
        "writable" => Some("UnsupportedCapability during mmap: shared mapping of routed file"),
        "flags" | "past" => Some("unsupported shared mapping request"),
        _ => Some("shadow of shared mapped file"),
    };
    if refusal.is_none() || matches!(case, "before" | "writable" | "flags" | "past") {
        let native = root.join("native");
        std::fs::write(&native, &data).unwrap();
        let mut cmd = Command::new(&binary);
        cmd.arg(case).arg(&native).arg(&other);
        let output = if barrier {
            mapping_barrier(cmd, &native)
        } else {
            cmd.output().unwrap()
        };
        let log = String::from_utf8_lossy(&output.stderr);
        eprintln!("routed: native {case}: {log}");
        assert!(output.status.success());
    }
    let run = launch_seeded(
        root,
        &host,
        port,
        &binary,
        &[case, path.to_str().unwrap()],
        &[],
    );
    eprintln!("routed: {case}: {}", run.stderr);
    assert!(run
        .stderr
        .contains(&format!("routed: {case} before mmap page={page}")));
    if let Some(reason) = refusal {
        assert_eq!(run.status, Some(1));
        assert!(run.stderr.contains(reason));
        assert!(!run.stderr.contains("mutation returned"));
        if reason == "shadow of shared mapped file" {
            assert!(run.stderr.contains(&format!("routed: {case} loaded A")));
            if case == "child" {
                assert!(run.stderr.contains("routed: child opening"));
            }
            assert!(!journal_records(&run)
                .1
                .iter()
                .any(|r| matches!(r.payload, JournalPayload::Prepare { .. })));
        }
        check_map_resume(&run);
    } else {
        assert_eq!(run.status, Some(0));
        assert_eq!(run.child_exit(), 0);
        assert!(run.stderr.contains(if case == "closed" {
            "closed EBADF"
        } else {
            "loaded "
        }));
    }
    if case == "unlinkat" {
        assert!(run
            .stderr
            .contains("routed: unlinkat succeeded then ENOENT"));
        check_map_resume(&run);
    }
    if case != "writable" {
        let mut seed = shadow_seed(&run);
        if case == "before" {
            seed.remove(seed.len() - 2);
        }
        assert!(f302_shadow_is_absent(&host, port, &seed));
    }
    assert!(f302_shadow_is_absent(&host, port, &shadow_path(&run)));
    assert_eq!(
        std::fs::read(path).unwrap(),
        if barrier { b"X".to_vec() } else { data.clone() }
    );
    assert_eq!(
        std::fs::read(other).unwrap(),
        if case == "alias" { data } else { b"X".to_vec() }
    );
    eprintln!("routed: host_map_{case} verified");
}

#[test]
fn routed_host_map_read() {
    check_host_map("read");
}

#[test]
fn routed_host_map_writer() {
    check_host_map("writer");
}

#[test]
fn routed_host_map_offset() {
    check_host_map("offset");
}

#[test]
fn routed_host_map_partial() {
    check_host_map("partial");
}

#[test]
fn routed_host_map_reuse() {
    check_host_map("reuse");
}

#[test]
fn routed_host_map_closed() {
    check_host_map("closed");
}

#[test]
fn routed_host_map_before() {
    check_host_map("before");
}

#[test]
fn routed_host_map_write() {
    check_host_map("write");
}

#[test]
fn routed_host_map_truncate() {
    check_host_map("truncate");
}

#[test]
fn routed_host_map_alias() {
    check_host_map("alias");
}

#[test]
fn routed_host_map_child() {
    check_host_map("child");
}

#[test]
fn routed_host_map_metadata() {
    check_host_map("metadata");
}

#[test]
fn routed_host_map_rename() {
    check_host_map("rename");
}

#[test]
fn routed_host_map_destination() {
    check_host_map("destination");
}

#[test]
fn routed_host_map_unmap() {
    check_host_map("unmap");
}

#[test]
fn routed_host_map_writable() {
    check_host_map("writable");
}

#[test]
fn routed_host_map_flags() {
    check_host_map("flags");
}

#[test]
fn routed_host_map_past() {
    check_host_map("past");
}

#[test]
fn routed_shared_mapping_ends_run() {
    check_position("mapshared");
}

#[test]
fn routed_writable_mapping_ends_run() {
    check_position("mapwrite");
}

#[test]
fn routed_dup_shares_position() {
    check_position("dup");
}

#[test]
fn routed_materialized_directory_seek() {
    check_position("dirseek");
}

#[test]
fn routed_materialized_directory_pread() {
    check_position("dirpread");
}

#[test]
fn routed_dev_directory() {
    check_position("devdir");
}

#[test]
fn routed_dev_fd_directory() {
    check_position("devfddir");
}

#[test]
fn routed_alias_close_public() {
    check_position("aliaspublic");
}

#[test]
fn routed_alias_close_nocancel() {
    check_position("aliasclose");
}

#[test]
fn routed_directory_dup_bulk() {
    check_position("dirbulk");
}

#[test]
fn routed_directory_dup_exec() {
    check_position("direxec");
}

#[test]
fn routed_low_alias_plain_spawn() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let workspace = root.join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"abcd").unwrap();
    let binary = fixture_binary(root, "umbra-userspace-descriptor", "UMBRA_DESCRIPTOR_PATH");
    let args = ["lowspawn", binary.to_str().unwrap()];
    assert!(Command::new(&binary)
        .current_dir(&workspace)
        .args(args)
        .arg("unused")
        .status()
        .unwrap()
        .success());
    let run = launch_seeded(root, &host, port, &binary, &args, &[]);
    eprintln!("routed: lowspawn status {:?}: {}", run.status, run.stderr);
    assert!(run.stderr.contains("routed: lowspawn fork b c parent d"));
    assert_eq!(run.status, Some(1));
    assert!(run.stderr.contains(
        "UnsupportedCapability during dup2: exec or spawn with a routed alias below the descriptor fence"
    ));
    eprintln!("routed: lowspawn verified");
}

#[test]
fn routed_directory_dup_position() {
    check_position("dirdup");
}

#[test]
fn routed_directory_dup2_position() {
    check_position("dirdup2");
}

#[test]
fn routed_dup2_replaces_descriptor() {
    check_position("dup2");
}

#[test]
fn routed_dup2_redirects_stdout() {
    check_position("redirect");
}

#[test]
fn routed_seek_shared_position() {
    check_position("shared");
}

#[test]
fn routed_pread_continues_short_read() {
    check_position("chunks");
}

#[test]
fn routed_pread_fault_cleanup() {
    check_position("badbuf");
}

#[test]
fn routed_seek_pread_copy_up() {
    check_position("copy");
}

#[test]
fn routed_seek_whiteout_ends_run() {
    check_position("whiteout");
}

#[test]
fn routed_seek_offsets() {
    check_position("lseek");
}

/// `fcntl(fd, F_DUPFD, 0)` on a routed descriptor is answered `EBADF`.
///
/// MEASURED. `fcntl`(92) has no `TRACED_STUBS` row, so the aliasing request
/// never reaches the overlay and the kernel answers `EBADF`(9) for a number it
/// does not own. The run survives and records `RunCompleted`.
///
/// The command is `F_DUPFD`(0), the bare duplicate. Its Rust twin issues
/// `F_DUPFD_CLOEXEC`(67) instead -- a different command on the same syscall,
/// which is why
/// `a_rust_file_try_clone_on_a_routed_descriptor_is_answered_ebadf` is a
/// separate case. Public `dup` and `dup2` are served independently;
/// neither `fcntl` duplication command goes through those wrappers.
///
/// WHAT REPLACES THIS WHEN `fcntl` IS ADMITTED. The positive invariant for an
/// alias is **shared offsets**: the two descriptors name one open file
/// description, so a `read` on the duplicate continues where a `read` on the
/// original stopped, a seek through either is visible through the other, and
/// closing one leaves the other usable. Assert that, not merely that the
/// duplicate is a number above the fence -- a duplicate with its own private
/// offset would satisfy the weaker claim and be wrong.
#[test]
fn a_routed_fcntl_dupfd_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor(scratch.path(), &host, port, "dupfd");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "dupfd");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// `ftruncate(fd, 2)` on a routed descriptor is answered `EBADF`.
///
/// MEASURED. `ftruncate`(201) has no `TRACED_STUBS` row and the kernel answers
/// `EBADF`(9) for a descriptor number it does not own.
///
/// This is the destructive one, and the assertion that matters most is the one
/// that could not be read off an exit code: the base file's bytes are still
/// `seed\n`, on the host *and* in the shadow. A truncation that half-landed --
/// the shape where the call fails after the object has already been shortened
/// -- would exit `9` exactly like a clean refusal and pass any assertion that
/// only read the status. `assert_workspace_pristine` would not catch it either,
/// since it compares entry names. The byte reads are what make the refusal
/// *bounded* rather than merely reported.
///
/// WHAT REPLACES THIS WHEN `ftruncate` IS ADMITTED. The positive invariant is
/// **exact truncation**: after `ftruncate(fd, 2)` the object is exactly two
/// bytes, those bytes are `se`, and a read past the new end returns nothing.
/// Extension is the other half and is worth asserting in the same breath --
/// `ftruncate` past the end zero-fills, so growing `seed\n` to 8 bytes must
/// leave `seed\n\0\0\0` and not 8 bytes of anything else. Keep both byte reads
/// and change what they expect.
#[test]
fn a_routed_ftruncate_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor(scratch.path(), &host, port, "ftruncate");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "ftruncate");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// `fsync(fd)` on a routed descriptor is answered `EBADF`.
///
/// MEASURED. `fsync`(95) has no `TRACED_STUBS` row and the kernel answers
/// `EBADF`(9).
///
/// This is the refusal a caller is least able to compensate for, and the reason
/// is the direction of the error. A program that cannot seek can often restructure
/// itself to read forward; a program that cannot *flush* has no way to obtain
/// the guarantee it asked for, and the only honest responses are to fail the
/// write it was about to acknowledge or to proceed without durability. `EBADF`
/// is also the least informative answer it could get: the descriptor it just
/// wrote through successfully is reported invalid, which reads as a bug in the
/// caller rather than as a missing capability.
///
/// Note the asymmetry with the Rust half, which is measured and not incidental:
/// `File::sync_all` does **not** issue this syscall. It issues
/// `fcntl(F_FULLFSYNC)`, so this case is the only `fsync`(2) call site in the
/// pair. Its Rust counterpart is
/// `a_rust_file_sync_all_on_a_routed_descriptor_is_answered_ebadf`.
///
/// WHAT REPLACES THIS WHEN `fsync` IS ADMITTED. The positive invariant is an
/// **honest sync result**: `fsync` returns zero only once the bytes written
/// through that descriptor are durable in the store, and returns an error
/// otherwise -- never zero on a flush that did not happen. Assert it by reading
/// the written bytes back through the client *after* the successful `fsync` and
/// before the descriptor is closed, which is the only ordering where "durable
/// now" is distinguishable from "durable at close".
///
/// **Admitting the syscall is not sufficient here, and this case must not be
/// rewritten as though it were.** An honest sync result cannot be issued until
/// the userspace-NFS flush work lands -- verifier-mismatch recovery, and the
/// strict-remote-persistence mode that is still refused at `open_run`, which
/// are **#108 items 2-3**. A `TRACED_STUBS` row for 95 added before then would
/// buy a call that returns zero with no durability guarantee behind it, which
/// is a worse outcome than the `EBADF` recorded here: it is the
/// silent-wrong-answer shape rather than the loud-refusal shape. If this case
/// goes red because the row was added alone, the replacement assertion is that
/// `fsync` reports an **error**.
#[test]
fn a_routed_fsync_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor(scratch.path(), &host, port, "fsync");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "fsync");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

#[test]
fn routed_pread_preserves_position() {
    check_position("pread");
}

/// `pwrite(fd, "X", 1, 0)` on a routed descriptor is answered `EBADF`.
///
/// MEASURED. `pwrite`(154) has no `TRACED_STUBS` row, while plain `write` on
/// the same descriptor is served. Unlike `pread`, `pwrite` has no public wrapper.
///
/// It is also the second destructive case, and the byte assertions carry the
/// same weight they do for `ftruncate`: a `pwrite` that landed its byte and
/// *then* failed would exit `9` indistinguishably from one that never touched
/// the object. The base file is still `seed\n` on the host and byte-identical
/// in the shadow, so the single `X` this case tried to place at offset 0 went
/// nowhere.
///
/// WHAT REPLACES THIS WHEN `pwrite` IS ADMITTED. The positive invariant is the
/// `pread` case's, in the other direction: the byte lands at the offset named
/// and **nowhere else** -- `Xeed\n`, not `seed\nX` and not `X` alone -- and the
/// descriptor's own position is unchanged afterwards. The "nowhere else" half
/// is the one that needs the shadow read: an implementation that appended, or
/// that truncated and rewrote, would satisfy "the byte is in the file".
#[test]
fn a_routed_pwrite_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor(scratch.path(), &host, port, "pwrite");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "pwrite");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

#[test]
fn routed_rust_seek() {
    check_position("seek");
}

/// `File::try_clone()` on a routed descriptor is answered `EBADF`.
///
/// MEASURED, and this is where the pair earns its existence. `try_clone` does
/// **not** issue the `F_DUPFD`(0) its C twin issues: it issues `fcntl`(92) with
/// command **67**, `F_DUPFD_CLOEXEC`, because `std` sets the close-on-exec
/// variant unconditionally. Same syscall number, different command, and a
/// C-only fixture would have reported the wrong call for Rust's aliasing path.
/// The fcntl shim passes this command through, so the kernel returns
/// `EBADF`. The separate public `dup` wrapper shares the open description.
///
/// WHAT REPLACES THIS WHEN `fcntl` IS ADMITTED. The alias invariant --
/// **shared offsets** -- stated through `std`: the clone and the original name
/// one open file description, so reading through the clone continues where the
/// original stopped, a `seek` through either is visible through the other, and
/// dropping one leaves the other usable. Assert the close-on-exec bit too,
/// since `try_clone` is specified to set it and a `F_DUPFD`-based
/// implementation would silently not.
#[test]
fn a_rust_file_try_clone_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor_std(scratch.path(), &host, port, "try_clone");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "try_clone");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// `File::set_len(2)` on a routed descriptor is answered `EBADF`.
///
/// MEASURED. `set_len` compiles to `ftruncate`(201) -- the same syscall the C
/// half's `ftruncate` case issues, so the pair agrees here as it does for
/// `seek` -- and the kernel answers `EBADF`(9) for a descriptor number it does
/// not own.
///
/// The destructive-case reasoning is the C twin's and applies unchanged: the
/// byte reads on the host and in the shadow are what separate a clean refusal
/// from a truncation that half-landed, and neither the exit code nor
/// `assert_workspace_pristine` could tell them apart.
///
/// WHAT REPLACES THIS WHEN `ftruncate` IS ADMITTED. **Exact truncation**,
/// through `std`: after `set_len(2)` the file is exactly two bytes and they are
/// `se`; after `set_len(8)` it is exactly eight and the tail is zero-filled,
/// `seed\n\0\0\0`. `std` documents both directions of `set_len`, so both are
/// expressible here and both should be asserted -- an implementation that only
/// shortened would pass a one-directional test.
#[test]
fn a_rust_file_set_len_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor_std(scratch.path(), &host, port, "set_len");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "set_len");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// `File::sync_all()` on a routed descriptor is answered `EBADF`.
///
/// MEASURED, and the second place the pair's two halves diverge. `sync_all`
/// does **not** issue `fsync`(95): it issues `fcntl`(92) with command **51**,
/// `F_FULLFSYNC`, which is Darwin's stronger barrier. `File::sync_data` was
/// measured to issue the identical call on this SDK, so **Rust has no
/// `fsync`(2) call site for a `File` at all** -- which is why there is no
/// `sync_data` case: it would be a byte-identical measurement under a different
/// name, and the slate's one-scenario-per-primitive rule excludes it.
///
/// The disposition is `EBADF`(9) with the run surviving, the same as the C
/// half's `fsync`, for the same root cause: `fcntl` has no `TRACED_STUBS` row,
/// so no command of it reaches the overlay. The durability reasoning is the C
/// twin's -- a caller that cannot flush cannot obtain the guarantee it asked
/// for, and `EBADF` tells it to look for a bug in itself instead.
///
/// WHAT REPLACES THIS WHEN `fcntl` IS ADMITTED. An **honest sync result**:
/// `sync_all` returns `Ok(())` only once the bytes written through that `File`
/// are durable in the store, and an `Err` otherwise -- never `Ok` for a flush
/// that did not happen, which is the failure mode `umbra-userspace-stdio.c`
/// characterizes for a different call. Assert it by reading the written bytes
/// back through the client after the `Ok` and before the `File` is dropped.
/// `sync_data`'s own result is worth asserting beside it once the call is
/// reachable, since the two are the same syscall today and need not stay so.
///
/// **Admitting `fcntl` is not sufficient here either**, for the C twin's
/// reason: the honest result this case is waiting on is gated on the
/// userspace-NFS flush work -- verifier-mismatch recovery, and the
/// strict-remote-persistence mode still refused at `open_run`, which are
/// **#108 items 2-3** -- not on the syscall becoming reachable. An `Ok(())`
/// issued before then would be the silent wrong answer, and the replacement
/// assertion in that interim is that `sync_all` returns an `Err`.
#[test]
fn a_rust_file_sync_all_on_a_routed_descriptor_is_answered_ebadf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor_std(scratch.path(), &host, port, "sync_all");

    assert_descriptor_refusal_answered_ebadf(&run, &host, port, "sync_all");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **Served-member control**, the C half: `fstat(fd, &info)` **succeeds** on the
/// very descriptor the four C primitives are refused on.
///
/// MEASURED: `child_exit()` `141` -- the fixture's "the primitive succeeded"
/// status -- a recorded `RunCompleted`, and no post-refusal sentinel, because
/// the fixture never reached the path that writes one.
///
/// Compare with the four C refusals. A served metadata request shows
/// that descriptor calls can succeed on the same kind of routed file.
///
/// WHAT CHANGES WHEN THE OTHERS ARE ADMITTED: nothing here, and that is the
/// point -- this case is the invariant the others are measured against. It
/// **inverts**, though: anything but `141` is a regression rather than
/// progress, and if `fstat` ever starts answering `EBADF` the seven refusal cases
/// stop being evidence of anything and should be read as broken rather than as
/// newly correct.
#[test]
fn a_routed_fstat_is_served_on_the_descriptor_the_others_are_refused_on() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor(scratch.path(), &host, port, "fstat");

    assert_descriptor_control_was_served(&run, &host, port, "fstat");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **Served-member control**, the Rust half: `File::metadata()` **succeeds** on
/// the very descriptor the three Rust primitives are refused on.
///
/// MEASURED, and identical to the C control -- `child_exit()` `141`, a recorded
/// `RunCompleted`, no post-refusal sentinel. `std`'s `metadata` on an open
/// `File` is `fstat`(339), the same syscall the C control issues, so the pair
/// agrees here.
///
/// Both halves are controlled rather than one, for the reason the append pair
/// controls both and for a reason this pair has measured twice: `std` does not
/// reliably reach the same syscall as the obvious C spelling. It does not for
/// `try_clone` and it does not for `sync_all`. So "the Rust side's served
/// member is served" is a separate measurement from the C side's, not a
/// corollary of it, and without it the three Rust refusals would rest on the C
/// control alone.
///
/// WHAT CHANGES WHEN THE OTHERS ARE ADMITTED: nothing, and it inverts the same
/// way the C control does -- anything but `141` here is a regression, and it
/// would invalidate the three Rust refusal cases rather than improve them.
#[test]
fn a_rust_file_metadata_is_served_on_the_descriptor_the_others_are_refused_on() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_descriptor_std(scratch.path(), &host, port, "metadata");

    assert_descriptor_control_was_served(&run, &host, port, "metadata");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

// ===========================================================================
// The no-follow path walk: `O_SEARCH` directory open, `openat` leaf, and what
// `O_NOFOLLOW` means when the final component is a symlink.
//
// Nine cases, and what separates them from the descriptor cases above is
// the question they ask. Those ask "is this call on a routed descriptor served
// or refused". These ask "does the WALK compose, and which COMPONENT does a flag
// govern" -- a path-resolution question, not a descriptor-operation one. The
// five stages are fixed across every case and the fixture's exit code names the
// first one that failed: (a) open the parent with `O_SEARCH`, (b) `openat` the
// leaf, (c) fd metadata, (d) `set_len(0)`, (e) write.
//
// **Stage (d) is NOT this group's finding and no case here asserts on it.** Four
// of the shapes below reach (d) and fail there with `ftruncate`(201)'s `EBADF`,
// which is already characterized by
// `a_rust_file_set_len_on_a_routed_descriptor_is_answered_ebadf` above, under
// umbrella #165. These cases carry (d) only because REACHING it is the proof
// that (a), (b) and (c) composed, and their assertions say exactly that -- the
// stage reached, never the errno. When #165 is fixed they advance to (e) and
// each one's doc comment says what to write in its place.
//
// EVERY DISPOSITION BELOW IS EXECUTED, against live NFS-Ganesha at
// `9e89f60a`, with the rig first validated by routing a shipped case
// (`umbra-userspace-rustio edit`) end to end. Nothing here is predicted.
// ===========================================================================

/// The fixture reached stage (d) -- so (a), (b) and (c) all composed.
///
/// Named for the stage REACHED rather than for `set_len`'s errno, because that
/// errno is #165's and this group asserts on neither it nor its call number.
const WALK_REACHED_SET_LEN: i32 = 155;

/// The fixture was refused at stage (b), the leaf `openat`.
///
/// What the HOST exits for a no-follow symlink leaf, where the refusal is
/// answered to the caller as `ELOOP`(62), and since #167 what the ROUTED run
/// exits for it too -- `o_nofollow_on_a_symlink_leaf_answers_eloop_to_the_tracee`
/// asserts it positively, and that assertion is how the tracee's `ELOOP` is
/// stated at all, because the fixture reports its verdict only by exit status. Two
/// further cases assert they did NOT exit it, which is how "the parent symlink
/// was followed" and "the leaf opens without the flag" are stated.
const WALK_REFUSED_AT_LEAF_OPEN: i32 = 153;

/// What kind of object the harness seeds into the approved workspace.
///
/// The three kinds are the whole point: two of them stop the run before it
/// launches and one does not, which is what makes the refusals a statement about
/// the object's KIND rather than about host-seeding.
enum SeededEntry {
    Fifo,
    Symlink,
    Regular,
}

/// Seed one entry into the workspace `launch` is about to use.
///
/// This runs BEFORE `launch`, which is what makes it work: `launch` creates the
/// workspace with `create_dir_all` and writes `seed.txt` into it, and neither
/// removes anything already there. So the inventory scan the supervisor runs at
/// startup sees this entry, which is the only way to put an object in front of
/// that scan -- a routed run cannot create a FIFO or a symlink the scan would
/// reject, because the scan happens before the tracee exists.
///
/// `libc::mkfifo` rather than a `mkfifo(1)` child, because the utility's exit
/// status would have to be translated back into the errno this needs to not
/// have; it is already a dev-dependency of this crate for `getmntinfo`.
fn seed_workspace_entry(scratch: &Path, kind: SeededEntry) -> PathBuf {
    let prepared = scratch.join("workspace").join("prepared");
    std::fs::create_dir_all(&prepared).expect("the seeded workspace subdirectory");
    let leaf = prepared.join("leaf.txt");
    match kind {
        SeededEntry::Fifo => {
            let mut path = leaf.as_os_str().as_bytes().to_vec();
            path.push(0);
            let made = unsafe { libc::mkfifo(path.as_ptr().cast(), 0o600) };
            assert_eq!(
                made,
                0,
                "mkfifo on the host failed, so the case cannot seed the object it \
                 exists to have refused: errno {}",
                std::io::Error::last_os_error()
            );
        }
        SeededEntry::Symlink => {
            std::fs::write(prepared.join("target.txt"), b"original bytes\n")
                .expect("the symlink's target");
            std::os::unix::fs::symlink("target.txt", &leaf).expect("the seeded symlink");
        }
        SeededEntry::Regular => {
            std::fs::write(&leaf, b"original bytes\n").expect("the seeded regular file");
        }
    }
    leaf
}

/// Run the walk fixture and return umbra's own status and stderr, without
/// requiring that the run ever started.
///
/// A deliberate sibling of `launch` rather than a parameter on it. `launch`
/// scrapes the run id out of the `umbra: run <uuid> prepared` line and **panics
/// when that line is absent** -- correctly, because every case it serves has a
/// run to identify. The two cases below are the ones where no run is ever
/// prepared: the workspace inventory scan refuses before the supervisor reaches
/// that point, so there is no id to scrape and a `Run` cannot be built at all.
/// Folding this into `launch` would mean making its return optional for every
/// caller in this file to buy two.
fn attempt_routed_nofollow(
    scratch: &Path,
    host: &str,
    port: u16,
    case: &str,
) -> (Option<i32>, String) {
    let workspace = scratch.join("workspace");
    let state = scratch.join("state");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let destination = workspace.join("out.txt");
    let registry = registry(scratch, host, port);
    let fixture = rust_fixture_binary(scratch, "umbra-userspace-nofollow", "UMBRA_NOFOLLOW_PATH");
    let output = Command::new(binaries().join("umbra"))
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .arg("--experimental")
        .arg("--")
        .arg(&fixture)
        .arg(case)
        .arg(&destination)
        .stdin(Stdio::null())
        .output()
        .expect("umbra run");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Assert the walk composed all the way to stage (d).
///
/// **What this asserts and what it deliberately does not.** It asserts the
/// STAGE the walk reached: `WALK_REACHED_SET_LEN` means the `O_SEARCH` directory
/// open was served, the `openat` of the leaf relative to that virtual descriptor
/// was served, and `fstat` on the result reported a regular file. It asserts
/// nothing about why (d) then failed -- not the call number, not the errno, not
/// the mechanism. That failure is `ftruncate`(201)'s and it belongs to #165 and
/// to `a_rust_file_set_len_on_a_routed_descriptor_is_answered_ebadf`; a second
/// assertion on it here would pin one defect in two places and make the fix
/// touch both.
///
/// The pre-walk sentinel is what stops the rest from being vacuous: it proves
/// this run was routing into its own shadow before the walk began, so an absent
/// `done` sentinel means the walk stopped rather than that nothing ever ran.
fn assert_walk_composed_through_to_set_len(run: &Run, host: &str, port: u16, case: &str) {
    assert_eq!(
        run.child_exit(),
        WALK_REACHED_SET_LEN,
        "the {case} walk did not reach stage (d): exit {} is a failure at an \
         earlier stage, so the O_SEARCH open, the relative openat and the \
         descriptor's metadata no longer compose:\n{}",
        run.child_exit(),
        run.stderr
    );
    assert!(
        journal_records_completion(run),
        "the {case} walk reached stage (d) but the run recorded no RunCompleted, \
         so the refusal was propagated rather than answered to the tracee"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}live").as_bytes())
        )
        .expect("the pre-walk sentinel is in the run's shadow")
        .as_slice(),
        case.as_bytes(),
        "the {case} walk was not routing into its shadow before it started, so \
         nothing below about where it stopped means anything"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}done").as_bytes())
        ),
        None,
        "the {case} walk wrote its completion sentinel, so it finished every \
         stage -- stage (d) is now served and this case must be rewritten to \
         assert the replacement bytes instead of the stage reached"
    );
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).expect("the seeded base file"),
        b"seed\n",
        "the {case} walk changed the seeded base file's bytes"
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// Assert the no-follow symlink-leaf refusal was ANSWERED to the tracee.
///
/// The post-#167 shape, and every discriminator that used to be negative is now
/// positive. This helper asserted the opposite until the fix landed -- no
/// `finished:` line, no `RunCompleted` -- because an `Err` out of `resolve` is
/// raised rather than answered and the tracee was never resumed. The open arm
/// now returns `Ok(ResolvedAction::Deny(Errno(62)))`, so the refusal reaches
/// `deny_to_tracee`, the tracee is resumed with `ELOOP` in its errno, and it
/// runs on to its own exit.
///
/// **The tracee's `ELOOP` is asserted through the fixture's exit code, because
/// that is the only verdict channel this fixture uses.** Its verdict travels
/// in its exit status alone -- it does not print the errno -- and
/// `deny_to_tracee` logs nothing, so no stream anywhere carries the number 62.
/// What `WALK_REFUSED_AT_LEAF_OPEN` says instead is that stage (b)'s `openat`
/// returned an error AND the leaf was left byte-identical: the same arm of the
/// fixture exits 158, not 153, if the object changed. Which error it was is
/// pinned by the served control rather than by this assertion -- identical
/// tree, identical walk, `O_NOFOLLOW` cleared, and the same leaf opens -- so
/// stage (b) failing here is a statement about the flag and not about symlinks.
///
/// The pre-walk sentinel is what keeps the rest from being vacuous: it proves
/// this run was routing into its own shadow before the walk began, so a
/// stage-(b) exit means the open was refused rather than that nothing ever ran.
fn assert_nofollow_symlink_leaf_was_answered_eloop(run: &Run, host: &str, port: u16, case: &str) {
    assert!(
        !run.stderr.contains("open refuses final symlink"),
        "the final-symlink refusal was raised out of `resolve` rather than \
         answered to the tracee, so the run ended and #167 is back:\n{}",
        run.stderr
    );
    assert_eq!(
        run.child_exit(),
        WALK_REFUSED_AT_LEAF_OPEN,
        "the {case} walk did not report the stage-(b) refusal: exit {} means \
         either the no-follow leaf open was not refused at all, or it was \
         refused and the leaf changed anyway (158), which a refusal ordered \
         before (d) must never do:\n{}",
        run.child_exit(),
        run.stderr
    );
    assert!(
        journal_records_completion(run),
        "the {case} walk was answered its refusal and exited, but the run \
         recorded no RunCompleted, so the denial did not carry it to completion"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}live").as_bytes())
        )
        .expect("the pre-walk sentinel is in the run's shadow")
        .as_slice(),
        case.as_bytes(),
        "the run was not routing into its shadow before the refused open, so \
         nothing above about the run ending means anything"
    );
    assert_eq!(
        read_through_client(
            host,
            port,
            &shadow_leaf(run, format!(".{case}done").as_bytes())
        ),
        None,
        "the run wrote its completion sentinel although stage (b) was refused, \
         so the walk ran past a leaf open it was answered an error for"
    );
    // **The leaf is unmutated** -- the second half of the write-ascending
    // invariant, and the half nothing else here can reach.
    //
    // `assert_workspace_pristine` below is structurally incapable of covering
    // it: that compares HOST workspace entry *names*, and this leaf never exists
    // on the host at all, being built in-run in the shadow. The fixture's own
    // exit 158 does not retire this read-back either, though the reason changed
    // with #167: the refusal no longer ends the run, so the fixture IS resumed
    // and `mutated_before_write` IS evaluated, and a 153 rather than a 158 is
    // the fixture's own verdict that the object was untouched. The two are
    // still not redundant, because they do not share a channel. 158 is the
    // fixture reading the bytes back through its own routed read -- inside the
    // run, through umbra -- while this reads them out of the export through an
    // independent NFSv4 client after the run has ended, so it still holds if
    // the routed read is itself the thing that is wrong. Nor does it presuppose
    // a resumed tracee, where a 158 exists only if the fixture got far enough to
    // run its own check -- though that independence is about what the read-back
    // can prove and not about what still executes here: should the refusal ever
    // harden back into a run-ending raise, the stderr assertion at the head of
    // this helper fires long before the read-back is reached.
    //
    // Spelled out component by component because `shadow_leaf` cannot express
    // this path -- it only appends a suffix to the *destination's* leaf, and this
    // object is a sibling three components deeper.
    let mut leaf = shadow_path(run);
    leaf.pop();
    leaf.extend([
        case.as_bytes().to_vec(),
        b"parent".to_vec(),
        b"target.txt".to_vec(),
    ]);
    assert_eq!(
        read_through_client(host, port, &leaf).as_deref(),
        Some(&b"original bytes\n"[..]),
        "the refused no-follow walk left the leaf changed or missing. Stages (a) \
         through (c) are read-only on the leaf, so a refusal before (d) must \
         leave it byte-identical -- if this fires, the refusal is no longer \
         ordered before the mutation and the defect is far larger than the \
         answered-ELOOP disposition the rest of this helper pins"
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// **The walk-composition baseline: an `O_SEARCH` directory open and an `openat`
/// of a leaf relative to the virtual descriptor it returns both work.**
///
/// This is the case the other four are read against, and it is the one that
/// proves the routed side can walk at all. Nothing in this suite had composed
/// two routed opens before: every other fixture names its target by a whole path
/// and lets the engine resolve it once. Here the first open returns a virtual
/// directory descriptor and the second resolves a name *against that
/// descriptor*, which is a different engine path -- `DirRef::Fd`, with an anchor
/// lookup and an object-identity re-check -- and a third call, `fstat`, then
/// describes the result.
///
/// MEASURED, not predicted: (a) served, returning `fd=4096`, the first number
/// above the `RLIMIT_NOFILE` fence; (b) served, returning `fd=4097`; (c) served,
/// reporting `is_file=true len=15`. The walk then fails at (d).
///
/// **The (d) failure is inherited, not this case's finding.** `set_len` is
/// `ftruncate`(201), already characterized by
/// `a_rust_file_set_len_on_a_routed_descriptor_is_answered_ebadf` under umbrella
/// #165, and this case asserts the stage it reached rather than that errno --
/// see `assert_walk_composed_through_to_set_len`. The mechanism is the kernel's,
/// not a refusal: `ftruncate` is in neither the interposer's replaced
/// symbols nor `abi::TRACED_STUBS`, so it reaches the kernel bare and the kernel
/// has never heard of a descriptor above the fence.
///
/// WHAT REPLACES THIS WHEN #165 IS FIXED. The walk runs to (e) and the fixture
/// exits 0, so this case fails on `child_exit() == 155` rather than passing
/// vacuously. What to write then is the positive invariant the fixture already
/// computes and this assertion cannot reach: the leaf holds exactly
/// `replaced by the no-follow walk\n`, read back through the NFSv4 client, and
/// the `done` sentinel is present.
#[test]
fn a_routed_walk_composes_an_o_search_open_with_an_openat_of_the_leaf() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_nofollow(scratch.path(), &host, port, "safe-path");

    assert_walk_composed_through_to_set_len(&run, &host, port, "safe-path");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **`O_NOFOLLOW` governs the FINAL component only: a symlink in a parent
/// position is followed, and the leaf opens.**
///
/// The tree is `link -> real` with the file at `real/leaf.txt`, and the walk
/// opens `link` at stage (a) and then `leaf.txt` relative to it at stage (b)
/// **with `O_NOFOLLOW` set**. POSIX scopes `O_NOFOLLOW` to the last component,
/// so the parent symlink must be followed and the open must succeed; the host
/// control does exactly that.
///
/// MEASURED: the routed walk agrees with the host and the leaf opens, reaching
/// (d). That makes this case the SCOPE half of the pair whose other half is
/// `o_nofollow_on_a_symlink_leaf_answers_eloop_to_the_tracee`
/// below: without this one, that one would be consistent with a routed run
/// refusing any walk that touches a symlink anywhere, which it does not.
///
/// The assertion that carries that claim is `child_exit() != 153`: 153 is the
/// stage-(b) refusal code, so exiting anything else means the leaf open was not
/// refused, and the parent symlink was therefore followed. The (d) failure it
/// then hits is #165's, asserted as a stage and not as an errno -- see
/// `a_routed_walk_composes_an_o_search_open_with_an_openat_of_the_leaf`.
///
/// WHAT REPLACES THIS WHEN #165 IS FIXED. Same as the baseline's: the walk
/// reaches (e), and what to assert is that `real/leaf.txt` holds the replacement
/// bytes -- read back by its real name, never through `link`, so the assertion
/// is about the object and not about the symlink that found it.
#[test]
fn a_symlink_in_a_parent_component_is_followed_although_the_leaf_open_is_no_follow() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_nofollow(scratch.path(), &host, port, "symlink-in-parent");

    // The scope claim, stated as its own assertion rather than left implicit in
    // the stage code: a refusal at (b) is what a resolver that applied
    // `O_NOFOLLOW` to every component would produce.
    assert_ne!(
        run.child_exit(),
        WALK_REFUSED_AT_LEAF_OPEN,
        "the leaf open was refused although the symlink was in a PARENT \
         component -- `O_NOFOLLOW` is being applied to more than the final \
         component, which is neither what POSIX says nor what the host does:\n{}",
        run.stderr
    );
    assert_walk_composed_through_to_set_len(&run, &host, port, "symlink-in-parent");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **`O_NOFOLLOW` on a symlink LEAF is answered to the tracee as `ELOOP`**, so
/// the program branches on it and runs on. This was #167 and it is now fixed.
///
/// The host answers `ELOOP`(62) to the caller and the program continues, which
/// is what POSIX requires, and the routed run now agrees: the tracee is resumed,
/// the fixture reaches its own stage-(b) exit code 153, and the journal records
/// `RunCompleted`. It used to raise `InvalidPath during overlay: open refuses
/// final symlink` instead -- the tracee was never resumed, there was no
/// `finished:` line, no `RunCompleted`, and the fixture's own exit code was
/// never produced at all, so a program had nothing to branch on.
///
/// MEASURED behaviour before the fix, at `9e89f60a`; the mechanism was read from
/// the source at the same pin. `no_follow` is decoded correctly and has exactly
/// ONE non-test consumer, `umbra-overlay/src/engine.rs`'s `follow_final`
/// computation; with the flag set the resolver does not follow and the final
/// object is a `LogicalSymlink`. The open arm reached there returned
/// `Err(error(ErrorKind::InvalidPath, "open refuses final symlink"))`, and an
/// `Err` out of `resolve` is raised and ends the run -- only an
/// `Ok(ResolvedAction::Deny(Errno))` is answered to the tracee and resumed. The
/// fix is that one arm, now `Ok(ResolvedAction::Deny(Errno(62)))`. This is the
/// same family of pathname refusals as non-empty removal (Refs #81).
/// Exclusive-create collisions now answer EEXIST through Deny as well.
///
/// **Nor is this fix in path resolution, despite being about a path flag.**
/// `resolve_path_follow` has already returned successfully and `lookup` has
/// already run before the `match operation` this arm belongs to is entered; the
/// arm then reads the *already resolved* final object's `stat.kind`. The
/// genuinely resolution-stage raise is the expansion-bound check inside
/// `resolve_path_follow`, which this change deliberately leaves alone. What is
/// new here is the disposition rather than the stage: this is the first of the
/// three to be answered to the tracee instead of raised.
///
/// **`ErrorKind::SymlinkLoop` is deliberately NOT what carries this.** It exists
/// in `umbra-core` and this site still does not use it, which the issue read as
/// the obvious remedy. It is not one: the only production use, the expansion-
/// bound check in `Overlay::resolve_path_follow`, is itself an
/// `Err(error(ErrorKind::SymlinkLoop, ..))` and is therefore raised exactly like
/// the defect was, and nothing in production translates that kind into an errno
/// -- the one `SymlinkLoop => Errno(62)` map in the tree lives in
/// `umbra-platform-macos`'s own test fixtures. Routing through the kind would
/// have reproduced #167 under a different name.
///
/// **This case is non-vacuous in the other direction now.** It reddens if the
/// refusal hardens back into a raise: `assert_nofollow_symlink_leaf_was_answered_eloop`
/// requires the `finished:` line, the stage-(b) code and the `RunCompleted`, and
/// it keeps asserting the leaf is byte-identical -- a softened refusal still must
/// not have touched it.
#[test]
fn o_nofollow_on_a_symlink_leaf_answers_eloop_to_the_tracee() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_nofollow(scratch.path(), &host, port, "symlink-leaf");

    // **THIS CASE WENT RED WHEN F-1 SOFTENED TO A TRACEE `ELOOP` RESPONSE**, by
    // design, and the assertions below are the replacement its predecessor
    // named: the tracee's `ELOOP`(62) via the fixture's own stage-(b) exit code
    // 153, and a `RunCompleted` in the journal. The leaf-unmutated assertion is
    // kept exactly as it was -- a softened refusal still must not have touched
    // the leaf, and that half of the invariant never depended on the
    // disposition.
    assert_nofollow_symlink_leaf_was_answered_eloop(&run, &host, port, "symlink-leaf");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **The follow half of the pair: the SAME symlink leaf opens when the walk does
/// not ask for `O_NOFOLLOW`.**
///
/// Identical tree, identical walk, one bit of difference. This is what makes the
/// case above a statement about `O_NOFOLLOW` rather than about symlinks: without
/// this half, a routed run that refused every symlink leaf under every flag
/// would satisfy it just as well, and the defect would be mis-filed as a blanket
/// symlink refusal with a much larger blast radius than it has.
///
/// MEASURED: the leaf is followed, `fstat` reports the regular file behind it,
/// and the walk reaches (d) -- the same stage the baseline reaches, which is the
/// point. The (d) failure is #165's and is asserted as a stage, not an errno;
/// see `a_routed_walk_composes_an_o_search_open_with_an_openat_of_the_leaf`.
///
/// WHAT REPLACES THIS WHEN #165 IS FIXED. The walk reaches (e) and what to
/// assert is that `target.txt` -- the symlink's target, read back by its own
/// name -- holds the replacement bytes, which is the proof the follow reached
/// the object rather than replacing the link.
#[test]
fn the_same_symlink_leaf_opens_when_the_walk_does_not_ask_for_no_follow() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_nofollow(scratch.path(), &host, port, "symlink-leaf-follow");

    // The run must have SURVIVED, which is the half of the pair this case owns.
    // Its twin asserts the absence of this line; asserting its presence here is
    // what makes the two a controlled comparison rather than two observations.
    assert!(
        run.stderr.contains("finished:"),
        "the walk without `O_NOFOLLOW` also ended the run, so the refusal its \
         twin pins is not about `O_NOFOLLOW` at all and both cases are \
         mis-framed:\n{}",
        run.stderr
    );
    assert_ne!(
        run.child_exit(),
        WALK_REFUSED_AT_LEAF_OPEN,
        "the symlink leaf was refused at stage (b) even without `O_NOFOLLOW`, \
         so the refusal is a blanket one and its twin's framing as a no-follow \
         defect is wrong:\n{}",
        run.stderr
    );
    assert_walk_composed_through_to_set_len(&run, &host, port, "symlink-leaf-follow");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **The routed open-flag decoder admits every `O_SEARCH` combination, including
/// bare `O_EXEC` -- which the host refuses `EISDIR`.** A silent divergence in
/// the permissive direction.
///
/// `O_SEARCH` is not an independent bit on this platform: it is
/// `O_EXEC | O_DIRECTORY` = `0x40100000`. The decoder masks `0x100000`, so the
/// `O_DIRECTORY` half is decoded and the open is served as a plain directory
/// open, while the `O_EXEC` half (`0x40000000`) is dropped with no diagnostic --
/// and `OpenFlags` has no field that could hold it, so the bit is *structurally*
/// unrepresentable rather than merely unhandled. The measured consequence is
/// that a routed open SUCCEEDS where the host answers `EISDIR`(21): umbra is
/// more permissive than the thing it is emulating, which is the direction that
/// does not fail closed.
///
/// Worth naming beside it, because the tree states the opposite principle
/// elsewhere: `at_flags` in the same ABI module *refuses* unmodelled `*at` bits,
/// on the stated grounds that silently forwarding a flag the decode did not
/// represent would execute different semantics from the ones the namespace
/// resolved. `open_flags` applies no such rule.
///
/// **It reports through the export rather than through its exit status**, for
/// the directory-listing fixture's reason: seven results do not fit in one exit
/// code, and an exit code could say that the admitted set changed but never
/// WHICH row changed -- and the row is the finding. The fixture writes one
/// `label=ok` or `label=errno:N` line per combination into the routed workspace
/// and this reads the record back out through the NFSv4 client with nothing
/// mounted.
#[test]
fn the_routed_open_flag_decoder_admits_every_o_search_combination_including_bare_o_exec() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_nofollow(scratch.path(), &host, port, "flagscan");

    assert_eq!(
        run.child_exit(),
        0,
        "the flag scan did not complete:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(&run),
        "the flag scan recorded no RunCompleted"
    );
    // The admitted set, pinned row by row and errno by errno.
    //
    // **THIS IS THE ASSERTION THAT GOES RED WHEN `O_EXEC` IS PROPERLY
    // ADMITTED**, which is the substitution this case carries: the slate asked
    // for a case that reddens when "virtual-dirfd rejection" softens, and there
    // is no such rejection to soften -- `openat` on a virtual dirfd is SERVED at
    // this pin, measured, returning a second virtual descriptor. The real
    // admission point is this row. A decoder that represents the `O_EXEC` bit
    // would answer `EISDIR`(21) to bare `O_EXEC` on a directory, as the host
    // does, and this comparison fails on the exact line that changed -- which is
    // why the errno is in the record and not just the word "refused". Replace
    // `O_EXEC=ok` with `O_EXEC=errno:21` when that lands.
    let expected = "O_RDONLY=ok\n\
                    O_RDONLY|O_DIRECTORY=ok\n\
                    O_RDONLY|O_DIRECTORY|O_CLOEXEC=ok\n\
                    O_SEARCH=ok\n\
                    O_SEARCH|O_CLOEXEC=ok\n\
                    O_EXEC=ok\n\
                    O_RDONLY|O_NOFOLLOW|O_DIRECTORY=ok\n";
    let record = read_through_client(&host, port, &shadow_leaf(&run, b".flagscan"))
        .expect("the flag-scan record is in the run's shadow");
    assert_eq!(
        String::from_utf8_lossy(&record),
        expected,
        "the routed decoder's admitted flag set changed"
    );
    assert_host_write_root_empty(&run);
    assert_workspace_pristine(&run);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

// Both negative coverage controls depend on the complete public wrapper set.
// A replacement of one symbol by another must also force review.
fn checked_interposer_symbols(interpose: &str) -> &str {
    let replaced = interpose
        .split_once("umbra_interposed[]")
        .expect("the interpose array is defined")
        .1
        .split_once("};")
        .expect("the interpose array is terminated")
        .0;
    let symbols = [
        "open", "lseek", "pread", "mmap", "dup", "dup2", "read", "write", "getcwd", "flock",
        "fchmod", "close", "ioctl", "fcntl",
    ];
    assert_eq!(
        replaced.matches("(const void *)umbra_").count(),
        symbols.len()
    );
    for name in symbols {
        assert!(
            replaced.contains(&format!(
                "(const void *)umbra_{name}, (const void *){name}}}"
            )),
            "missing public interposition for {name}"
        );
    }
    replaced
}

/// **`mkfifo` is in neither the interposed set nor `TRACED_STUBS`, so it reaches
/// the kernel bare** -- which is why no FIFO case exists anywhere in this group.
///
/// This is the classification half of a measurement whose behavioural half
/// cannot be shipped. Enumerated here by reading the two tables as text, because
/// both are literal arrays and a keyword grep over either is exactly the kind of
/// evidence that has been wrong in this file before.
///
/// MEASURED CONSEQUENCE, EXECUTED at this pin with an audit probe that is
/// deliberately not shipped: an in-run `mkfifo` answers `ENOENT`(2) and the host
/// workspace stays pristine. The kernel resolves the *host* path, whose parent
/// exists only in this run's shadow, so there is nothing there to make a node
/// in -- and the pristine host is what confirms the kernel-bare classification
/// by measurement rather than by reading the table.
///
/// **NO HANDLING-VERSUS-BLOCKING DISTINCTION IS DRAWN ANYWHERE IN THIS GROUP,
/// IN EITHER DIRECTION.** A named-pipe leaf cannot be constructed at this pin by
/// either route -- in-run `mkfifo` is kernel-bare as asserted here, and a
/// host-seeded FIFO never reaches a tracee at all, as the next case asserts --
/// so nothing here says whether a routed run would handle one correctly, block
/// on one, or refuse one. The `O_NONBLOCK` the fixture sets on every leaf open
/// is a hazard guard on an unreachable shape, not evidence about it: measured
/// host-side, `O_WRONLY` on a FIFO with no reader blocks forever and had to be
/// killed, which would hang the session watchdog rather than fail a case.
///
/// `mknod` is in the same two tables and in neither of them, so it is
/// kernel-bare by the same reading -- but it was never exercised, in this group
/// or by the audit, and this case claims nothing behavioural about it.
/// `mkfifo` is the libc spelling that matters here.
#[test]
fn mkfifo_is_in_neither_the_interposed_set_nor_the_traced_stubs() {
    let abi = include_str!("../../umbra-platform-macos/src/abi.rs");
    let interpose = include_str!("../../umbra-platform-macos/interpose/umbra_interpose.c");

    let stubs = abi
        .split_once("pub const TRACED_STUBS")
        .expect("the traced-stub table is defined in abi.rs")
        .1
        .split_once("\n];")
        .expect("the traced-stub table is terminated")
        .0;
    for call in ["mkfifo", "mknod"] {
        assert!(
            !stubs.contains(&format!("(\"{call}\",")),
            "{call} has a TRACED_STUBS row now, so it is breakpointed rather than \
             kernel-bare and the reason this group ships no FIFO case has changed"
        );
    }

    let replaced = checked_interposer_symbols(interpose);
    for call in ["mkfifo", "mknod"] {
        assert!(
            !replaced.contains(call),
            "{call} is interposed now, so it is no longer kernel-bare"
        );
    }
}

/// **A host-seeded FIFO in the approved workspace stops the run before it
/// launches.** The second of the two refusals that make a FIFO case
/// unconstructible.
///
/// The supervisor walks the approved workspace before the tracee exists and
/// refuses any entry that is not a regular file or a directory. So there is no
/// run, no run id, and no tracee: this case cannot use `launch` at all, because
/// `launch` scrapes the `prepared` line that is never printed.
///
/// MEASURED: `UnsupportedCapability during run.workspace: <path>: only regular
/// files and directories are supported`, with no `prepared` line in the output
/// at all. Together with the kernel-bare `mkfifo` above, this is why the slate's
/// named-pipe case was removed rather than deferred -- it is not a refusal to
/// characterize at a walk stage, it is a pair of refusals at *construction*, one
/// of them before the tracee exists. **No handling-versus-blocking distinction
/// can be drawn here at all**; see the case above.
///
/// The same scan is also why every symlink tree in this group is built IN-RUN:
/// a seeded symlink is refused by the next case's message.
#[test]
fn a_host_seeded_fifo_in_the_approved_workspace_stops_the_run_before_it_launches() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let leaf = seed_workspace_entry(scratch.path(), SeededEntry::Fifo);
    let (status, stderr) = attempt_routed_nofollow(scratch.path(), &host, port, "safe-path");

    assert_ne!(
        status,
        Some(0),
        "the seeded FIFO did not fail the run:\n{stderr}"
    );
    assert!(
        stderr.contains("only regular files and directories are supported"),
        "the run did not stop on the workspace inventory scan's refusal:\n{stderr}"
    );
    assert!(
        !stderr.contains(" prepared"),
        "a run was prepared although the workspace scan refused, so the refusal \
         now happens after the tracee exists and a FIFO case may be \
         constructible after all:\n{stderr}"
    );
    assert!(
        leaf.exists(),
        "the refused run removed the seeded FIFO from the host"
    );
}

/// **A host-seeded symlink in the approved workspace stops the run before it
/// launches** -- which is why every symlink tree in this group is built in-run.
///
/// Refused by name, one arm earlier than the FIFO above: the inventory walk
/// tests `is_symlink()` before it tests for a regular file or directory, so the
/// message is the symlink-specific one. As with the FIFO, there is no run id and
/// no tracee, so `launch` cannot serve this case.
///
/// MEASURED: `UnsupportedCapability during run.workspace: <path>: symbolic links
/// in the approved workspace are not supported`, with no `prepared` line.
///
/// **This is a harness constraint with teeth, not a curiosity.** It is the
/// reason the three symlink cases in this group build their trees with
/// `symlink`(57) inside the run -- which works, because that call *does* have a
/// `TRACED_STUBS` row -- rather than having the harness stage them, which is how
/// every other fixture in this file gets the objects it reads.
#[test]
fn a_host_seeded_symlink_in_the_approved_workspace_stops_the_run_before_it_launches() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let leaf = seed_workspace_entry(scratch.path(), SeededEntry::Symlink);
    let (status, stderr) = attempt_routed_nofollow(scratch.path(), &host, port, "safe-path");

    assert_ne!(
        status,
        Some(0),
        "the seeded symlink did not fail the run:\n{stderr}"
    );
    assert!(
        stderr.contains("symbolic links in the approved workspace are not supported"),
        "the run did not stop on the workspace inventory scan's symlink refusal:\n{stderr}"
    );
    assert!(
        !stderr.contains(" prepared"),
        "a run was prepared although the workspace scan refused the symlink, so \
         symlink trees may no longer need to be built in-run:\n{stderr}"
    );
    assert!(
        leaf.symlink_metadata().is_ok(),
        "the refused run removed the seeded symlink from the host"
    );
}

/// **A host-seeded REGULAR leaf launches and walks exactly as a shadow-created
/// one does** -- so the two refusals above are about the object's KIND, not
/// about host-seeding.
///
/// This is the control that stops the pair above from being read as "host-seeded
/// trees do not work in this harness", which would be a wrong lesson with
/// consequences: it would imply the symlink cases are built in-run for a harness
/// reason rather than because the scan refuses the kind, and it would leave the
/// FIFO's unconstructibility looking like an accident of staging.
///
/// MEASURED: the same seeded location that holds a FIFO in one case and a
/// symlink in another holds a regular file here, the inventory scan admits it,
/// the run is prepared, the tracee launches, and the walk reaches stage (d) with
/// the same `155` the shadow-created baseline reports. The walk itself still
/// builds its own tree in the shadow -- the seeded file's job is to be *present*
/// in front of the scan, not to be walked -- so what this case adds is the
/// admission, not a second walk.
///
/// `assert_workspace_pristine` is deliberately not called here, and this is the
/// one case in the group where that is correct: it asserts the workspace holds
/// exactly `seed.txt`, and this case has put a second entry there on purpose.
/// The seeded leaf's bytes are checked instead.
#[test]
fn a_host_seeded_regular_leaf_launches_and_walks_as_a_shadow_created_one_does() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let leaf = seed_workspace_entry(scratch.path(), SeededEntry::Regular);
    let run = routed_nofollow(scratch.path(), &host, port, "safe-path");

    assert_eq!(
        run.child_exit(),
        WALK_REACHED_SET_LEN,
        "a seeded regular file in the workspace changed where the walk stops, so \
         the inventory scan is doing more than admitting it:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(&run),
        "the run with a seeded regular leaf recorded no RunCompleted"
    );
    assert_eq!(
        std::fs::read(&leaf).expect("the seeded regular leaf"),
        b"original bytes\n",
        "the run changed the seeded base-layer file's bytes on the host"
    );
    assert_host_write_root_empty(&run);
}

/// The link target the symlink-read fixture creates, and the bytes a served
/// `readlink` would hand back. Must match `umbra-userspace-metadata.rs`'s
/// `TARGET`.
const LINK_TARGET: &[u8] = b"target.txt";

/// Assert that the readlink answer lets the fixture complete successfully.
///
/// The symlink cases check exact target bytes and returned length inside the
/// fixture; the regular-file case checks EINVAL. Zero exit and RunCompleted
/// establish continuation, and both shadow sentinels establish routed progress.
/// The independent target read-back also proves that reading the link or
/// answering EINVAL did not change the original file.
fn assert_readlink_answer_completed(run: &Run, host: &str, port: u16, case: &str) {
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert_eq!(run.child_exit(), 0, "{}", run.stderr);
    assert!(journal_records_completion(run));
    assert!(!run.stderr.contains("ReadLink requires set_readlink_buffer"));
    for suffix in ["live", "done"] {
        assert_eq!(
            read_through_client(
                host,
                port,
                &shadow_leaf(run, format!(".{case}{suffix}").as_bytes())
            )
            .as_deref(),
            Some(case.as_bytes())
        );
    }
    let mut leaf = shadow_path(run);
    leaf.pop();
    leaf.extend([
        case.as_bytes().to_vec(),
        b"parent".to_vec(),
        b"target.txt".to_vec(),
    ]);
    assert_eq!(
        read_through_client(host, port, &leaf).as_deref(),
        Some(&b"original bytes\n"[..])
    );
    assert_host_write_root_empty(run);
    assert_workspace_pristine(run);
}

/// The routed call returns the exact target and length, then execution continues.
#[test]
fn a_routed_readlink_on_a_shadow_symlink_answers_the_target() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_metadata(scratch.path(), &host, port, "readlink-shadow");

    assert_readlink_answer_completed(&run, &host, port, "readlink-shadow");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// The routed call returns the exact target and length, then execution continues.
#[test]
fn a_routed_readlinkat_on_a_shadow_symlink_answers_the_target() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_metadata(scratch.path(), &host, port, "readlinkat-shadow");

    assert_readlink_answer_completed(&run, &host, port, "readlinkat-shadow");
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **The host control: the same fixture, the same two cases, outside umbra
/// entirely -- both reach their completion sentinel and exit 0.**
///
/// This runs the identical binary against a plain host tmpdir and independently
/// checks that both syscall forms return the expected target and complete. A
/// failure here identifies a fixture or host problem before attributing a routed
/// failure to umbra.
///
/// **It needs neither Ganesha nor umbra**, so it is not gated on the fixture
/// endpoint and carries no `declared_probe` skip: a mutated `umbra` binary
/// cannot affect a run that never invokes `umbra`. It therefore executes on
/// every host that runs this suite, including the eight probe invocations where
/// the two routed cases skip -- which is exactly when a silently broken fixture
/// would otherwise go unnoticed.
///
/// It checks the same fixture contract as the routed cases: stages (a) and (b)
/// both pass (exit 0 requires bytes equal to `LINK_TARGET`), both sentinels are
/// written, and the
/// link's target is unmutated.
#[test]
fn the_symlink_read_fixture_reaches_its_completion_sentinel_on_the_host() {
    let scratch = tempfile::tempdir().unwrap();
    let fixture = rust_fixture_binary(
        scratch.path(),
        "umbra-userspace-metadata",
        "UMBRA_METADATA_PATH",
    );
    for case in ["readlink-shadow", "readlinkat-shadow"] {
        let root = scratch.path().join(format!("host-{case}"));
        std::fs::create_dir_all(&root).unwrap();
        let destination = root.join("out.txt");
        let status = Command::new(&fixture)
            .arg(case)
            .arg(&destination)
            .stdin(Stdio::null())
            .status()
            .expect("the symlink-read fixture runs on the host");

        assert_eq!(
            status.code(),
            Some(0),
            "{case} did not succeed unrouted on the host; check the fixture and \
             host before attributing a routed failure to umbra"
        );
        // The completion sentinel, which the fixture writes ONLY after the link
        // read returned `LINK_TARGET` and the target read-back matched. Its
        // presence establishes successful continuation on the host, as the routed
        // helper also requires in the shadow.
        let mut done = destination.clone().into_os_string();
        done.push(format!(".{case}done"));
        assert_eq!(
            std::fs::read(PathBuf::from(done)).expect("the host completion sentinel"),
            case.as_bytes(),
            "{case} exited 0 on the host without writing its completion sentinel"
        );
        let mut live = destination.clone().into_os_string();
        live.push(format!(".{case}live"));
        assert_eq!(
            std::fs::read(PathBuf::from(live)).expect("the host pre-sequence sentinel"),
            case.as_bytes(),
            "{case} did not write its pre-sequence sentinel on the host, so that \
             sentinel's presence in a routed shadow would prove nothing"
        );
        // The link resolves to the bytes the fixture wrote, through the link, on
        // the host -- so `LINK_TARGET` is the answer a SERVED routed read owes
        // the tracee, which is what the helper above records as the replacement
        // assertion.
        assert_eq!(
            std::fs::read_link(root.join(case).join("parent").join("link"))
                .expect("the in-run symlink exists on the host")
                .as_os_str()
                .as_bytes(),
            LINK_TARGET,
            "{case} built a link pointing somewhere other than LINK_TARGET, so \
             the routed cases' replacement assertion names the wrong bytes"
        );
        assert_eq!(
            std::fs::read(root.join(case).join("parent").join("target.txt"))
                .expect("the link's target exists on the host"),
            b"original bytes\n",
            "{case} changed the link's target on the host, where nothing is \
             routed -- so the fixture mutates it and the routed \
             target-unmutated assertion proves nothing about umbra"
        );
    }
}

/// **`stat`, `lstat` and legacy `getdirentries` are in neither the
/// interposed set nor `TRACED_STUBS`, so they reach the kernel bare** -- which
/// is why no path-metadata case exists anywhere in this suite.
///
/// This is the classification half of a measurement whose behavioural half
/// CANNOT be shipped, and the reason is the finding: a routed run never sees
/// these calls at all. `stat` issues 338 and `lstat` issues 340 -- measured on
/// this host by scanning each resolved libc stub for the `movz x16, #imm16`
/// preceding its `svc`, which is the same technique `install()` uses -- and
/// neither carries a breakpoint nor is rebound by the interposer. For a path
/// only the run created, the kernel answers `ENOENT`: a wrong answer that looks
/// like a right one. An assertion on it would pin the KERNEL rather than umbra,
/// which is why `umbra-userspace-rustio.rs`'s DELIBERATELY ABSENT block refuses
/// to make one and why `umbra-userspace-nofollow.rs`'s stage (c) takes its
/// metadata from a descriptor instead.
///
/// **THIS IS THE CASE THAT GOES RED WHEN #152 IS FIXED PROPERLY**, and it is the
/// only one of the four this slice adds that does. #152's residual is path
/// `Stat`, and `Access` with a permission bit, on a stored file or directory, refused
/// `ENOTSUP` in `Overlay::resolve`; routing them properly means answering them through an ABI
/// encoder the way `Fstat` already is, and a path `Stat` cannot be answered at
/// all while the calls that issue it carry no breakpoint. So the fix must add
/// rows here, and the moment it does this case fails by name. The two
/// `readlink` cases in this group already assert answered targets and successful
/// completion through the bound output buffer; adding path metadata routing
/// does not change those expectations.
///
/// **WHAT TO WRITE HERE WHEN THAT LANDS**: the remaining negative row
/// assertions invert into positive ones naming the numbers the new rows carry,
/// and this case's name changes with them. The interpose count assertion stays:
/// routing metadata through the tracer must not quietly grow the interposer.
///
/// Enumerated by reading the two tables as TEXT and asserting on LITERALS,
/// because both are literal arrays and a keyword grep over either is exactly the
/// kind of evidence that has been wrong in this file before. Each call is
/// asserted twice, by symbol row and by syscall number, because the two failure
/// modes differ: a row added under a different symbol spelling would slip past
/// the first, and a renumbering would slip past the second. The number
/// assertions are scoped to the table so references in comments don't count.
#[test]
fn stat_lstat_and_legacy_getdirentries_are_bare_but_refill_is_traced() {
    let abi = include_str!("../../umbra-platform-macos/src/abi.rs");
    let interpose = include_str!("../../umbra-platform-macos/interpose/umbra_interpose.c");

    let stubs = abi
        .split_once("pub const TRACED_STUBS")
        .expect("the traced-stub table is defined in abi.rs")
        .1
        .split_once("\n];")
        .expect("the traced-stub table is terminated")
        .0;
    // By symbol row. `("stat",` is not a substring of `("fstat",` and `("lstat",`
    // is not a substring of either, so these three do not alias the rows that DO
    // exist -- which is the reason the open paren is part of every needle.
    for (call, number) in [("stat", "338"), ("lstat", "340"), ("getdirentries", "196")] {
        assert!(
            !stubs.contains(&format!("(\"{call}\",")),
            "{call} has a TRACED_STUBS row now, so it is breakpointed rather \
             than kernel-bare. Every claim in this suite that path metadata \
             cannot reach umbra needs re-measuring, and the fixtures that take \
             their metadata from a descriptor to avoid it can now take it from \
             a path"
        );
        assert!(
            !stubs.contains(number),
            "syscall {number} ({call}) has a TRACED_STUBS row now under some \
             other symbol spelling, so it is breakpointed rather than \
             kernel-bare"
        );
    }
    assert!(stubs.contains("(\"__getdirentries64\", 344, Delivery::Namespace)"));
    // The positive half, and it is what the two `readlink` cases in this group
    // rest on: both numbers must still be breakpointed, or those cases are
    // measuring a kernel-bare call instead of the routed target answer.
    for (call, number) in [("readlink", "58"), ("readlinkat", "473")] {
        assert!(
            stubs.contains(&format!("(\"{call}\", {number}")),
            "{call}({number}) no longer has a TRACED_STUBS row, so a routed \
             link read is kernel-bare and the two target-answer cases in this \
             group are no longer about umbra at all"
        );
    }

    let replaced = checked_interposer_symbols(interpose);
    for call in ["stat", "lstat", "getdirentries", "readlink"] {
        assert!(
            !replaced.contains(call),
            "{call} is interposed now, so it is no longer reached the way this \
             group measured it"
        );
    }
}

/// **A forked child's write and its parent's next write share one offset**
/// (#172's regression case).
///
/// One descriptor, three writes, two processes: the parent writes `seed`, forks,
/// the child writes `child` on the descriptor it inherited, and the parent --
/// after the handshake and the reap -- writes `parent` on the SAME descriptor.
/// POSIX gives those three writes one open file description, so they append in
/// sequence and the object holds `seedchildparent` (15 bytes).
///
/// **It replaces a characterization, as that case's own doc directed.** Until
/// #172 was fixed this sequence produced `seedparent` (10 bytes): a forked
/// child got a copy of every offset, because `track_process` cloned the
/// parent's `ProcessContext` by value, so the parent's third write started
/// where its own first write ended and overwrote the child's bytes. That case
/// pinned the divergent bytes GREEN and said to delete it, not repair it, the
/// day shared offsets landed. The supervisor now keeps one shared position per
/// open file description, and this case asserts the POSIX bytes instead.
///
/// **Why the third write is the whole case.**
/// `a_routed_descriptor_survives_a_fork_and_the_child_s_write_reaches_the_store`
/// measures the first two writes and asserts `seedchild`, and that sequence
/// cannot tell a copied offset from a shared one: both place the child's write
/// at 4. Only a write issued by the PARENT after the child has advanced the
/// position discriminates.
///
/// **Why the verdict is bytes.** A reported position alone cannot prove
/// where the writes landed. Read back through the independent NFS client.
/// The host control below runs the identical
/// binary unrouted and gets the same 15 bytes.
#[test]
fn a_forked_child_s_write_and_its_parent_s_next_write_share_one_offset() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_lifecycle(scratch.path(), &host, port, "sharedofd");

    assert_eq!(
        run.child_exit(),
        0,
        "the three-write fork sequence did not complete, so nothing is \
         measured about offsets:\n{}",
        run.stderr
    );

    // The load-bearing assertion. `seedparent` (10 bytes) is the copied-offset
    // answer #172 measured; `seedchildparent` (15) is POSIX.
    let stored = read_through_client(&host, port, &shadow_path(&run))
        .expect("the shadow object exists in the export");
    assert_eq!(
        stored.as_slice(),
        b"seedchildparent",
        "the parent's post-reap write did not land after the child's bytes on the \
         descriptor they share ({}): {:?}",
        if stored.as_slice() == b"seedparent" {
            "#172 regressed: the fork copied the offset instead of sharing it"
        } else {
            "a disposition nobody has measured"
        },
        String::from_utf8_lossy(&stored)
    );

    // The run was routing when it did it. Without this, every assertion above
    // is equally consistent with a run that never reached the fork.
    let mut live = shadow_path(&run);
    live.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".sharedofdlive");
    assert_eq!(
        read_through_client(&host, port, &live)
            .expect("the pre-sequence sentinel is in the shadow")
            .as_slice(),
        b"sharedofd",
        "the pre-sequence sentinel is not in the shadow, so the sequence above \
         was not measured inside a routed run"
    );
    // And the sequence ran to the end: this case characterizes BYTES, not a
    // refusal, so a missing completion sentinel would mean something else
    // entirely happened.
    let mut done = shadow_path(&run);
    done.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".sharedofddone");
    assert_eq!(
        read_through_client(&host, port, &done)
            .expect("the completion sentinel is in the shadow")
            .as_slice(),
        b"sharedofd",
        "the fixture did not reach its completion sentinel, so the bytes above \
         are a partial sequence rather than the measured disposition"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert!(
        journal_records_completion(&run),
        "the journal has no completion record for a run that finished"
    );
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **A bare forked child's `chdir` moves its own logical working directory and
/// not its parent's** -- the same `ProcessContext` cloning the case above
/// measures as a defect, asked of a field where copying is the correct answer.
///
/// This case ships GREEN, and it is here so the fixture is not a one-sided story
/// about cloning: duplicating the descriptor table breaks POSIX, duplicating the
/// working directory IS POSIX, and both come out of the same
/// `.map(|p| p.context.clone())`.
///
/// **No `exec` anywhere, which is the whole distinction from the shipped
/// `a_forked_child_s_chdir_is_routed_and_its_relative_write_lands_there`
/// shape.** That case's child `exec`s a helper, and an `exec` rebuilds the
/// address space and re-arms the interposer -- so a pass there is equally
/// consistent with the working directory being re-derived at `exec` time rather
/// than cloned at `fork` time. With a bare fork there is no `exec` to re-derive
/// anything, so cloning is the only mechanism left that can produce the split.
///
/// **Both names are asserted, which is what makes it discriminating.** One
/// relative spelling, `leaf.txt`, written twice from two anchors: the child's
/// lands inside `<path>.d` and the parent's lands beside the workspace root. A
/// single shared anchor would put both in one place -- `<path>.d/leaf.txt`
/// holding `parent` and the workspace-root name absent entirely -- which
/// satisfies "the child's write landed somewhere" just as well.
#[test]
fn a_bare_forked_child_s_chdir_does_not_move_its_parent_s_cwd() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_lifecycle(scratch.path(), &host, port, "cwdsplit");

    assert_eq!(
        run.child_exit(),
        0,
        "the bare-fork chdir sequence did not complete:\n{}",
        run.stderr
    );

    // The child's anchor: inside the directory it moved into.
    let mut moved = shadow_path(&run);
    moved
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".d");
    moved.push(b"leaf.txt".to_vec());
    let inner = read_through_client(&host, port, &moved)
        .expect("the child's relative write landed in the directory it chdir'd into");
    assert_eq!(
        inner.as_slice(),
        b"child",
        "the directory the child moved into does not hold the CHILD's bytes. \
         `parent` here means the parent's own relative write resolved against \
         the child's anchor, so the `chdir` moved a working directory the two \
         processes share: {:?}",
        String::from_utf8_lossy(&inner)
    );

    // The parent's anchor: beside the workspace root, where a working directory
    // that never moved resolves a relative name.
    let mut stayed = shadow_path(&run);
    stayed.pop();
    stayed.push(b"leaf.txt".to_vec());
    let outer = read_through_client(&host, port, &stayed)
        .expect("the parent's relative write landed at the launch directory");
    assert_eq!(
        outer.as_slice(),
        b"parent",
        "the parent's relative write is not beside the workspace root, so its \
         own working directory followed the child's: {:?}",
        String::from_utf8_lossy(&outer)
    );

    let mut done = shadow_path(&run);
    done.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".cwdsplitdone");
    assert_eq!(
        read_through_client(&host, port, &done)
            .expect("the completion sentinel is in the shadow")
            .as_slice(),
        b"cwdsplit",
        "the fixture did not reach its completion sentinel"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **An `exec` whose child rebuilt its environment from nothing keeps that child
/// mediated** -- a replaced `argv[0]`, an explicit `PATH`, a marker of the
/// fixture's own, every inherited variable dropped, and `DYLD_INSERT_LIBRARIES`
/// deliberately carried across.
///
/// This case preserves the loader setting. It differs from the shipped
/// `a_forked_child_that_execs_a_different_binary_is_mediated_in_the_new_image`
/// in exactly one respect, which is the respect that matters: that case's child
/// `exec`s with the environment it inherited, so it measures that umbra re-arms
/// the interposer in a new image. This one rebuilds `envp` from scratch first,
/// so it measures that re-arming survives an environment retaining nothing the
/// launch put there except the single variable dyld needs.
///
/// **The preserved set is a set of one, measured rather than assumed.** umbra
/// injects exactly one variable into a supervised launch -- `native.rs` says
/// "One variable, and only dyld's" -- because the interposer's image and its
/// descriptor floor are written into the library's own `__DATA` through the
/// debugger port rather than read from the environment. So a controlled rebuild
/// that keeps `DYLD_INSERT_LIBRARIES` keeps everything mediation depends on.
///
/// Check bytes because creating an object does not prove a write reached the
/// store. The routed_exec_env cases separately check a missing setting.
#[test]
fn an_exec_with_a_rebuilt_environment_keeps_the_child_mediated() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    assert_no_nfs_mount(&host, port, &[scratch.path()], "before the run");
    let run = routed_lifecycle(scratch.path(), &host, port, "execenv");

    assert_eq!(
        run.child_exit(),
        0,
        "the rebuilt-environment exec did not complete. 177 means `execve` \
         returned, so the new image never ran at all:\n{}",
        run.stderr
    );

    // The load-bearing assertion: the exec'd image's own routed write, read
    // back out of the export by a client that shares no resolution code with
    // the run.
    let mut produced = shadow_path(&run);
    produced
        .last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".exec");
    let written = read_through_client(&host, port, &produced)
        .expect("the exec'd image's object exists in the export");
    assert_eq!(
        written.as_slice(),
        b"execenv",
        "the new image's write did not reach the store: {:?}",
        String::from_utf8_lossy(&written)
    );

    let mut done = shadow_path(&run);
    done.last_mut()
        .expect("the shadow path has a leaf")
        .extend_from_slice(b".execenvdone");
    assert_eq!(
        read_through_client(&host, port, &done)
            .expect("the completion sentinel is in the shadow")
            .as_slice(),
        b"execenv",
        "the parent did not reach its completion sentinel, so it never reaped \
         the exec'd child cleanly"
    );
    assert!(
        run.stderr.contains("finished:"),
        "the run did not finish:\n{}",
        run.stderr
    );
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[scratch.path()], "after the run");
}

/// **The host control: the same fixture, all three cases, outside umbra entirely
/// -- every one reaches its completion sentinel and exits 0.**
///
/// This is what makes the three routed cases above say something about umbra,
/// and for `sharedofd` it does more than that: it is the POSIX half of the
/// comparison. Run unrouted against a plain tmpdir, where `fork` shares the
/// open file description the way POSIX requires, the identical binary produces
/// `seedchildparent` -- the 15 bytes the routed case asserts. So a routed
/// `seedparent` (what #172 measured before shared offsets) is umbra's
/// divergence, not a fixture that cannot append all three writes.
///
/// **It needs neither Ganesha nor umbra**, so it is not gated on the fixture
/// endpoint and carries no `declared_probe` skip: a mutated `umbra` binary
/// cannot affect a run that never invokes `umbra`. It therefore executes on
/// every host that runs this suite, including the probe invocations where all
/// three routed cases skip -- which is exactly when a silently broken fixture
/// would otherwise go unnoticed.
///
/// **One test looping three cases rather than three tests**, following
/// `the_symlink_read_fixture_reaches_its_completion_sentinel_on_the_host`: what
/// it asserts is the fixture's own contract, which is one claim about one
/// program.
///
/// Each case runs with its own working directory, which `cwdsplit` requires: its
/// parent writes a RELATIVE name from a directory it never moved, so the
/// unrouted anchor has to be somewhere the case owns rather than wherever cargo
/// happened to start the test binary.
#[test]
fn the_lifecycle_fixture_reaches_its_completion_sentinels_on_the_host() {
    let scratch = tempfile::tempdir().unwrap();
    let fixture = rust_fixture_binary(
        scratch.path(),
        "umbra-userspace-lifecycle",
        "UMBRA_LIFECYCLE_PATH",
    );
    let helper = lifecycle_helper(scratch.path());
    for case in ["sharedofd", "cwdsplit", "execenv"] {
        let root = scratch.path().join(format!("host-{case}"));
        std::fs::create_dir_all(&root).unwrap();
        let destination = root.join("out.txt");
        let status = Command::new(&fixture)
            .arg(case)
            .arg(&destination)
            .env("UMBRA_LIFECYCLE_HELPER", &helper)
            // The unrouted anchor for `cwdsplit`'s parent-side relative write.
            .current_dir(&root)
            .stdin(Stdio::null())
            .status()
            .expect("the lifecycle fixture runs on the host");

        assert_eq!(
            status.code(),
            Some(0),
            "{case} did not succeed unrouted on the host, so the routed cases' \
             assertions are consistent with a broken fixture rather than with \
             umbra"
        );

        // Both sentinels. The completion one is what gives the routed cases'
        // sentinel assertions their meaning.
        for suffix in ["live", "done"] {
            let mut name = destination.clone().into_os_string();
            name.push(format!(".{case}{suffix}"));
            assert_eq!(
                std::fs::read(PathBuf::from(name)).expect("the host sentinel"),
                case.as_bytes(),
                "{case} exited 0 on the host without writing its {suffix} \
                 sentinel, so that sentinel's presence in a routed shadow \
                 would prove nothing"
            );
        }

        // The per-case contract, which is what the routed halves compare
        // against.
        match case {
            // THE POSIX CONTROL. Where the open file description genuinely is
            // shared, all three writes append and the object is 15 bytes --
            // the bytes the routed `sharedofd` case asserts.
            "sharedofd" => assert_eq!(
                std::fs::read(&destination).expect("the host object exists"),
                b"seedchildparent",
                "the three-write sequence does not append on a host where \
                 `fork` shares the offset, so the routed 15-byte assertion \
                 measures nothing about umbra's model"
            ),
            // Two anchors, two objects, one relative spelling -- unrouted,
            // where `chdir` plainly works.
            "cwdsplit" => {
                assert_eq!(
                    std::fs::read(root.join("out.txt.d").join("leaf.txt"))
                        .expect("the child's relative write exists on the host"),
                    b"child",
                    "{case} did not write the child's bytes into the directory \
                     it chdir'd into, on a host where nothing is routed"
                );
                assert_eq!(
                    std::fs::read(root.join("leaf.txt"))
                        .expect("the parent's relative write exists on the host"),
                    b"parent",
                    "{case} did not write the parent's bytes at its own \
                     unmoved anchor, on a host where nothing is routed"
                );
            }
            // The exec'd helper runs and writes, unrouted, with an environment
            // its parent rebuilt -- which pins that the rebuild itself does not
            // break the exec.
            "execenv" => assert_eq!(
                std::fs::read(root.join("out.txt.exec"))
                    .expect("the exec'd helper's object exists on the host"),
                b"execenv",
                "{case}'s rebuilt-environment exec did not produce its object \
                 on the host, so the routed case's assertion is consistent \
                 with a rebuild that breaks `execve` outright"
            ),
            other => panic!("unlisted host case {other}"),
        }
    }
}

// Increment A: process-group membership is observed until the group disappears.
// The provider's tracee and debugserver must remain in this group. A surviving
// group fails qualification; killing the CLI alone is never cleanup evidence.
// Census output goes to regular temporary files, so a full pipe cannot block ps.
// Even an injected hung census is killed and polled, never waited on unboundedly.

// Cleanup qualification is deferred until the caller has recorded its oracles.
// An unknown terminal status stays unknown; it is never synthesized as an exit.
#[derive(Clone, Copy, Debug)]
struct SlateStatus(Option<std::process::ExitStatus>);
impl SlateStatus {
    fn success(self) -> bool {
        self.0.is_some_and(|s| s.success())
    }
    fn code(self) -> Option<i32> {
        self.0.and_then(|s| s.code())
    }
    fn signal(self) -> Option<i32> {
        self.0
            .and_then(|s| std::os::unix::process::ExitStatusExt::signal(&s))
    }
}
impl std::fmt::Display for SlateStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(s) => write!(f, "{s}"),
            None => write!(f, "NOT AVAILABLE"),
        }
    }
}
struct SlateOutput {
    status: SlateStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
fn slate_finish_cleanup() {
    let failures = SLATE_CLEANUP_FAILURES.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    assert!(
        failures.is_empty(),
        "cleanup qualification failed AFTER oracle recording: {failures:?}"
    );
}
fn slate_cleanup_failure(detail: String) {
    SLATE_CLEANUP_FAILURES.with(|slot| slot.borrow_mut().push(detail));
}
thread_local! {
    static SLATE_CLEANUP_FAILURES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    static SLATE_CENSUS_INJECT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static SLATE_CENSUS_EVIDENCE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}
fn slate_census(command: &mut Command, deadline: std::time::Instant) -> Result<String, String> {
    use std::io::{Read, Seek, Write};
    use std::time::{Duration, Instant, SystemTime};
    let started = Instant::now();
    let wall = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_micros();
    let mut out = tempfile::tempfile().map_err(|e| e.to_string())?;
    let mut err = tempfile::tempfile().map_err(|e| e.to_string())?;
    let limit = deadline.min(started + Duration::from_millis(400));
    let budget = limit.saturating_duration_since(started);
    let mut killed = None;
    let mut reaped = None;
    let result = (|| {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(err.try_clone().unwrap())
            .spawn()
            .map_err(|e| e.to_string())?;
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                reaped = Some(started.elapsed().as_micros());
                if killed.is_some() {
                    return Err("census overrun: killed and reaped".into());
                }
                return if status.success()
                    || (command.get_program() == "/bin/ps" && status.code() == Some(1))
                {
                    Ok(())
                } else {
                    Err(format!("census status {status}"))
                };
            }
            if killed.is_none() && Instant::now() + Duration::from_millis(100) >= limit {
                child.kill().map_err(|e| e.to_string())?;
                killed = Some(started.elapsed().as_micros());
            }
            if Instant::now() >= limit {
                return Err("census could not be reaped within its bound; ESCALATE".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    out.rewind().unwrap();
    err.rewind().unwrap();
    let mut stdout = String::new();
    let mut stderr = String::new();
    out.read_to_string(&mut stdout).unwrap();
    err.read_to_string(&mut stderr).unwrap();
    SLATE_CENSUS_EVIDENCE.with(|slot| { if let Some(path)=slot.borrow().as_ref() {
        let row=serde_json::json!({"kind":if result.is_ok() { "READING" } else { "NO_READING" },"started_unix_us":wall,"budget_us":budget.as_micros(),"elapsed_us":started.elapsed().as_micros(),"killed_us":killed,"reaped_us":reaped,"error":result.as_ref().err(),"stdout":stdout,"stderr":stderr});
        writeln!(std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap(),"{row}").unwrap();
    }});
    result.map(|()| stdout)
}

fn slate_census_event(kind: &str, detail: &str) {
    use std::io::Write;
    SLATE_CENSUS_EVIDENCE.with(|slot| {
        if let Some(path) = slot.borrow().as_ref() {
            let row = serde_json::json!({"kind":kind,"detail":detail});
            writeln!(
                std::fs::OpenOptions::new().append(true).open(path).unwrap(),
                "{row}"
            )
            .unwrap();
        }
    });
}
fn slate_group_members(group: u32, deadline: std::time::Instant) -> Result<String, String> {
    let injected = SLATE_CENSUS_INJECT.with(|slot| slot.borrow_mut().take());
    let mut error = "phase budget exhausted before census".to_string();
    for attempt in 1..=3 {
        if deadline.saturating_duration_since(std::time::Instant::now())
            <= std::time::Duration::from_millis(100)
        {
            break;
        }
        slate_census_event("ATTEMPT", &format!("group={group} attempt={attempt}"));
        let mut command = Command::new(injected.as_deref().unwrap_or(Path::new("/bin/ps")));
        if injected.is_some() {
            command.arg("hang-census");
        } else {
            command.args([
                "-g",
                &group.to_string(),
                "-o",
                "pid=,ppid=,pgid=,stat=,command=",
            ]);
        }
        match slate_census(&mut command, deadline) {
            Ok(text) => {
                return Ok(text
                    .lines()
                    .filter(|line| {
                        line.split_whitespace()
                            .nth(2)
                            .is_some_and(|v| v == group.to_string())
                    })
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            Err(reason) => error = reason,
        }
    }
    slate_census_event("NO_READING_EXHAUSTED", &error);
    Err(error)
}

/// #193 (O8): in launchd's session a supervised `umbra run` stays in the launch
/// group only as a relay; the run itself lives in the session S that the
/// relay's guardian leads. `seen` is the latest instant when the guardian was
/// observed as the living relay's child, so S was this run's session then: a process in
/// S that started before `seen` was in S at `seen` (a session id changes only
/// by `setsid`, which cannot yield S, and `setpgid` cannot cross sessions), and
/// so belongs to this run (L39). Outside launchd's session there is no relay.
#[derive(Clone, Copy, Debug)]
struct SlateRunSession {
    sid: i32,
    seen: (u64, u64),
}

/// The run's session, found by parentage: the one `umbra` child of the
/// launched `umbra` (the group's leader) that leads its own session. Native
/// fixtures, whose own children may lead sessions, are never matched.
fn slate_run_session(group: u32) -> Result<Option<SlateRunSession>, String> {
    // The explicit qualification relay uses the real guardian even outside
    // launchd. All other runs retain the existing session admission rule.
    let Some(leader) = slate_process(group as i32)?.filter(|p| {
        p.command == "umbra243relay"
            // SAFETY: getsid reads no memory of ours.
            || (unsafe { libc::getsid(0) } == 1 && p.command == "umbra")
    }) else {
        return Ok(None);
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let seen = (now.as_secs(), u64::from(now.subsec_micros()));
    let guardian = slate_processes()?.into_iter().find(|p| {
        p.ppid == leader.pid
            && p.sid == p.pid
            && p.pid > 1
            && p.command == "umbra"
            && p.start < seen
    });
    // The relay still alive afterwards: the guardian was its unreaped child.
    let still = slate_process(leader.pid)?.is_some_and(|p| p.start == leader.start);
    Ok(guardian
        .filter(|_| still)
        .map(|g| SlateRunSession { sid: g.pid, seen }))
}

/// The run's live session members as census lines in the group census's
/// columns (`pid ppid pgid stat command`), recorded as a SESSION_READING: a
/// witness separate from the group's READING rows and from the ledger's
/// escaped-session census.
fn slate_session_members(session: SlateRunSession) -> Result<String, String> {
    use std::io::Write;
    let lines = slate_processes()?
        .into_iter()
        .filter(|p| p.sid == session.sid && p.start < session.seen)
        .map(|p| {
            let stat = match p.status {
                1 => "I",
                2 => "R",
                3 => "S",
                4 => "T",
                5 => "Z",
                _ => "?",
            };
            format!("{} {} {} {stat} {}", p.pid, p.ppid, p.pgid, p.command)
        })
        .collect::<Vec<_>>()
        .join("\n");
    SLATE_CENSUS_EVIDENCE.with(|slot| {
        if let Some(path) = slot.borrow().as_ref() {
            let row = serde_json::json!({"kind": "SESSION_READING", "sid": session.sid,
                "seen_sec": session.seen.0, "seen_usec": session.seen.1, "stdout": lines});
            writeln!(
                std::fs::OpenOptions::new().append(true).open(path).unwrap(),
                "{row}"
            )
            .unwrap();
        }
    });
    Ok(lines)
}

/// The group census plus, once the run's session is known, its members. The
/// guardian is looked for again on every pass while the relay lives: each
/// verified sighting of the same session advances `seen`, so members the run
/// starts later (providers, debugservers, the tracee) are covered too. Once the
/// relay is gone, the last sighting stands.
fn slate_run_members(
    group: u32,
    deadline: std::time::Instant,
    session: &mut Option<SlateRunSession>,
) -> Result<String, String> {
    let mut members = slate_group_members(group, deadline)?;
    match (slate_run_session(group)?, *session) {
        (Some(found), None) => {
            slate_census_event("RUN_SESSION", &format!("{found:?}"));
            *session = Some(found);
        }
        (Some(found), Some(known)) if found.sid == known.sid => *session = Some(found),
        (Some(found), Some(known)) => {
            // The relay spawns one guardian; a second is a different run.
            return Err(format!("run session changed from {known:?} to {found:?}"));
        }
        (None, _) => {}
    }
    if let Some(found) = *session {
        let in_session = slate_session_members(found)?;
        if !in_session.is_empty() {
            if !members.is_empty() {
                members.push('\n');
            }
            members.push_str(&in_session);
        }
    }
    Ok(members)
}

// #324: green master full-test spans were 19.333–44.855 s (runs
// 44969696993, 46143299654, 46335260290). Quiet-admitted routed comparisons
// were 25.854–53.954 s; another hit 60 s at 360/400 records. 120 s gives
// 2.224x the longest completed comparison; later host load can still cut loudly.
const OFD_RACE_EXECUTION_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

// #324: the same green runs measured 23.191–46.217 s full-test spans.
// Quiet-admitted routed comparisons were 33.757–44.097 s; another hit 60 s
// at 210/400 writes (roughly 114 s projected). 180 s gives 4.082x the longest
// completed comparison. That projection sizes margin, not guaranteed throughput.
const FOUR_HUNDRED_WRITES_EXECUTION_LIMIT: std::time::Duration =
    std::time::Duration::from_secs(180);

/// `slate_bounded` with a rank-11 watch: same 60-second deadline.
fn slate_watched(command: &mut Command, evidence: &Path, watch: &SlateWatch) -> SlateOutput {
    slate_watched_for(command, evidence, watch, std::time::Duration::from_secs(60))
}
fn slate_watched_for(
    command: &mut Command,
    evidence: &Path,
    watch: &SlateWatch,
    timeout: std::time::Duration,
) -> SlateOutput {
    let (output, timed_out) = slate_launch(command, evidence, timeout, Some(watch));
    if timed_out {
        eprintln!("external execution deadline elapsed (limit: {timeout:?})");
        slate_cleanup_failure("external execution deadline elapsed".into());
    }
    output
}
fn slate_bounded(command: &mut Command, evidence: &Path) -> SlateOutput {
    let (output, timed_out) =
        slate_bounded_for(command, evidence, std::time::Duration::from_secs(60));
    if timed_out {
        eprintln!("external execution deadline elapsed (limit: 60s)");
        slate_cleanup_failure("external execution deadline elapsed".into());
    }
    output
}
fn slate_bounded_for(
    command: &mut Command,
    evidence: &Path,
    timeout: std::time::Duration,
) -> (SlateOutput, bool) {
    slate_launch(command, evidence, timeout, None)
}
/// #205: end a timed-out run debugger-last. The launched `umbra` (in a
/// terminal, the supervisor; in launchd's session, the relay, whose death
/// starts the guardian's own debugger-last ending of session S) is ended
/// first, so the platform provider tears its sessions down in order. Then
/// wait until no live member of the run's group or session is a debugserver
/// or traced, capped at 3 s + 4 s per debugserver seen at the first reading
/// (the platform's worst case, emergency path included). Only then may the
/// group be killed: killing a debugserver while its program is held hands the
/// program to launchd as a zombie nobody collects.
///
/// Returns what the drain read ([`SlateDrain`]).
///
/// A census that cannot be read is never taken as "nothing left": the
/// drain keeps waiting to its cap and records the error.
fn slate_debugger_last(
    child: &mut std::process::Child,
    group: u32,
    run_session: &mut Option<SlateRunSession>,
) -> SlateDrain {
    use std::time::Duration;
    let _ = child.kill();
    slate_drain(
        |bound| slate_run_members(group, bound, run_session),
        slate_traced,
        Duration::from_secs(3),
        Duration::from_secs(4),
    )
}

/// What the debugger-last drain read (#205): the debugservers seen at the
/// first readable census (D), the cap that followed from it, whether the cap
/// was reached, and the last census error, if any census failed.
#[derive(Debug)]
struct SlateDrain {
    debuggers: usize,
    cap: std::time::Duration,
    exceeded: bool,
    census_error: Option<String>,
}

/// The drain loop behind [`slate_debugger_last`]: wait until a readable census
/// shows no live debugserver and no traced member, capped at `base + per * D`
/// from the first readable census (`base + per` until there is one).
fn slate_drain(
    mut members: impl FnMut(std::time::Instant) -> Result<String, String>,
    traced: impl Fn(i32) -> Option<bool>,
    base: std::time::Duration,
    per: std::time::Duration,
) -> SlateDrain {
    use std::time::{Duration, Instant};
    let live = |line: &&str| {
        !line
            .split_whitespace()
            .nth(3)
            .is_some_and(|stat| stat.starts_with('Z'))
    };
    let start = Instant::now();
    let mut first: Option<(usize, Duration)> = None;
    let mut census_error = None;
    loop {
        let cap = first.map_or(base + per, |(_, cap)| cap);
        match members(start + cap) {
            Ok(members) => {
                let debuggers = members
                    .lines()
                    .filter(live)
                    .filter(|line| line.contains("debugserver"))
                    .count();
                let any_traced = members
                    .lines()
                    .filter(live)
                    .filter_map(|line| line.split_whitespace().next()?.parse().ok())
                    // A trace state that cannot be read is not "untraced": it
                    // keeps the drain waiting, as an unreadable census does.
                    .any(|pid| traced(pid) != Some(false));
                let (d, cap) =
                    *first.get_or_insert_with(|| (debuggers, base + per * debuggers.max(1) as u32));
                if debuggers == 0 && !any_traced {
                    return SlateDrain {
                        debuggers: d,
                        cap,
                        exceeded: false,
                        census_error,
                    };
                }
                if start.elapsed() >= cap {
                    return SlateDrain {
                        debuggers: d,
                        cap,
                        exceeded: true,
                        census_error,
                    };
                }
            }
            Err(error) => {
                census_error = Some(error);
                if start.elapsed() >= cap {
                    return SlateDrain {
                        debuggers: first.map_or(0, |(d, _)| d),
                        cap,
                        exceeded: true,
                        census_error,
                    };
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Whether `pid` is traced (`PROC_FLAG_TRACED`), read-only; `None` when its
/// record cannot be read.
fn slate_traced(pid: i32) -> Option<bool> {
    // SAFETY: plain old data, filled by proc_pidinfo below.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: `info` is writable for `size` bytes.
    let got = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (got == size).then_some(info.pbi_flags & 2 != 0) // PROC_FLAG_TRACED
}

/// #205: the drain never reads an unavailable census as nothing left.
#[test]
fn slate_drain_never_reads_an_unavailable_census_as_empty() {
    use std::time::{Duration, Instant};
    let (base, per) = (Duration::from_millis(30), Duration::from_millis(40));
    let start = Instant::now();
    let drain = slate_drain(
        |_| Err("census unavailable".into()),
        |_| Some(false),
        base,
        per,
    );
    assert!(drain.exceeded, "an unread census drained: {drain:?}");
    assert!(
        start.elapsed() >= base + per,
        "returned before its cap: {drain:?}"
    );
    assert_eq!(drain.census_error.as_deref(), Some("census unavailable"));
    let mut calls = 0;
    let drain = slate_drain(
        |_| {
            calls += 1;
            if calls == 1 {
                Err("transient".into())
            } else {
                Ok(String::new())
            }
        },
        |_| Some(false),
        base,
        per,
    );
    assert!(!drain.exceeded, "a readable empty census drains: {drain:?}");
    assert_eq!(drain.census_error.as_deref(), Some("transient"));
    let drain = slate_drain(
        |_| Ok("4242 1 4242 S /usr/bin/debugserver".into()),
        |_| Some(false),
        base,
        per,
    );
    assert!(drain.exceeded && drain.debuggers == 1, "{drain:?}");
    // A live member whose trace state cannot be read keeps the drain waiting.
    let start = Instant::now();
    let drain = slate_drain(
        |_| Ok("4343 1 4343 S /bin/sleep".into()),
        |_| None,
        base,
        per,
    );
    assert!(
        drain.exceeded,
        "an unreadable trace state drained: {drain:?}"
    );
    assert!(start.elapsed() >= base + per, "{drain:?}");
}

/// #205 (D-A): whether the cleanup must drain debugger-last before it kills
/// anything: the run exited on its own (`exited`), it was not drained already,
/// and members are left (`live` in its group or session, `escaped` from it).
fn slate_drain_before_kill(drained: bool, exited: bool, live: usize, escaped: usize) -> bool {
    !drained && exited && (live > 0 || escaped > 0)
}

/// #205 (D-A): after a normal exit that leaves members, the cleanup drains
/// before any kill, once; a run already drained (timed out) or with nothing
/// left does not.
#[test]
fn slate_normal_exit_drains_before_any_kill() {
    assert!(
        slate_drain_before_kill(false, true, 2, 0),
        "live members left"
    );
    assert!(
        slate_drain_before_kill(false, true, 0, 1),
        "an escaped member left"
    );
    assert!(
        !slate_drain_before_kill(true, true, 2, 0),
        "drained once already"
    );
    assert!(!slate_drain_before_kill(false, true, 0, 0), "nothing left");
    assert!(
        !slate_drain_before_kill(false, false, 2, 0),
        "still running: not an exit"
    );
}

/// #205: the cleanup census's budget after a debugger-last ending with `d`
/// debugservers: the guardian's drain cap (3 s + 4 s per debugserver), its
/// sweep (3 s) and its supervisor reap (1 s), plus a 2 s census margin.
fn slate_cleanup_budget(d: usize) -> std::time::Duration {
    std::time::Duration::from_secs(9) + std::time::Duration::from_secs(4) * d.max(1) as u32
}

/// #205: the start of a case's window for [`slate_launchd_zombies`], in the
/// units `proc_bsdinfo` reports start times in.
fn slate_zombie_window() -> (u64, u64) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    (d.as_secs(), u64::from(d.subsec_micros()))
}

/// #205 per-case guard: launchd-parented zombies of this user whose image is a
/// fixture of this suite (`umbra-userspace-*`, `umbra-slate-*`, `umbra-fix-*`,
/// by process name, `pbi_name`) and that started inside the case's window. A
/// failed census is reported as no reading.
///
/// The group census accepts zombies that are still in the run's group as
/// dead-table residue. A zombie **under launchd** is different: when a
/// debugger process ends while its program has started exiting, the kernel
/// hands the program to launchd, which never collects it, and it stays until a
/// reboot. Counting only: nothing is signalled on this basis.
fn slate_launchd_zombies(since: (u64, u64)) -> Vec<String> {
    let Ok(out) = Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,stat="])
        .output()
    else {
        return vec!["ps unavailable: no reading".into()];
    };
    // A failed census is no reading, never "no zombies".
    if !out.status.success() {
        return vec![format!(
            "ps failed ({}): no reading: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )];
    }
    // SAFETY: getuid has no arguments.
    let uid = unsafe { libc::getuid() };
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [pid, ppid, stat] = fields[..] else {
            continue;
        };
        if ppid != "1" || !stat.starts_with('Z') {
            continue;
        }
        let Ok(pid) = pid.parse::<i32>() else {
            continue;
        };
        // SAFETY: plain old data, filled by proc_pidinfo below.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: `info` is writable for `size` bytes; arg 1 asks for the
        // zombie fallback.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                1,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if got != size
            || info.pbi_status != libc::SZOMB
            || info.pbi_ppid != 1
            || info.pbi_uid != uid
        {
            continue;
        }
        let start = (info.pbi_start_tvsec, info.pbi_start_tvusec);
        // `pbi_comm` keeps 15 bytes (`umbra-userspace-spawn` reads as
        // `umbra-userspace`); `pbi_name` keeps the name to 32 bytes.
        let c_name = |raw: &[libc::c_char]| -> String {
            raw.iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8 as char)
                .collect()
        };
        let name = match c_name(&info.pbi_name) {
            long if !long.is_empty() => long,
            _ => c_name(&info.pbi_comm),
        };
        let ours = ["umbra-userspace-", "umbra-slate-", "umbra-fix-"]
            .iter()
            .any(|prefix| name.starts_with(prefix));
        if ours && start >= since {
            found.push(format!("{pid} {name} start={}.{:06}", start.0, start.1));
        }
    }
    found
}

fn slate_launch(
    command: &mut Command,
    evidence: &Path,
    timeout: std::time::Duration,
    watch: Option<&SlateWatch>,
) -> (SlateOutput, bool) {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    let zombie_window = slate_zombie_window();
    SLATE_CENSUS_EVIDENCE
        .with(|slot| *slot.borrow_mut() = Some(evidence.with_extension("census.jsonl")));
    std::fs::write(evidence.with_extension("census.jsonl"), "").unwrap();
    let mut watched = SlateWatchState::default();
    if let Some(watch) = watch {
        // The observer appends and every reader decodes the whole directory,
        // so records left by an earlier launch against this evidence root
        // would count as this one's.
        slate_fresh_dir(&watch.signals);
        if let Some(observer) = &watch.observer {
            command
                .env("DYLD_INSERT_LIBRARIES", observer)
                .env("UMBRA_SLATE_SIGNAL_DIR", &watch.signals);
        }
    }
    let collected =
        std::sync::Arc::new(std::sync::Mutex::new([Vec::<u8>::new(), Vec::<u8>::new()]));
    let retain = |detail: &str| {
        let bytes = collected.lock().unwrap();
        std::fs::write(evidence.with_extension("stdout"), &bytes[0]).unwrap();
        std::fs::write(evidence.with_extension("stderr"), &bytes[1]).unwrap();
        let stderr = String::from_utf8_lossy(&bytes[1]);
        let tracee = stderr
            .lines()
            .find(|line| line.contains("finished:"))
            .unwrap_or("tracee_status=NOT AVAILABLE");
        std::fs::write(
            evidence.with_extension("cleanup"),
            format!("{detail}\n{tracee}\n"),
        )
        .unwrap();
    };
    let ledgered = watch.is_some_and(|w| w.ledger || w.directory_barrier.is_some());
    // The #284 and held exit commands' pre_exec creates and verifies a fresh session.
    // Making it a group leader first would make that setsid fail with EPERM.
    if !command.get_envs().any(|(key, value)| {
        key == "UMBRA_F284_OWN_SESSION" && value == Some(std::ffi::OsStr::new("1"))
    }) {
        command.process_group(0);
    }
    command
        .stdin(if ledgered {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let capture_enabled = command.get_envs().any(|(key, value)| {
        key == "UMBRA_DEADLINE_CAPTURE" && value.is_some_and(|value| value == "1")
    });
    let mut child = command.spawn().expect("bounded launch");
    let group = child.id();
    watched.input = child.stdin.take();
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    for (which, mut pipe) in [
        (0, Box::new(out) as Box<dyn Read + Send>),
        (1, Box::new(err) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        let collected = collected.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            let result = loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break Ok(collected.lock().unwrap()[which].clone()),
                    Ok(n) => collected.lock().unwrap()[which].extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => break Err(e),
                }
            };
            let _ = tx.send((which, result));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let mut census_error = None;
    let mut group_kills = 0;
    let mut census = String::new();
    let mut timed_out = false;
    let mut members = String::new();
    let mut run_session = None;
    let status = loop {
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        if deadline.saturating_duration_since(Instant::now()) > Duration::from_millis(400) {
            match slate_run_members(group, deadline, &mut run_session) {
                Ok(found) => {
                    census.push_str(&found);
                    census.push('\n');
                    members = found;
                }
                Err(error) => {
                    census_error = Some(error);
                    break None;
                }
            }
        }
        if let Some(sampled) = watch.and_then(|watch| watch.sampled.as_ref()) {
            sampled(group, &members);
        }
        if let Some(watch) = watch {
            watched.session = run_session;
            let stdout = collected.lock().unwrap()[0].clone();
            if let Err(error) = watched.poll(watch, group, &stdout, &members) {
                census_error = Some(error);
                break None;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20)); // polling, never fixture ordering
    };
    // The run's direct process can end between two samples; a held provider
    // still waits for one.
    if let Some(sampled) = watch.and_then(|watch| watch.sampled.as_ref()) {
        if let Ok(found) = slate_run_members(group, deadline, &mut run_session) {
            sampled(group, &found);
        }
    }
    if watch.is_some() {
        watched.snapshot(group, "direct-exit-or-deadline");
    }
    // The ledger's stdin is closed here, so a fixture still waiting for an
    // acknowledgment reads EOF rather than blocking past its own process.
    drop(watched.input.take());
    let mut grace_budget = Duration::from_secs(10);
    if timed_out || census_error.is_some() {
        if timed_out && capture_enabled {
            deadline_capture::capture(
                child.id() as i32,
                run_session.map(|session| session.sid),
                evidence,
            );
        }
        // #205: end the run debugger-last before the group kill, and give the
        // cleanup census room for the guardian's own drain and sweep in SID 1.
        let SlateDrain {
            debuggers,
            cap,
            exceeded,
            census_error: drain_error,
        } = slate_debugger_last(&mut child, group, &mut run_session);
        grace_budget = grace_budget.max(slate_cleanup_budget(debuggers));
        slate_census_event(
            "DRAIN",
            &format!(
                "debuggers={debuggers} cap={cap:?} exceeded={exceeded} census_error={drain_error:?} grace={grace_budget:?}"
            ),
        );
        eprintln!(
            "{}: #205 drain: D={debuggers} cap={cap:?} exceeded={exceeded} census_error={drain_error:?} cleanup grace={grace_budget:?}",
            evidence.display()
        );
        // SAFETY: this child was launched as leader of its own process group.
        unsafe {
            libc::kill(-(group as i32), libc::SIGKILL);
            group_kills += 1;
        }
    }
    let mut grace = Instant::now() + grace_budget;
    // A timed-out or census-failed run was already drained debugger-last.
    let mut drained = timed_out || census_error.is_some();
    let mut status = status;

    let mut pipes: [Option<Vec<u8>>; 2] = [None, None];
    let mut cleanup_failure = None;
    let mut zombies = String::new();
    loop {
        if status.is_none() {
            status = child.try_wait().unwrap();
        }
        while let Ok((which, bytes)) = rx.try_recv() {
            match bytes {
                Ok(bytes) => pipes[which] = Some(bytes),
                Err(e) => {
                    cleanup_failure = Some(format!("cleanup FAILED: pipe read: {e}"));
                }
            }
        }
        if cleanup_failure.is_some() {
            break;
        }
        if grace.saturating_duration_since(Instant::now()) <= Duration::from_millis(100) {
            cleanup_failure =
                Some("cleanup UNMEASURABLE: insufficient remaining census/reap budget".into());
            break;
        }
        let members = match slate_run_members(group, grace, &mut run_session) {
            Ok(members) => members,
            Err(error) => {
                cleanup_failure = Some(format!("cleanup UNMEASURABLE: {error}"));
                break;
            }
        };
        census.push_str(&members);
        census.push('\n');
        zombies = members
            .lines()
            .filter(|line| {
                line.split_whitespace()
                    .nth(3)
                    .is_some_and(|v| v.starts_with('Z'))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let live = members
            .lines()
            .filter(|line| {
                !line
                    .split_whitespace()
                    .nth(3)
                    .is_some_and(|v| v.starts_with('Z'))
            })
            .collect::<Vec<_>>();
        // Ledger census: every announced child by birth identity, whatever
        // session or group it is in now (R3). No reading is UNMEASURABLE.
        let (escaped, unannounced) = match watched.ledger_census(group) {
            Ok(found) => found,
            Err(error) => {
                cleanup_failure = Some(format!("cleanup UNMEASURABLE: ledger: {error}"));
                break;
            }
        };
        if !unannounced.is_empty() {
            cleanup_failure = Some(format!(
                "cleanup FAILED: unannounced descendant(s) outside the group: {unannounced:?}"
            ));
            break;
        }
        if status.is_some()
            && live.is_empty()
            && escaped.is_empty()
            && pipes.iter().all(Option::is_some)
        {
            break;
        }
        if grace.saturating_duration_since(Instant::now()) <= Duration::from_millis(400) {
            cleanup_failure=Some(format!("cleanup FAILED: grace exhausted with live={live:?}, escaped={escaped:?}, direct_status={status:?}, pipes_complete={}",pipes.iter().all(Option::is_some)));
            break;
        }
        // #205 (D-A): a run that exited on its own but left members is ended
        // debugger-last too: drain first (3 s + 4 s per debugserver, the same
        // cap), then read again before any kill. Its grace pauses meanwhile.
        if slate_drain_before_kill(drained, status.is_some(), live.len(), escaped.len()) {
            drained = true;
            let started = Instant::now();
            let drain = slate_drain(
                |bound| slate_run_members(group, bound, &mut run_session),
                slate_traced,
                Duration::from_secs(3),
                Duration::from_secs(4),
            );
            grace += started.elapsed();
            slate_census_event(
                "DRAIN",
                &format!(
                    "normal-exit debuggers={} cap={:?} exceeded={} census_error={:?}",
                    drain.debuggers, drain.cap, drain.exceeded, drain.census_error
                ),
            );
            continue;
        }
        slate_census_event(
            "PROGRESS",
            "poll/reap direct child, drain pipes and signal survivors with grace remaining",
        );
        // An escaped child is signalled only by the PID whose birth identity
        // the census above just matched, so a recycled PID is never touched.
        for birth in &escaped {
            slate_census_event("LEDGER_KILL", &format!("{birth:?}"));
            unsafe {
                libc::kill(birth.pid, libc::SIGKILL);
            }
            group_kills += 1;
        }
        // Signal live PIDs only. Zombies are already dead and cannot be killed.
        if status.is_some() {
            for line in &live {
                let pid = line
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<i32>()
                    .unwrap();
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                group_kills += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(error) = census_error.as_ref() {
        cleanup_failure = Some(format!("cleanup UNMEASURABLE during execution: {error}"));
    }
    if let Some(watch) = watch {
        watched.snapshot(group, "after-cleanup");
        watched.retain(watch, evidence);
    }
    let buffered = collected.lock().unwrap();
    let output = SlateOutput {
        status: SlateStatus(status),
        stdout: pipes[0].take().unwrap_or_else(|| buffered[0].clone()),
        stderr: pipes[1].take().unwrap_or_else(|| buffered[1].clone()),
    };
    drop(buffered);
    std::fs::write(evidence.with_extension("stdout"), &output.stdout).unwrap();
    std::fs::write(evidence.with_extension("stderr"), &output.stderr).unwrap();
    let launchd_zombies = slate_launchd_zombies(zombie_window);
    if !launchd_zombies.is_empty() && cleanup_failure.is_none() {
        cleanup_failure = Some(format!(
            "cleanup FAILED: launchd-parented zombies of this case (#205): {launchd_zombies:?}"
        ));
    }
    if let Some(error) = cleanup_failure {
        slate_census_event(
            if error.contains("UNMEASURABLE") {
                "NO_READING_EXHAUSTED"
            } else {
                "TERMINAL_FAILURE"
            },
            &error,
        );
        retain(&format!("{error}; supervisor_status={:?} timed_out={timed_out} group={group} zombies={zombies:?}\n{census}",output.status));
        slate_cleanup_failure(format!("{}: {error}", evidence.display()));
    } else {
        let disposition = if zombies.is_empty() {
            "cleanup CLEAN"
        } else {
            "cleanup ZOMBIES_ONLY: no live survivors; accepted dead-table residue"
        };
        std::fs::write(evidence.with_extension("cleanup"),format!("{disposition}; status={} timed_out={timed_out} group_kills={group_kills} group={group} final_live_members=0 pipes=EOF direct_child=reaped zombies={zombies:?}\n{census}",output.status)).unwrap();
    }
    (output, timed_out)
}

// Rank-11 additions to the launcher (owner scope S3, design-gate R2/R3).
// `slate_launch` with a watch adds three things and changes nothing else:
//  - the test-only signal observer dylib, injected by environment into the
//    launched tree (a native fixture, or `umbra` and the providers it starts);
//  - external snapshots of PID/PPID/PGID/SID/terminal/foreground group from
//    `proc_pidinfo`, at launch, on every new delivery record, at the direct
//    child's exit and after cleanup -- never from the processes themselves;
//  - a birth-identity ledger for fixture children that leave the group.
// Group census, deadline, grace and the L26 taxonomy are the r10 code above.
/// Told the launched process and every group sample (`pid ppid ...` lines) as it
/// is taken.
type SampleWatch = Box<dyn Fn(u32, &str)>;
struct SlateWatch {
    sampled: Option<SampleWatch>,
    directory_barrier: Option<Box<dyn Fn() -> Result<(), String>>>,
    receipts: Option<StoppedReceipts>,
    observer: Option<PathBuf>,
    signals: PathBuf,
    ledger: bool,
}
impl SlateWatch {
    fn new(scratch: &Path, evidence: &Path, ledger: bool) -> SlateWatch {
        SlateWatch {
            sampled: None,
            directory_barrier: None,
            receipts: None,
            observer: Some(slate_observer(scratch)),
            signals: evidence.with_extension("signals"),
            ledger,
        }
    }
}

/// A process's birth identity: its PID and the start time `proc_pidinfo`
/// reports. A PID whose start time differs is a different process.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SlateBirth {
    pid: i32,
    start: (u64, u64),
}

#[derive(Default)]
struct SlateWatchState {
    stopped: Vec<SlateBirth>,
    receipt_dir: Option<PathBuf>,
    input: Option<std::process::ChildStdin>,
    ledger: Vec<SlateBirth>,
    announced: usize,
    delivered: usize,
    launched: bool,
    members: std::collections::BTreeSet<i32>,
    snapshots: Vec<serde_json::Value>,
    /// #193 (O8): the run's session in launchd's session, once found.
    session: Option<SlateRunSession>,
}
struct StoppedReceipts {
    dir: PathBuf,
    listener: std::os::unix::net::UnixListener,
}
impl SlateWatchState {
    fn observe_stopped(&mut self, receipts: &StoppedReceipts, group: u32) -> std::io::Result<()> {
        use std::io::{BufRead, Write};
        let dir = &receipts.dir;
        let i = self.stopped.len();
        let mut reply = None;
        let request = dir.join(format!("birth{i}"));
        let (pid, start) = match receipts.listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
                let mut line = String::new();
                std::io::BufReader::new(&mut stream).read_line(&mut line)?;
                std::fs::write(dir.join("phase"), &line)?;
                #[derive(serde::Deserialize)]
                struct Phase {
                    child: i32,
                    start_sec: u64,
                    start_usec: u64,
                }
                let phase: Phase = serde_json::from_str(&line)?;
                reply = Some(stream);
                (phase.child, (phase.start_sec, phase.start_usec))
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !request.try_exists()? {
                    return Ok(());
                }
                serde_json::from_slice(&std::fs::read(request)?)?
            }
            Err(e) => return Err(e),
        };
        let birth = SlateBirth { pid, start };
        let sample = slate_pidinfo_with_zombies(pid, true)?
            .ok_or_else(|| std::io::Error::other("missing stopped child"))?;
        if sample.start != start || sample.ppid == 1 || self.stopped.contains(&birth) {
            return Err(std::io::Error::other("invalid stopped birth"));
        }
        self.stopped.push(birth);
        self.receipt_dir = Some(dir.clone());
        if !self.ledger.contains(&birth) {
            self.ledger.push(birth);
        }
        self.snapshot(group, "stopped");
        let row = self.snapshots.last().unwrap();
        if !row["processes"].as_array().is_some_and(|members| {
            members
                .iter()
                .any(|p| p["pid"] == pid && p["start_sec"] == start.0 && p["start_usec"] == start.1)
        }) {
            return Err(std::io::Error::other("stopped child absent from sample"));
        }
        std::fs::write(
            dir.join("observed"),
            serde_json::to_vec(
                &self
                    .stopped
                    .iter()
                    .map(|b| (b.pid, b.start))
                    .collect::<Vec<_>>(),
            )?,
        )?;
        if let Some(mut stream) = reply {
            stream.write_all(b"E")
        } else {
            std::fs::write(dir.join(format!("ack{i}")), b"ok")
        }
    }
    fn sample_birth(&self, birth: &SlateBirth) -> Result<Option<SlateProcess>, String> {
        if !self.stopped.contains(birth) {
            return slate_process(birth.pid);
        }
        let sample = slate_pidinfo_with_zombies(birth.pid, true)
            .map_err(|e| e.to_string())?
            .filter(|p| p.start == birth.start);
        if let Some(p) = &sample {
            if p.ppid == 1 {
                std::fs::write(
                    self.receipt_dir.as_ref().unwrap().join("handoff"),
                    p.pid.to_string(),
                )
                .map_err(|e| e.to_string())?;
            }
        }
        Ok(sample)
    }

    fn poll(
        &mut self,
        watch: &SlateWatch,
        group: u32,
        stdout: &[u8],
        members: &str,
    ) -> Result<(), String> {
        use std::io::Write;
        if let Some(receipts) = &watch.receipts {
            self.observe_stopped(receipts, group)
                .map_err(|e| e.to_string())?;
            for birth in &self.stopped {
                self.sample_birth(birth)?;
            }
        }
        if !self.launched {
            self.launched = true;
            self.snapshot(group, "launch");
        }
        let current: std::collections::BTreeSet<i32> = members
            .lines()
            .filter_map(|l| l.split_whitespace().next()?.parse().ok())
            .collect();
        if !current.is_subset(&self.members) && self.snapshots.len() < 64 {
            self.snapshot(group, "group-change");
        }
        self.members.extend(current);
        let delivered = slate_signal_records(&watch.signals)
            .iter()
            .filter(|r| r["kind"] == "delivered")
            .count();
        if delivered > self.delivered {
            self.delivered = delivered;
            self.snapshot(group, "signal-record");
        }
        if let Some(barrier) = &watch.directory_barrier {
            if self.input.is_some() && stdout.ends_with(b"routed: barrier\n") {
                barrier()?;
                self.input
                    .take()
                    .unwrap()
                    .write_all(b"G")
                    .map_err(|e| e.to_string())?;
            }
        }
        if !watch.ledger {
            return Ok(());
        }
        let text = String::from_utf8_lossy(stdout);
        // Only newline-terminated lines: a read can end mid-announcement, and
        // a partial `ledger pid=12` would be counted as announced and never
        // re-read once the rest of the number arrives.
        let complete = text.rfind('\n').map_or("", |end| &text[..end]);
        let announced: Vec<i32> = complete
            .lines()
            .filter_map(|l| l.strip_prefix("ledger pid="))
            .map(|v| v.trim().parse().unwrap())
            .collect();
        for pid in announced.into_iter().skip(self.announced) {
            self.announced += 1;
            // The child cannot have been reaped: its parent is blocked on the
            // acknowledgment this has not sent yet, so its PID is its own.
            let found = slate_process(pid)?
                .ok_or_else(|| format!("announced child {pid} not live at identification"))?;
            let birth = SlateBirth {
                pid,
                start: found.start,
            };
            if !self.ledger.contains(&birth) {
                self.ledger.push(birth);
            }
            self.snapshot(group, "ledger-announce");
            let input = self.input.as_mut().ok_or("ledger without stdin")?;
            input
                .write_all(b"G")
                .and_then(|()| input.flush())
                .map_err(|e| format!("ledger acknowledgment: {e}"))?;
        }
        Ok(())
    }
    /// Live announced children, and any process outside the launch group
    /// whose parent, group or session is an announced child and which was
    /// never announced itself (R3: a survivor, TERMINAL_FAILURE).
    fn ledger_census(&self, group: u32) -> Result<(Vec<SlateBirth>, Vec<i32>), String> {
        if self.ledger.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut live = Vec::new();
        for birth in &self.ledger {
            if let Some(found) = self.sample_birth(birth)? {
                if found.start == birth.start {
                    live.push(*birth);
                }
            }
        }
        let owners: Vec<i32> = live.iter().map(|b| b.pid).collect();
        let unannounced = slate_processes()?
            .into_iter()
            .filter(|p| p.pgid != group as i32 && !owners.contains(&p.pid))
            .filter(|p| {
                owners.contains(&p.ppid) || owners.contains(&p.pgid) || owners.contains(&p.sid)
            })
            .map(|p| p.pid)
            .collect();
        Ok((live, unannounced))
    }
    fn snapshot(&mut self, group: u32, phase: &str) {
        let owners: Vec<i32> = self
            .ledger
            .iter()
            .filter(|b| !self.stopped.contains(b))
            .map(|b| b.pid)
            .collect();
        let at = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let row = match slate_processes() {
            Ok(all) => serde_json::json!({"phase": phase, "unix_us": at, "processes": all
                .iter()
                .filter(|p| p.pgid == group as i32 || owners.contains(&p.pid)
                    || self.stopped.iter().any(|b| b.pid==p.pid && b.start==p.start)
                    || owners.contains(&p.pgid) || owners.contains(&p.sid)
                    || self.session.is_some_and(|s| p.sid == s.sid && p.start < s.seen))
                .map(SlateProcess::json)
                .collect::<Vec<_>>()}),
            Err(error) => serde_json::json!({"phase": phase, "unix_us": at,
                "processes": "UNAVAILABLE", "error": error}),
        };
        self.snapshots.push(row);
    }
    fn retain(&self, watch: &SlateWatch, evidence: &Path) {
        let lines: Vec<String> = self.snapshots.iter().map(|r| r.to_string()).collect();
        std::fs::write(
            evidence.with_extension("snapshots.jsonl"),
            lines.join("\n") + "\n",
        )
        .unwrap();
        std::fs::write(
            evidence.with_extension("ledger.json"),
            serde_json::to_vec_pretty(&serde_json::json!(self
                .ledger
                .iter()
                .map(|b| serde_json::json!({"pid": b.pid, "start_sec": b.start.0,
                    "start_usec": b.start.1}))
                .collect::<Vec<_>>()))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            evidence.with_extension("signals.json"),
            serde_json::to_vec_pretty(&slate_signal_records(&watch.signals)).unwrap(),
        )
        .unwrap();
    }
}

/// One process as the kernel reports it to another process.
#[derive(Clone, Debug)]
struct SlateProcess {
    pid: i32,
    ppid: i32,
    pgid: i32,
    /// `getsid`; -1 when the kernel would not say.
    sid: i32,
    /// Controlling terminal device and its foreground group, if any.
    tty: Option<u32>,
    tpgid: u32,
    status: u32,
    start: (u64, u64),
    command: String,
}
impl SlateProcess {
    fn json(&self) -> serde_json::Value {
        serde_json::json!({"pid": self.pid, "ppid": self.ppid, "pgid": self.pgid,
            "sid": self.sid, "session_leader": self.sid == self.pid,
            "tty": self.tty.map(|d| format!("{:#x}", d)), "tpgid": self.tpgid,
            "status": self.status, "start_sec": self.start.0, "start_usec": self.start.1,
            "command": self.command})
    }
}
/// `Ok(None)` is ESRCH, which `proc_pidinfo` answers for an exited (zombie)
/// process exactly as for an absent one -- measured -- so it means "not live".
fn slate_process(pid: i32) -> Result<Option<SlateProcess>, String> {
    slate_pidinfo(pid).map_err(|e| format!("proc_pidinfo({pid}): {e}"))
}
fn slate_pidinfo(pid: i32) -> std::io::Result<Option<SlateProcess>> {
    slate_pidinfo_with_zombies(pid, false)
}
fn slate_pidinfo_with_zombies(pid: i32, zombies: bool) -> std::io::Result<Option<SlateProcess>> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            u64::from(zombies),
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if written != size {
        let error = std::io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(error),
        };
    }
    // SAFETY: getsid reads no memory of ours.
    let sid = unsafe { libc::getsid(pid) };
    let command = unsafe { std::ffi::CStr::from_ptr(info.pbi_comm.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    Ok(Some(SlateProcess {
        pid,
        ppid: info.pbi_ppid as i32,
        pgid: info.pbi_pgid as i32,
        sid,
        tty: (info.e_tdev != u32::MAX).then_some(info.e_tdev),
        tpgid: info.e_tpgid,
        status: info.pbi_status,
        start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        command,
    }))
}
/// Every process of this user the kernel lists, read one by one. A process
/// that exits between the listing and the read is skipped; another user's is
/// refused EPERM and is not this harness's to census.
fn slate_processes() -> Result<Vec<SlateProcess>, String> {
    // SAFETY: a null buffer asks only for the count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Err(format!("proc_listallpids count {count}"));
    }
    let mut pids = vec![0i32; count as usize + 256];
    // SAFETY: the buffer holds `pids.len()` ints and the size says so.
    let listed = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
        )
    };
    if listed <= 0 {
        return Err(format!("proc_listallpids {listed}"));
    }
    let mut found = Vec::new();
    for pid in pids.into_iter().take(listed as usize).filter(|p| *p > 0) {
        match slate_pidinfo(pid) {
            Ok(Some(process)) => found.push(process),
            Ok(None) => {}
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => {}
            Err(error) => return Err(format!("proc_pidinfo({pid}): {error}")),
        }
    }
    Ok(found)
}

/// An empty directory at `path`, whatever an earlier run left there.
fn slate_fresh_dir(path: &Path) {
    match std::fs::remove_dir_all(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => panic!("clearing {}: {e}", path.display()),
    }
    std::fs::create_dir_all(path).unwrap();
}

/// The observer dylib, compiled from `experiments/fixtures/umbra-slate-signals.c`.
fn slate_observer(scratch: &Path) -> PathBuf {
    let binary = scratch.join("umbra-slate-signals.dylib");
    if binary.is_file() {
        return binary;
    }
    let source = repository().join("experiments/fixtures/umbra-slate-signals.c");
    let built = Command::new("clang")
        .args(["-arch", "arm64", "-O1", "-dynamiclib"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .output()
        .expect("clang");
    assert!(
        built.status.success(),
        "compiling {}: {}",
        source.display(),
        String::from_utf8_lossy(&built.stderr)
    );
    binary
}

/// Decode every observer record under `directory`. A trailing partial record
/// is reported as such: a coverage gap, never a delivery.
fn slate_signal_records(directory: &Path) -> Vec<serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    let mut files: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
    files.sort();
    for file in files {
        let bytes = std::fs::read(&file).unwrap();
        for chunk in bytes.chunks(104) {
            if chunk.len() != 104 || chunk[..4] != 0x534c4154u32.to_le_bytes() {
                rows.push(serde_json::json!({"kind": "PARTIAL_OR_FOREIGN",
                    "file": file.display().to_string(), "length": chunk.len()}));
                continue;
            }
            let u32_at = |at: usize| u32::from_le_bytes(chunk[at..at + 4].try_into().unwrap());
            let i32_at = |at: usize| i32::from_le_bytes(chunk[at..at + 4].try_into().unwrap());
            let i64_at = |at: usize| i64::from_le_bytes(chunk[at..at + 8].try_into().unwrap());
            let name = &chunk[72..104];
            let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(32)];
            let mask = u32_at(44);
            let signals: Vec<u32> = (1..32).filter(|n| mask & (1 << n) != 0).collect();
            rows.push(serde_json::json!({
                "kind": match u32_at(8) {
                    0 => "installed", 1 => "delivered", 2 => "declined", 3 => "intact-at-exit",
                    _ => "UNKNOWN" },
                "sequence": u32_at(12), "recipient": i32_at(16), "parent": i32_at(20),
                "group": i32_at(24), "signal": i32_at(28), "si_code": i32_at(32),
                "si_pid": i32_at(36), "si_uid": u32_at(40), "mask_signals": signals,
                "dropped_before": u32_at(48), "unix_sec": i64_at(56), "unix_nsec": i64_at(64),
                "image": String::from_utf8_lossy(name),
            }));
        }
    }
    rows
}

// Preserve a no-reading classification before trying to interpret product output.
fn slate_prepared_run<'a>(stderr: &'a str, cleanup: &str) -> &'a str {
    let line = cleanup.lines().next().expect("cleanup summary");
    assert!(!line.contains("UNMEASURABLE"), "{line}");
    stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|value| value.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("prepared run missing; {line}\n{stderr}"))
}

#[test]
fn slate_launcher_timeout_and_census_overrun() {
    use std::time::{Duration, Instant};
    let Some(evidence) = slate_evidence() else {
        return;
    };
    std::fs::create_dir_all(&evidence).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-userspace-threads",
        "UMBRA_THREADS_PATH",
    );
    // Pay macOS first-exec assessment before any of the short budgets below.
    // No arguments exercises the fixture's immediate usage exit (2), without
    // entering a workload. The same inode is reused by all three phases.
    let assessed = Command::new(&program).output().expect("fixture pre-exec");
    assert_eq!(
        assessed.status.code(),
        Some(2),
        "fixture pre-exec: {}",
        String::from_utf8_lossy(&assessed.stderr)
    );
    let start = Instant::now();
    let (output, timed_out) = slate_bounded_for(
        Command::new(&program).arg("hang"),
        &evidence.join("forced"),
        Duration::from_secs(1),
    );
    assert!(timed_out);
    assert_eq!(output.status.signal(), Some(libc::SIGKILL));
    assert!(start.elapsed() < Duration::from_secs(12));
    let cleanup = std::fs::read_to_string(evidence.join("forced.cleanup")).unwrap();
    let seen: std::collections::BTreeSet<_> = cleanup
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        .collect();
    assert!(
        seen.len() >= 2,
        "group-kill qualification must observe both hang processes"
    );
    assert!(
        cleanup.contains("group_kills=1")
            && cleanup.contains("final_live_members=0 pipes=EOF direct_child=reaped")
    );
    let start = Instant::now();
    let error = slate_census(
        Command::new(&program).arg("hang-census"),
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap_err();
    assert_eq!(error, "census overrun: killed and reaped");
    assert!(start.elapsed() < Duration::from_secs(1));
    std::fs::write(evidence.join("census-overrun.txt"), error).unwrap();
    // Exercise the launcher failure branch, not just the census primitive.
    SLATE_CENSUS_INJECT.with(|slot| *slot.borrow_mut() = Some(program));
    let failed = std::panic::catch_unwind(|| {
        slate_bounded(
            Command::new("/bin/echo").arg("retained-before-census-failure"),
            &evidence.join("injected-failure"),
        );
        std::fs::write(
            evidence.join("oracle-after-cleanup-failure.txt"),
            "oracle reached before deferred qualification",
        )
        .unwrap();
        slate_finish_cleanup();
    });
    assert!(failed.is_err());
    assert!(
        std::fs::read_to_string(evidence.join("injected-failure.stdout"))
            .unwrap()
            .contains("retained-before-census-failure")
    );
    assert!(
        std::fs::read_to_string(evidence.join("injected-failure.cleanup"))
            .unwrap()
            .contains("cleanup UNMEASURABLE")
    );
    assert!(
        std::fs::read_to_string(evidence.join("injected-failure.census.jsonl"))
            .unwrap()
            .contains("killed_us")
    );
    // The copyout reporting path must retain the actual no-reading diagnosis.
    let cleanup = std::fs::read_to_string(evidence.join("injected-failure.cleanup")).unwrap();
    let diagnostic = std::panic::catch_unwind(|| slate_prepared_run("", &cleanup)).unwrap_err();
    let diagnostic = diagnostic.downcast_ref::<String>().expect("panic text");
    assert_eq!(diagnostic, cleanup.lines().next().unwrap());
    assert!(diagnostic.contains("UNMEASURABLE"));
}

#[test]
fn slate_c10_01_single_thread_control() {
    slate_main_io_control("c10-01");
}

// Ordinary Namespace I/O with a live helper, NOT a Fork-guard witness.
// Removing the Fork guard should leave this case passing.
#[test]
fn slate_c10_02_main_io_helper_alive() {
    slate_main_io_control("c10-02");
}

#[test]
fn slate_c10_03_helper_io() {
    slate_main_io_control("c10-03");
}

#[test]
fn slate_c10_04_alternating_files() {
    slate_main_io_control("c10-04");
}
#[test]
fn slate_c10_05_competing_files() {
    slate_main_io_control("c10-05");
}
#[test]
fn slate_c10_06_shared_descriptor_handoff() {
    slate_main_io_control("c10-06");
}

#[test]
fn slate_c10_14_tokio_sync_io() {
    slate_main_io_control("c10-14");
}

// ATTRIBUTION GAP: Tokio fs exposes task-level Result, not blocking-worker
// per-syscall errno. An async task ID is not a blocking-pool TID.
// A task completing before correct stored bytes, blocking-pool attribution loss or timeout falsifies the target. Do not assume async tasks equal OS threads or that runtime worker count bounds blocking threads.
// Watch task/path/payload, Results, independent bytes and lifecycle diagnostics.
// A passing bounded run is NOT proof of blocking-pool syscall attribution.
#[test]
fn slate_c10_15_tokio_async_roundtrip() {
    slate_main_io_control("c10-15");
}

fn slate_evidence() -> Option<PathBuf> {
    let evidence = input("UMBRA_SLATE_EVIDENCE")?;
    if declared_probe().is_some() {
        eprintln!("SKIP: slate characterization requires unmutated production");
        return None;
    }
    Some(PathBuf::from(evidence))
}

fn slate_main_io_control(case: &str) {
    let payload: &[u8] = match case {
        "c10-03" => b"HELPER",
        "c10-14" => b"RUNTIME",
        "c10-15" => b"ASYNC",
        _ => b"MAIN",
    };
    let expected = slate_expected_files(case, payload);
    let Some(evidence) = slate_evidence() else {
        return;
    };
    let evidence = evidence.join(case);
    std::fs::create_dir_all(&evidence).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let program = if matches!(case, "c10-14" | "c10-15") {
        let target = evidence.parent().unwrap().join("tokio-target");
        let built = slate_bounded(
            Command::new("cargo")
                .args(["build", "--locked", "--manifest-path"])
                .arg(repository().join("experiments/fixtures/slate-r10-tokio/Cargo.toml"))
                .arg("--target-dir")
                .arg(&target)
                .args(["--bin", "slate-r10-tokio"]),
            &evidence.join("fixture-build"),
        );
        assert!(built.status.success(), "fixture build prerequisite failed");
        target.join("debug/slate-r10-tokio")
    } else {
        fixture_binary(
            scratch.path(),
            "umbra-userspace-threads",
            "UMBRA_THREADS_PATH",
        )
    };
    let native = scratch.path().join("native");
    std::fs::create_dir(&native).unwrap();
    std::fs::write(native.join("seed.txt"), b"ABCDEF").unwrap();
    let output = slate_bounded(
        Command::new(&program)
            .arg(case)
            .arg(native.join("seed.txt"))
            .arg(native.join("out.txt"))
            .arg(native.join("records")),
        &evidence.join("native"),
    );
    assert!(output.status.success());
    for (name, bytes) in &expected {
        assert_eq!(
            std::fs::read(native.join(name)).unwrap(),
            *bytes,
            "native {name}"
        );
    }
    let records = std::fs::read(native.join("records")).unwrap();
    std::fs::write(evidence.join("native.records"), &records).unwrap();
    if matches!(case, "c10-04" | "c10-05" | "c10-06") {
        slate_team_records(&records, case);
    } else if matches!(case, "c10-14" | "c10-15") {
        slate_tokio_records(&records, case);
    } else {
        slate_control_records(&records, payload);
    }
    if case == "c10-03" {
        slate_helper_io_records(&records);
    }
    if case == "c10-02" {
        slate_blocking_handoff_records(&records);
    }
    let (host, port) = fixture().expect("live Ganesha required; no skipped qualification");
    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), b"ABCDEF").unwrap();
    let registry = registry(scratch.path(), &host, port);
    assert_no_nfs_mount(&host, port, &[&workspace], "slate before");
    let output = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&registry)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(&state)
            .args(["--experimental", "--"])
            .arg(&program)
            .arg(case)
            .arg(workspace.join("seed.txt"))
            .arg(workspace.join("out.txt"))
            .arg(workspace.join("records")),
        &evidence.join("routed"),
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    let id = stderr
        .lines()
        .find_map(|l| {
            l.strip_prefix("umbra: run ")
                .and_then(|v| v.strip_suffix(" prepared"))
        })
        .expect("prepared run");
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: workspace.join("out.txt"),
        state,
        workspace,
        registry,
    };
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert_eq!(run.child_exit(), 0);
    let mut verified = String::new();
    for (name, bytes) in &expected {
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = name.as_bytes().to_vec();
        assert_eq!(
            read_through_client(&host, port, &path).expect(name),
            *bytes,
            "NFS {name}"
        );
        assert_eq!(
            stored_size_through_client(&host, port, &path),
            Some(bytes.len() as u64)
        );
        verified.push_str(&format!(
            "{name} bytes={} length={}\n",
            String::from_utf8_lossy(bytes),
            bytes.len()
        ));
    }
    std::fs::write(evidence.join("per-file-oracles.txt"), &verified).unwrap();
    let mut path = shadow_path(&run);
    *path.last_mut().unwrap() = b"records".to_vec();
    let records = read_whole_object_through_client(&host, port, &path).expect("record object");
    std::fs::write(evidence.join("routed.records"), &records).unwrap();
    if matches!(case, "c10-04" | "c10-05" | "c10-06") {
        slate_team_records(&records, case);
    } else if matches!(case, "c10-14" | "c10-15") {
        slate_tokio_records(&records, case);
    } else {
        slate_control_records(&records, payload);
    }
    if case == "c10-03" {
        slate_helper_io_records(&records);
    }
    if case == "c10-02" {
        slate_blocking_handoff_records(&records);
    }
    assert!(journal_records_completion(&run));
    // Separate writer-authority witness: resume acquires with TakeoverPolicy::Refuse.
    // Do not inspect the backend's private marker representation.
    let reopened = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&run.registry)
            .arg("--workspace")
            .arg(&run.workspace)
            .arg("--state-dir")
            .arg(&run.state)
            .arg(run.run_id.0.to_string()),
        &evidence.join("reopen"),
    );
    assert!(reopened.status.success());
    assert!(String::from_utf8_lossy(&reopened.stderr).contains("requires no reconciliation"));
    std::fs::write(
        evidence.join("writer-authority.txt"),
        format!(
            "resume_status={} stderr_match=requires no reconciliation\n",
            reopened.status
        ),
    )
    .unwrap();
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_no_nfs_mount(&host, port, &[&run.workspace], "slate after");
    std::fs::write(evidence.join("oracles.txt"), format!("native_tracee=0 native_supervisor=not-applicable\nrouted_supervisor={:?} routed_tracee={}\nNFS verified_files={} journal=RunCompleted host=pristine host_allowance=empty run_id={}\n", run.status, run.child_exit(), expected.len(), run.run_id.0)).unwrap();
    slate_finish_cleanup();
}
fn slate_control_records(bytes: &[u8], payload: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    assert!(text.starts_with("phase=complete tid="));
    assert!(text.contains(&format!(
        "input=ABCDEF output={} length={}",
        String::from_utf8_lossy(payload),
        payload.len()
    )));
    for line in text.lines().skip(1) {
        assert!(line.ends_with("errno=0"), "{line}");
    }
    assert!(text.contains("open-input "));
    assert!(text.contains("open-output "));
    assert_eq!(
        text.lines().filter(|l| l.starts_with("close 0 ")).count(),
        2
    );
    for (name, total) in [("read", 6), ("write", payload.len() as i64)] {
        let n: i64 = text
            .lines()
            .filter_map(|l| l.strip_prefix(&format!("{name} ")))
            .map(|l| l.split_whitespace().next().unwrap().parse::<i64>().unwrap())
            .inspect(|n| assert!(*n > 0))
            .sum();
        assert_eq!(n, total);
    }
}

// Main acquired the helper's mutex after wait entry while the release predicate
// was false. This excludes an already-ready wait, without claiming kernel sleep
// duration or excluding spurious wakeups (which the fixture counts and loops).
fn slate_blocking_handoff_records(bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    let header = text.lines().next().unwrap();
    let field = |name: &str| -> u64 {
        header
            .split_whitespace()
            .find_map(|part| part.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("missing {name}"))
            .parse()
            .unwrap()
    };
    assert_ne!(field("tid"), field("helper_tid"));
    assert_ne!(field("helper_tid"), 0);
    assert_eq!(field("ready"), 1);
    assert!(field("waits_before_io") >= 1);
    assert!(field("wait_calls") >= field("waits_before_io"));
    assert_eq!(field("wait_returns"), field("wait_calls"));
    assert_eq!(field("finished_before_release"), 0);
    assert_eq!(field("finished_after_join"), 1);
}

fn slate_helper_io_records(bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    let field = |line: &str, key: &str| -> u64 {
        line.split_whitespace()
            .find_map(|s| s.strip_prefix(&format!("{key}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    let header = text.lines().next().unwrap();
    let helper = field(header, "io_tid");
    assert_ne!(helper, 0);
    assert_ne!(helper, field(header, "tid"));
    assert_eq!(field(header, "helper_entered"), 1);
    assert_eq!(field(header, "helper_done"), 1);
    assert!(field(header, "main_waits") >= 1);
    for line in text.lines().skip(1) {
        assert_eq!(field(line, "tid"), helper);
    }
}

fn slate_expected_files(case: &str, payload: &[u8]) -> Vec<(String, Vec<u8>)> {
    if matches!(case, "c10-04" | "c10-05") {
        (0..4)
            .flat_map(|round| {
                ['M', 'H'].map(move |role| {
                    let bytes = if case == "c10-04" {
                        format!("{role}{round:02}")
                    } else {
                        format!("{}{round:02}", if role == 'M' { "MAIN" } else { "HELPER" })
                    };
                    (format!("out.txt.{role}{round:02}"), bytes.into_bytes())
                })
            })
            .collect()
    } else {
        vec![(
            "out.txt".into(),
            if case == "c10-06" {
                b"AABBBC".to_vec()
            } else {
                payload.to_vec()
            },
        )]
    }
}
fn slate_team_records(bytes: &[u8], case: &str) {
    let text = std::str::from_utf8(bytes).unwrap();
    let mut lines = text.lines();
    let header = lines.next().unwrap();
    assert!(header.starts_with("phase=complete "));
    let field = |line: &str, key: &str| -> i64 {
        line.split_whitespace()
            .find_map(|v| v.strip_prefix(&format!("{key}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    let main = field(header, "main_tid");
    let helper = field(header, "helper_tid");
    assert!(main > 0 && helper > 0 && main != helper);
    assert_eq!(field(header, "joined"), 1);
    assert_eq!(field(header, "mode"), case[4..].parse::<i64>().unwrap());
    assert_eq!(
        field(header, "barrier_generations"),
        if case == "c10-05" { 9 } else { 1 }
    );
    assert_eq!(
        field(header, "turn"),
        match case {
            "c10-04" => 8,
            "c10-06" => 2,
            _ => 0,
        }
    );
    let rows: Vec<_> = lines.collect();
    for line in &rows {
        assert_eq!(field(line, "errno"), 0);
        assert_eq!(
            field(line, "tid"),
            if line.contains("role=M") {
                main
            } else {
                helper
            }
        );
    }
    if case == "c10-06" {
        assert_eq!(rows.len(), 5);
        let opens: Vec<_> = rows
            .iter()
            .filter(|l| l.starts_with("open-output "))
            .collect();
        assert_eq!(opens.len(), 1);
        let fd = field(opens[0], "fd");
        assert!(fd >= 0);
        for row in &rows {
            assert_eq!(field(row, "fd"), fd);
        }
        for (round, role, n) in [(0, "M", 2), (1, "H", 3), (2, "M", 1)] {
            let writes: Vec<_> = rows
                .iter()
                .filter(|l| l.starts_with("write ") && field(l, "round") == round)
                .collect();
            assert_eq!(writes.len(), 1);
            assert!(writes[0].contains(&format!("role={role}")));
            assert_eq!(
                writes[0]
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse::<i64>()
                    .unwrap(),
                n
            );
        }
        assert_eq!(
            rows.iter()
                .filter(|l| l.starts_with("close 0 ")
                    && l.contains("role=M")
                    && field(l, "round") == 2)
                .count(),
            1
        );
    } else {
        assert_eq!(rows.len(), 24);
        for round in 0..4 {
            for role in ["M", "H"] {
                let group: Vec<_> = rows
                    .iter()
                    .filter(|l| field(l, "round") == round && l.contains(&format!("role={role}")))
                    .collect();
                assert_eq!(group.len(), 3);
                assert!(group[0].starts_with("open-output "));
                assert!(group[1].starts_with("write "));
                assert!(group[2].starts_with("close 0 "));
                let fd = field(group[0], "fd");
                assert!(fd >= 0);
                assert_eq!(field(group[1], "fd"), fd);
                assert_eq!(field(group[2], "fd"), fd);
                let expected = if case == "c10-04" {
                    3
                } else if role == "M" {
                    6
                } else {
                    8
                };
                assert_eq!(
                    group[1]
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .parse::<i64>()
                        .unwrap(),
                    expected
                );
            }
        }
    }
}

// RUNTIME-WITNESS LIMITATION: a bypassed guard emitting a matching diagnostic
// could satisfy the behavioural half. Even paired with the unchanged structural
// test, this does NOT prove the guard fired at the guarded instruction.
// Classification ceiling: CHARACTERIZED REFUSAL WITH A RECORDED RUNTIME-WITNESS LIMITATION.
#[test]
fn slate_c10_10_fork_helper_refusal() {
    let Some(evidence) = slate_evidence() else {
        return;
    };
    let evidence = evidence.join("c10-10");
    std::fs::create_dir_all(&evidence).unwrap();
    let native_source = repository().join("crates/umbra-platform-macos/src/native.rs");
    let digest = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&native_source)
        .output()
        .expect("compute native.rs SHA-256 prerequisite");
    assert!(
        digest.status.success(),
        "native.rs SHA-256 prerequisite failed"
    );
    // Re-characterized for #365: the complete
    // single_thread function and its Delivery::Fork and WaitPlan::Park call
    // sites are byte-identical to master e68033e5. The refusal classification,
    // writer-reopen oracle and runtime-witness limitation are unchanged.
    // Re-characterized for #383: the complete single_thread function and its
    // Delivery::Fork and WaitPlan::Park call sites are byte-identical to master
    // dc02eda9. The refusal classification, writer-reopen oracle and
    // runtime-witness limitation are unchanged.
    // Re-characterized for #387: single_thread and the complete Delivery::Fork
    // and WaitPlan::Park arms are byte-identical to 56026737. The same refusal,
    // writer-reopen oracle and runtime-witness limitation apply.
    // For #399 the complete single_thread function, Delivery::Fork and
    // WaitPlan::Park arms match 6e7d12f3 byte for byte. The runtime refusal
    // and writer reopen checks below retain the same witness limitation.
    // Re-characterized for #404: the complete single_thread function and
    // Delivery::Fork and WaitPlan::Park arms are byte-identical to 6cc4e17e.
    // The refusal, writer-reopen check and runtime-witness limitation still apply.
    // For #405 the complete single_thread function and the Delivery::Fork
    // and WaitPlan::Park arms are byte-identical to 6cc4e17e. CI checks the
    // runtime refusal and writer reopen with the same witness limitation.
    // For #409 the complete single_thread function and the Delivery::Fork
    // and WaitPlan::Park arms match 8870699b byte for byte. The refusal
    // and writer reopen checks retain the same runtime witness limitation.
    // Routed refill only adds the installation guard for 344. single_thread,
    // Delivery::Fork and WaitPlan::Park are byte-identical to bce8351c.
    // Merging #425 into #409 combines both native.rs changes; single_thread
    // and both arms are byte-identical to 81f31a76, 477b7ba9 and 59d8cd8a.
    // Merging #426 into #424's routed descriptor work combines both native.rs
    // changes; single_thread and both arms are byte-identical to 59d8cd8a,
    // e53de86c and 7553ed41.
    // Shared host mappings add mod mapping and map_host for #437. single_thread,
    // Delivery::Fork and WaitPlan::Park are byte-identical to 5ce26fad.
    // Routed fchmod changes breakpoint dispatch. single_thread and the complete
    // Delivery::Fork and WaitPlan::Park arms match 82428073 byte for byte.
    // The routed refusal and writer reopen were observed again with the same
    // runtime-witness limitation.
    // Since 6f917432, single_thread validates distinct nonzero thread IDs and
    // reports the caller and first reply even if the register read fails.
    // Delivery::Fork passes the syscall number before the memory snapshot;
    // the rest of that arm is byte-identical. WaitPlan::Park adds test output
    // and admits selected local waits before the numbered guard. The waiting
    // assignment and signal probe after it are byte-identical.
    // Teardown's own interrupt handling now matches master again.
    // A buffered T11 can settle an inherited interrupt before k.
    // For #460 including the early child birth check, single_thread and the
    // complete Delivery::Fork and WaitPlan::Park
    // arms match 9e33a773 byte for byte. The same witness limitation applies.
    // For #471 only prepare_spawn_directories changed. single_thread and
    // both complete guard arms are byte-identical to a79501b3.
    // For #480 single_thread and the complete Delivery::Fork and
    // WaitPlan::Park arms match 5f888e10 byte for byte. The runtime
    // refusal still does not identify the instruction that refused it.
    // For #483, single_thread and both arms match b8e223a0 byte for byte.
    // The added SETFD check applies only to interposer traps. The native
    // helper still wrote and the routed run refused before the child wrote.
    // For #490, single_thread and both complete arms match 46f62a11.
    // For #469, single_thread and the complete Fork arm match d2bb84c2.
    // Park adds a routed sibling check after local admission and test witnesses.
    // The native helper wrote; the routed refusal still cannot name the instruction.
    // After the SIGCHLD and fixture changes, single_thread and Fork match
    // 5b8a0c9e. Only the child release comment changed in Park. The paired
    // helper again wrote natively and refused when routed.
    // The handler reentry guard leaves single_thread, Fork and Park identical
    // to 612feb4c. The native write and routed refusal still hold.
    // Delivery for another child leaves single_thread and the complete Fork
    // and Park arms identical to 307a2784. The overlapping exit changes
    // leave all three identical to 0051d37e. Delivery during the final
    // wait return leaves all three byte-identical to f44b8626.
    // All three still match b94d5441. The second-owner check is inside
    // routed_siblings, after the local branch and outside the fork path.
    // The handler entry and sibling resume guards leave all three
    // byte-identical to b07963ec.
    // Ordinary SIGCHLD forwarding and checking for a child exit before
    // a routed wait leave all three identical to 1ffef630.
    // Protected packed spawn resumes leave all three identical to feabf496.
    // 2026-12-18: #510 changes only twin_routed_missing_source_is_fatal.
    // single_thread and the Fork and Park arms match b03b00eb byte for byte.
    // #508's SIGCHLD handler calls, merged with #510, add Session methods and
    // a would-park check before the wait plan's match; single_thread and the
    // Fork and Park arms stay byte-identical to 1e50d5b7.
    // Refusing every signal stop during a handler call changes only the
    // stop path; all three remain identical to 1e50d5b7.
    // For #517, single_thread and the complete Fork and Park arms match
    // 66894015 byte for byte. The native write, routed refusal and writer
    // reopen checks still cannot identify the instruction that refused.
    // For #520 (the held stat's test controls and one-piece retiring line),
    // single_thread and the complete Fork and Park arms match 66894015.
    // For #545 (register values kept from a complete stop), single_thread and
    // the complete Fork and Park arms match 9e586010 byte for byte. The native
    // run wrote, the routed run refused before the child wrote and the writer
    // reopened; the same runtime-witness limitation applies.
    // For #559, single_thread and the Fork and Park arms match 40bb6df0.
    // The native child wrote, the routed run refused before the child wrote,
    // and the writer reopened. The same runtime-witness limitation applies.
    // For #465, only test traces of protected returns and thread list checks
    // changed in native.rs. single_thread and the Fork and Park arms match 7e327578.
    // For #564 (routed sequential reads answered through a shared page), merged
    // with #465, single_thread and the complete Fork and Park arms match bc1c0bc7
    // byte for byte. The native child wrote, the routed run refused before the
    // child wrote, and the writer reopened. The same limitation applies.
    // Re-characterized on f898cccf: both guard sites passed the structural
    // check, the native child wrote, the routed run refused before the write,
    // and the writer reopened. Only the host file writes comment changed in
    // native.rs; the runtime-witness limitation above still applies.
    // For #582, single_thread and the Fork and Park arms match 47aba166 byte
    // for byte. Only the spawn region and its argument registers changed. The
    // native child wrote, the routed run refused before the child wrote, and
    // the writer reopened. The same runtime-witness limitation applies.
    // For #601, native.rs gains only calls into the root_third test order,
    // behind test-park-order. single_thread and the Fork and Park arms match
    // 355b13e4 byte for byte. The native child wrote, the routed run refused
    // before the child wrote, and the writer reopened. The same limitation applies.
    // For #608, native.rs gains only the entry_order module and one call into it
    // in poll_event, behind test-park-order. single_thread and the Fork and Park
    // arms match bd7970aa byte for byte. The native child wrote, the routed run
    // refused before the child wrote, and the writer reopened. The same
    // limitation applies.
    // For #603, single_thread and the Fork arm match bd7970aa byte for byte.
    // Park passes the pid to both park_wait calls and asks admits_routed for a
    // routed wait. A wait it does not admit still reaches single_thread. The
    // native child wrote, the routed run refused before the child wrote, and
    // the writer reopened. The same runtime-witness limitation applies.
    // An owed SIGCHLD call now comes before a routed wait's answer. That happens before
    // dispatch of the computed plan and only for routed runs. single_thread and Fork
    // still match.
    // A signal stop beside another thread's window, and the platform's own late interrupt,
    // changed only the stop handling. single_thread and Fork still match.
    // Finished waits, a handler left by a jump and the checks of the step before k change
    // only the stop, return and teardown paths. single_thread and the Fork and Park arms
    // match 34d5cb51 byte for byte.
    // The answers of the step before k change only the teardown. All three match 7f1f47eb.
    // The changes for signals that meet are in the resume, stop and return paths. All three
    // still match 7f1f47eb.
    // How long the evidence of a child's end stays valid, and the check for an older request
    // before k, are in the return, stop and teardown paths. All three match a69441be.
    // So are the changes that give a lost SIGCHLD back to its own thread, with one check
    // before an exec.
    // The check points for the tests of what comes after a lost SIGCHLD are in the exec path and
    // the stop handling. All three still match.
    // What comes between a lost SIGCHLD and its call, and the handler call beside another
    // thread's open call, change the resume, stop and return paths and the check before an exec.
    // All three still match.
    // The question about a handler before an open call goes on, and the check points on sigwait
    // while a SIGCHLD call is owed, are in the resume and stop paths. All three still match.
    // Giving a checked sigwait its own registers back is in the stop handling. All three still
    // match 34d5cb51.
    // A sigwait that begins alone is in the resume path and the stop handling. All three still
    // match 34d5cb51.
    assert_eq!(
        String::from_utf8(digest.stdout).unwrap().split_whitespace().next(),
        Some("9d82db7fde89670b9239a4bcb6c1be1c09419b26c2f23bd6bfabc2bf680c09c8"),
        "RE-CHARACTERIZE C10-10: native.rs changed; repeat the structural and runtime refusal characterization before updating this pin"
    );
    // Compile is a prerequisite, not part of the 60-second execution window.
    let build = Command::new("cargo")
        .current_dir(repository())
        .args([
            "test",
            "-p",
            "umbra-platform-macos",
            "--lib",
            "--no-run",
            "--message-format=json",
        ])
        .output()
        .expect("guard target build");
    std::fs::write(evidence.join("guard-build.stdout"), &build.stdout).unwrap();
    std::fs::write(evidence.join("guard-build.stderr"), &build.stderr).unwrap();
    assert!(build.status.success(), "guard build prerequisite failed");
    let executable = String::from_utf8(build.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|row| {
            (row["reason"] == "compiler-artifact"
                && row["profile"]["test"] == true
                && row["target"]["name"] == "umbra_platform_macos")
                .then(|| row["executable"].as_str().map(PathBuf::from))
                .flatten()
        })
        .expect("guard test executable");
    let guard = slate_bounded(
        Command::new(executable).args(["fork_and_unqualified_park_still_refuse", "--nocapture"]),
        &evidence.join("guard"),
    );
    assert!(guard.status.success());
    assert!(String::from_utf8_lossy(&guard.stdout).contains("1 passed"));
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-userspace-threads",
        "UMBRA_THREADS_PATH",
    );
    let native = scratch.path().join("native");
    std::fs::create_dir(&native).unwrap();
    // Rank-11 S3 instrumentation for #186: the observer and the external
    // snapshots ride along; every assertion below is the r10 one, unchanged.
    let control = slate_watched(
        Command::new(&program)
            .arg("c10-10")
            .arg(native.join("seed.txt"))
            .arg(native.join("out.txt"))
            .arg(native.join("records")),
        &evidence.join("native"),
        &SlateWatch::new(scratch.path(), &evidence.join("native"), false),
    );
    assert!(control.status.success());
    let child = b"C10-10-CHILD-WRITE-ATTEMPT\n";
    assert_eq!(std::fs::read(native.join("out.txt")).unwrap(), child);
    let ready = std::fs::read(native.join("records")).unwrap();
    slate_fork_ready(&ready);
    let done = std::fs::read(native.join("records.done")).unwrap();
    assert!(String::from_utf8_lossy(&done).contains("child_exit=0 joined=1"));
    std::fs::write(evidence.join("native.ready"), ready).unwrap();
    std::fs::write(evidence.join("native.done"), done).unwrap();
    std::fs::write(evidence.join("native.child"), child).unwrap();
    let (host, port) = fixture().expect("live Ganesha");
    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), b"ABCDEF").unwrap();
    let registry = registry(scratch.path(), &host, port);
    assert_no_nfs_mount(&host, port, &[&workspace], "fork before");
    let output = slate_watched(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&registry)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(&state)
            .args(["--experimental", "--"])
            .arg(&program)
            .arg("c10-10")
            .arg(workspace.join("seed.txt"))
            .arg(workspace.join("out.txt"))
            .arg(workspace.join("records")),
        &evidence.join("routed"),
        &SlateWatch::new(scratch.path(), &evidence.join("routed"), false),
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    let id = stderr
        .lines()
        .find_map(|l| {
            l.strip_prefix("umbra: run ")
                .and_then(|s| s.strip_suffix(" prepared"))
        })
        .expect("prepared run");
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: workspace.join("out.txt"),
        workspace,
        state,
        registry,
    };
    let shadow = shadow_path(&run);
    let child_absent = read_through_client(&host, port, &shadow).is_none();
    let mut path = shadow.clone();
    *path.last_mut().unwrap() = b"records".to_vec();
    let ready = read_whole_object_through_client(&host, port, &path).expect("pre-fork readiness");
    std::fs::write(evidence.join("routed.ready"), &ready).unwrap();
    slate_fork_ready(&ready);
    *path.last_mut().unwrap() = b"records.done".to_vec();
    let no_done = read_through_client(&host, port, &path).is_none();
    let completed = journal_records_completion(&run);
    std::fs::write(evidence.join("oracles.txt"),format!("supervisor={:?} tracee_status_line={:?}\nchild_shadow_absent={child_absent} child_host_absent={} post_fork_absent={no_done} journal_completed={completed} run_id={}\n",run.status,run.stderr.lines().find(|l|l.contains("finished:")),!run.destination.exists(),run.run_id.0)).unwrap();
    assert!(run
        .stderr
        .contains("fork/deferred wait requires one thread"));
    assert_ne!(run.status, Some(0));
    assert!(!run.stderr.contains("finished:"));
    assert!(child_absent && !run.destination.exists() && no_done);
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_no_nfs_mount(&host, port, &[&run.workspace], "fork after");
    // This fork control stays in the sampled group.
    slate_assert_tracee_not_orphaned(&evidence.join("routed"));
    // Observe reopen separately; refusal runs need not be journalled complete.
    let reopened = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&run.registry)
            .arg("--workspace")
            .arg(&run.workspace)
            .arg("--state-dir")
            .arg(&run.state)
            .arg(run.run_id.0.to_string()),
        &evidence.join("reopen"),
    );
    std::fs::write(
        evidence.join("writer-authority.txt"),
        format!(
            "resume_status={}\n{}",
            reopened.status,
            String::from_utf8_lossy(&reopened.stderr)
        ),
    )
    .unwrap();
    assert!(reopened.status.success(), "writer authority reopen failed");
    slate_finish_cleanup();
}
fn slate_fork_ready(bytes: &[u8]) {
    let s = std::str::from_utf8(bytes).unwrap();
    assert!(s.starts_with("phase=pre-fork ") && s.ends_with("finished=0\n"));
    let field = |key: &str| -> u64 {
        s.split_whitespace()
            .find_map(|x| x.strip_prefix(&format!("{key}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    assert_ne!(field("main_tid"), field("helper_tid"));
    assert!(field("helper_tid") > 0);
    assert_eq!(field("ready"), 1);
    assert!(field("waits") >= 1);
}

fn slate_tokio_records(bytes: &[u8], case: &str) {
    let text = std::str::from_utf8(bytes).unwrap();
    let header = text.lines().next().unwrap();
    let field = |key: &str| -> u64 {
        header
            .split_whitespace()
            .find_map(|s| s.strip_prefix(&format!("{key}=")))
            .unwrap()
            .parse()
            .unwrap()
    };
    assert!(header.starts_with("phase=complete "));
    let ids = [
        field("tid"),
        field("main_tid"),
        field("worker0"),
        field("worker1"),
    ];
    assert!(ids.iter().all(|id| *id > 0));
    assert_eq!(
        ids.into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    assert_eq!(field("workers_ready"), 2);
    assert_eq!(field("workers_still_alive"), 2);
    assert!(text.ends_with("owner_joined=1\n"));
    if case == "c10-14" {
        assert!(header.contains("output=RUNTIME length=7"));
        let rows: Vec<_> = text
            .lines()
            .skip(1)
            .filter(|l| !l.starts_with("owner_joined"))
            .collect();
        for row in &rows {
            assert!(row.contains(&format!("tid={} ", field("tid"))));
            assert!(row.ends_with("errno=0"));
        }
        assert_eq!(rows.iter().filter(|r| r.starts_with("close 0 ")).count(), 2);
        for (op, total) in [("read", 6), ("write", 7)] {
            let n: i64 = rows
                .iter()
                .filter(|r| r.starts_with(&format!("{op} ")))
                .map(|r| r.split_whitespace().nth(1).unwrap().parse::<i64>().unwrap())
                .inspect(|n| assert!(*n > 0))
                .sum();
            assert_eq!(n, total);
        }
    } else {
        assert!(header.contains("output=ASYNC length=5"));
        let rows: Vec<_> = text
            .lines()
            .skip(1)
            .filter(|l| !l.starts_with("owner_joined"))
            .collect();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].starts_with("dispatch task=roundtrip operation=write path="));
        assert!(rows[0].contains("out.txt"));
        assert!(rows[1].starts_with("result task=roundtrip operation=write value=Ok(())"));
        assert!(rows[2]
            .starts_with("result task=roundtrip operation=read value=Ok([65, 83, 89, 78, 67])"));
        for row in &rows {
            assert!(row.ends_with(&format!("poll_tid={}", field("tid"))));
        }
    }
}

// ---------------------------------------------------------------------------
// Rank 11: posix_spawn admission, inherited descriptors, E8's pipe launch.
//
// Every leaf runs the native control on disposable data first, then the
// enforced userspace-registry run against live Ganesha, with identical fixture
// bytes and arguments other than the root. Both launches carry the S3 schema:
// the observer dylib (native: the fixture tree; routed: `umbra` and the
// providers, never the tracee, whose environment umbra builds from nothing)
// and external `proc_pidinfo` snapshots. Records and shadow bytes are written
// to the evidence directory BEFORE any classification assertion, so a red
// assertion still leaves its reading behind.
//
// Classification vocabulary (owner scope S1/S5): SUPPORTED-AND-CORRECT,
// EXACT KNOWN REFUSAL, DEMONSTRATED SEMANTIC DEFECT (filed separately, open,
// never fixed here, except where a later fix turned the case into its
// regression test: C11-05, C11-09 and the race case, #189 and #190), NOT
// QUALIFIED.
// ---------------------------------------------------------------------------

/// The full E8 request is structurally valid but pairs 0x4000 with the new-session flag
/// (0x0400), which routed runs refuse before processing file actions or starting the child.
const SLATE_SPAWN_REFUSAL: &str = "spawn unsupported combination 0x4000 with new-session flag (0x0400) before group and file actions";

/// One case's built fixtures and its evidence directory.
struct SlateSpawn {
    evidence: PathBuf,
    scratch: tempfile::TempDir,
    program: PathBuf,
    helper: PathBuf,
    provider_environment: Vec<(String, String)>,
    platform_timeout_ms: Option<u64>,
    guardian: bool,
    /// The worker is meant to end before the run is announced.
    #[cfg(feature = "test-provider-exit-order")]
    startup_exit: bool,
    session_fixture: bool,
}
fn slate_spawn(case: &str) -> Option<SlateSpawn> {
    let evidence = slate_evidence()?.join(case);
    std::fs::create_dir_all(&evidence).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let group = case.starts_with("group-");
    let program = if case.starts_with("exec-env-") {
        fixture_binary(scratch.path(), "routed-exec", "UMBRA_ROUTED_EXEC_PATH")
    } else if case.starts_with("spawn-env-") {
        fixture_binary(
            scratch.path(),
            "routed-spawn-env",
            "UMBRA_ROUTED_SPAWN_ENV_PATH",
        )
    } else if case.starts_with("session-") {
        fixture_binary(
            scratch.path(),
            "routed-session",
            "UMBRA_ROUTED_SESSION_PATH",
        )
    } else if group {
        fixture_binary(scratch.path(), "routed-group", "UMBRA_ROUTED_GROUP_PATH")
    } else {
        fixture_binary(scratch.path(), "umbra-userspace-spawn", "UMBRA_SPAWN_PATH")
    };
    // Absolute by construction: umbra refuses a relative spawn path before
    // the guard, which would be a different stage.
    let helper = fixture_binary(
        scratch.path(),
        "umbra-userspace-spawn-child",
        "UMBRA_SPAWN_CHILD_PATH",
    )
    .canonicalize()
    .unwrap();
    let mut hashes = String::new();
    for path in [&program, &helper, &slate_observer(scratch.path())] {
        let digest = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(path)
            .output()
            .unwrap();
        hashes.push_str(&String::from_utf8_lossy(&digest.stdout));
    }
    std::fs::write(evidence.join("fixture-hashes.txt"), hashes).unwrap();
    Some(SlateSpawn {
        session_fixture: ["session-", "exec-env-", "spawn-env-"]
            .iter()
            .any(|prefix| case.starts_with(prefix)),
        evidence,
        scratch,
        program,
        helper,
        provider_environment: Vec::new(),
        platform_timeout_ms: None,
        guardian: false,
        #[cfg(feature = "test-provider-exit-order")]
        startup_exit: false,
    })
}

/// The native control. Every file the fixture left is copied into evidence.
fn slate_spawn_native(spawn: &SlateSpawn, mode: &str) -> (PathBuf, SlateOutput) {
    let root = spawn.scratch.path().join("native");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let watch = SlateWatch::new(
        spawn.scratch.path(),
        &spawn.evidence.join("native"),
        matches!(mode, "c11-10" | "ledger-escape"),
    );
    if spawn.session_fixture {
        std::fs::create_dir(root.join("target")).unwrap();
        std::fs::write(root.join("seed.txt"), b"ABCDEF").unwrap();
    }
    let mut command = Command::new(&spawn.program);
    command.arg(mode).arg(&root).arg(&spawn.helper);
    if mode == "c11-10" {
        use std::os::unix::process::CommandExt;
        // The observer reserves fd 900; a smaller inherited soft limit leaves
        // its output at fd 3 and contaminates the exact native census. Supply
        // that instrument prerequisite without changing the census oracle.
        // SAFETY: getrlimit/setrlimit use only stack storage in the child.
        unsafe {
            command.pre_exec(|| {
                let mut limit: libc::rlimit = std::mem::zeroed();
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if limit.rlim_cur < 1024 {
                    limit.rlim_cur = 1024;
                    if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
    }
    let output = slate_watched(&mut command, &spawn.evidence.join("native"), &watch);
    let kept = spawn.evidence.join("native-root");
    std::fs::create_dir_all(&kept).unwrap();
    for entry in std::fs::read_dir(&root).unwrap() {
        let entry = entry.unwrap();
        if entry.path().is_file() {
            std::fs::copy(entry.path(), kept.join(entry.file_name())).unwrap();
        }
    }
    (root, output)
}

/// A routed run's reading: the run, its status, and every named object read
/// back through the client (`None` = the lookup found no such name).
struct SlateRouted {
    run: Run,
    output: SlateOutput,
    objects: std::collections::BTreeMap<String, Option<Vec<u8>>>,
    host: String,
    port: u16,
}
impl SlateRouted {
    fn object(&self, name: &str) -> Option<&[u8]> {
        self.objects[name].as_deref()
    }
    fn text(&self, name: &str) -> String {
        String::from_utf8_lossy(self.object(name).unwrap_or_else(|| panic!("{name} absent")))
            .into_owned()
    }
}
const SLATE_RECORDS: [&str; 3] = ["records.pre", "records.done", "records.child"];

/// The exact refusal of a packed spawn on an unqualified spawn profile.
// Expected identity is independently read by the test, never accepted from
// the provider's own diagnostic. Unknown hosts cannot turn positive tests into
// a passing profile-refusal arm.
fn expected_spawn_capture() -> String {
    let output = Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.osversion"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let profile = match std::str::from_utf8(&output.stdout).unwrap().trim() {
        "26B131" => "26B131-v1",
        "25F80" => "25F80-v2",
        other => panic!("no qualified spawn expectation for {other}"),
    };
    format!("spawn-capture descriptor=non-null profile={profile}")
}

fn slate_spawn_routed(spawn: &SlateSpawn, mode: &str, names: &[&str]) -> SlateRouted {
    slate_spawn_routed_for(spawn, mode, names, std::time::Duration::from_secs(60))
}
fn slate_spawn_routed_for(
    spawn: &SlateSpawn,
    mode: &str,
    names: &[&str],
    timeout: std::time::Duration,
) -> SlateRouted {
    slate_spawn_with_tree(spawn, mode, names, timeout, None)
}

fn slate_spawn_with_tree(
    spawn: &SlateSpawn,
    mode: &str,
    names: &[&str],
    timeout: std::time::Duration,
    tree: Option<&DirectoryTree>,
) -> SlateRouted {
    let (host, port) = fixture().expect("live Ganesha required; no skipped qualification");
    let workspace = spawn.scratch.path().join("workspace");
    let state = spawn.scratch.path().join("state");
    let workspace = tree.map_or(workspace, |tree| tree.root.clone());
    if tree.is_none() {
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("seed.txt"), b"ABCDEF").unwrap();
    }
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    if spawn.session_fixture {
        std::fs::create_dir(workspace.join("target")).unwrap();
    }
    let registry = registry(spawn.scratch.path(), &host, port);
    if let Some(timeout_ms) = spawn.platform_timeout_ms {
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        config["providers"]["platform"]["options"] = serde_json::json!(serde_json::to_vec(
            &serde_json::json!({"timeout_ms": timeout_ms})
        )
        .unwrap());
        std::fs::write(&registry, serde_json::to_vec(&config).unwrap()).unwrap();
    }
    assert_no_nfs_mount(&host, port, &[&workspace], "rank-11 before");
    let mut watch = SlateWatch::new(spawn.scratch.path(), &spawn.evidence.join("routed"), false);
    if let Some(tree) = tree {
        tree.arm(&mut watch);
    }
    if let Some((_, dir)) = spawn
        .provider_environment
        .iter()
        .find(|(k, _)| k == "UMBRA_GROUP_DIR")
    {
        let dir = PathBuf::from(dir);
        let listener = std::os::unix::net::UnixListener::bind(dir.join("p")).unwrap();
        listener.set_nonblocking(true).unwrap();
        watch.receipts = Some(StoppedReceipts { dir, listener });
    }
    let mut command = Command::new(if spawn.guardian {
        binaries().join("examples/umbra243relay")
    } else {
        binaries().join("umbra")
    });
    command.env("UMBRA_DEADLINE_CAPTURE", "1");
    #[cfg(feature = "test-provider-exit-order")]
    let order = ExitOrder::arm(spawn.scratch.path(), &mut watch, &mut command);
    if spawn.guardian {
        command
            .env("UMBRA_FIX_243_RELAY_EXE", binaries().join("umbra"))
            .env(
                "UMBRA_FIX_243_RELAY_RECORDS",
                spawn.evidence.join("guardian"),
            );
    }
    let output = slate_watched_for(
        command
            .env("UMBRA_SPAWN_LOG", "1")
            .envs(
                spawn
                    .provider_environment
                    .iter()
                    .map(|(key, value)| (key, value)),
            )
            .args(["run", "--registry"])
            .arg(&registry)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(&state)
            .args(["--experimental", "--"])
            .arg(&spawn.program)
            .arg(mode)
            .arg(&workspace)
            .arg(&spawn.helper),
        &spawn.evidence.join("routed"),
        &watch,
        timeout,
    );
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup"))
        .expect("routed cleanup record");
    #[cfg(feature = "test-provider-exit-order")]
    if let Some(order) = order {
        order.finish(&stderr);
    }
    // Only the held startup cases may end before the run is announced.
    #[cfg(feature = "test-provider-exit-order")]
    let unannounced = spawn.startup_exit && stderr.contains(ARMED_RESPONSE_LOST);
    #[cfg(not(feature = "test-provider-exit-order"))]
    let unannounced = false;
    let id = if unannounced {
        assert!(!cleanup.contains("UNMEASURABLE"), "{cleanup}");
        uuid::Uuid::nil()
    } else {
        uuid::Uuid::parse_str(slate_prepared_run(&stderr, &cleanup)).unwrap()
    };
    let run = Run {
        run_id: RunId(id),
        status: output.status.code(),
        stderr,
        destination: workspace.join("child.txt"),
        state,
        workspace,
        registry,
    };
    let mut objects = std::collections::BTreeMap::new();
    let mut kept = serde_json::Map::new();
    for name in names.iter().chain(SLATE_RECORDS.iter()) {
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = name.as_bytes().to_vec();
        let bytes = read_whole_object_through_client(&host, port, &path);
        kept.insert(
            name.to_string(),
            match &bytes {
                Some(b) => serde_json::json!(String::from_utf8_lossy(b)),
                None => serde_json::json!(null),
            },
        );
        objects.insert(name.to_string(), bytes);
    }
    std::fs::write(
        spawn.evidence.join("routed-objects.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "run_id": run.run_id.0.to_string(), "supervisor_status": output.status.to_string(),
            "tracee_status_line": run.stderr.lines().find(|l| l.contains("finished:")),
            "refusal_diagnostic": run.stderr.contains(SLATE_SPAWN_REFUSAL),
            "objects_through_client": kept,
        }))
        .unwrap(),
    )
    .unwrap();
    SlateRouted {
        run,
        output,
        objects,
        host,
        port,
    }
}

#[cfg(feature = "test-provider-exit-order")]
const ARMED_RESPONSE_LOST: &str = "order: Armed response lost";

/// The provider executables' reports of one held order (#537), as
/// `umbra_core::provider::exit_order` sends them.
#[cfg(feature = "test-provider-exit-order")]
struct ExitOrder {
    hold: &'static str,
    listener: std::os::unix::net::UnixListener,
    reports: std::cell::RefCell<Vec<ExitReport>>,
    /// The launched `umbra` and its session, read at the first sample.
    launched: std::cell::Cell<Option<(i32, i32)>>,
}
#[cfg(feature = "test-provider-exit-order")]
struct ExitReport {
    /// `ready <role> <hold> <pid> <session> <program>`.
    ready: Vec<String>,
    stream: std::os::unix::net::UnixStream,
    heard: Vec<u8>,
    sampled: bool,
}
#[cfg(feature = "test-provider-exit-order")]
thread_local! {
    /// `<role>:exit` or `<role>:request`: what this case holds.
    static EXIT_HOLD: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}
#[cfg(feature = "test-provider-exit-order")]
impl ExitReport {
    fn steps(&self) -> Vec<&str> {
        std::str::from_utf8(&self.heard).unwrap().lines().collect()
    }
}
#[cfg(feature = "test-provider-exit-order")]
impl ExitOrder {
    fn arm(
        scratch: &Path,
        watch: &mut SlateWatch,
        command: &mut Command,
    ) -> Option<std::rc::Rc<ExitOrder>> {
        use std::os::unix::process::CommandExt;
        let hold = EXIT_HOLD.get()?;
        // In launchd's session the run would get a session of its own, and the
        // guardian's sweep of it could end a held provider before a sample shows
        // it. From a session made here the guardian leads none and sweeps none,
        // in CI as in a local run.
        // SAFETY: setsid and getsid are async-signal-safe and take no pointers.
        unsafe {
            command.env("UMBRA_F284_OWN_SESSION", "1").pre_exec(|| {
                if libc::setsid() < 0 || libc::getsid(0) == 1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let path = scratch.join("order");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        command
            .env("UMBRA_PROVIDER_EXIT_SOCKET", path)
            .env("UMBRA_PROVIDER_EXIT_HOLD", hold);
        let order = std::rc::Rc::new(ExitOrder {
            hold,
            listener,
            reports: Default::default(),
            launched: Default::default(),
        });
        let sampled = order.clone();
        watch.sampled = Some(Box::new(move |launched, members| {
            sampled.sampled(launched, members)
        }));
        Some(order)
    }

    /// Take new providers; each one's first line is its readiness.
    fn accept(&self) {
        use std::io::{BufRead, BufReader};
        loop {
            let stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(error) => panic!("exit order: accept: {error}"),
            };
            stream.set_nonblocking(false).unwrap();
            // macOS refuses the bound once the peer has closed, and then no read
            // can wait: what it sent is there, followed by the end.
            if let Err(error) = stream.set_read_timeout(Some(std::time::Duration::from_secs(30))) {
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput,
                    "exit order: {error}"
                );
            }
            // One byte at a time, so nothing after the line is taken with it.
            let mut line = String::new();
            BufReader::with_capacity(1, &stream)
                .read_line(&mut line)
                .expect("exit order: a provider connected without its readiness");
            println!("routed: exit order {}", line.trim_end());
            self.reports.borrow_mut().push(ExitReport {
                ready: line.trim_end().splitn(6, ' ').map(Into::into).collect(),
                stream,
                heard: Vec::new(),
                sampled: false,
            });
        }
    }

    /// Answer a waiting provider once this sample shows it with parent PID 1.
    /// The sample itself stays in the census the case checks later.
    fn sampled(&self, launched: u32, members: &str) {
        use std::io::{Read, Write};
        if self.launched.get().is_none() {
            let launched = launched as i32;
            // SAFETY: getsid reads no memory of ours.
            let session = unsafe { libc::getsid(launched) };
            self.launched.set(Some((launched, session)));
        }
        self.accept();
        for report in self.reports.borrow_mut().iter_mut() {
            report.stream.set_nonblocking(true).unwrap();
            if let Err(error) = report.stream.read_to_end(&mut report.heard) {
                assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock, "exit order");
            }
            let waits = matches!(report.steps().last(), Some(&("held" | "pending")));
            let alone = members.lines().any(|line| {
                let mut fields = line.split_whitespace();
                fields.next() == Some(&report.ready[3]) && fields.next() == Some("1")
            });
            if waits && alone && !report.sampled {
                report.stream.set_nonblocking(false).unwrap();
                report.stream.write_all(b"sampled\n").unwrap();
                report.sampled = true;
            }
        }
    }

    /// Record whether the run had a session of its own, apart from the one the
    /// launched `umbra` leads, and refuse a run that did. Each provider reported
    /// its session itself, so one that has gone still counts.
    fn check_session(&self) {
        let (launched, session) = self.launched.get().expect("exit order: no sample");
        let reports = self.reports.borrow();
        let providers: Vec<i32> = reports
            .iter()
            .map(|report| report.ready[4].parse().expect("exit order: no session"))
            .collect();
        assert_eq!(providers.len(), 2, "exit order: one report per provider");
        let separate = providers.iter().any(|sid| *sid != launched);
        println!(
            "routed: run session separate={} launched={launched} session={session} providers={providers:?}",
            if separate { "yes" } else { "no" }
        );
        assert_eq!(session, launched, "exit order: umbra leads no session");
        assert!(!separate, "exit order: the run had a separate session");
    }

    /// Judge the order before any other check. A missed order, a build without
    /// the reports or a lost report is a failure of its own: never a pass, and
    /// never the parent PID 1 failure.
    fn finish(&self, stderr: &str) {
        use std::io::Read;
        self.accept();
        assert!(!stderr.contains("exit order:"), "{stderr}");
        self.check_session();
        let mut reports = self.reports.borrow_mut();
        for (role, program) in [
            ("storage", "umbra-storage-nfs-userspace"),
            ("journal", "umbra-journal-file"),
        ] {
            let report = reports
                .iter_mut()
                .find(|report| report.ready[1] == role)
                .unwrap_or_else(|| panic!("exit order: no readiness from {role}"));
            assert_eq!(report.ready[2], self.hold, "exit order: another hold");
            assert_eq!(
                Path::new(&report.ready[5]).canonicalize().unwrap(),
                binaries().join(program).canonicalize().unwrap(),
                "exit order: another {role} build ran"
            );
            // The end of its reports is the end of the provider.
            report.stream.set_nonblocking(false).unwrap();
            report
                .stream
                .read_to_end(&mut report.heard)
                .unwrap_or_else(|error| panic!("exit order: {role} still runs: {error}"));
            let steps = report.steps();
            let expected: &[&[&str]] = match self.hold.split_once(':').unwrap() {
                // Its owner stopped it, before or while it was held; or it
                // outlived its owner and a group sample shows that.
                (held, "exit") if held == role && !report.sampled => &[&[], &["held"]],
                (held, "exit") if held == role => &[&["held"]],
                (held, "request") if held == role && report.sampled => {
                    &[&["pending", "resumed", "answered"]]
                }
                (held, "request") if held == role => &[],
                _ => &[&[]],
            };
            println!(
                "routed: exit order {role} steps={steps:?} {}",
                if report.sampled {
                    "outlived its owner"
                } else {
                    "not seen with parent PID 1"
                }
            );
            assert!(
                expected.contains(&steps.as_slice()),
                "exit order missed by {role}: {steps:?}"
            );
        }
    }
}

/// What every routed leaf owes after its own oracles: no host effect, no
/// mount, a reopen that takes writer authority, no SIGHUP anywhere observed.
fn slate_spawn_finish(spawn: &SlateSpawn, routed: &SlateRouted) {
    slate_spawn_finish_reopen(spawn, routed, false);
}

fn slate_spawn_finish_reopen(spawn: &SlateSpawn, routed: &SlateRouted, unconfirmed: bool) {
    slate_spawn_reopen_tree(spawn, routed, unconfirmed, None);
}

fn slate_spawn_reopen_tree(
    spawn: &SlateSpawn,
    routed: &SlateRouted,
    unconfirmed: bool,
    tree: Option<&DirectoryTree>,
) {
    let reopened = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&routed.run.registry)
            .arg("--workspace")
            .arg(&routed.run.workspace)
            .arg("--state-dir")
            .arg(&routed.run.state)
            .arg(routed.run.run_id.0.to_string()),
        &spawn.evidence.join("reopen"),
    );
    std::fs::write(
        spawn.evidence.join("writer-authority.txt"),
        format!(
            "resume_status={}\n{}",
            reopened.status,
            String::from_utf8_lossy(&reopened.stderr)
        ),
    )
    .unwrap();
    if unconfirmed {
        assert!(
            !reopened.status.success(),
            "unconfirmed tree regained writer authority"
        );
        assert!(
            String::from_utf8_lossy(&reopened.stderr).contains("LeaseLost during open_run"),
            "unexpected reopen refusal: {}",
            String::from_utf8_lossy(&reopened.stderr)
        );
        assert!(
            journal_has_lifecycle(&routed.run, |lifecycle| {
                matches!(lifecycle, JournalLifecycle::RecoveryRequired)
            }),
            "missing durable recovery-required marker"
        );
    } else {
        assert!(reopened.status.success(), "writer authority reopen failed");
    }
    if let Some(tree) = tree {
        tree.verify();
    } else if spawn.session_fixture {
        let root = &routed.run.workspace;
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(root.join("target")).unwrap().count(), 0);
    } else {
        assert_workspace_pristine(&routed.run);
    }
    assert_host_write_root_empty(&routed.run);
    assert_eq!(
        std::fs::read(routed.run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_no_nfs_mount(
        &routed.host,
        routed.port,
        &[&routed.run.workspace],
        "rank-11 after",
    );
    for side in ["native", "routed"] {
        let records = slate_signal_records(&spawn.evidence.join(side).with_extension("signals"));
        assert!(
            !records
                .iter()
                .any(|r| r["kind"] == "delivered" && r["signal"] == libc::SIGHUP),
            "{side}: an observed process received SIGHUP: {records:?}"
        );
    }
    slate_assert_tracee_not_orphaned(&spawn.evidence.join("routed"));
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup")).unwrap();
    let first = cleanup.lines().next().unwrap_or_default();
    assert!(
        first.starts_with("cleanup CLEAN")
            && first.contains("group_kills=0")
            && first.contains("zombies=\"\""),
        "{cleanup}"
    );
    slate_finish_cleanup();
}

/// #186 regression witness (cause-gate ruling R4(a)), and session-independent:
/// no sampled member of the routed run's process group (census readings and
/// snapshots) is observed reparented to launchd (PPID 1), and the run's cleanup
/// ends CLEAN: the harness reaped its direct child, and the run's group had no
/// live member and no zombie at the final census. CLEAN does not prove the
/// routed tracee itself was waited for. Group tests also sample stopped births
/// outside the launch group and require their disappearance at drain.
///
/// Before the ordered teardown, refusals in the #186 arc left the tracee as a
/// PPID-1 zombie in both sessions (E1/E2: 21/21 runs), and this assertion failed
/// on 3 of the 4 refusal cases' pre-fix readings. C11-02 attributes showed no
/// PPID-1 member on its one pre-fix reading. Debugserver was killed
/// while it still held the tracee, so the tracee went to launchd uncounted
/// (xnu-12377.121.6 `kern_exit.c:2610-2614`). In launchd's own session that
/// orphans the whole group with SIGHUP. Every census reading and every watched
/// snapshot of the group is checked, not just the last one. In launchd's
/// session (#193) the run lives in its guardian's session, so the session's
/// readings (SESSION_READING) are checked the same way.
fn slate_assert_tracee_not_orphaned(evidence: &Path) {
    let census = std::fs::read_to_string(evidence.with_extension("census.jsonl")).unwrap();
    let mut readings = 0;
    for line in census.lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap();
        if row["kind"] != "READING" && row["kind"] != "SESSION_READING" {
            continue;
        }
        readings += 1;
        for member in row["stdout"].as_str().unwrap_or_default().lines() {
            assert_ne!(
                member.split_whitespace().nth(1),
                Some("1"),
                "#186: a member of the run's group was reparented to launchd: {member}"
            );
        }
    }
    assert!(
        readings > 0,
        "#186: the witness read no census of the run's group"
    );
    if let Ok(snapshots) = std::fs::read_to_string(evidence.with_extension("snapshots.jsonl")) {
        for line in snapshots.lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            for process in row["processes"].as_array().into_iter().flatten() {
                assert_ne!(
                    process["ppid"], 1,
                    "#186: a member of the run's group was reparented to launchd \
                     ({} snapshot): {process}",
                    row["phase"]
                );
            }
        }
    }
    let cleanup = std::fs::read_to_string(evidence.with_extension("cleanup")).unwrap();
    assert!(
        cleanup.starts_with("cleanup CLEAN"),
        "#186: cleanup did not end CLEAN; a zombie remained in the run's group: {cleanup}"
    );
}

/// Which images the observer attested installation in, per side. A missing
/// image is a coverage gap to report (R2), not a failure of the case.
fn slate_observer_coverage(spawn: &SlateSpawn, side: &str) -> Vec<String> {
    let mut images: Vec<String> =
        slate_signal_records(&spawn.evidence.join(side).with_extension("signals"))
            .iter()
            .filter(|r| r["kind"] == "installed")
            .map(|r| r["image"].as_str().unwrap().to_string())
            .collect();
    images.sort();
    images
}

fn slate_field<'a>(text: &'a str, line: &str, key: &str) -> &'a str {
    text.lines()
        .find(|l| l.starts_with(line))
        .unwrap_or_else(|| panic!("no `{line}` record in:\n{text}"))
        .split_whitespace()
        .find_map(|part| part.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
        .unwrap_or_else(|| panic!("no {key} in `{line}`:\n{text}"))
}

/// C-N1: the only `detail` a NOT QUALIFIED run carries -- which run it was
/// and how the supervisor ended. Nothing derived from its outputs, because an
/// unqualified (stopped, signalled, refused-off-script) run's outputs are not
/// a reading of the case.
fn slate_unqualified_detail(routed: &SlateRouted) -> serde_json::Value {
    serde_json::json!({
        "qualified": false,
        "run_id": routed.run.run_id.0.to_string(),
        "supervisor_status": routed.output.status.to_string(),
    })
}

/// C-N1: a mediated two-process run completed as the case expects -- the
/// supervisor exited 0 and accounted for both exits. Labels that interpret a
/// completed run's outputs (DEMONSTRATED SEMANTIC DEFECT, SUPPORTED-AND-CORRECT)
/// require it.
fn slate_two_exit_completion(routed: &SlateRouted) -> bool {
    routed.run.status == Some(0)
        && routed
            .run
            .stderr
            .contains("finished: Some(Code(0)) after 2 process exits")
}

fn slate_record(spawn: &SlateSpawn, classification: &str, detail: serde_json::Value) {
    std::fs::write(
        spawn.evidence.join("classification.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "classification": classification,
            "detail": detail,
            "observer_native": slate_observer_coverage(spawn, "native"),
            "observer_routed": slate_observer_coverage(spawn, "routed"),
        }))
        .unwrap(),
    )
    .unwrap();
}

/// C11-01 and the three C11-02 leaves: one helper, one write each from child
/// and parent, a different public pointer shape per mode.
fn slate_spawn_shape(mode: &str, admitted: bool) {
    let Some(spawn) = slate_spawn(mode) else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert_eq!(std::fs::read(root.join("parent.txt")).unwrap(), b"PARENT");
    let done = std::fs::read_to_string(root.join("records.done")).unwrap();
    let child = std::fs::read_to_string(root.join("records.child")).unwrap();
    assert_eq!(slate_field(&done, "spawn ", "result"), "0");
    assert_eq!(
        slate_field(&done, "spawn ", "pid"),
        slate_field(&child, "identity ", "pid")
    );
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "parent.txt"]);
    let refused = routed.run.stderr.contains(SLATE_SPAWN_REFUSAL)
        && !routed.run.stderr.contains("spawn unsupported action CHDIR");
    let correct = routed.run.status == Some(0)
        && routed.object("child.txt") == Some(b"CHILD".as_slice())
        && routed.object("parent.txt") == Some(b"PARENT".as_slice());
    let exact_refusal = refused
        && routed.run.status != Some(0)
        && !routed.run.stderr.contains("finished:")
        && routed.object("records.pre").is_some()
        && ["records.done", "records.child", "child.txt", "parent.txt"]
            .iter()
            .all(|name| routed.object(name).is_none());
    let classification = match (correct && !refused, exact_refusal) {
        (true, _) => "SUPPORTED-AND-CORRECT",
        (_, true) => "EXACT KNOWN REFUSAL",
        _ => "NOT QUALIFIED",
    };
    // C-N1: the derived reading (`x2_side`, `emission_site`) is recorded only
    // for a qualified run; a NOT QUALIFIED one keeps its identity alone.
    slate_record(
        &spawn,
        classification,
        if classification == "NOT QUALIFIED" {
            slate_unqualified_detail(&routed)
        } else {
            serde_json::json!({
                "capture": routed.run.stderr.lines().find(|line| line.starts_with("spawn-capture ")),
                "policy": routed.run.stderr.lines().find(|line| line.starts_with("spawn-policy ")),
                "run_id": routed.run.run_id.0.to_string(),
                "supervisor_status": routed.output.status.to_string(),
            })
        },
    );
    if admitted {
        let packed = matches!(mode, "c11-02-attributes" | "c11-02-both");
        let capture = if packed {
            expected_spawn_capture()
        } else {
            "spawn-capture descriptor=null".into()
        };
        assert!(
            routed.run.stderr.lines().any(|line| line == capture),
            "{}",
            routed.run.stderr
        );
        if packed {
            assert!(
                routed
                    .run
                    .stderr
                    .lines()
                    .any(|line| line == "spawn-policy flags=0x0000 actions=0"),
                "{}",
                routed.run.stderr
            );
        }
        assert_eq!(
            classification, "SUPPORTED-AND-CORRECT",
            "{}",
            routed.run.stderr
        );
        assert_eq!(routed.run.child_exit(), 0);
        // A mediated child: the supervisor accounted for two process exits,
        // and the child's write is in the shadow, not on the host. Its own
        // getppid() is no witness -- MEASURED: under the tracer it reports the
        // debugserver attached to it, so PPID comes from the external census.
        assert!(
            routed
                .run
                .stderr
                .contains("finished: Some(Code(0)) after 2 process exits"),
            "{}",
            routed.run.stderr
        );
        assert!(journal_records_completion(&routed.run));
    } else {
        assert_eq!(
            classification, "EXACT KNOWN REFUSAL",
            "{}",
            routed.run.stderr
        );
        let pre = routed.text("records.pre");
        assert!(pre.starts_with(&format!("phase=pre-spawn mode={mode} ")));
        for line in pre.lines().filter(|l| l.contains("-init ")) {
            assert!(line.split_whitespace().any(|t| t == "result=0"), "{line}");
        }
    }
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// C11-01: both public pointers null. The positive foundation for rank 11.
#[test]
fn slate_c11_01_null_spawn_control() {
    slate_spawn_shape("c11-01", true);
}

/// C11-02, actions only: an initialized, EMPTY file-actions object.
#[test]
fn slate_c11_02_empty_actions() {
    slate_spawn_shape("c11-02-actions", true);
}

/// C11-02, attributes only: an initialized, empty attribute object.
#[test]
fn slate_c11_02_empty_attributes() {
    slate_spawn_shape("c11-02-attributes", true);
}

/// C11-02, both objects initialized and empty.
#[test]
fn slate_c11_02_empty_both() {
    slate_spawn_shape("c11-02-both", true);
}

fn fix_243_signal(mode: &str, child_record: &str, flags: &str) {
    let Some(spawn) = slate_spawn(mode) else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert_eq!(std::fs::read(root.join("parent.txt")).unwrap(), b"PARENT");
    assert!(std::fs::read_to_string(root.join("records.child"))
        .unwrap()
        .contains(child_record));
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("parent-signal ignored=1 blocked=1"));
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "parent.txt"]);
    let correct = slate_two_exit_completion(&routed)
        && routed.object("child.txt") == Some(b"CHILD".as_slice())
        && routed.object("parent.txt") == Some(b"PARENT".as_slice());
    slate_record(
        &spawn,
        if correct {
            "SUPPORTED-AND-CORRECT"
        } else {
            "NOT QUALIFIED"
        },
        serde_json::json!({"run_id": routed.run.run_id.0.to_string(),
            "expected_child_signal": child_record}),
    );
    assert!(correct, "{}", routed.run.stderr);
    assert!(routed.text("records.child").contains(child_record));
    assert!(routed
        .text("records.done")
        .contains("parent-signal ignored=1 blocked=1"));
    assert!(routed
        .run
        .stderr
        .contains(&format!("spawn-policy flags={flags} actions=0")));
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_243_sigpipe_default() {
    fix_243_signal(
        "fix-243-sigdefault",
        "child-signal default=1 ignored=0 blocked=1",
        "0x0004",
    );
}

#[test]
fn fix_243_sigpipe_mask() {
    fix_243_signal(
        "fix-243-sigmask",
        "child-signal default=0 ignored=1 blocked=0",
        "0x0008",
    );
}

/// Native apparatus: an ignored disposition must still trip the signal oracle
/// after removing the observer's constructor interference from this child.
#[test]
fn fix_243_signal_oracle_rejects_ignored_child() {
    let Some(spawn) = slate_spawn("fix-243-sigdefault-mutant") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-sigdefault-mutant");
    assert!(!native.status.success());
    assert!(std::fs::read_to_string(root.join("records.child"))
        .unwrap()
        .contains("child-signal default=0 ignored=1 blocked=1"));
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("exited=1 code=81"));
    slate_finish_cleanup();
}

fn fix_243_pipe(mode: &str) {
    let Some(spawn) = slate_spawn(mode) else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert_eq!(
        std::fs::read(root.join("victim.txt")).unwrap(),
        b"SEEDPARENT"
    );
    let native_done = std::fs::read_to_string(root.join("records.done")).unwrap();
    assert!(native_done.contains("pipe-result bytes=13 payload=FIX-243-NONCE eof=1"));
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "victim.txt"]);
    let correct = slate_two_exit_completion(&routed)
        && routed.object("child.txt") == Some(b"CHILD".as_slice())
        && routed.object("victim.txt") == Some(b"SEEDPARENT".as_slice());
    slate_record(
        &spawn,
        if correct {
            "SUPPORTED-AND-CORRECT"
        } else {
            "NOT QUALIFIED"
        },
        serde_json::json!({"run_id": routed.run.run_id.0.to_string()}),
    );
    assert!(correct, "{}", routed.run.stderr);
    assert!(routed
        .text("records.done")
        .contains("pipe-result bytes=13 payload=FIX-243-NONCE eof=1"));
    if matches!(
        mode,
        "fix-243-cloexec"
            | "fix-243-error-recovery"
            | "fix-243-inherit-cloexec"
            | "fix-243-close-before-dup"
            | "fix-243-dup-before-close"
    ) {
        let expected = "pruned-victim result=-1 errno=9";
        assert!(std::fs::read_to_string(root.join("records.child"))
            .unwrap()
            .contains(expected));
        assert!(routed.text("records.child").contains(expected));
    }
    if mode == "fix-243-inherit-cloexec" || mode == "fix-243-close-before-dup" {
        let expected = if mode == "fix-243-inherit-cloexec" {
            "parent-flags before=1 after=1"
        } else {
            "parent-flags before=0 after=0"
        };
        assert!(native_done.contains(expected));
        assert!(routed.text("records.done").contains(expected));
    }
    if mode == "fix-243-error-recovery" {
        assert!(native_done.contains("kernel-error result=9 expected=9"));
        assert!(routed
            .text("records.done")
            .contains("kernel-error result=9 expected=9"));
    }
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_243_inherit_cloexec_kernel_fd() {
    fix_243_pipe("fix-243-inherit-cloexec");
}
#[test]
fn fix_243_close_before_dup_cloexec_default() {
    fix_243_pipe("fix-243-close-before-dup");
}
#[test]
fn fix_243_dup_before_close_cloexec_default() {
    fix_243_pipe("fix-243-dup-before-close");
}

#[test]
fn fix_243_kernel_pipe_actions() {
    fix_243_pipe("fix-243-pipe");
}

#[test]
fn fix_243_second_thread_null_spawn() {
    let Some(spawn) = slate_spawn("fix-243-thread-null") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-thread-null");
    assert!(native.status.success(), "native: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("null-thread result=0"));
    let routed = slate_spawn_routed(&spawn, "fix-243-thread-null", &["child.txt"]);
    assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
    assert_eq!(routed.text("child.txt"), "CHILD");
    assert!(routed.text("records.done").contains("null-thread result=0"));
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_distinct_parent_backing_overlap() {
    let Some(mut spawn) = slate_spawn("fix-243-overlap") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-overlap");
    assert!(native.status.success(), "native: {}", native.status);
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("completed=2"));
    spawn.provider_environment.extend([
        ("UMBRA_FIX_243_REGION_TRACE".into(), "1".into()),
        ("UMBRA_FIX_243_OVERLAP_PARENTS".into(), "2".into()),
    ]);
    let routed = slate_spawn_routed(&spawn, "fix-243-overlap", &[]);
    assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
    assert!(routed.text("records.done").contains("completed=2"));
    let mut active = std::collections::BTreeSet::new();
    let mut peak = 0;
    let mut verified = 0;
    let mut absent = 0;
    for line in routed.run.stderr.lines() {
        if let Some(json) = line.strip_prefix("spawn-region ") {
            let r: serde_json::Value = serde_json::from_str(json).unwrap();
            let key = (r["parent"].to_string(), r["sequence"].to_string());
            match r["event"].as_str().unwrap() {
                "allocated" => {
                    assert!(active.insert(key));
                    peak = peak.max(active.len());
                }
                "overlap-verified" => {
                    assert!(active.contains(&key));
                    verified += 1;
                }
                "release-result" => {
                    assert_eq!(r["result"], 0);
                    assert!(active.remove(&key));
                }
                _ => panic!("unknown region event"),
            }
        } else if let Some(json) = line.strip_prefix("spawn-mapping ") {
            let r: serde_json::Value = serde_json::from_str(json).unwrap();
            assert_eq!(r["absent"], true);
            absent += 1;
        }
    }
    assert_eq!(peak, 2);
    assert_eq!(verified, 2);
    assert_eq!(absent, 2);
    assert!(active.is_empty());
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_provider_region_cap() {
    let Some(mut spawn) = slate_spawn("fix-243-cap") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-cap");
    assert!(native.status.success(), "native: {}", native.status);
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("completed=17"));
    spawn.provider_environment.extend([
        ("UMBRA_FIX_243_REGION_TRACE".into(), "1".into()),
        ("UMBRA_FIX_243_OVERLAP_PARENTS".into(), "17".into()),
    ]);
    let routed = slate_spawn_routed(&spawn, "fix-243-cap", &[]);
    assert_ne!(routed.run.status, Some(0));
    assert!(
        routed
            .run
            .stderr
            .contains("spawn snapshot capacity exceeded"),
        "{}",
        routed.run.stderr
    );
    let records: Vec<serde_json::Value> = routed
        .run
        .stderr
        .lines()
        .filter_map(|l| l.strip_prefix("spawn-region "))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(records.len(), 16);
    let mut parents = std::collections::BTreeSet::new();
    for r in records {
        assert_eq!(r["event"], "allocated");
        assert_eq!(r["bytes"], 81920);
        assert!(parents.insert(r["parent"].to_string()));
    }
    assert!(routed.object("records.done").is_none());
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup")).unwrap();
    assert!(
        cleanup.starts_with("cleanup CLEAN")
            && cleanup.lines().next().unwrap().contains("group_kills=0")
            && cleanup.lines().next().unwrap().contains("zombies=\"\""),
        "{cleanup}"
    );
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
fn fix_243_region_fault(fault: &str) {
    let Some(mut spawn) = slate_spawn(&format!("fix-243-region-{fault}")) else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "c11-02-attributes");
    assert!(native.status.success());
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    spawn.provider_environment.extend([
        ("UMBRA_FIX_243_REGION_TRACE".into(), "1".into()),
        ("UMBRA_FIX_243_REGION_FAULT".into(), fault.into()),
    ]);
    let routed = slate_spawn_routed(&spawn, "c11-02-attributes", &["child.txt", "parent.txt"]);
    assert_ne!(routed.run.status, Some(0));
    assert!(routed.object("records.pre").is_some());
    for name in ["child.txt", "parent.txt", "records.child", "records.done"] {
        assert!(routed.object(name).is_none(), "unexpected {name}");
    }
    let allocations: Vec<serde_json::Value> = routed
        .run
        .stderr
        .lines()
        .filter_map(|l| l.strip_prefix("spawn-region "))
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    if fault == "allocate" {
        assert!(
            routed.run.stderr.contains("spawn snapshot allocation"),
            "{}",
            routed.run.stderr
        );
        assert!(allocations.is_empty());
    } else {
        assert_eq!(allocations.len(), 1);
        assert_eq!(allocations[0]["event"], "allocated");
        let record: serde_json::Value = serde_json::from_str(
            routed
                .run
                .stderr
                .lines()
                .find_map(|l| l.strip_prefix("spawn-write-fault "))
                .expect("actual write fault"),
        )
        .unwrap();
        assert_eq!(record["failed"], true);
        assert_eq!(record["region"], allocations[0]["address"]);
        assert_eq!(record["parent_stopped"], true);
        assert_eq!(record["child_created"], false);
    }
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup")).unwrap();
    assert!(
        cleanup.starts_with("cleanup CLEAN")
            && cleanup.lines().next().unwrap().contains("group_kills=0")
            && cleanup.lines().next().unwrap().contains("zombies=\"\""),
        "{cleanup}"
    );
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// #205: a packed spawn refused while a sibling fork is still in its window.
/// The root forks a first child, which spawns with the same combination as E8 (refused
/// in routed runs), and at once a second child. The probe
/// `UMBRA_FIX_205_FORK_WINDOW_HOLD` keeps the second fork in its window, its
/// child unenrolled and spinning at the return gate, until the refusal tears
/// the run down. The refusal must be exact, and nothing may outlive umbra:
/// cleanup clean with no group kill and no zombie.
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_205_refusal_with_an_unenrolled_fork_child() {
    let Some(mut spawn) = slate_spawn("fix-205-fork-window") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-205-fork-window");
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("fork-window spawn result=0 completed=2"));
    spawn
        .provider_environment
        .push(("UMBRA_FIX_205_FORK_WINDOW_HOLD".into(), "1".into()));
    let routed = slate_spawn_routed(&spawn, "fix-205-fork-window", &["child.txt"]);
    let diagnostic = SLATE_SPAWN_REFUSAL;
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup")).unwrap();
    let first = cleanup.lines().next().unwrap_or_default();
    let held = routed.run.stderr.contains("fork-window-hold parent=");
    // The second fork really produced a child that stayed unenrolled in its
    // window: the teardown found it by parentage and ended it.
    let swept = routed
        .run
        .stderr
        .contains("unenrolled fork child ended: pid=");
    let exact = routed.run.status != Some(0)
        && routed.run.stderr.contains(diagnostic)
        && !routed.run.stderr.contains("cleanup also failed")
        && !routed.run.stderr.contains("finished:")
        && routed.object("records.pre").is_some()
        && ["records.child", "records.done", "child.txt"]
            .iter()
            .all(|name| routed.object(name).is_none());
    let clean = first.starts_with("cleanup CLEAN")
        && first.contains("group_kills=0")
        && first.contains("zombies=\"\"");
    slate_record(
        &spawn,
        if held && swept && exact && clean {
            "EXACT KNOWN REFUSAL"
        } else {
            "NOT QUALIFIED"
        },
        serde_json::json!({
            "diagnostic": diagnostic, "fork_window_held": held,
            "unenrolled_child_swept": swept, "cleanup": first,
            "run_id": routed.run.run_id.0.to_string(),
        }),
    );
    assert!(
        held,
        "the probe never held a fork window:\n{}",
        routed.run.stderr
    );
    assert!(
        swept,
        "no unenrolled fork child was found in the held window:\n{}",
        routed.run.stderr
    );
    assert!(exact, "{}", routed.run.stderr);
    assert!(clean, "something outlived umbra: {cleanup}");
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_region_allocation_failure() {
    fix_243_region_fault("allocate");
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_region_write_failure() {
    fix_243_region_fault("write");
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_region_success_error_cycles() {
    let Some(mut spawn) = slate_spawn("fix-243-region-cycles") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-region-cycles");
    assert!(native.status.success(), "native: {}", native.status);
    assert_eq!(
        std::fs::read_to_string(root.join("records.done"))
            .unwrap()
            .matches("success=0")
            .count(),
        8
    );
    spawn
        .provider_environment
        .push(("UMBRA_FIX_243_REGION_TRACE".into(), "1".into()));
    let routed = slate_spawn_routed(&spawn, "fix-243-region-cycles", &[]);
    assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
    assert_eq!(routed.text("records.done").matches("success=0").count(), 8);
    let mut active = None;
    let mut released = None;
    let mut releases = 0;
    let mut mappings = 0;
    for line in routed.run.stderr.lines() {
        if let Some(json) = line.strip_prefix("spawn-region ") {
            let record: serde_json::Value = serde_json::from_str(json).unwrap();
            let key = (
                record["parent"].clone(),
                record["sequence"].clone(),
                record["address"].clone(),
            );
            assert_eq!(record["bytes"], 81920);
            assert_eq!(record["result"], 0);
            match record["event"].as_str().unwrap() {
                "allocated" => {
                    assert!(active.replace(key).is_none());
                    assert!(released.is_none());
                }
                "release-result" => {
                    assert_eq!(active.take(), Some(key.clone()));
                    released = Some(key);
                    releases += 1;
                }
                other => panic!("unexpected region event {other}"),
            }
        } else if let Some(json) = line.strip_prefix("spawn-mapping ") {
            let record: serde_json::Value = serde_json::from_str(json).unwrap();
            assert_eq!(
                released.take(),
                Some((
                    record["parent"].clone(),
                    record["sequence"].clone(),
                    record["start"].clone()
                ))
            );
            assert_eq!(record["absent"], true, "{record}");
            mappings += 1;
        }
    }
    assert!(active.is_none() && released.is_none());
    assert_eq!(releases, 16);
    assert_eq!(mappings, 16);
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_243_same_parent_threads() {
    let Some(spawn) = slate_spawn("fix-243-threads") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "fix-243-threads");
    assert!(native.status.success(), "native: {}", native.status);
    let native_done = std::fs::read_to_string(root.join("records.done")).unwrap();
    assert_eq!(native_done.matches("result=0").count(), 2);
    let routed = slate_spawn_routed(&spawn, "fix-243-threads", &[]);
    assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
    assert_eq!(routed.text("records.done").matches("result=0").count(), 2);
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_243_cloexec_default_prunes_logical_descriptors() {
    fix_243_pipe("fix-243-cloexec");
}

#[test]
fn fix_243_kernel_error_then_success() {
    fix_243_pipe("fix-243-error-recovery");
}

fn fix_243_refusal(mode: &str, diagnostic: &str) {
    let Some(spawn) = slate_spawn(mode) else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("spawn result=0"));
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "opened.txt", "victim.txt"]);
    let exact = routed.run.status != Some(0)
        && routed.run.stderr.contains(diagnostic)
        && !routed.run.stderr.contains("finished:")
        && routed.object("records.pre").is_some()
        && ["records.child", "records.done", "child.txt", "opened.txt"]
            .iter()
            .all(|name| routed.object(name).is_none());
    slate_record(
        &spawn,
        if exact {
            "EXACT KNOWN REFUSAL"
        } else {
            "NOT QUALIFIED"
        },
        serde_json::json!({"diagnostic": diagnostic, "run_id": routed.run.run_id.0.to_string()}),
    );
    assert!(exact, "{}", routed.run.stderr);
    if mode.contains("virtual-") {
        assert_eq!(routed.object("victim.txt"), Some(b"SEED".as_slice()));
        assert_eq!(std::fs::read(root.join("victim.txt")).unwrap(), b"SEED");
    }
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_243_accepts_session() {
    let mode = "fix-243-refuse-setsid";
    let Some(spawn) = slate_spawn(mode) else {
        return;
    };
    routed_session_count();
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success());
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt"]);
    routed_session_count();
    assert!(slate_two_exit_completion(&routed), "{}", routed.run.stderr);
    assert_eq!(routed.object("child.txt"), Some(b"CHILD".as_slice()));
    assert!(routed.text("records.done").contains("spawn result=0"));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}
#[test]
fn fix_243_refuses_session_combination() {
    fix_243_refusal("fix-243-refuse-combination", SLATE_SPAWN_REFUSAL);
}
fn group_case(case: &str, phase: &str) {
    #[allow(unused_mut)]
    let mut directory = format!("group-{case}-{phase}");
    // Cases that hold different providers keep separate samples.
    #[cfg(feature = "test-provider-exit-order")]
    if let Some(hold) = EXIT_HOLD.get() {
        directory = format!("{directory}-{}", hold.replace(':', "-"));
    }
    let Some(mut sp) = slate_spawn(&directory) else {
        return;
    };
    let fenced = matches!(phase, "acquired" | "lost" | "conflict" | "setup-conflict");
    sp.helper = PathBuf::from("routed");
    let mode = if matches!(case, "force" | "plain") {
        "new"
    } else {
        case
    };
    let root = sp.scratch.path().join("native");
    std::fs::create_dir(&root).unwrap();
    let watch = SlateWatch::new(sp.scratch.path(), &sp.evidence.join("native"), false);
    let n = slate_watched(
        Command::new(&sp.program).arg(mode).arg(&root).arg("native"),
        &sp.evidence.join("native"),
        &watch,
    );
    let out = String::from_utf8_lossy(&n.stdout);
    println!("routed: native {out}");
    assert!(n.status.success(), "native {}", n.status);
    let leave = matches!(case, "leave" | "exec");
    let name = if leave { "after-exit" } else { "group-answer" };
    if case != "absent" {
        assert_eq!(std::fs::read(root.join(name)).unwrap(), b"child");
    }
    if leave {
        assert!(out.contains("reader saw child") && out.contains("stored after parent exit"));
    }
    let dir = sp.scratch.path().join("births");
    std::fs::create_dir(&dir).unwrap();
    sp.provider_environment.extend([
        ("UMBRA_TEARDOWN_LOG".into(), "1".into()),
        ("UMBRA_GROUP_PHASE".into(), phase.into()),
        ("UMBRA_GROUP_DIR".into(), dir.display().to_string()),
    ]);
    let sock = dir.join("p");
    let stage = match phase {
        "acquired" => "task-acquired",
        "unregistered" => "unregistered",
        "inserted" => "inserted",
        _ => "none",
    };
    if stage != "none" {
        sp.provider_environment.extend([
            (
                "UMBRA_FIX_243_PROBE_SOCKET".into(),
                sock.display().to_string(),
            ),
            ("UMBRA_FIX_243_PROBE_PHASE".into(), stage.into()),
            ("UMBRA_FIX_243_PROBE_TRIGGER".into(), "terminate".into()),
        ]);
    }
    let r = slate_spawn_routed(&sp, case, &["group-answer", "after-exit"]);
    let err = &r.run.stderr;
    let got = String::from_utf8_lossy(&r.output.stdout);
    let ids: Vec<(i32, (u64, u64))> = if dir.join("observed").exists() {
        serde_json::from_slice(&std::fs::read(dir.join("observed")).unwrap()).unwrap()
    } else {
        vec![]
    };
    println!(
        "routed: {case}/{phase} status={:?} ids={ids:?} {got} {err}",
        r.run.status
    );
    assert!(
        !err.contains("spawn unsupported attribute SETPGROUP"),
        "spawn unsupported attribute SETPGROUP"
    );
    assert!(phase == "acquired" || !dir.join("handoff").exists());
    for &(pid, start) in &ids {
        assert!(slate_pidinfo_with_zombies(pid, true)
            .unwrap()
            .is_none_or(|p| p.start != start));
    }
    if stage != "none" {
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("phase")).unwrap()).unwrap();
        assert_eq!(data["phase"], stage);
        assert_eq!(data["watchdog_registered"], phase != "unregistered");
        if phase != "acquired" {
            assert_eq!(data["session_inserted"], phase == "inserted");
        }
        if phase == "inserted" {
            for key in ["child_stopped", "parent_stopped", "region_owned"] {
                assert_eq!(data[key], true);
            }
        }
    }
    if phase == "setup-conflict" {
        assert_eq!(ids.len(), 1);
        assert!(
            err.contains("resolving the image this session now runs"),
            "{err}"
        );
        assert!(!got.contains("running pid=") && r.object(name).is_none());
    }
    slate_spawn_finish_reopen(&sp, &r, fenced);
    slate_finish_cleanup();
    assert_eq!(err.contains("unconfirmed obligations"), fenced, "{err}");
    if !fenced {
        assert!(!err.contains("cleanup also failed"), "{err}");
    }
    if phase != "normal" && phase != "drop" {
        if !fenced {
            let (pid, start) = ids[0];
            let report = err
                .lines()
                .find(|l| {
                    l.contains(&format!(
                        "TeardownReport {{ pid: {pid}, identity: Some({start:?})"
                    ))
                })
                .expect("child teardown");
            assert!(report
                .split_once("KillSent")
                .unwrap()
                .1
                .split_once("Barrier(Confirmed(")
                .unwrap()
                .1
                .contains("TracerReaped(true)"));
            assert!(report.contains("unconfirmed: false"));
        }

        assert_ne!(r.run.status, Some(0));
        assert_eq!(ids.len(), 1);
        assert!(
            phase == "setup-conflict"
                || err.contains(&format!("group fault {phase}"))
                || err.contains(&format!("injected {phase} terminate failure")),
            "{err}"
        );
        assert!(r.object(name).is_none() && !got.contains("running pid="));
        assert!(r.object("after-exit").is_none());
    } else {
        if case == "force" {
            assert!(
                got.contains("held peer=") && err.contains("spawn unsupported attribute RESETIDS"),
                "{err}"
            );
        } else {
            assert_eq!(r.run.status, Some(0), "{err}");
        }
        if case == "absent" {
            assert!(r.object("after-exit").is_none() && r.object("group-answer").is_none());
            for o in [&out, &got] {
                assert!(
                    o.contains("answer=1 pid=-1")
                        && o.contains("absent wait=-1 status=-1 errno=10")
                        && o.contains("next answer=0"),
                    "{o}"
                );
            }
        } else {
            assert_eq!(r.object(name), Some(b"child".as_slice()));
        }
        if leave {
            assert!(got.contains("reader saw child") && got.contains("stored after parent exit"));
        }
        if leave || case == "force" {
            let pid = got
                .split("leader=")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let start = ids.iter().find(|(id, _)| id.to_string() == pid).unwrap().1;
            let line = err
                .lines()
                .find(|l| {
                    l.contains(&format!(
                        "TeardownReport {{ pid: {pid}, identity: Some({start:?})"
                    ))
                })
                .expect("teardown");
            let action = if leave { "KillSkipped" } else { "KillSent" };
            let confirmed = line
                .split_once(action)
                .unwrap()
                .1
                .split_once("Barrier(Confirmed(")
                .unwrap()
                .1
                .split_once("TracerReaped(true)")
                .unwrap()
                .0;
            assert!(
                line.contains("unconfirmed: false") && (!leave || confirmed.contains("W00")),
                "{line}"
            );
        }
        let expected = match case {
            "existing" => 3,
            "force" | "absent" => 1,
            _ => 2,
        };
        if phase == "drop" {
            assert_eq!(ids.len(), expected - 1);
            println!("routed: program succeeded and drain clean; testing dropped receipt");
        }
        assert_eq!(ids.len(), expected, "missing stopped receipt for {got}");

        for line in got.lines().filter(|l| {
            l.contains("running pid=") || l.contains("waited=") && !l.contains("waited=-1")
        }) {
            let pid: i32 = line
                .split('=')
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!(ids.iter().any(|id| id.0 == pid));
        }
    }
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_plain_exit() {
    group_case("plain", "acquired");
}
#[test]
fn fix_243_group_new() {
    group_case("new", "normal");
}
#[test]
fn fix_243_group_own() {
    group_case("own", "normal");
}
#[test]
fn fix_243_group_existing() {
    group_case("existing", "normal");
}
#[test]
fn fix_243_group_absent() {
    group_case("absent", "normal");
}
#[test]
fn fix_243_group_force() {
    group_case("force", "normal");
}
#[test]
fn fix_243_group_leave() {
    group_case("leave", "normal");
}
#[test]
fn fix_243_group_exec() {
    group_case("exec", "normal");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_unregistered_group_exit() {
    group_case("new", "unregistered");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_group_exit() {
    group_case("new", "acquired");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_group_exit() {
    group_case("new", "inserted");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_missing_group_exit() {
    group_case("new", "missing");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_drop_group_exit() {
    group_case("new", "drop");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_lost_group_exit() {
    group_case("new", "lost");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_conflict_group_exit() {
    group_case("new", "conflict");
}
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn fix_537_held_storage_exit() {
    EXIT_HOLD.set(Some("storage:exit"));
    group_case("new", "lost");
}
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn fix_537_held_journal_exit() {
    EXIT_HOLD.set(Some("journal:exit"));
    group_case("new", "lost");
}
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn fix_502_held_journal_exit() {
    EXIT_HOLD.set(Some("journal:exit"));
    session_case("new", "connected-disagree");
}
/// The worker fails while arming, before a run owner exists. Needs `umbra`
/// built with `umbra-supervisor/probe-managed-arm-reply-loss`.
#[cfg(feature = "test-provider-exit-order")]
fn held_startup_exit(hold: &'static str) {
    EXIT_HOLD.set(Some(hold));
    let mut sp = slate_spawn(&format!("group-startup-{}", hold.replace(':', "-"))).unwrap();
    sp.helper = PathBuf::from("routed");
    sp.startup_exit = true;
    let r = slate_spawn_routed(&sp, "new", &["group-answer"]);
    println!("routed: startup status={:?} {}", r.run.status, r.run.stderr);
    assert!(
        r.run.stderr.contains(ARMED_RESPONSE_LOST),
        "startup did not reach the forced failure: {}",
        r.run.stderr
    );
    assert_eq!(r.run.status, Some(1));
    assert!(r.object("group-answer").is_none(), "the program ran");
    slate_assert_tracee_not_orphaned(&sp.evidence.join("routed"));
    slate_finish_cleanup();
}
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn fix_537_held_startup_storage_exit() {
    held_startup_exit("storage:exit");
}
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn fix_537_held_startup_journal_exit() {
    held_startup_exit("journal:exit");
}
/// In a session made by the test, a writer release still pending when the owner
/// leaves completes on its own, so the finished run reopens (#537).
#[cfg(feature = "test-provider-exit-order")]
#[test]
fn pending_storage_request() {
    EXIT_HOLD.set(Some("storage:request"));
    let mut sp = slate_spawn("group-pending-storage").unwrap();
    sp.helper = PathBuf::from("routed");
    let r = slate_spawn_routed(&sp, "new", &["group-answer"]);
    println!("routed: pending status={:?} {}", r.run.status, r.run.stderr);
    assert_eq!(r.run.status, Some(1));
    assert_eq!(r.object("group-answer"), Some(&b"child"[..]));
    let reopened = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&r.run.registry)
            .arg("--workspace")
            .arg(&r.run.workspace)
            .arg("--state-dir")
            .arg(&r.run.state)
            .arg(r.run.run_id.0.to_string()),
        &sp.evidence.join("reopen"),
    );
    let answer = String::from_utf8_lossy(&reopened.stderr);
    println!("routed: pending reopen {} {answer}", reopened.status);
    assert_eq!(reopened.status.code(), Some(0), "{answer}");
    slate_finish_cleanup();
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_setup_conflict_group_exit() {
    group_case("new", "setup-conflict");
}
#[test]
fn fix_243_refuses_resetids() {
    fix_243_refusal(
        "fix-243-refuse-resetids",
        "spawn unsupported attribute RESETIDS",
    );
}
#[test]
fn fix_243_refuses_fileport_dup2() {
    fix_243_refusal(
        "fix-243-refuse-fileport",
        "spawn unsupported action FILEPORT_DUP2",
    );
}
#[test]
fn fix_243_refuses_open() {
    fix_243_refusal("fix-243-refuse-open", "spawn unsupported action OPEN");
}
#[test]
fn fix_243_accepts_chdir() {
    directory_case("accepts");
}
#[test]
fn fix_243_accepts_late_chdir() {
    directory_case("accepts_late");
}
include!("userspace_run/spawn_directory.rs");
#[test]
fn fix_243_refuses_fchdir() {
    fix_243_refusal("fix-243-refuse-fchdir", "spawn unsupported action FCHDIR");
}
#[test]
fn fix_243_refuses_virtual_before_chdir() {
    fix_243_refusal(
        "fix-243-refuse-virtual-before-chdir",
        "spawn virtual descriptor action",
    );
}
#[test]
fn fix_243_refuses_chdir_before_virtual() {
    fix_243_refusal(
        "fix-243-refuse-chdir-before-virtual",
        "spawn virtual descriptor action",
    );
}
#[test]
fn fix_243_refuses_virtual_source() {
    fix_243_refusal(
        "fix-243-refuse-virtual-source",
        "spawn virtual descriptor action",
    );
}
#[test]
fn fix_243_refuses_virtual_destination() {
    fix_243_refusal(
        "fix-243-refuse-virtual-destination",
        "spawn virtual descriptor action",
    );
}

/// Local comparison only: surviving owners are recorded as NOT QUALIFIED.
/// Build the provider with the matching probe feature for this apparatus.
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
fn fix_243_fault_reading(case: &str, mode: &str, root_probe: bool, command: u8) {
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    let Some(mut spawn) = slate_spawn(case) else {
        return;
    };
    spawn.guardian = case.starts_with("fix-243-guardian-");
    let loss_after_failure = case.ends_with("-failure-loss");
    if loss_after_failure {
        spawn
            .provider_environment
            .push(("UMBRA_FIX_243_PROBE_AFTER_FAILURE".into(), "1".into()));
    }
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success());
    if !root_probe {
        assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    }
    if case.ends_with("-watchdog") {
        // Configure the real watchdog below the existing 12s RPC deadline;
        // the independent 60s slate deadline remains unchanged.
        spawn.platform_timeout_ms = Some(10_000);
    }
    let phase = match case {
        "fix-243-guardian-unregistered" => "unregistered",
        "fix-243-guardian-copyout-failure-loss" => "caller-copyout",
        "fix-243-guardian-free-failure-loss" => "remote-free",
        "fix-243-copyout-error" => "caller-copyout",
        "fix-243-free-error" => "remote-free",
        "fix-243-register-error" => "register-commit",
        name if name.starts_with("fix-243-policy-") => "policy-ready",
        name if name.starts_with("fix-243-inserted-") => "inserted",
        name if name.starts_with("fix-243-unregistered-") => "unregistered",
        _ => "task-acquired",
    };
    if case == "fix-243-policy-error" {
        spawn
            .provider_environment
            .push(("UMBRA_FIX_243_OWNER_TRACE".into(), "1".into()));
    }
    spawn
        .provider_environment
        .push(("UMBRA_FIX_243_PROBE_PHASE".into(), phase.into()));
    if let Some(trigger) = case
        .strip_prefix("fix-243-inserted-")
        .or_else(|| case.strip_prefix("fix-243-acquired-"))
        .or_else(|| case.strip_prefix("fix-243-policy-"))
    {
        spawn
            .provider_environment
            .push(("UMBRA_FIX_243_PROBE_TRIGGER".into(), trigger.into()));
    }
    let socket = spawn
        .evidence
        .parent()
        .unwrap()
        .join(format!("{}.sock", case.trim_start_matches("fix-243-")));
    match std::fs::remove_file(&socket) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("remove stale probe socket {}: {error}", socket.display()),
    }
    let listener = UnixListener::bind(&socket).unwrap();
    spawn.provider_environment.push((
        "UMBRA_FIX_243_PROBE_SOCKET".into(),
        socket.to_str().unwrap().into(),
    ));
    if root_probe {
        spawn
            .provider_environment
            .push(("UMBRA_FIX_243_PROBE_ROOT".into(), "1".into()));
    }
    let evidence = spawn.evidence.clone();
    let observer = std::thread::spawn(move || {
        let mut pollfd = libc::pollfd {
            fd: listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: a single initialized pollfd; a bounded wait for the rendezvous.
        assert_eq!(
            unsafe { libc::poll(&mut pollfd, 1, 15000) },
            1,
            "probe did not rendezvous"
        );
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut line)
            .unwrap();
        let record: serde_json::Value = serde_json::from_str(&line).unwrap();
        std::fs::write(evidence.join("provider-rendezvous.json"), &line).unwrap();
        assert_eq!(
            record["phase"],
            if phase == "policy-ready" {
                "inserted"
            } else {
                phase
            }
        );
        if phase != "task-acquired" && phase != "unregistered" {
            assert_eq!(record["session_inserted"], true);
            assert_eq!(record["parent_stopped"], true);
            assert_eq!(record["child_stopped"], true);
            assert_eq!(record["region_owned"], phase != "register-commit");
        }
        assert_eq!(record["watchdog_registered"], phase != "unregistered");
        let child = record["child"].as_i64().unwrap() as i32;
        let observed = slate_process(child)
            .unwrap()
            .expect("child alive at rendezvous");
        assert_eq!(record["start_sec"], observed.start.0);
        assert_eq!(record["start_usec"], observed.start.1);
        std::fs::write(
            evidence.join("independent-child.json"),
            serde_json::to_vec_pretty(&observed.json()).unwrap(),
        )
        .unwrap();
        if phase == "policy-ready" {
            stream.write_all(b"C").unwrap();
            assert_eq!(
                unsafe { libc::poll(&mut pollfd, 1, 15000) },
                1,
                "policy rendezvous absent"
            );
            let (mut policy_stream, _) = listener.accept().unwrap();
            policy_stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut policy = String::new();
            BufReader::new(policy_stream.try_clone().unwrap())
                .read_line(&mut policy)
                .unwrap();
            assert_eq!(policy.trim(), format!("policy-ready {}", observed.pid));
            let still_stopped = slate_process(observed.pid)
                .unwrap()
                .expect("child before Ready");
            assert_eq!(still_stopped.start, observed.start);
            std::fs::write(evidence.join("policy-ready.txt"), policy).unwrap();
            policy_stream.write_all(&[command]).unwrap();
        } else {
            stream
                .write_all(&[if loss_after_failure { b'E' } else { command }])
                .unwrap();
            if loss_after_failure {
                assert_eq!(unsafe { libc::poll(&mut pollfd, 1, 15000) }, 1);
                let (mut failed, _) = listener.accept().unwrap();
                failed
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut line = String::new();
                BufReader::new(failed.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                std::fs::write(evidence.join("failed-owner.json"), &line).unwrap();
                let retained: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(retained["phase"], format!("{phase}-failed"));
                for key in [
                    "child",
                    "start_sec",
                    "start_usec",
                    "provider",
                    "watchdog_registered",
                    "session_inserted",
                    "parent_stopped",
                    "child_stopped",
                    "region_owned",
                ] {
                    assert_eq!(retained[key], record[key], "{key}");
                }
                let current = slate_process(child)
                    .unwrap()
                    .expect("child retained after failure");
                assert_eq!(current.start, observed.start);
                failed.write_all(b"P").unwrap();
            }
        }
        observed
    });
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "parent.txt"]);
    let observed = observer.join().unwrap();
    std::fs::remove_file(socket).unwrap();
    assert_ne!(routed.run.status, Some(0));
    if case == "fix-243-policy-error" {
        let owners: serde_json::Value = serde_json::from_str(
            routed
                .run
                .stderr
                .lines()
                .find_map(|l| l.strip_prefix("spawn-teardown-owners "))
                .expect("policy failure must reach owned teardown"),
        )
        .unwrap();
        assert!(
            owners
                .as_array()
                .unwrap()
                .iter()
                .any(|owner| owner["pid"] == observed.pid
                    && owner["birth"] == serde_json::json!([observed.start.0, observed.start.1])
                    && owner["stopped"] == true),
            "policy failure discarded child Session: {owners}"
        );
    }
    for name in ["records.child", "records.done", "child.txt", "parent.txt"] {
        assert!(routed.object(name).is_none(), "pre-commit effect: {name}");
    }
    let cleanup = std::fs::read_to_string(spawn.evidence.join("routed.cleanup")).unwrap();
    std::fs::write(spawn.evidence.join("primary-cleanup.txt"), &cleanup).unwrap();
    slate_record(
        &spawn,
        "NOT QUALIFIED",
        serde_json::json!({
            "comparison_only": true, "mode": mode, "cleanup": cleanup,
            "observed_identity": observed.json(),
            "reap_established": false,
        }),
    );
    if command == b'E' && phase != "unregistered" {
        assert!(
            routed.run.stderr.contains(match phase {
                "policy-ready" if case.ends_with("deadline") => "session timed out",
                "policy-ready" if case.ends_with("session-drop") =>
                    "injected policy-ready session-drop failure",
                "policy-ready" if case.ends_with("backend-drop") =>
                    "injected policy-ready backend-drop failure",
                "policy-ready" if case.ends_with("terminate") =>
                    "injected policy-ready terminate failure",
                "policy-ready" => "injected policy-before-Ready failure",
                "caller-copyout" => "spawn caller PID delivery failed",
                "remote-free" => "spawn snapshot release failed",
                "register-commit" => "injected final register commit failure",
                "inserted" if case.ends_with("deadline") => "session timed out",
                "inserted" if case.ends_with("session-drop") =>
                    "injected inserted session-drop failure",
                "inserted" if case.ends_with("backend-drop") =>
                    "injected inserted backend-drop failure",
                "inserted" if case.ends_with("terminate") => "injected inserted terminate failure",
                "inserted" if case.ends_with("watchdog") => "injected inserted watchdog failure",
                "task-acquired" if case.ends_with("deadline") => "session timed out",
                "task-acquired" if case.ends_with("session-drop") =>
                    "injected acquired session-drop failure",
                "task-acquired" if case.ends_with("backend-drop") =>
                    "injected acquired backend-drop failure",
                "task-acquired" if case.ends_with("terminate") =>
                    "injected acquired terminate failure",
                "task-acquired" if case.ends_with("watchdog") =>
                    "injected acquired watchdog failure",
                _ => "injected attach failure after registration",
            }),
            "{}",
            routed.run.stderr
        );
        assert!(
            cleanup.starts_with("cleanup CLEAN")
                && cleanup.lines().next().unwrap().contains("group_kills=0")
                && cleanup.lines().next().unwrap().contains("zombies=\"\""),
            "{cleanup}"
        );
        slate_record(
            &spawn,
            "REGISTERED CLEANUP QUALIFIED",
            serde_json::json!({
                "fault": phase, "provider_loss": false,
                "identity": observed.json(), "cleanup": cleanup,
            }),
        );
    }
    if spawn.guardian {
        let census = std::fs::read_to_string(spawn.evidence.join("routed.census.jsonl")).unwrap();
        assert!(
            census.contains("SESSION_READING"),
            "guardian session was not observed"
        );
        let records = std::fs::read_dir(spawn.evidence.join("guardian")).unwrap();
        let mut complete = false;
        for entry in records {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            for line in text.lines() {
                let record: serde_json::Value = serde_json::from_str(line).unwrap();
                if record["event"] == "sweep" {
                    assert_eq!(record["outcome"], "COMPLETE", "{record}");
                    assert!(
                        record["owned_alive"].as_array().is_some_and(Vec::is_empty),
                        "{record}"
                    );
                    complete = true;
                }
            }
        }
        assert!(complete, "guardian COMPLETE sweep record missing");
        assert!(
            cleanup.starts_with("cleanup CLEAN")
                && cleanup.lines().next().unwrap().contains("group_kills=0")
                && cleanup.lines().next().unwrap().contains("zombies=\"\""),
            "{cleanup}"
        );
        assert!(
            slate_process(observed.pid)
                .unwrap()
                .is_none_or(|p| p.start != observed.start),
            "guardian left recorded child identity present"
        );
        slate_record(
            &spawn,
            "GUARDIAN CLEANUP QUALIFIED",
            serde_json::json!({
                "fault": phase, "identity": observed.json(), "cleanup": cleanup,
                "reap_established": false,
            }),
        );
    }
    // Recovery is a harness obligation, never a production cleanup pass.
    assert!(
        slate_process(observed.pid)
            .unwrap()
            .is_none_or(|now| now.start != observed.start || now.status == 5),
        "recorded process still live after harness recovery"
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_provider_loss_no_spawn_reading() {
    fix_243_fault_reading("fix-243-loss-no-spawn", "fix-243-no-spawn", true, b'P');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_provider_loss_null_reading() {
    fix_243_fault_reading("fix-243-loss-null", "c11-01", false, b'P');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_registered_attach_failure() {
    fix_243_fault_reading("fix-243-attach-error", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_completion_copyout_failure() {
    fix_243_fault_reading("fix-243-copyout-error", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_completion_free_failure() {
    fix_243_fault_reading("fix-243-free-error", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_completion_register_failure() {
    fix_243_fault_reading("fix-243-register-error", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_deadline() {
    fix_243_fault_reading(
        "fix-243-inserted-deadline",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_session_drop() {
    fix_243_fault_reading(
        "fix-243-inserted-session-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_backend_drop() {
    fix_243_fault_reading(
        "fix-243-inserted-backend-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_terminate() {
    fix_243_fault_reading(
        "fix-243-inserted-terminate",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_inserted_watchdog() {
    fix_243_fault_reading(
        "fix-243-inserted-watchdog",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_unregistered_null_reading() {
    fix_243_fault_reading("fix-243-unregistered-null", "c11-01", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_unregistered_packed_reading() {
    fix_243_fault_reading(
        "fix-243-unregistered-packed",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_before_ready_failure() {
    fix_243_fault_reading("fix-243-policy-error", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_watchdog() {
    fix_243_fault_reading("fix-243-policy-watchdog", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_deadline() {
    fix_243_fault_reading(
        "fix-243-acquired-deadline",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_session_drop() {
    fix_243_fault_reading(
        "fix-243-acquired-session-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_backend_drop() {
    fix_243_fault_reading(
        "fix-243-acquired-backend-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_terminate() {
    fix_243_fault_reading(
        "fix-243-acquired-terminate",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_acquired_watchdog() {
    fix_243_fault_reading(
        "fix-243-acquired-watchdog",
        "c11-02-attributes",
        false,
        b'E',
    );
}

/// C11-05 apparatus (design-gate R4, amendment A2): the kernel `dup2` collision
/// premise, with the errno the first reading did not keep.
#[test]
fn slate_c11_05_collision_premise_apparatus() {
    let Some(spawn) = slate_spawn("c11-05-premise") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "c11-05-premise");
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("victim.txt")).unwrap(), b"");
    let pre = std::fs::read_to_string(root.join("records.pre")).unwrap();
    assert_eq!(
        slate_field(&pre, "dup2-live-victim", "result"),
        slate_field(&pre, "dup2-live-victim", "victim")
    );
    assert!(std::fs::read_to_string(root.join("records.done"))
        .unwrap()
        .contains("pipe-read result=16 bytes=COLLISION-c11-05"));
    let routed = slate_spawn_routed(&spawn, "c11-05-premise", &["victim.txt"]);
    let pre = routed.text("records.pre");
    let victim: u64 = slate_field(&pre, "dup2-live-victim", "victim")
        .parse()
        .unwrap();
    let limit: u64 = slate_field(&pre, "dup2-live-victim", "rlimit-cur")
        .parse()
        .unwrap();
    // C-N1: an apparatus reading only from a run whose tracee ran to its end
    // under supervision; otherwise NOT QUALIFIED with identity alone.
    let finished = routed.run.stderr.lines().find(|l| l.contains("finished:"));
    slate_record(
        &spawn,
        if finished.is_some() {
            "APPARATUS READING"
        } else {
            "NOT QUALIFIED"
        },
        if finished.is_some() {
            serde_json::json!({
                "dup2_result": slate_field(&pre, "dup2-live-victim", "result"),
                "dup2_errno": slate_field(&pre, "dup2-live-victim", "errno"),
                "victim": victim, "rlimit_cur": limit,
                "tracee_exit": finished,
                "run_id": routed.run.run_id.0.to_string(),
            })
        } else {
            slate_unqualified_detail(&routed)
        },
    );
    // The source is a kernel pipe. The dup2 wrapper passes that source
    // through, so RLIMIT_NOFILE still rules out a target above the fence.
    assert_eq!(slate_field(&pre, "dup2-live-victim", "result"), "-1");
    assert_eq!(slate_field(&pre, "dup2-live-victim", "errno"), "9");
    assert_eq!(limit, 4096);
    assert!(
        victim >= limit,
        "a virtual descriptor below the fence: {victim}"
    );
    assert_eq!(routed.run.child_exit(), 34);
    assert_eq!(routed.object("victim.txt"), Some(b"".as_slice()));
    assert!(routed.object("records.done").is_none());
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// C11-05, the null-pointer leaf only (owner scope S1; amendment A2's natural
/// allocation, no dup2 to make the collision). Does a spawned child keep the
/// parent's close-on-exec ROUTED descriptor? It must not: XNU's `posix_spawn`
/// execs the new image through `fdt_exec`, which closes it.
///
/// **#189's regression case, inverted from its characterization.** Until #189
/// was fixed the spawn's `Child` event cloned the parent's whole descriptor
/// table and only the `Exec` arm swept close-on-exec entries, so the child kept
/// V: its `write(V)` returned 16 and the nonce landed in the parent's victim
/// object (`VICTIM-SEEDCOLLISION-c11-05`, a DEMONSTRATED SEMANTIC DEFECT). Now
/// the supervisor sweeps a spawned child's close-on-exec routed descriptors
/// before it runs, so `write(V)` answers `EBADF` -- the overlay's answer for a
/// number the process does not hold -- the victim stays `VICTIM-SEED`, and the
/// non-close-on-exec control still reaches its object.
///
/// No kernel/virtual collision arises routed, and none can: virtual numbers
/// start at the RLIMIT_NOFILE fence the tracee is held to (4096), so the
/// child's `pipe()` lands far below V. A2's dup2 discriminators do not
/// discriminate either: `dup2` onto V and onto 4200 (never virtual) both fail
/// EBADF, which is the kernel's limit check, not a reading of umbra's table.
#[test]
fn slate_c11_05_cloexec_null_spawn() {
    let Some(spawn) = slate_spawn("c11-05") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "c11-05");
    assert!(native.status.success(), "native control: {}", native.status);
    let child = std::fs::read_to_string(root.join("records.child")).unwrap();
    assert_eq!(
        std::fs::read(root.join("victim.txt")).unwrap(),
        b"VICTIM-SEED"
    );
    assert_eq!(
        std::fs::read(root.join("control.txt")).unwrap(),
        b"CONTROL-c11-05"
    );
    // Natively the collision arises: V's number is free after exec and the
    // pipe's write end lands on it, so the nonce is in the pipe.
    assert_eq!(slate_field(&child, "pipe ", "collision"), "1");
    assert!(child.contains("pipe-read result=16 errno=0 bytes=COLLISION-c11-05"));
    assert_eq!(
        slate_field(&child, "kernel-view kernel-cloexec", "getfd"),
        "-1"
    );
    assert_ne!(
        slate_field(&child, "kernel-view kernel-inherited", "getfd"),
        "-1"
    );
    let routed = slate_spawn_routed(&spawn, "c11-05", &["victim.txt", "control.txt"]);
    let child = routed.text("records.child");
    let victim = routed.object("victim.txt").map(<[u8]>::to_vec);
    let stale = victim.as_deref() == Some(b"VICTIM-SEEDCOLLISION-c11-05".as_slice())
        && slate_field(&child, "write-victim", "result") == "16";
    let pruned = victim.as_deref() == Some(b"VICTIM-SEED".as_slice())
        && slate_field(&child, "write-victim", "result") == "-1"
        && slate_field(&child, "write-victim", "errno") == "9";
    // C-N1: a label, and the outputs behind it, only for a completed run.
    let completed = slate_two_exit_completion(&routed);
    let label = match (completed, stale, pruned) {
        (true, true, _) => "DEMONSTRATED SEMANTIC DEFECT",
        (true, false, true) => "SUPPORTED-AND-CORRECT",
        _ => "NOT QUALIFIED",
    };
    slate_record(
        &spawn,
        label,
        if label == "NOT QUALIFIED" {
            slate_unqualified_detail(&routed)
        } else {
            serde_json::json!({
                "victim": victim.as_deref().map(String::from_utf8_lossy),
                "control": routed.object("control.txt").map(String::from_utf8_lossy),
                "child_records": child,
                "run_id": routed.run.run_id.0.to_string(),
            })
        },
    );
    assert!(
        !stale,
        "#189 regressed: the spawned child's write through the parent's \
         close-on-exec routed descriptor reached the victim:\n\
         victim={victim:?}\n{child}"
    );
    assert!(
        pruned,
        "the spawned child's write on a close-on-exec routed number must fail \
         EBADF and leave the victim VICTIM-SEED:\nvictim={victim:?}\n{child}"
    );
    assert_eq!(slate_field(&child, "kernel-view control", "getfd"), "0");
    assert_eq!(slate_field(&child, "kernel-view control", "errno"), "0");
    assert_eq!(slate_field(&child, "kernel-view victim", "getfd"), "-1");
    assert_eq!(slate_field(&child, "kernel-view victim", "errno"), "9");
    assert_eq!(slate_field(&child, "write-victim", "errno"), "9");
    assert_eq!(slate_field(&child, "pipe ", "collision"), "0");
    assert_eq!(
        slate_field(&child, "pipe-read", "errno"),
        libc::EAGAIN.to_string()
    );
    assert_eq!(
        routed.object("control.txt"),
        Some(b"CONTROL-c11-05".as_slice())
    );
    assert_eq!(slate_field(&child, "rlimit-nofile", "cur"), "4096");
    for probe in ["dup2-victim", "dup2-never-virtual-above-fence"] {
        assert_eq!(slate_field(&child, probe, "result"), "-1");
        assert_eq!(slate_field(&child, probe, "errno"), "9");
    }
    assert_eq!(slate_field(&child, "dup2-never-virtual ", "result"), "100");
    assert!(
        routed
            .run
            .stderr
            .contains("finished: Some(Code(0)) after 2 process exits"),
        "{}",
        routed.run.stderr
    );
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// C11-09: the spawn analogue of #172's fork offset case. Native `AABBBC`.
///
/// **#190's regression case, flipped from its characterization.** The child
/// writes `BBB` on the descriptor it inherited, and the parent's `C`, after the
/// acknowledgment and the reap, must land after the child's bytes, because
/// both descriptors refer to one open file description. Until #190 was fixed
/// the spawn copied the offset, so the parent's `C` started where its own `AA`
/// left it and overwrote the child's first byte: routed `AACBB`, every call
/// reporting success (a DEMONSTRATED SEMANTIC DEFECT). The supervisor now keeps
/// one shared position per open file description.
#[test]
fn slate_c11_09_inherited_offset() {
    let Some(spawn) = slate_spawn("c11-09") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "c11-09");
    assert!(native.status.success(), "native control: {}", native.status);
    assert_eq!(std::fs::read(root.join("out.txt")).unwrap(), b"AABBBC");
    let routed = slate_spawn_routed(&spawn, "c11-09", &["out.txt"]);
    let stored = routed.object("out.txt").map(<[u8]>::to_vec);
    // C-N1: DEMONSTRATED SEMANTIC DEFECT is the measured pre-fix #190 value from
    // a completed run, not "anything but AABBBC" -- a stopped or signalled run's
    // partial file (e.g. `AA`) is NOT QUALIFIED and carries no derived detail.
    let label = match (slate_two_exit_completion(&routed), stored.as_deref()) {
        (true, Some(b"AABBBC")) => "SUPPORTED-AND-CORRECT",
        (true, Some(b"AACBB")) => "DEMONSTRATED SEMANTIC DEFECT",
        _ => "NOT QUALIFIED",
    };
    slate_record(
        &spawn,
        label,
        if label == "NOT QUALIFIED" {
            slate_unqualified_detail(&routed)
        } else {
            serde_json::json!({
                "out": stored.as_deref().map(String::from_utf8_lossy),
                "records_done": routed.objects["records.done"].as_deref().map(String::from_utf8_lossy),
                "records_child": routed.objects["records.child"].as_deref().map(String::from_utf8_lossy),
                "run_id": routed.run.run_id.0.to_string(),
            })
        },
    );
    assert_eq!(
        stored.as_deref(),
        Some(b"AABBBC".as_slice()),
        "the parent's post-reap write did not land after the child's bytes on \
         the descriptor they share ({}): {:?}",
        if stored.as_deref() == Some(b"AACBB".as_slice()) {
            "#190 regressed: the offset was copied, not shared"
        } else {
            "a disposition nobody has measured"
        },
        stored.as_deref().map(String::from_utf8_lossy)
    );
    let child = routed.text("records.child");
    let done = routed.text("records.done");
    assert_eq!(slate_field(&child, "write-inherited", "result"), "3");
    assert_eq!(slate_field(&done, "ack ", "token"), "K");
    assert_eq!(slate_field(&done, "write-parent", "result"), "1");
    assert!(
        routed
            .run
            .stderr
            .contains("finished: Some(Code(0)) after 2 process exits"),
        "{}",
        routed.run.stderr
    );
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// A parent and its `posix_spawn`ed child write ONE inherited routed descriptor
/// at the same time, 10 six-byte records each, one `write(2)` per record, with
/// nothing ordering the writes against each other (#190).
///
/// Natively both descriptors refer to one open file description, so every
/// record lands exactly once: 20 records, 120 bytes. Routed, that holds only if
/// the position is shared *and* no second transfer can resolve against it
/// while a first is in flight -- the supervisor refuses any event between a
/// routed operation's entry and its exit. With copied positions (before #190)
/// both writers start at 0 and each overwrites the other's slots: measured 60
/// bytes, every chunk's index equal to its slot, on a completed run.
///
/// **What it does and does not show.** The byte assertion discriminates copied
/// from shared positions on any schedule. Whether a given reading was actually
/// contended is recorded, not asserted: the alternation count goes into the
/// classification record, and only a count of 3 or more shows the two writers'
/// transfers interleaved (2 is one writer after the other). It exercises the
/// schedules the scheduler happens to produce, not every schedule. Two hundred
/// records per writer also exercise retirement beyond the replay-cache budget.
#[test]
fn a_parent_and_its_spawned_child_writing_one_descriptor_at_once_lose_no_record() {
    let Some(spawn) = slate_spawn("ofd-race") else {
        return;
    };
    let expected = race_expected();
    let (root, native) = slate_spawn_native(&spawn, "ofd-race");
    assert!(native.status.success(), "native control: {}", native.status);
    let native_out = std::fs::read(root.join("out.txt")).unwrap();
    assert_eq!(native_out.len(), 2400, "native control length");
    assert_eq!(
        race_records(&native_out).as_ref(),
        Some(&expected),
        "native control records"
    );
    let routed = slate_spawn_routed_for(&spawn, "ofd-race", &["out.txt"], OFD_RACE_EXECUTION_LIMIT);
    let stored = routed.object("out.txt").map(<[u8]>::to_vec);
    let intact = stored.as_deref().and_then(race_records).as_ref() == Some(&expected);
    let completed = slate_two_exit_completion(&routed);
    let label = match (completed, intact) {
        (true, true) => "SUPPORTED-AND-CORRECT",
        (true, false) => "DEMONSTRATED SEMANTIC DEFECT",
        _ => "NOT QUALIFIED",
    };
    let alternations = stored.as_deref().map(race_alternations);
    eprintln!(
        "ofd-race: label={label} routed-length={:?} routed-alternations={alternations:?} \
         native-alternations={}",
        stored.as_ref().map(Vec::len),
        race_alternations(&native_out)
    );
    slate_record(
        &spawn,
        label,
        if label == "NOT QUALIFIED" {
            slate_unqualified_detail(&routed)
        } else {
            serde_json::json!({
                "routed_length": stored.as_ref().map(Vec::len),
                "routed_alternations": alternations,
                "native_alternations": race_alternations(&native_out),
                "routed_out": stored.as_deref().map(String::from_utf8_lossy),
                "records_done": routed.objects["records.done"].as_deref().map(String::from_utf8_lossy),
                "records_child": routed.objects["records.child"].as_deref().map(String::from_utf8_lossy),
                "run_id": routed.run.run_id.0.to_string(),
            })
        },
    );
    assert!(
        completed,
        "the routed race did not complete:\n{}",
        routed.run.stderr
    );
    assert_eq!(
        stored.as_ref().map(Vec::len),
        Some(2400),
        "two writers on one shared open file description lost or overwrote records"
    );
    assert!(
        intact,
        "the 2400 routed bytes are not the 400 records once each"
    );
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

fn race_expected() -> Vec<Vec<u8>> {
    let mut all = (0..200)
        .flat_map(|i| [format!("P{i:04}\n"), format!("C{i:04}\n")])
        .map(String::into_bytes)
        .collect::<Vec<_>>();
    all.sort();
    all
}

/// Every 6-byte chunk a well-formed record, sorted; `None` for anything else.
fn race_records(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    if !bytes.len().is_multiple_of(6) {
        return None;
    }
    let mut records = Vec::new();
    for chunk in bytes.chunks(6) {
        let well_formed = matches!(chunk[0], b'P' | b'C')
            && chunk[1..5].iter().all(u8::is_ascii_digit)
            && chunk[5] == b'\n';
        if !well_formed {
            return None;
        }
        records.push(chunk.to_vec());
    }
    records.sort();
    Some(records)
}

/// Maximal runs of same-writer records in file order. With both writers'
/// records present, 2 means one wrote all of its records before the other
/// started; 3 or more means their transfers interleaved.
fn race_alternations(bytes: &[u8]) -> usize {
    let writers = bytes.chunks(6).map(|chunk| chunk[0]).collect::<Vec<_>>();
    if writers.is_empty() {
        return 0;
    }
    1 + writers.windows(2).filter(|pair| pair[0] != pair[1]).count()
}

/// C11-10: E8's full pipe launch in single-threaded C. Natively the whole
/// composition must be exact; routed, the combination is refused before authorization
/// even though CHDIR alone is admitted. A refusal qualifies that boundary only,
/// never composition support.
#[test]
fn slate_c11_10_e8_pipe_refusal() {
    let Some(spawn) = slate_spawn("c11-10") else {
        return;
    };
    let (root, native) = slate_spawn_native(&spawn, "c11-10");
    assert!(native.status.success(), "native control: {}", native.status);
    let done = std::fs::read_to_string(root.join("records.done")).unwrap();
    let child = std::fs::read_to_string(root.join("records.child")).unwrap();
    assert_eq!(
        std::fs::read(root.join("child.txt")).unwrap(),
        b"C11-10-CHILD:e8-nonce"
    );
    for (stream, tag) in [("stdout", "OUT"), ("stderr", "ERR"), ("inherit", "INH")] {
        assert!(
            done.contains(&format!("{stream} bytes={tag}:e8-nonce length=12 eof=1")),
            "{stream}:\n{done}"
        );
    }
    assert!(
        slate_field(&done, "sigchld ", "count")
            .parse::<u32>()
            .unwrap()
            >= 1
    );
    assert_eq!(slate_field(&done, "wait ", "code"), "0");
    // The new-session flag (0x0400): the child leads its own session and group. CLOEXEC_DEFAULT plus
    // one addinherit_np: exactly 0, 1, 2 and the inherited write end are open.
    let pid = slate_field(&child, "identity ", "pid");
    assert_eq!(slate_field(&child, "identity ", "sid"), pid);
    assert_eq!(slate_field(&child, "identity ", "pgid"), pid);
    let inherited = slate_field(&child, "decoy ", "inherited");
    assert_eq!(
        child.lines().find(|l| l.starts_with("census")).unwrap(),
        format!("census 0 1 2 {inherited}")
    );
    assert_eq!(slate_field(&child, "decoy ", "open"), "0");
    assert_eq!(
        child.lines().find(|l| l.starts_with("cwd ")).unwrap(),
        format!("cwd {}", root.display())
    );
    let ledger = std::fs::read_to_string(spawn.evidence.join("native.ledger.json")).unwrap();
    assert!(ledger.contains(&format!("\"pid\": {pid}")), "{ledger}");
    let routed = slate_spawn_routed(&spawn, "c11-10", &["child.txt"]);
    let refused = routed.run.stderr.contains(SLATE_SPAWN_REFUSAL)
        && !routed.run.stderr.contains("spawn unsupported action CHDIR");
    let exact = refused
        && routed.run.status != Some(0)
        && !routed.run.stderr.contains("finished:")
        && routed.object("records.pre").is_some()
        && ["records.done", "records.child", "child.txt"]
            .iter()
            .all(|name| routed.object(name).is_none());
    // C-N1: the derived reading only for the qualified (exact) refusal.
    slate_record(
        &spawn,
        if exact {
            "EXACT KNOWN REFUSAL"
        } else {
            "NOT QUALIFIED"
        },
        if !exact {
            slate_unqualified_detail(&routed)
        } else {
            serde_json::json!({
            "trapped_stub": "__posix_spawn (244)",
            "capture": routed.run.stderr.lines().find(|line| line.starts_with("spawn-capture ")),
            "diagnostic": SLATE_SPAWN_REFUSAL,
            "stage": "packed descriptor validation, before authorization and kernel execution",
            "effect_boundary": "no records.done, no records.child, no child.txt in the shadow; \
                                host workspace pristine",
            "run_id": routed.run.run_id.0.to_string(),
            "supervisor_status": routed.output.status.to_string(),
            })
        },
    );
    assert!(exact, "{}", routed.run.stderr);
    assert!(
        routed
            .run
            .stderr
            .lines()
            .any(|line| line == expected_spawn_capture()),
        "{}",
        routed.run.stderr
    );
    let pre = routed.text("records.pre");
    assert!(pre.starts_with("phase=pre-spawn mode=c11-10\n"));
    for line in pre.lines().filter(|l| l.contains(" result=")) {
        assert!(line.split_whitespace().any(|t| t == "result=0"), "{line}");
    }
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

/// Apparatus (design-gate R3): a child born into its own session is invisible
/// to the r10 process-group census. The fixture spawns one with
/// POSIX_SPAWN_SETSID, announces it, and exits without releasing or reaping
/// it; the child holds the launcher's output pipes and never exits by itself.
/// With the ledger, cleanup must find it by birth identity and end it. The
/// counterfactual runs the same fixture through the r10 launcher alone, which
/// must fail cleanup rather than report it clean.
#[test]
fn slate_c11_ledger_escaped_session_cleanup() {
    let Some(spawn) = slate_spawn("ledger") else {
        return;
    };
    let (_, output) = slate_spawn_native(&spawn, "ledger-escape");
    assert!(output.status.success(), "{}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let pid: i32 = slate_field(&stdout, "ledger ", "pid").parse().unwrap();
    let cleanup = std::fs::read_to_string(spawn.evidence.join("native.cleanup")).unwrap();
    let census = std::fs::read_to_string(spawn.evidence.join("native.census.jsonl")).unwrap();
    let snapshots = std::fs::read_to_string(spawn.evidence.join("native.snapshots.jsonl")).unwrap();
    assert!(cleanup.starts_with("cleanup CLEAN") || cleanup.starts_with("cleanup ZOMBIES_ONLY"));
    assert!(census.contains("LEDGER_KILL"), "{census}");
    // The ledger saw it in its own session, outside the launch group.
    let announced = snapshots
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|row| row["phase"] == "ledger-announce")
        .expect("an announcement snapshot");
    let row = announced["processes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pid"] == pid)
        .expect("the announced child in its snapshot")
        .clone();
    assert_eq!(row["sid"], pid);
    assert_eq!(row["pgid"], pid);
    assert_eq!(row["session_leader"], true);
    let ledger: serde_json::Value =
        serde_json::from_slice(&std::fs::read(spawn.evidence.join("native.ledger.json")).unwrap())
            .unwrap();
    let birth = (
        ledger[0]["start_sec"].as_u64().unwrap(),
        ledger[0]["start_usec"].as_u64().unwrap(),
    );
    assert!(
        slate_process(pid).unwrap().is_none_or(|p| p.start != birth),
        "the escaped child survived cleanup"
    );
    slate_finish_cleanup();

    // Counterfactual: no ledger. The announcement goes unanswered (stdin is
    // /dev/null), the fixture exits 82, and the escaped child keeps the pipes.
    let root = spawn.scratch.path().join("counterfactual");
    std::fs::create_dir(&root).unwrap();
    let output = slate_bounded(
        Command::new(&spawn.program)
            .arg("ledger-escape")
            .arg(&root)
            .arg(&spawn.helper),
        &spawn.evidence.join("counterfactual"),
    );
    let failures = SLATE_CLEANUP_FAILURES.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    let stdout = std::fs::read_to_string(spawn.evidence.join("counterfactual.stdout")).unwrap();
    let escaped: i32 = slate_field(&stdout, "ledger ", "pid").parse().unwrap();
    // Not the harness's cleanup: hygiene, by the identity this run can still
    // check -- the helper's own session, which it leads.
    if let Some(found) = slate_process(escaped).unwrap() {
        if found.sid == escaped && found.command.starts_with("umbra-userspace") {
            unsafe {
                libc::kill(escaped, libc::SIGKILL);
            }
        }
    }
    assert_eq!(output.status.code(), Some(82));
    assert!(
        failures
            .iter()
            .any(|f| f.contains("cleanup FAILED: grace exhausted")
                && f.contains("pipes_complete=false")),
        "the r10 launcher alone must not report an escaped session clean: {failures:?}"
    );
}

/// Apparatus (design-gate R2): the observer against an uninstrumented fatal
/// SIGHUP on the same image. Both must die by SIGHUP; only the instrumented
/// one may leave records, and its delivery record must name this harness as
/// the sender. A difference in wait status would mean the observer changed
/// the experiment.
#[test]
fn slate_c11_signal_observer_qualification() {
    use std::time::{Duration, Instant};
    let Some(spawn) = slate_spawn("observer") else {
        return;
    };
    let observer = slate_observer(spawn.scratch.path());
    let mut statuses = Vec::new();
    for instrumented in [false, true] {
        let signals = spawn.evidence.join(if instrumented {
            "instrumented"
        } else {
            "plain"
        });
        // Fresh per run: a record from an earlier run here would be a second
        // delivery.
        slate_fresh_dir(&signals);
        let mut command = Command::new(&spawn.helper);
        command
            .arg("hold")
            .arg(spawn.scratch.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if instrumented {
            command
                .env("DYLD_INSERT_LIBRARIES", &observer)
                .env("UMBRA_SLATE_SIGNAL_DIR", &signals);
        }
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        // Readiness is the installation record, not a sleep. The plain image
        // has none, and SIGHUP's default action does not depend on timing.
        while instrumented
            && !slate_signal_records(&signals)
                .iter()
                .any(|r| r["kind"] == "installed")
        {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("the observer never attested installation");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        unsafe {
            libc::kill(child.id() as i32, libc::SIGHUP);
        }
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("SIGHUP did not end the {instrumented} image");
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        statuses.push(SlateStatus(Some(status)).signal());
        let records = slate_signal_records(&signals);
        std::fs::write(
            signals.with_extension("json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "status": status.to_string(), "records": records}))
            .unwrap(),
        )
        .unwrap();
        if !instrumented {
            assert!(records.is_empty());
            continue;
        }
        let delivered: Vec<_> = records
            .iter()
            .filter(|r| r["kind"] == "delivered")
            .collect();
        assert_eq!(delivered.len(), 1, "{records:?}");
        assert_eq!(delivered[0]["signal"], libc::SIGHUP);
        assert_eq!(delivered[0]["recipient"], child.id());
        assert_eq!(delivered[0]["si_pid"], std::process::id());
        assert_eq!(delivered[0]["si_uid"], unsafe { libc::getuid() });
        assert_eq!(delivered[0]["dropped_before"], 0);
        // Killed by the signal, so no destructor ran: no intact record.
        assert!(!records.iter().any(|r| r["kind"] == "intact-at-exit"));
    }
    assert_eq!(statuses, [Some(libc::SIGHUP), Some(libc::SIGHUP)]);
}

// ---- slate-r12: temporary-file publication and deletion ----
const C12_SRC: &[u8] = b"C12 complete source\n";
const C12_DST: &[u8] = b"C12 original destination, deliberately longer\n";

// Only NOENT is absence. Every transport/protocol failure is unavailable evidence.
fn c12_read(host: &str, port: u16, path: &[Vec<u8>]) -> Option<Vec<u8>> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.into();
    let deadline = Deadline { millis: 10_000 };
    let mut transport = LibnfsRawTransport::connect(config).unwrap();
    let mut handle = transport.root_filehandle(deadline).unwrap();
    let mut size = None;
    for component in path {
        match transport.lookup(
            &handle,
            &ComponentName::new(component.clone()).unwrap(),
            AttrMask::STAT,
            deadline,
        ) {
            Ok((next, attr)) => {
                handle = next;
                size = attr.size;
            }
            Err(e) if e.status() == Some(umbra_storage_nfs_userspace::error::Nfs4Status::NOENT) => {
                return None
            }
            Err(e) => panic!("C12 independent lookup unavailable: {e:?}"),
        }
    }
    let size = size.expect("server size");
    assert!(size < 1_048_576);
    let mut bytes = Vec::new();
    while bytes.len() < size as usize {
        let read = transport
            .read(
                &handle,
                umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
                bytes.len() as u64,
                (size as usize - bytes.len()).min(4096) as u32,
                deadline,
            )
            .unwrap();
        assert!(!read.data.is_empty(), "premature EOF");
        bytes.extend(read.data);
    }
    Some(bytes)
}
fn c12_launch(command: &mut Command, evidence: &Path) -> SlateOutput {
    let (out, timed_out) =
        slate_launch(command, evidence, std::time::Duration::from_secs(30), None);
    assert!(!timed_out, "C12 run deadline expired");
    out
}
#[test]
#[cfg(feature = "test-deadline-capture")]
fn deadline_capture_forced_provider_wait() {
    c12_case_with_capture(1, 1);
}

#[test]
#[cfg(feature = "test-deadline-capture")]
fn deadline_capture_provider_timeout_precedes_run_bound() {
    c12_case_with_capture(1, 3);
}

fn c12_case(mode: u8) {
    c12_case_with_capture(mode, 0);
}

fn c12_case_with_capture(mode: u8, force_capture: u8) {
    // Mutation jobs exercise other preregistrations; C12 runs on baseline only.
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(evidence_root) = slate_evidence() else {
        return;
    };
    let Some(program) = input("UMBRA_R12_PATH") else {
        return;
    };
    let Some(provider) = input("UMBRA_R12_PROVIDER") else {
        return;
    };
    let program = PathBuf::from(program);
    let provider = PathBuf::from(provider);
    let evidence = evidence_root.join(format!("C12-{mode:02}"));
    std::fs::create_dir(&evidence).expect("fresh evidence directory: never overwrite a reading");
    let mut hashes = String::new();
    for path in [
        &program,
        &provider,
        &binaries().join("umbra"),
        &binaries().join("umbra-platform-macos"),
    ] {
        let out = Command::new("/usr/bin/shasum")
            .args(["-a", "256"])
            .arg(path)
            .output()
            .unwrap();
        assert!(out.status.success());
        hashes.push_str(&String::from_utf8(out.stdout).unwrap());
    }
    std::fs::write(evidence.join("SHA256SUMS"), hashes).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let native = scratch.path().join("native");
    std::fs::create_dir(&native).unwrap();
    let native_out = c12_launch(
        Command::new(&program).arg(mode.to_string()).arg(&native),
        &evidence.join("native"),
    );
    assert!(
        native_out.status.success(),
        "native control: {:?}",
        native_out.stderr
    );
    assert!(!native.join("src").exists());
    assert_eq!(
        std::fs::read(native.join("dst")).unwrap(),
        if mode % 2 == 1 { C12_SRC } else { C12_DST }
    );
    std::fs::copy(native.join("dst"), evidence.join("native-dst")).unwrap();
    slate_finish_cleanup();

    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    let registry = registry(scratch.path(), &host, port);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    value["providers"]["storage"]["executable"] =
        serde_json::json!(provider.as_os_str().as_bytes());
    std::fs::write(&registry, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::copy(&registry, evidence.join("registry.json")).unwrap();
    let dst = umbra_core::StoragePath::new(
        umbra_core::StorageAnchor::Root,
        workspace.join("dst").as_os_str().as_bytes()[1..].to_vec(),
    )
    .unwrap();
    assert_no_nfs_mount(&host, port, &[&workspace], "C12 before");
    let mut routed_command = Command::new(binaries().join("umbra"));
    routed_command.env("UMBRA_DEADLINE_CAPTURE", "1");
    if let Some(started_ms) = deadline_capture::monotonic_ms() {
        routed_command.env("UMBRA_CAPTURE_START_MS", started_ms.to_string());
    }
    routed_command
        .env("UMBRA_R12_PROVIDER_LOG", evidence.join("provider.jsonl"))
        .env("UMBRA_R12_DST", serde_json::to_string(&dst).unwrap())
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .args(["--experimental", "--"])
        .arg(&program)
        .arg(mode.to_string())
        .arg(&workspace);
    if force_capture != 0 {
        routed_command.env("UMBRA_R12_HOLD_REQUEST", "1");
        let (output, timed_out) = slate_launch(
            &mut routed_command,
            &evidence.join("routed"),
            std::time::Duration::from_secs(match force_capture {
                3 => 30,
                _ => 5,
            }),
            None,
        );
        let log = std::fs::read_to_string(evidence.join("provider.jsonl")).unwrap();
        assert!(
            log.contains("\"test-request-held\""),
            "hold was not reached"
        );
        if force_capture == 3 {
            assert!(
                !timed_out,
                "provider request timeout must precede run bound"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("request deadline exceeded"), "{stderr}");
            assert!(!evidence.join("routed.capture.json").exists());
            slate_finish_cleanup();
            return;
        }
        assert!(
            timed_out,
            "forced provider hold must reach the proof deadline"
        );
        let capture: serde_json::Value =
            serde_json::from_slice(&std::fs::read(evidence.join("routed.capture.json")).unwrap())
                .unwrap();
        assert!(deadline_capture::last_elapsed().unwrap() < std::time::Duration::from_secs(10));
        assert!(capture["elapsed_ms"].as_u64().unwrap() < 10_000);
        assert!(capture["activity"]
            .as_array()
            .unwrap()
            .iter()
            .any(
                |m| m["role"].as_str().is_some_and(|r| r.starts_with("Worker"))
                    && m["classification"] == "waiting_or_idle"
            ));
        assert!(
            capture["second_ms"].as_u64().unwrap() >= capture["first_ms"].as_u64().unwrap() + 1000
        );
        assert!(capture["provider_tail"]
            .as_str()
            .unwrap()
            .contains("test-request-held"));
        assert!(capture["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"].as_str().is_some_and(|r| r.starts_with("Worker"))));
        assert!(capture["members"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["role"] == "StorageProvider"));
        slate_finish_cleanup();
        return;
    }
    let output = c12_launch(&mut routed_command, &evidence.join("routed"));
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let id = stderr
        .lines()
        .find_map(|l| {
            l.strip_prefix("umbra: run ")
                .and_then(|l| l.strip_suffix(" prepared"))
        })
        .expect("prepared run");
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: workspace.join("src"),
        workspace,
        state,
        registry,
    };
    let src_path = shadow_path(&run);
    let mut dst_path = src_path.clone();
    *dst_path.last_mut().unwrap() = b"dst".to_vec();
    let src = c12_read(&host, port, &src_path);
    let dst = c12_read(&host, port, &dst_path);
    fn keep_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for item in std::fs::read_dir(from).unwrap() {
            let item = item.unwrap();
            if item.file_type().unwrap().is_dir() {
                keep_tree(&item.path(), &to.join(item.file_name()));
            } else if item.file_type().unwrap().is_file() {
                std::fs::copy(item.path(), to.join(item.file_name())).unwrap();
            }
        }
    }
    keep_tree(&run.state_root(), &evidence.join("state"));
    let complete = journal_records_completion(&run);
    let records: Vec<serde_json::Value> = std::fs::read_to_string(evidence.join("provider.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    // Preserve the storage journal independently from the supervisor journal.
    // Names are pinned by journal.rs key_name/precondition_name/operation_name.
    let mut journal = serde_json::Map::new();
    let mut retained_intents = Vec::new();
    let mut private = src_path[..3].to_vec();
    private.extend([b".provider".to_vec(), b"retries".to_vec()]);
    for record in &records {
        if record["stage"] != "execute" {
            continue;
        }
        let request: umbra_core::StorageRequest =
            serde_json::from_value(record["value"]["request"].clone()).unwrap();
        if !request.operation.is_mutation() {
            continue;
        }
        let hex: String = request
            .context
            .idempotency_key
            .0
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        for name in [
            format!("key-{hex}"),
            format!("pre-{hex}"),
            format!("op-{}", request.context.operation_id.0),
        ] {
            let mut path = private.clone();
            path.push(name.as_bytes().to_vec());
            let bytes = c12_read(&host, port, &path);
            if matches!(
                request.operation,
                umbra_core::StorageOperation::Unlink { .. }
            ) && name.starts_with("key-")
            {
                retained_intents.push((bytes.clone(), request.clone(), record));
            }
            journal.insert(name, serde_json::json!(bytes));
        }
    }
    std::fs::write(
        evidence.join("storage-journal.json"),
        serde_json::to_vec_pretty(&journal).unwrap(),
    )
    .unwrap();
    let result = serde_json::json!({"case":mode,"run_id":run.run_id,"status":run.status,"src":src,"dst":dst,"completed":complete,"provider":records});
    std::fs::write(
        evidence.join("reading.json"),
        serde_json::to_vec_pretty(&result).unwrap(),
    )
    .unwrap();
    for (bytes, request, record) in retained_intents {
        let bytes = bytes.as_ref().expect("retained unlink intent");
        // Unlink has no raw data. Check both lengths and the exact request
        // independently of the provider, then compare its recorded error.
        let metadata = serde_json::to_vec(&request).unwrap();
        assert_eq!(&bytes[..3], b"RJ2");
        assert_eq!(&bytes[3..7], &(metadata.len() as u32).to_le_bytes());
        assert_eq!(&bytes[7..11], &[0; 4]);
        let end = 11 + metadata.len();
        assert_eq!(&bytes[11..end], metadata);
        let retained: Option<umbra_core::Result<umbra_core::StorageResponse>> =
            serde_json::from_slice(&bytes[end..]).unwrap();
        let failure = retained
            .expect("recorded failure")
            .expect_err("uncertain removal is never recorded as success");
        assert_eq!(
            serde_json::to_value(&failure).unwrap(),
            record["value"]["result"]["Err"]
        );
    }
    // Capture before assertions so a falsified prediction retains the reading.
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[&run.workspace], "C12 after");
    slate_finish_cleanup();
    assert_eq!(dst.as_deref(), Some(C12_DST));
    if mode % 2 == 1 {
        // C12-01/03 measured refusal: engine.rs's routed rewrite guard,
        // before storage dispatch. A future implementation must change this
        // characterization to complete publication and retained-fd identity.
        assert_eq!(src.as_deref(), Some(C12_SRC));
        assert_eq!(run.status, Some(1), "{}", run.stderr);
        assert_eq!(run.child_exit(), 69);
        assert!(run
            .stderr
            .contains(&format!("C12 mode={mode} result=-1 errno=45")));
        assert!(complete, "ordinary refusal must allow run finalization");
        assert!(
            !records
                .iter()
                .any(|r| r["value"]["request"]["operation"].get("Rename").is_some()),
            "refusal must precede storage rename dispatch"
        );
        for stage in ["release", "close"] {
            assert!(
                records
                    .iter()
                    .any(|r| r["stage"] == stage && r["value"].get("Ok").is_some()),
                "clean {stage} missing"
            );
        }
    } else {
        assert_eq!(src, None, "post-effect removal must leave source absent");
        assert_eq!(run.status, Some(1));
        assert!(!complete);
        assert!(
            run.stderr.contains("BLOCKED_RECOVERABLE:"),
            "{}",
            run.stderr
        );
        let removals: Vec<_> = records
            .iter()
            .filter(|r| {
                r["stage"] == "execute"
                    && r["value"]["request"]["operation"].get("Unlink").is_some()
            })
            .collect();
        assert_eq!(removals.len(), 1, "one focal removal, no retry");
        let original = &removals[0]["value"]["result"]["Err"];
        assert_eq!(original["kind"], "LeaseLost");
        let diagnosis = original["context"].as_str().unwrap();
        assert!(diagnosis.contains("the REMOVE of src succeeded"));
        assert!(diagnosis.contains("the server did not report atomic change info"));
        let write = records
            .iter()
            .find(|r| r["stage"] == "probe-write")
            .expect("same-authority write observation");
        assert_eq!(
            write["value"]["context"]["run_id"],
            removals[0]["value"]["request"]["context"]["run_id"]
        );
        assert_eq!(
            write["value"]["context"]["writer_epoch"],
            removals[0]["value"]["request"]["context"]["writer_epoch"]
        );
        let err = &write["value"]["result"]["Err"];
        assert_eq!(err["kind"], "InvalidState");
        assert!(err["context"].as_str().unwrap().contains(diagnosis));
        for stage in ["probe-flush", "probe-release", "probe-close"] {
            let r = records
                .iter()
                .find(|r| r["stage"] == stage)
                .expect("authority stage");
            let v = if stage == "probe-release" {
                &r["value"]["result"]
            } else {
                &r["value"]
            };
            assert!(v.get("Err").is_some(), "{stage}: {r}");
            assert_eq!(
                v["Err"]["kind"],
                if stage == "probe-flush" {
                    "InvalidState"
                } else {
                    "LeaseLost"
                }
            );
            assert!(v["Err"]["context"].as_str().unwrap().contains(diagnosis));
        }
        let marker = |stage: &str| -> Vec<u8> {
            serde_json::from_value(
                records
                    .iter()
                    .find(|r| r["stage"] == stage)
                    .expect("persisted marker observation")["value"]
                    .clone(),
            )
            .unwrap()
        };
        let before = marker("marker-before");
        let after = marker("marker-after");
        assert_eq!(before, after, "failed authority changed persisted marker");
        let decoded =
            umbra_storage_nfs_userspace::authority::marker::AdmissionMarker::decode(&after)
                .unwrap();
        assert_eq!(
            decoded.phase(),
            umbra_storage_nfs_userspace::authority::marker::AdmissionPhase::Held
        );
        assert!(records.iter().any(|r| r["stage"] == "probe-complete"));
        assert!(!records
            .iter()
            .any(|r| matches!(r["stage"].as_str(), Some("release" | "close"))
                && r["value"].get("Ok").is_some()));
    }
}
#[test]
fn slate_c12_01_closed_replacement() {
    c12_case(1);
}
#[test]
fn slate_c12_02_closed_unlink() {
    c12_case(2);
}
#[test]
fn slate_c12_03_open_destination_replacement() {
    c12_case(3);
}
#[test]
fn slate_c12_04_open_source_unlink() {
    c12_case(4);
}

#[test]
fn slate_c12_provider_handshake() {
    use umbra_storage::Storage;
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(provider) = input("UMBRA_R12_PROVIDER") else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let path = registry(scratch.path(), &host, port);
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut descriptor: umbra_core::provider::ProviderDescriptor =
        serde_json::from_value(value["providers"]["storage"].clone()).unwrap();
    descriptor.executable =
        BytePath::new(PathBuf::from(provider).as_os_str().as_bytes().to_vec()).unwrap();
    let mut options: serde_json::Value = serde_json::from_slice(&descriptor.options).unwrap();
    options["c12_log"] = serde_json::json!(scratch.path().join("handshake.jsonl"));
    descriptor.options = serde_json::to_vec(&options).unwrap();
    let proxy = umbra_storage::provider::Proxy::connect(&descriptor, 12_000).unwrap();
    assert!(proxy.capabilities().features.contains("userspace-nfsv4-v1"));
}

// ---- slate-r13: file locks and mappings; accepted ideation at e98fc2d7 ----
// Kept contiguous because the live client and lifecycle helpers are private.
// This launcher copy preserves the shared instrument while enforcing C13's
// independently pre-registered five-second cleanup grace.
/// Run a C13 child with bounded execution and the five-second cleanup grace.
fn c13_launch(
    command: &mut Command,
    evidence: &Path,
    timeout: std::time::Duration,
    watch: Option<&SlateWatch>,
) -> (SlateOutput, bool) {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};
    let zombie_window = slate_zombie_window();
    SLATE_CENSUS_EVIDENCE
        .with(|slot| *slot.borrow_mut() = Some(evidence.with_extension("census.jsonl")));
    std::fs::write(evidence.with_extension("census.jsonl"), "").unwrap();
    let mut watched = SlateWatchState::default();
    if let Some(watch) = watch {
        // The observer appends and every reader decodes the whole directory,
        // so records left by an earlier launch against this evidence root
        // would count as this one's.
        slate_fresh_dir(&watch.signals);
        if let Some(observer) = &watch.observer {
            command
                .env("DYLD_INSERT_LIBRARIES", observer)
                .env("UMBRA_SLATE_SIGNAL_DIR", &watch.signals);
        }
    }
    let collected =
        std::sync::Arc::new(std::sync::Mutex::new([Vec::<u8>::new(), Vec::<u8>::new()]));
    let retain = |detail: &str| {
        let bytes = collected.lock().unwrap();
        std::fs::write(evidence.with_extension("stdout"), &bytes[0]).unwrap();
        std::fs::write(evidence.with_extension("stderr"), &bytes[1]).unwrap();
        let stderr = String::from_utf8_lossy(&bytes[1]);
        let tracee = stderr
            .lines()
            .find(|line| line.contains("finished:"))
            .unwrap_or("tracee_status=NOT AVAILABLE");
        std::fs::write(
            evidence.with_extension("cleanup"),
            format!("{detail}\n{tracee}\n"),
        )
        .unwrap();
    };
    let ledgered = watch.is_some_and(|w| w.ledger);
    command
        .process_group(0)
        .stdin(if ledgered {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("bounded launch");
    let group = child.id();
    std::fs::write(evidence.with_extension("direct-pid"), group.to_string()).unwrap();
    watched.input = child.stdin.take();
    let out = child.stdout.take().unwrap();
    let err = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    for (which, mut pipe) in [
        (0, Box::new(out) as Box<dyn Read + Send>),
        (1, Box::new(err) as Box<dyn Read + Send>),
    ] {
        let tx = tx.clone();
        let collected = collected.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            let result = loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break Ok(collected.lock().unwrap()[which].clone()),
                    Ok(n) => collected.lock().unwrap()[which].extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => break Err(e),
                }
            };
            let _ = tx.send((which, result));
        });
    }
    drop(tx);
    let deadline = Instant::now() + timeout;
    let mut census_error = None;
    let mut group_kills = 0;
    let mut census = String::new();
    let mut timed_out = false;
    let mut members = String::new();
    let mut run_session = None;
    let status = loop {
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        if deadline.saturating_duration_since(Instant::now()) > Duration::from_millis(400) {
            match slate_run_members(group, deadline, &mut run_session) {
                Ok(found) => {
                    census.push_str(&found);
                    census.push('\n');
                    members = found;
                }
                Err(error) => {
                    census_error = Some(error);
                    break None;
                }
            }
        }
        if let Some(watch) = watch {
            watched.session = run_session;
            let stdout = collected.lock().unwrap()[0].clone();
            if let Err(error) = watched.poll(watch, group, &stdout, &members) {
                census_error = Some(error);
                break None;
            }
        }
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20)); // polling, never fixture ordering
    };
    if watch.is_some() {
        watched.snapshot(group, "direct-exit-or-deadline");
    }
    // The ledger's stdin is closed here, so a fixture still waiting for an
    // acknowledgment reads EOF rather than blocking past its own process.
    drop(watched.input.take());
    let mut grace_budget = Duration::from_secs(5);
    if timed_out || census_error.is_some() {
        // #205: end the run debugger-last before the group kill, and give the
        // cleanup census room for the guardian's own drain and sweep in SID 1.
        let SlateDrain {
            debuggers,
            cap,
            exceeded,
            census_error: drain_error,
        } = slate_debugger_last(&mut child, group, &mut run_session);
        grace_budget = grace_budget.max(slate_cleanup_budget(debuggers));
        slate_census_event(
            "DRAIN",
            &format!(
                "debuggers={debuggers} cap={cap:?} exceeded={exceeded} census_error={drain_error:?} grace={grace_budget:?}"
            ),
        );
        eprintln!(
            "{}: #205 drain: D={debuggers} cap={cap:?} exceeded={exceeded} census_error={drain_error:?} cleanup grace={grace_budget:?}",
            evidence.display()
        );
        // SAFETY: this child was launched as leader of its own process group.
        unsafe {
            libc::kill(-(group as i32), libc::SIGKILL);
            group_kills += 1;
        }
    }
    let mut grace = Instant::now() + grace_budget;
    // A timed-out or census-failed run was already drained debugger-last.
    let mut drained = timed_out || census_error.is_some();
    let mut status = status;

    let mut pipes: [Option<Vec<u8>>; 2] = [None, None];
    let mut cleanup_failure = None;
    let mut zombies = String::new();
    loop {
        if status.is_none() {
            status = child.try_wait().unwrap();
        }
        while let Ok((which, bytes)) = rx.try_recv() {
            match bytes {
                Ok(bytes) => pipes[which] = Some(bytes),
                Err(e) => {
                    cleanup_failure = Some(format!("cleanup FAILED: pipe read: {e}"));
                }
            }
        }
        if cleanup_failure.is_some() {
            break;
        }
        if grace.saturating_duration_since(Instant::now()) <= Duration::from_millis(100) {
            cleanup_failure =
                Some("cleanup UNMEASURABLE: insufficient remaining census/reap budget".into());
            break;
        }
        let members = match slate_run_members(group, grace, &mut run_session) {
            Ok(members) => members,
            Err(error) => {
                cleanup_failure = Some(format!("cleanup UNMEASURABLE: {error}"));
                break;
            }
        };
        census.push_str(&members);
        census.push('\n');
        zombies = members
            .lines()
            .filter(|line| {
                line.split_whitespace()
                    .nth(3)
                    .is_some_and(|v| v.starts_with('Z'))
            })
            .collect::<Vec<_>>()
            .join("\n");
        let live = members
            .lines()
            .filter(|line| {
                !line
                    .split_whitespace()
                    .nth(3)
                    .is_some_and(|v| v.starts_with('Z'))
            })
            .collect::<Vec<_>>();
        // Ledger census: every announced child by birth identity, whatever
        // session or group it is in now (R3). No reading is UNMEASURABLE.
        let (escaped, unannounced) = match watched.ledger_census(group) {
            Ok(found) => found,
            Err(error) => {
                cleanup_failure = Some(format!("cleanup UNMEASURABLE: ledger: {error}"));
                break;
            }
        };
        if !unannounced.is_empty() {
            cleanup_failure = Some(format!(
                "cleanup FAILED: unannounced descendant(s) outside the group: {unannounced:?}"
            ));
            break;
        }
        if status.is_some()
            && live.is_empty()
            && escaped.is_empty()
            && pipes.iter().all(Option::is_some)
        {
            break;
        }
        if grace.saturating_duration_since(Instant::now()) <= Duration::from_millis(400) {
            cleanup_failure = Some(format!(
                "cleanup FAILED: grace exhausted with live={live:?}, escaped={escaped:?}, direct_status={status:?}, pipes_complete={}",
                pipes.iter().all(Option::is_some)
            ));
            break;
        }
        // #205 (D-A): a run that exited on its own but left members is ended
        // debugger-last too: drain first (3 s + 4 s per debugserver, the same
        // cap), then read again before any kill. Its grace pauses meanwhile.
        if slate_drain_before_kill(drained, status.is_some(), live.len(), escaped.len()) {
            drained = true;
            let started = Instant::now();
            let drain = slate_drain(
                |bound| slate_run_members(group, bound, &mut run_session),
                slate_traced,
                Duration::from_secs(3),
                Duration::from_secs(4),
            );
            grace += started.elapsed();
            slate_census_event(
                "DRAIN",
                &format!(
                    "normal-exit debuggers={} cap={:?} exceeded={} census_error={:?}",
                    drain.debuggers, drain.cap, drain.exceeded, drain.census_error
                ),
            );
            continue;
        }
        slate_census_event(
            "PROGRESS",
            "poll/reap direct child, drain pipes and signal survivors with grace remaining",
        );
        // An escaped child is signalled only by the PID whose birth identity
        // the census above just matched, so a recycled PID is never touched.
        for birth in &escaped {
            slate_census_event("LEDGER_KILL", &format!("{birth:?}"));
            unsafe {
                libc::kill(birth.pid, libc::SIGKILL);
            }
            group_kills += 1;
        }
        // Signal live PIDs only. Zombies are already dead and cannot be killed.
        if status.is_some() {
            for line in &live {
                let pid = line
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<i32>()
                    .unwrap();
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                group_kills += 1;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if let Some(error) = census_error.as_ref() {
        cleanup_failure = Some(format!("cleanup UNMEASURABLE during execution: {error}"));
    }
    if let Some(watch) = watch {
        watched.snapshot(group, "after-cleanup");
        watched.retain(watch, evidence);
    }
    let buffered = collected.lock().unwrap();
    let output = SlateOutput {
        status: SlateStatus(status),
        stdout: pipes[0].take().unwrap_or_else(|| buffered[0].clone()),
        stderr: pipes[1].take().unwrap_or_else(|| buffered[1].clone()),
    };
    drop(buffered);
    std::fs::write(evidence.with_extension("stdout"), &output.stdout).unwrap();
    std::fs::write(evidence.with_extension("stderr"), &output.stderr).unwrap();
    let launchd_zombies = slate_launchd_zombies(zombie_window);
    if !launchd_zombies.is_empty() && cleanup_failure.is_none() {
        cleanup_failure = Some(format!(
            "cleanup FAILED: launchd-parented zombies of this case (#205): {launchd_zombies:?}"
        ));
    }
    if let Some(error) = cleanup_failure {
        slate_census_event(
            if error.contains("UNMEASURABLE") {
                "NO_READING_EXHAUSTED"
            } else {
                "TERMINAL_FAILURE"
            },
            &error,
        );
        retain(&format!(
            "{error}; supervisor_status={:?} timed_out={timed_out} group={group} zombies={zombies:?}\n{census}",
            output.status
        ));
        slate_cleanup_failure(format!("{}: {error}", evidence.display()));
    } else {
        let disposition = if zombies.is_empty() {
            "cleanup CLEAN"
        } else {
            "cleanup ZOMBIES_ONLY: no live survivors; accepted dead-table residue"
        };
        std::fs::write(evidence.with_extension("cleanup"),format!("{disposition}; status={} timed_out={timed_out} group_kills={group_kills} group={group} final_live_members=0 pipes=EOF direct_child=reaped zombies={zombies:?}\n{census}",output.status)).unwrap();
    }
    (output, timed_out)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct C13Report {
    version: serde_json::Value,
    case: serde_json::Value,
    mode: serde_json::Value,
    nonce: serde_json::Value,
    pid: serde_json::Value,
    phase: serde_json::Value,
    probe_fd: serde_json::Value,
    seed_read_ok: serde_json::Value,
    operation: serde_json::Value,
    result: serde_json::Value,
    error: serde_json::Value,
    memory_check: serde_json::Value,
    unlock: serde_json::Value,
    unmap: serde_json::Value,
    probe_close: serde_json::Value,
    pipe: Option<C13Pipe>,
    sentinel_written: serde_json::Value,
    intended_exit: serde_json::Value,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct C13Pipe {
    read_fd: i32,
    write_fd: i32,
    before: String,
    after: String,
    eof: bool,
    writer_close: i32,
    reader_close: i32,
}
/// Check the complete native or routed primitive report against its pinned disposition.
fn c13_report(bytes: &[u8], case: usize, mode: &str, nonce: &str, evidence: &Path) {
    use serde_json::{json, Value};
    assert_eq!(bytes.last(), Some(&b'\n'));
    // Typed deserialization rejects duplicate fields, including nested pipe keys.
    let report: C13Report = serde_json::from_slice(bytes).expect("complete C13 report");
    let value = serde_json::to_value(report).unwrap();
    let raw: Value = serde_json::from_slice(bytes).unwrap();
    assert_eq!(
        raw, value,
        "missing keys must not become default null fields"
    );
    let native = mode == "native";
    let positive = native || case <= 2 || case == 5;
    let fd = value["probe_fd"].clone();
    if case != 5 {
        assert!(fd.as_i64().unwrap() >= 0);
    } else {
        assert_eq!(fd, Value::Null);
    }
    let pid = value["pid"].as_i64().expect("numeric PID");
    let snapshots = std::fs::read_to_string(evidence.with_extension("snapshots.jsonl")).unwrap();
    let direct_pid: i64 = std::fs::read_to_string(evidence.with_extension("direct-pid"))
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        (mode == "native" && direct_pid == pid)
            || snapshots.lines().any(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                v["processes"]
                    .as_array()
                    .is_some_and(|ps| ps.iter().any(|p| p["pid"] == pid))
            }),
        "tracee PID absent from independent census"
    );
    let pipe = if case != 5 {
        let r = value["pipe"]["read_fd"].as_i64().unwrap();
        let w = value["pipe"]["write_fd"].as_i64().unwrap();
        assert!(r >= 0 && w >= 0 && r != w && json!(r) != fd && json!(w) != fd);
        json!({"read_fd":r,"write_fd":w,"before":format!("C13-PIPE {nonce} before\n"),
            "after":format!("C13-PIPE {nonce} after\n"),"eof":true,"writer_close":0,"reader_close":0})
    } else {
        Value::Null
    };
    let operation = [
        "",
        "File::try_lock",
        "flock",
        "F_SETLK",
        "mmap_shared",
        "mmap_anon",
    ][case];
    let result = match case {
        1 => {
            if positive {
                "ok"
            } else {
                "os_error"
            }
        }
        2 | 3 => {
            if positive {
                "0"
            } else {
                "-1"
            }
        }
        _ => {
            if positive {
                "mapped"
            } else {
                "MAP_FAILED"
            }
        }
    };
    assert_eq!(
        value,
        json!({"version":1,"case":format!("C13-{case:02}"),"mode":mode,"nonce":nonce,
        "pid":pid,"phase":"complete","probe_fd":fd,"seed_read_ok":if case!=5 {json!(true)} else {Value::Null},
        "operation":operation,"result":result,"error":if positive {Value::Null} else {json!(libc::EBADF)},
        "memory_check":if case>=4 && positive {json!(true)} else {Value::Null},
        "unlock":if case<=3 && positive {json!(0)} else {Value::Null},
        "unmap":if case>=4 && positive {json!(0)} else {Value::Null},
        "probe_close":if case!=5 {json!(0)} else {Value::Null},"pipe":pipe,
        "sentinel_written":true,"intended_exit":if positive {0} else {9}})
    );
}
/// Qualify one primitive with a native control, routed run, and cleanup checks.
fn c13_case(case: usize) {
    // Existing mutation invocations characterize other primitives; C13 runs
    // only against unmutated binaries, like the existing slate families.
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(evidence) = input("UMBRA_SLATE_EVIDENCE") else {
        return;
    };
    let evidence = PathBuf::from(evidence).join(format!("c13-{case:02}"));
    std::fs::create_dir_all(&evidence).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let variable = if case == 1 {
        "UMBRA_C13_RUST_PATH"
    } else {
        "UMBRA_C13_C_PATH"
    };
    let Some(program) = input(variable) else {
        return;
    };
    let program = PathBuf::from(program);
    assert!(program.is_file());
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    assert!(page > 0);
    let seed = vec![0x53; page as usize];
    for mode in ["native", "routed"] {
        let root = scratch.path().join(mode);
        std::fs::create_dir(&root).unwrap();
        // macOS temp dirs sit behind the /var -> /private/var symlink; the
        // routed workspace and the shadow path need the resolved spelling.
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("seed.txt"), &seed).unwrap();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        std::fs::write(evidence.join(format!("{mode}-nonce")), &nonce).unwrap();
        let side = evidence.join(mode);
        let mut command;
        let state = scratch.path().join("state");
        let registry = registry(scratch.path(), &host, port);
        if mode == "native" {
            command = Command::new(&program);
        } else {
            std::fs::create_dir(&state).unwrap();
            assert_no_nfs_mount(&host, port, &[&root], "C13 before");
            command = Command::new(binaries().join("umbra"));
            command
                .args(["run", "--registry"])
                .arg(&registry)
                .arg("--workspace")
                .arg(&root)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"])
                .arg(&program);
        }
        command
            .arg(format!("C13-{case:02}"))
            .arg(&root)
            .arg(mode)
            .arg(&nonce);
        let watch = SlateWatch {
            sampled: None,
            directory_barrier: None,
            receipts: None,
            observer: None,
            signals: side.with_extension("signals"),
            ledger: false,
        };
        let (output, timeout) = c13_launch(
            &mut command,
            &side,
            std::time::Duration::from_secs(30),
            Some(&watch),
        );
        assert!(!timeout, "C13 deadline exceeded");
        let mut objects = std::collections::BTreeMap::new();
        let names = ["seed.txt", "c13-report.json", "c13-sentinel.txt"];
        if mode == "native" {
            for name in names {
                objects.insert(name, std::fs::read(root.join(name)).unwrap());
            }
            let mut names: Vec<_> = std::fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            names.sort();
            assert_eq!(
                names,
                vec![
                    std::ffi::OsString::from("c13-report.json"),
                    "c13-sentinel.txt".into(),
                    "seed.txt".into()
                ]
            );
            assert_eq!(output.status.code(), Some(0));
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let id = stderr
                .lines()
                .find_map(|l| {
                    l.strip_prefix("umbra: run ")
                        .and_then(|v| v.strip_suffix(" prepared"))
                })
                .expect("prepared run");
            let run = Run {
                run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
                status: output.status.code(),
                stderr,
                destination: root.join("seed.txt"),
                state,
                workspace: root.clone(),
                registry,
            };
            for name in names {
                let mut path = shadow_path(&run);
                *path.last_mut().unwrap() = name.as_bytes().to_vec();
                let bytes = read_whole_object_through_client(&host, port, &path);
                std::fs::write(
                    evidence.join(format!("routed-{name}.observation")),
                    format!("{bytes:?}"),
                )
                .unwrap();
                if case == 4 && name != "seed.txt" {
                    assert!(bytes.is_none(), "mapping refusal must precede {name}");
                    continue;
                }
                objects.insert(name, bytes.expect("required shadow object"));
            }
            let stored = c13_shadow_names(&host, port, &run);
            if case == 4 {
                assert!(run
                    .stderr
                    .contains("shared writable mapping of routed file"));
                assert!(!journal_records_completion(&run));
                assert_eq!(stored, vec![b"seed.txt".to_vec()]);
            } else {
                assert_eq!(
                    stored,
                    vec![
                        b"c13-report.json".to_vec(),
                        b"c13-sentinel.txt".to_vec(),
                        b"seed.txt".to_vec()
                    ]
                );
                if case <= 2 {
                    let report: serde_json::Value =
                        serde_json::from_slice(&objects["c13-report.json"]).unwrap();
                    eprintln!("routed: C13-{case} report={report}");
                    assert!(report["error"].is_null(), "lock errno {}", report["error"]);
                }
                assert_eq!(run.child_exit(), if case <= 2 || case == 5 { 0 } else { 9 });
                assert!(journal_records_completion(&run));
            }
            assert_eq!(run.status, Some(if case <= 2 || case == 5 { 0 } else { 1 }));
            assert_workspace_pristine(&run);
            assert_host_write_root_empty(&run);
            assert_eq!(std::fs::read(root.join("seed.txt")).unwrap(), seed);
            let (reopen, timed) = c13_launch(
                Command::new(binaries().join("umbra"))
                    .args(["resume", "--registry"])
                    .arg(&run.registry)
                    .arg("--workspace")
                    .arg(&root)
                    .arg("--state-dir")
                    .arg(&run.state)
                    .arg(run.run_id.0.to_string()),
                &evidence.join("reopen"),
                std::time::Duration::from_secs(30),
                None,
            );
            assert!(!timed && reopen.status.success(), "writer authority reopen");
            assert_no_nfs_mount(&host, port, &[&root], "C13 after");
        }
        for (name, bytes) in &objects {
            std::fs::write(evidence.join(format!("{mode}-{name}")), bytes).unwrap();
        }
        if case == 4 && mode == "routed" {
            assert_eq!(objects["seed.txt"], seed);
            slate_finish_cleanup();
            continue;
        }
        c13_report(&objects["c13-report.json"], case, mode, &nonce, &side);
        assert_eq!(
            objects["c13-sentinel.txt"],
            format!("C13-SENTINEL C13-{case:02} {mode} {nonce}\n").as_bytes()
        );
        let mut expected = seed.clone();
        if mode == "native" && case == 4 {
            expected[..4].copy_from_slice(b"C13!");
        }
        assert_eq!(objects["seed.txt"], expected);
        slate_finish_cleanup();
    }
    if case <= 2 {
        eprintln!("routed: C13-{case:02} verified");
        return;
    }
    eprintln!(
        "C13-{case:02} qualified; C13-06 paired control={}",
        case != 5 && case != 4
    );
}
#[test]
/// Compare Rust try_lock and unlock with native success.
fn slate_c13_01_rust_lock() {
    c13_case(1);
}
#[test]
/// Compare exclusive nonblocking flock and unlock with native success.
fn slate_c13_02_flock() {
    c13_case(2);
}
#[test]
/// Pin the routed record-lock refusal against a successful native control.
fn slate_c13_03_record_lock() {
    c13_case(3);
}
#[test]
/// Pin the routed shared-file-mapping refusal against a native control.
fn slate_c13_04_shared_mapping() {
    c13_case(4);
}
#[test]
/// Verify anonymous mappings succeed in both native and routed runs.
fn slate_c13_05_anonymous_mapping() {
    c13_case(5);
}

/// Enumerate shadow names with a bounded, progressing directory census.
fn c13_shadow_names(host: &str, port: u16, run: &Run) -> Vec<Vec<u8>> {
    use umbra_storage_nfs_userspace::transport::{DirCookie, DirVerifier, ReadDirRequest};
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    let deadline = Deadline { millis: 5000 };
    let mut transport = LibnfsRawTransport::connect(config).unwrap();
    let mut handle = transport.root_filehandle(deadline).unwrap();
    let mut path = shadow_path(run);
    path.pop();
    for part in path {
        handle = transport
            .lookup(
                &handle,
                &ComponentName::new(part).unwrap(),
                AttrMask::STAT,
                deadline,
            )
            .unwrap()
            .0;
    }
    let mut request = ReadDirRequest {
        cookie: DirCookie(0),
        verifier: DirVerifier([0; 8]),
        dir_count: 4096,
        max_count: 8192,
        attrs: AttrMask::STAT,
    };
    let mut names = Vec::new();
    for _ in 0..16 {
        let page = transport.readdir(&handle, request, deadline).unwrap();
        for entry in &page.entries {
            names.push(entry.name.as_bytes().to_vec());
        }
        if page.eof {
            names.sort();
            return names;
        }
        let next = page
            .entries
            .last()
            .expect("nonterminal page must progress")
            .cookie;
        assert_ne!(next, request.cookie);
        request.cookie = next;
        request.verifier = page.verifier;
    }
    panic!("directory census exceeded bounded page budget");
}

// ---- slate-r14: Codex-configured SQLite WAL ----
// The observer is outside the supervised tree. A persisted BEFORE without its
// AFTER remains an interrupted operation, never an inferred SQLite error.
struct R14Observer {
    address: std::net::SocketAddr,
    nonce: String,
    worker: std::thread::JoinHandle<Result<Vec<serde_json::Value>, String>>,
}
fn r14_read_exact(
    socket: &mut std::net::TcpStream,
    mut bytes: &mut [u8],
    end: std::time::Instant,
) -> Result<(), String> {
    use std::io::Read;
    while !bytes.is_empty() {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err("frame deadline".into());
        }
        socket
            .set_read_timeout(Some(left))
            .map_err(|e| e.to_string())?;
        match socket.read(bytes) {
            Ok(0) => return Err("EOF before terminal exchange".into()),
            Ok(n) => {
                bytes = &mut bytes[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
impl R14Observer {
    fn start(
        evidence: PathBuf,
        inspect: impl FnMut(&serde_json::Value, std::time::Instant) -> Result<serde_json::Value, String>
            + Send
            + 'static,
    ) -> Self {
        Self::start_with_nonce(evidence, uuid::Uuid::new_v4().to_string(), inspect)
    }

    fn start_with_nonce(
        evidence: PathBuf,
        nonce: String,
        mut inspect: impl FnMut(&serde_json::Value, std::time::Instant) -> Result<serde_json::Value, String>
            + Send
            + 'static,
    ) -> Self {
        use std::{
            io::Write,
            time::{Duration, Instant},
        };
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let token = nonce.clone();
        let worker = std::thread::spawn(move || {
            std::fs::create_dir_all(&evidence).map_err(|e| e.to_string())?;
            let mut log =
                std::fs::File::create(evidence.join("phases.jsonl")).map_err(|e| e.to_string())?;
            let result = (|| {
                let ready = Instant::now() + Duration::from_secs(5);
                let (mut socket, _) = loop {
                    match listener.accept() {
                        Ok(s) => break s,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < ready =>
                        {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        Err(e) => return Err(format!("readiness: {e}")),
                    }
                };
                socket.set_nonblocking(false).map_err(|e| e.to_string())?;
                let end = Instant::now() + Duration::from_secs(45);
                let mut records = Vec::new();
                let mut observed_pid = None;
                loop {
                    // Waiting for SQLite is bounded by the run deadline, not the
                    // frame deadline (the configured SQLite busy timeout is 5s).
                    let mut size = [0; 4];
                    r14_read_exact(&mut socket, &mut size[..1], end)?;
                    let frame_end = end.min(Instant::now() + Duration::from_secs(3));
                    r14_read_exact(&mut socket, &mut size[1..], frame_end)?;
                    let n = u32::from_be_bytes(size) as usize;
                    if n > 65536 {
                        return Err("oversize frame".into());
                    }
                    let mut bytes = vec![0; n];
                    r14_read_exact(&mut socket, &mut bytes, frame_end)?;
                    let record: serde_json::Value =
                        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                    let seq = records.len() as u64 + 1;
                    if record["kind"] == "HELLO" {
                        observed_pid = record["data"]["pid"].as_i64().map(|v| v as i32);
                    }

                    if record["nonce"] != token || record["seq"] != seq {
                        return Err("nonce/sequence mismatch".into());
                    }
                    if (seq == 1 && record["kind"] != "HELLO")
                        || (seq == 2 && record["kind"] != "PING")
                    {
                        return Err("invalid handshake".into());
                    }
                    log.write_all(&bytes)
                        .and_then(|_| log.write_all(b"\n"))
                        .and_then(|_| log.flush())
                        .map_err(|e| e.to_string())?;
                    if record["kind"] == "ERROR"
                        || (record["kind"] == "AFTER"
                            && ["connect", "commit", "close"]
                                .iter()
                                .any(|p| record["phase"] == *p))
                    {
                        let observation = inspect(
                            &record,
                            frame_end.min(Instant::now() + Duration::from_secs(2)),
                        )?;
                        std::fs::write(
                            evidence.join(format!("sidecars-{seq}.json")),
                            serde_json::to_vec_pretty(&observation).unwrap(),
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    let ack = serde_json::to_vec(
                        &serde_json::json!({"nonce":token,"seq":seq,"kind":"ACK"}),
                    )
                    .unwrap();
                    let mut reply = (ack.len() as u32).to_be_bytes().to_vec();
                    reply.extend(ack);
                    let mut left = reply.as_slice();
                    while !left.is_empty() {
                        let budget = frame_end.saturating_duration_since(Instant::now());
                        if budget.is_zero() {
                            return Err("ACK deadline".into());
                        }
                        socket
                            .set_write_timeout(Some(budget))
                            .map_err(|e| e.to_string())?;
                        let n = socket.write(left).map_err(|e| e.to_string())?;
                        if n == 0 {
                            return Err("ACK write zero".into());
                        }
                        left = &left[n..];
                    }
                    if let Some(pid) = observed_pid {
                        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
                        let size = std::mem::size_of::<libc::proc_taskinfo>();
                        let got = unsafe {
                            libc::proc_pidinfo(
                                pid,
                                libc::PROC_PIDTASKINFO,
                                0,
                                (&mut info as *mut libc::proc_taskinfo).cast(),
                                size as i32,
                            )
                        };
                        let sample = serde_json::json!({"pid":pid,"seq":seq,"bytes":got,"expected_bytes":size,"threads":if got==size as i32 {Some(info.pti_threadnum)}else{None},"errno":if got==size as i32 {None}else{std::io::Error::last_os_error().raw_os_error()}});
                        std::fs::write(
                            evidence.join(format!("threads-{seq}.json")),
                            serde_json::to_vec(&sample).unwrap(),
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    let done = record["kind"] == "TERMINAL";
                    records.push(record);
                    if done {
                        // TERMINAL was received and its ACK fully written above.
                        // Drop closes our descriptor; peer teardown is not another
                        // protocol obligation (shutdown can report ENOTCONN).
                        return Ok(records);
                    }
                }
            })();
            if let Err(error) = &result {
                std::fs::write(
                    evidence.join("apparatus-failure.txt"),
                    format!("APPARATUS_FAILURE: {error}\n"),
                )
                .map_err(|e| e.to_string())?;
            }
            result
        });
        Self {
            address,
            nonce,
            worker,
        }
    }
}

fn r14_sha256(bytes: &[u8]) -> String {
    unsafe extern "C" {
        fn CC_SHA256(data: *const u8, len: u32, out: *mut u8) -> *mut u8;
    }
    let mut digest = [0u8; 32];
    assert!(bytes.len() <= u32::MAX as usize);
    // CommonCrypto writes exactly CC_SHA256_DIGEST_LENGTH bytes to this buffer.
    unsafe {
        CC_SHA256(bytes.as_ptr(), bytes.len() as u32, digest.as_mut_ptr());
    }
    digest.iter().map(|b| format!("{b:02x}")).collect()
}
fn r14_native_sidecars(
    directory: &Path,
    end: std::time::Instant,
) -> Result<serde_json::Value, String> {
    let mut objects = serde_json::Map::new();
    for name in ["state.sqlite", "state.sqlite-wal", "state.sqlite-shm"] {
        if std::time::Instant::now() >= end {
            return Err("sidecar deadline".into());
        }
        match std::fs::read(directory.join(name)) {
            Ok(bytes) => {
                objects.insert(
                    name.into(),
                    serde_json::json!({"sha256":r14_sha256(&bytes),"bytes":bytes,"size":bytes.len()}),
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                objects.insert(name.into(), serde_json::Value::Null);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let mut names = std::fs::read_dir(directory)
        .map_err(|e| e.to_string())?
        .map(|e| e.map(|v| v.file_name().as_bytes().to_vec()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    names.sort();
    objects.insert("directory".into(), serde_json::json!({"names":names}));
    Ok(serde_json::Value::Object(objects))
}
fn r14_program() -> PathBuf {
    let path = std::env::var_os("UMBRA_SLATE_R14_PATH")
        .map(PathBuf::from)
        .expect("UMBRA_SLATE_R14_PATH must name the prebuilt pinned fixture");
    assert!(path.is_file());
    path
}
fn r14_native(
    mode: &str,
    root: &Path,
    evidence: &Path,
) -> (SlateOutput, Result<Vec<serde_json::Value>, String>) {
    std::fs::create_dir_all(evidence).unwrap();
    let state = root.join("codex-home");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(root.join("project")).unwrap();
    let watch = SlateWatch::new(root, evidence, true);
    let inspect = state.clone();
    let observer = R14Observer::start(evidence.join("observer"), move |_, end| {
        r14_native_sidecars(&inspect, end)
    });
    let output = slate_watched(
        Command::new(r14_program())
            .arg(mode)
            .arg(state.join("state.sqlite"))
            .arg(observer.address.to_string())
            .arg(&observer.nonce)
            .current_dir(root.join("project")),
        &evidence.join("native"),
        &watch,
    );
    let records = observer.worker.join().expect("observer panicked");
    let cleanup = std::fs::read_to_string(evidence.join("native.cleanup")).unwrap();
    assert!(r14_cleanup_clean(&cleanup), "{cleanup}");
    (output, records)
}
// Instrument prerequisite only; these synthetic records are never SQL readings.
#[test]
fn slate_r14_observer_native_qualification() {
    if slate_evidence().is_none() {
        return;
    }
    let evidence = std::env::var_os("UMBRA_SLATE_R14_EVIDENCE")
        .map(PathBuf::from)
        .expect("rank-14 evidence directory required")
        .join("apparatus-native");
    for mode in ["qualify-ok", "qualify-error", "qualify-disconnect"] {
        let scratch = tempfile::tempdir().unwrap();
        let (output, records) = r14_native(mode, scratch.path(), &evidence.join(mode));
        assert!(output.status.success());
        if mode == "qualify-disconnect" {
            assert!(records
                .unwrap_err()
                .contains("EOF before terminal exchange"));
            let persisted =
                std::fs::read_to_string(evidence.join(mode).join("observer/phases.jsonl")).unwrap();
            assert!(persisted.lines().last().unwrap().contains("BEFORE"));
        } else {
            let records = records.unwrap();
            assert_eq!(records.last().unwrap()["kind"], "TERMINAL");
            assert_eq!(
                records.iter().filter(|v| v["kind"] == "ERROR").count(),
                usize::from(mode == "qualify-error")
            );
        }
    }
    slate_finish_cleanup();
}

fn r14_deadline(end: std::time::Instant) -> Result<Deadline, String> {
    let millis = end
        .saturating_duration_since(std::time::Instant::now())
        .as_millis();
    if millis == 0 {
        return Err("sidecar deadline exhausted".into());
    }
    Ok(Deadline {
        millis: millis as u64,
    })
}
fn r14_nfs_object(
    host: &str,
    port: u16,
    components: &[Vec<u8>],
    end: std::time::Instant,
) -> Result<serde_json::Value, String> {
    use umbra_storage_nfs_userspace::error::Nfs4Status;
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.into();
    config.limits.default_deadline = r14_deadline(end)?;
    let mut client = LibnfsRawTransport::connect(config).map_err(|e| e.to_string())?;
    let mut handle = client
        .root_filehandle(r14_deadline(end)?)
        .map_err(|e| e.to_string())?;
    for component in components {
        match client.lookup(
            &handle,
            &ComponentName::new(component.clone()).map_err(|e| e.to_string())?,
            AttrMask::STAT,
            r14_deadline(end)?,
        ) {
            Ok((next, _)) => handle = next,
            Err(e) if e.status() == Some(Nfs4Status::NOENT) => return Ok(serde_json::Value::Null),
            Err(e) => return Err(e.to_string()),
        }
    }
    let before = client
        .getattr(&handle, AttrMask::STAT, r14_deadline(end)?)
        .map_err(|e| e.to_string())?;
    if before.file_type == Some(Nfs4Type::Directory) {
        use umbra_storage_nfs_userspace::transport::{DirCookie, DirVerifier, ReadDirRequest};
        let mut cookie = DirCookie(0);
        let mut verifier = DirVerifier([0; 8]);
        let mut names = Vec::new();
        loop {
            let page = client
                .readdir(
                    &handle,
                    ReadDirRequest {
                        cookie,
                        verifier,
                        dir_count: 4096,
                        max_count: 16384,
                        attrs: AttrMask::STAT,
                    },
                    r14_deadline(end)?,
                )
                .map_err(|e| e.to_string())?;
            for entry in &page.entries {
                names.push(entry.name.as_bytes().to_vec());
            }
            if page.eof {
                break;
            }
            let next = page
                .entries
                .last()
                .ok_or("nonterminal empty directory page")?
                .cookie;
            if next == cookie {
                return Err("directory cookie made no progress".into());
            }
            cookie = next;
            verifier = page.verifier;
        }
        names.sort();
        return Ok(serde_json::json!({"names":names}));
    }
    if before.file_type != Some(Nfs4Type::Regular) {
        return Err("sidecar is not regular".into());
    }
    let size = before.size.ok_or("missing size")?;
    if size > 16 * 1024 * 1024 {
        return Err("toy sidecar exceeds 16 MiB observation budget".into());
    }
    let mut bytes = Vec::new();
    while (bytes.len() as u64) < size {
        let reply = client
            .read(
                &handle,
                umbra_storage_nfs_userspace::handle::Stateid::ANONYMOUS,
                bytes.len() as u64,
                (size - bytes.len() as u64).min(65536) as u32,
                r14_deadline(end)?,
            )
            .map_err(|e| e.to_string())?;
        if reply.data.is_empty() {
            return Err("short sidecar read".into());
        }
        bytes.extend(reply.data);
    }
    let after = client
        .getattr(&handle, AttrMask::STAT, r14_deadline(end)?)
        .map_err(|e| e.to_string())?;
    Ok(
        serde_json::json!({"sha256":r14_sha256(&bytes),"bytes":bytes,"before":format!("{before:?}"),"after":format!("{after:?}"),"stable":before==after}),
    )
}
fn r14_run_id(state: &Path) -> Result<uuid::Uuid, String> {
    let ids = std::fs::read_dir(state)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|s| uuid::Uuid::parse_str(s).ok())
        })
        .collect::<Vec<_>>();
    if ids.len() != 1 {
        return Err(format!("expected exactly one run directory: {ids:?}"));
    }
    Ok(ids[0])
}
fn r14_routed(
    mode: &str,
    root: &Path,
    evidence: &Path,
) -> (Run, Result<Vec<serde_json::Value>, String>) {
    let (host, port) = fixture().expect("Ganesha required");
    std::fs::create_dir_all(evidence).unwrap();
    let workspace = root.join("approved");
    let state = root.join("journal");
    std::fs::create_dir_all(workspace.join("project")).unwrap();
    std::fs::create_dir_all(workspace.join("codex-home")).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let database = workspace.join("codex-home/state.sqlite");
    let registry = registry(root, &host, port);
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
    config["providers"]["platform"]["options"] =
        serde_json::json!(serde_json::to_vec(&serde_json::json!({"timeout_ms":45000})).unwrap());
    std::fs::write(&registry, serde_json::to_vec(&config).unwrap()).unwrap();
    let watch = SlateWatch::new(root, evidence, true);
    let seen_state = state.clone();
    let seen_database = database.clone();
    let seen_host = host.clone();
    let observer = R14Observer::start(evidence.join("observer"), move |_, end| {
        let id = r14_run_id(&seen_state)?;
        let mut objects = serde_json::Map::new();
        for suffix in ["", "-wal", "-shm", ".lock"] {
            let mut path = vec![
                EXPORT.to_vec(),
                RUN_PARENT.to_vec(),
                id.to_string().into_bytes(),
                b"root".to_vec(),
            ];
            let logical = format!("{}{suffix}", seen_database.display());
            path.extend(
                logical
                    .as_bytes()
                    .split(|b| *b == b'/')
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_vec()),
            );
            objects.insert(
                format!("state.sqlite{suffix}"),
                r14_nfs_object(&seen_host, port, &path, end)?,
            );
        }
        let id = r14_run_id(&seen_state)?;
        let mut directory = vec![
            EXPORT.to_vec(),
            RUN_PARENT.to_vec(),
            id.to_string().into_bytes(),
            b"root".to_vec(),
        ];
        directory.extend(
            seen_database
                .parent()
                .unwrap()
                .as_os_str()
                .as_bytes()
                .split(|b| *b == b'/')
                .filter(|p| !p.is_empty())
                .map(|p| p.to_vec()),
        );
        objects.insert(
            "directory".into(),
            r14_nfs_object(&seen_host, port, &directory, end)?,
        );
        Ok(serde_json::Value::Object(objects))
    });
    assert_no_nfs_mount(&host, port, &[&workspace], "rank-14 before");
    let output = slate_watched(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&registry)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(&state)
            .arg("--env")
            .arg(format!(
                "CODEX_HOME={}",
                workspace.join("codex-home").display()
            ))
            .args(["--experimental", "--"])
            .arg(r14_program())
            .arg(mode)
            .arg(&database)
            .arg(observer.address.to_string())
            .arg(&observer.nonce),
        &evidence.join("routed"),
        &watch,
    );
    let records = observer.worker.join().expect("observer panic");
    let run = Run {
        run_id: RunId(r14_run_id(&state).unwrap()),
        status: output.status.code(),
        stderr: String::from_utf8(output.stderr).unwrap(),
        destination: database,
        state,
        workspace,
        registry,
    };
    let cleanup = std::fs::read_to_string(evidence.join("routed.cleanup")).unwrap();
    assert!(r14_cleanup_clean(&cleanup), "{cleanup}");
    assert_no_nfs_mount(&host, port, &[&run.workspace], "rank-14 after");
    (run, records)
}
#[test]
fn slate_r14_observer_routed_qualification() {
    if slate_evidence().is_none() {
        return;
    }
    let evidence =
        PathBuf::from(std::env::var_os("UMBRA_SLATE_R14_EVIDENCE").expect("evidence required"))
            .join("apparatus-routed");
    for mode in ["qualify-ok", "qualify-error", "qualify-disconnect"] {
        let scratch = tempfile::tempdir().unwrap();
        let (run, records) = r14_routed(mode, scratch.path(), &evidence.join(mode));
        assert_eq!(run.status, Some(0), "{}", run.stderr);
        assert_eq!(run.child_exit(), 0);
        if mode == "qualify-disconnect" {
            assert!(records
                .unwrap_err()
                .contains("EOF before terminal exchange"));
        } else {
            let records = records.unwrap();
            assert_eq!(records.last().unwrap()["kind"], "TERMINAL");
            assert_eq!(
                records.iter().filter(|v| v["kind"] == "ERROR").count(),
                usize::from(mode == "qualify-error")
            );
        }
        assert!(journal_records_completion(&run));
        assert_host_write_root_empty(&run);
    }
    slate_finish_cleanup();
}

// Independent Darwin SDK layout oracle for the ruled logical filesystem.
// Compare the whole result, including padding, rather than selecting fields.
fn f214_expected_metadata(run_id: RunId) -> Vec<u8> {
    let mut bytes = vec![0u8; 2168];
    bytes[..64].fill(0xff);
    bytes[68..72].fill(0xff);
    let digest = r14_sha256(format!("umbra-overlay-v1:{}", run_id.0).as_bytes());
    for index in 0..8 {
        bytes[48 + index] = u8::from_str_radix(&digest[index * 2..index * 2 + 2], 16).unwrap();
    }
    bytes[72..77].copy_from_slice(b"umbra");
    bytes[88] = b'/';
    let source = format!("umbra:{}", run_id.0);
    bytes[1112..1112 + source.len()].copy_from_slice(source.as_bytes());
    bytes
}

#[test]
fn f214_native_exec_replaces_canary() {
    let Some(root) = slate_evidence() else {
        return;
    };
    let evidence = root.join("f214_native_exec_canary");
    slate_fresh_dir(&evidence);
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-fix-214-statfs",
        "UMBRA_FIX_214_STATFS_PATH",
    );
    let output = slate_bounded(
        Command::new(&program)
            .arg("native-canary-exec")
            .arg(scratch.path()),
        &evidence.join("native"),
    );
    assert!(output.status.success(), "native exec canary control");
    let marker = std::fs::read_to_string(scratch.path().join("records.canary")).unwrap();
    assert!(marker.trim().parse::<u32>().unwrap() > 0);
    std::fs::write(evidence.join("replacement-image.pid"), marker).unwrap();
    slate_finish_cleanup();
}

#[test]
fn f214_metadata_fields() {
    f214_metadata_case("fields");
}

#[test]
fn f214_base_copyup_identity() {
    f214_metadata_case("copyup");
}

#[test]
fn f214_open_unlink() {
    f214_metadata_case("unlink");
}

#[test]
fn f214_rename_refusal_preserves_binding() {
    f214_metadata_case("rename-refusal");
}

#[test]
fn f214_error_precedence() {
    f214_metadata_case("errors");
}

#[test]
fn f214_copyup_concurrent() {
    f214_metadata_case("concurrent");
}

#[test]
fn f214_fork_exec() {
    f214_metadata_case("fork");
}

#[test]
fn f214_distinct_runs() {
    let Some(first) = f214_metadata_case("distinct-a") else {
        return;
    };
    let second = f214_metadata_case("distinct-b").expect("second run");
    assert_ne!(first, second);
    assert_ne!(
        &f214_expected_metadata(first)[48..56],
        &f214_expected_metadata(second)[48..56]
    );
}

#[test]
fn f214_native_mount_identity_preserved() {
    let Some(root) = slate_evidence() else {
        return;
    };
    let evidence = root.join("identity_snapshot");
    slate_fresh_dir(&evidence);
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-fix-214-statfs",
        "UMBRA_FIX_214_STATFS_PATH",
    );
    let spawn = SlateSpawn {
        session_fixture: false,
        evidence,
        scratch,
        helper: program.clone(),
        program,
        provider_environment: Vec::new(),
        platform_timeout_ms: None,
        guardian: false,
        #[cfg(feature = "test-provider-exit-order")]
        startup_exit: false,
    };
    let native_root = spawn.scratch.path().join("native");
    std::fs::create_dir(&native_root).unwrap();
    let native = slate_bounded(
        Command::new(&spawn.program)
            .arg("identity-snapshot")
            .arg(&native_root),
        &spawn.evidence.join("native"),
    );
    assert!(native.status.success());
    let routed = slate_spawn_routed(&spawn, "identity-snapshot", &["records.pid"]);
    slate_spawn_finish(&spawn, &routed);
    assert!(routed.output.status.success(), "{}", routed.run.stderr);
    assert!(journal_records_completion(&routed.run));
    slate_finish_cleanup();
    let identity_rows = |text: &str| {
        text.lines()
            .filter(|line| line.starts_with("identity-base path="))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let native_rows = identity_rows(std::str::from_utf8(&native.stderr).unwrap());
    let routed_rows = identity_rows(&routed.run.stderr);
    assert_eq!(native_rows.len(), 3, "native mount identity table");
    assert_eq!(
        routed_rows, native_rows,
        "base native mount view must survive routing"
    );
}

fn f214_metadata_case(mode: &str) -> Option<RunId> {
    let root = slate_evidence()?;
    let evidence = root.join(format!("f214_{mode}"));
    slate_fresh_dir(&evidence);
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-fix-214-statfs",
        "UMBRA_FIX_214_STATFS_PATH",
    );
    let spawn = SlateSpawn {
        session_fixture: false,
        evidence,
        scratch,
        helper: program.clone(),
        program,
        provider_environment: Vec::new(),
        platform_timeout_ms: None,
        guardian: false,
        #[cfg(feature = "test-provider-exit-order")]
        startup_exit: false,
    };
    let native_root = spawn.scratch.path().join("native");
    std::fs::create_dir(&native_root).unwrap();
    std::fs::write(native_root.join("seed.txt"), b"ABCDEF").unwrap();
    let watch = SlateWatch::new(spawn.scratch.path(), &spawn.evidence.join("native"), false);
    let native = slate_watched(
        Command::new(&spawn.program)
            .arg(mode)
            .arg(&native_root)
            .arg(&spawn.helper),
        &spawn.evidence.join("native"),
        &watch,
    );
    assert!(
        native.status.success(),
        "native control: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(
        std::fs::read(native_root.join("records.done"))
            .unwrap()
            .len(),
        2 * 2168,
        "native SDK ABI size"
    );
    std::fs::copy(
        native_root.join("records.done"),
        spawn.evidence.join("native-metadata.bin"),
    )
    .unwrap();
    let routed = slate_spawn_routed(&spawn, mode, &["records.pid"]);
    // Execute lifecycle obligations even when the positive metadata oracle fails.
    slate_spawn_finish(&spawn, &routed);
    assert!(journal_records_completion(&routed.run));
    slate_finish_cleanup();
    assert!(
        routed.output.status.success(),
        "routed metadata: {}",
        routed.run.stderr
    );
    let expected = f214_expected_metadata(routed.run.run_id);
    let records = routed.object("records.done").expect("metadata records");
    assert_eq!(records.len(), 2 * expected.len());
    assert_eq!(&records[..2168], expected.as_slice(), "fstatfs");
    assert_eq!(&records[2168..], expected.as_slice(), "final fstatfs");
    if mode == "fork" {
        let native_pid = std::fs::read(native_root.join("records.pid")).unwrap();
        let routed_pid = routed
            .object("records.pid")
            .expect("child completion marker");
        for name in ["records.pre", "records.child"] {
            let native_marker = std::fs::read(native_root.join(name)).unwrap();
            std::fs::write(
                spawn.evidence.join(format!("native-{name}")),
                &native_marker,
            )
            .unwrap();
            assert_eq!(native_marker, native_pid);
            assert_eq!(
                routed.object(name).expect("metadata phase marker"),
                routed_pid
            );
        }
    }
    Some(routed.run.run_id)
}

fn r14_value(records: &[serde_json::Value], phase: &str) -> serde_json::Value {
    let values = records
        .iter()
        .filter(|r| r["phase"] == phase && r["kind"] == "AFTER")
        .collect::<Vec<_>>();
    assert_eq!(values.len(), 1, "{phase}: {records:?}");
    serde_json::from_str(values[0]["data"]["result"].as_str().unwrap()).unwrap()
}
fn r14_assert_rows(records: &[serde_json::Value], rows: &[&str]) {
    assert_eq!(r14_value(records, "rows"), serde_json::json!(rows));
    assert_eq!(r14_value(records, "integrity"), serde_json::json!(["ok"]));
    assert_eq!(records.last().unwrap()["data"]["ok"], true);
}
fn r14_assert_options(records: &[serde_json::Value]) {
    for (key, value) in [
        ("journal_mode", "wal"),
        ("synchronous", "1"),
        ("auto_vacuum", "2"),
        ("busy_timeout", "5000"),
    ] {
        assert_eq!(r14_value(records, key), serde_json::json!([value]), "{key}");
    }
}
fn r14_copy_seed(source: &Path, destination: &Path) {
    std::fs::create_dir_all(destination).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        assert!(entry.file_type().unwrap().is_file());
        std::fs::copy(entry.path(), destination.join(entry.file_name())).unwrap();
    }
}
fn r14_snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, path: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let e = entry.unwrap();
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                out.insert(p.strip_prefix(root).unwrap().to_owned(), Vec::new());
                walk(root, &p, out);
            } else {
                assert!(e.file_type().unwrap().is_file());
                out.insert(
                    p.strip_prefix(root).unwrap().to_owned(),
                    std::fs::read(p).unwrap(),
                );
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}
fn r14_case(seeded: bool) {
    let case = if seeded { "C14-02" } else { "C14-01" };
    let evidence =
        PathBuf::from(std::env::var_os("UMBRA_SLATE_R14_EVIDENCE").expect("evidence required"))
            .join(case);
    assert!(
        !evidence.exists(),
        "refusing to overwrite an earlier reading"
    );
    std::fs::create_dir_all(&evidence).unwrap();
    let mut identities = serde_json::Map::new();
    for (name, cmd, args) in [
        ("source_commit", "git", vec!["rev-parse", "HEAD"]),
        ("os", "uname", vec!["-a"]),
        ("toolchain", "rustc", vec!["-Vv"]),
    ] {
        let output = Command::new(cmd).args(args).output().unwrap();
        assert!(output.status.success());
        identities.insert(
            name.into(),
            serde_json::json!(String::from_utf8(output.stdout).unwrap()),
        );
    }
    for (name, path) in [
        ("fixture", r14_program()),
        ("umbra", binaries().join("umbra")),
        ("platform", binaries().join("umbra-platform-macos")),
        ("storage", binaries().join("umbra-storage-nfs-userspace")),
        (
            "dependencies",
            repository().join("experiments/fixtures/umbra-slate-r14-sqlite/Cargo.lock"),
        ),
    ] {
        identities.insert(
            name.into(),
            serde_json::json!({"path":path,"sha256":r14_sha256(&std::fs::read(&path).unwrap())}),
        );
    }
    identities.insert("routing".into(),serde_json::json!({"approved_root":"disposable parent","project":"approved/project","CODEX_HOME":"approved/codex-home","pool_limit":1,"provider_timeout_ms":45000,"external_timeout_seconds":60}));
    std::fs::write(
        evidence.join("identities.json"),
        serde_json::to_vec_pretty(&identities).unwrap(),
    )
    .unwrap();

    // Keep journal/base data even when an assertion fails; first readings lost
    // these tempdirs, so subsequent qualification must retain them explicitly.
    let native = tempfile::tempdir_in(&evidence).unwrap();
    let routed = tempfile::tempdir_in(&evidence).unwrap();
    let native = native.keep();
    let routed = routed.keep();
    let approved = routed.as_path().join("approved");
    std::fs::create_dir_all(approved.join("codex-home")).unwrap();
    std::fs::create_dir_all(approved.join("project")).unwrap();
    if seeded {
        let seed = tempfile::tempdir().unwrap();
        let (out, records) = r14_native("seed", seed.path(), &evidence.join("seed-create"));
        assert!(out.status.success());
        let records = records.unwrap();
        r14_assert_options(&records);
        r14_assert_rows(&records, &["r14-seed"]);
        let (out, records) = r14_native("verify", seed.path(), &evidence.join("seed-verify"));
        assert!(out.status.success());
        r14_assert_rows(&records.unwrap(), &["r14-seed"]);
        r14_copy_seed(
            &seed.path().join("codex-home"),
            &native.as_path().join("codex-home"),
        );
        r14_copy_seed(
            &seed.path().join("codex-home"),
            &approved.join("codex-home"),
        );
        r14_copy_seed(
            &seed.path().join("codex-home"),
            &evidence.join("seed-artifacts"),
        );
    }
    let mode = if seeded { "existing" } else { "fresh" };
    let expected: &[&str] = if seeded {
        &["r14-new", "r14-seed"]
    } else {
        &["r14-new"]
    };
    let (out, records) = r14_native(mode, native.as_path(), &evidence.join("native-control"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let records = records.unwrap();
    r14_assert_options(&records);
    r14_assert_rows(&records, expected);
    assert_eq!(
        r14_value(&records, "initial-rows"),
        if seeded {
            serde_json::json!(["r14-seed"])
        } else {
            serde_json::json!([])
        }
    );
    r14_copy_seed(
        &native.as_path().join("codex-home"),
        &evidence.join("native-artifacts"),
    );
    let verify_root = evidence.join("native-artifacts-verify-root");
    r14_copy_seed(
        &evidence.join("native-artifacts"),
        &verify_root.join("codex-home"),
    );
    let (verified, records) = r14_native(
        "verify",
        &verify_root,
        &evidence.join("native-artifacts-verify"),
    );
    assert!(
        verified.status.success(),
        "{}",
        String::from_utf8_lossy(&verified.stderr)
    );
    r14_assert_rows(&records.unwrap(), expected);
    let before = r14_snapshot(&approved);
    let (run, records) = r14_routed(mode, routed.as_path(), &evidence.join("routed-reading"));
    let after = r14_snapshot(&approved);
    let (code, message) = ("3850", "disk I/O error");
    eprintln!(
        "routed: {case} supervisor {:?} records {records:?}",
        run.status
    );
    std::fs::write(evidence.join("disposition.txt"),format!("case={case} expected=connect-error-{code} supervisor={:?} records={records:?} host_unchanged={}\n{}",run.status,before==after,run.stderr)).unwrap();
    assert_eq!(before, after, "routed run changed host roots");
    assert_host_write_root_empty(&run);
    // Neither connect failure leaves a lock. Check the observer barrier and
    // the independent store reading after teardown.
    let lock_snapshot: serde_json::Value = serde_json::from_slice(
        &std::fs::read(evidence.join("routed-reading/observer/sidecars-5.json")).unwrap(),
    )
    .unwrap();
    let (lock_host, lock_port) = fixture().unwrap();
    let mut lock_path = shadow_path(&run);
    lock_path.last_mut().unwrap().extend_from_slice(b".lock");
    let lock_after = r14_nfs_object(
        &lock_host,
        lock_port,
        &lock_path,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )
    .unwrap();
    std::fs::write(
        evidence.join("lock-directory.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "after_connect": lock_snapshot["state.sqlite.lock"],
            "after_teardown": lock_after,
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        lock_snapshot.get("state.sqlite.lock"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(lock_after, serde_json::Value::Null);
    let directory = serde_json::json!({"names":[b"state.sqlite"]});
    assert_eq!(lock_snapshot["directory"], directory);
    assert_eq!(run.status, Some(1), "{}", run.stderr);
    assert_eq!(run.child_exit(), 20);
    assert!(run.stderr.contains("ProcessFailed during run.child"));
    let records = records.unwrap();
    let errors = records
        .iter()
        .filter(|r| r["kind"] == "ERROR")
        .collect::<Vec<_>>();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["phase"], "connect");
    assert_eq!(errors[0]["seq"], 5);
    assert_eq!(errors[0]["data"]["code"], code);
    assert_eq!(
        errors[0]["data"]["variant"],
        format!("Database(SqliteError {{ code: {code}, message: \"{message}\" }})")
    );
    assert_eq!(records.last().unwrap()["data"]["ok"], false);
    assert!(!records.iter().any(|r| r["phase"] == "schema"));
    let sidecars = lock_snapshot;
    assert_eq!(sidecars["state.sqlite"]["stable"], true);
    let bytes: Vec<u8> = serde_json::from_value(sidecars["state.sqlite"]["bytes"].clone()).unwrap();
    let expected_bytes = if seeded {
        std::fs::read(evidence.join("seed-artifacts/state.sqlite")).unwrap()
    } else {
        Vec::new()
    };
    assert_eq!(bytes, expected_bytes);
    for name in ["state.sqlite-wal", "state.sqlite-shm"] {
        assert_eq!(sidecars.get(name), Some(&serde_json::Value::Null));
    }
    let (host, port) = fixture().unwrap();
    let post = r14_nfs_object(
        &host,
        port,
        &shadow_path(&run),
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )
    .unwrap();
    std::fs::write(
        evidence.join("post-stop-database.json"),
        serde_json::to_vec(&post).unwrap(),
    )
    .unwrap();
    assert_eq!(post["sha256"], r14_sha256(&expected_bytes));
    assert_eq!(post["stable"], true);
    assert_eq!(post["bytes"], serde_json::json!(expected_bytes));
    let mut parent = shadow_path(&run);
    parent.pop();
    let listing = r14_nfs_object(
        &host,
        port,
        &parent,
        std::time::Instant::now() + std::time::Duration::from_secs(2),
    )
    .unwrap();
    std::fs::write(
        evidence.join("post-stop-directory.json"),
        serde_json::to_vec(&listing).unwrap(),
    )
    .unwrap();
    assert_eq!(listing, directory);
    assert!(journal_records_completion(&run));
    std::fs::write(
        evidence.join("journal-disposition.txt"),
        "RunCompleted decoded from retained journal\n",
    )
    .unwrap();
    let release = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&run.registry)
            .arg("--workspace")
            .arg(&run.workspace)
            .arg("--state-dir")
            .arg(&run.state)
            .arg(run.run_id.0.to_string()),
        &evidence.join("writer-authority"),
    );
    assert!(
        release.status.success(),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );
    assert!(String::from_utf8_lossy(&release.stderr).contains("requires no reconciliation"));
    eprintln!("routed: {case} connect error {code}, database, sidecars, absent lock and clean resume verified");
    slate_finish_cleanup();
}
#[test]
fn slate_r14_01_fresh_sqlite_wal() {
    if slate_evidence().is_none() {
        return;
    }
    r14_case(false);
}
#[test]
fn slate_r14_02_existing_sqlite_wal() {
    if slate_evidence().is_none() {
        return;
    }
    r14_case(true);
}

fn r14_cleanup_clean(text: &str) -> bool {
    text.lines()
        .next()
        .is_some_and(|line| line.starts_with("cleanup CLEAN;") && line.contains("zombies=\"\""))
}
#[test]
fn slate_r14_instrument_repair_replay() {
    if slate_evidence().is_none() {
        return;
    }
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        time::{Duration, Instant},
    };
    let fixture = repository().join("experiments/fixtures/umbra-slate-r14-sqlite");
    let hello = std::fs::read(fixture.join("repair-hello.jsonl")).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&hello).unwrap();
    assert_eq!(record["kind"], "HELLO");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let ready = Instant::now() + Duration::from_secs(3);
    let (mut receiver, _) = loop {
        match listener.accept() {
            Ok(pair) => break pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < ready => {
                std::thread::yield_now();
            }
            Err(e) => panic!("replay listener readiness: {e}"),
        }
    };
    // Exact original transport fault, deterministically before releasing data.
    // On Darwin an accepted socket inherits the listener's nonblocking flag.
    let mut byte = [0];
    let error = receiver.read(&mut byte).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(error.raw_os_error(), Some(35));
    receiver.set_nonblocking(false).unwrap();
    sender.write_all(&hello).unwrap();
    let mut replay = vec![0; hello.len()];
    r14_read_exact(
        &mut receiver,
        &mut replay,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(
        replay, hello,
        "the repaired reader changed the retained raw bytes"
    );
    // Known true failure: peer closure remains an error, not empty success.
    sender.shutdown(std::net::Shutdown::Both).unwrap();
    assert_eq!(
        r14_read_exact(
            &mut receiver,
            &mut byte,
            Instant::now() + Duration::from_secs(3)
        )
        .unwrap_err(),
        "EOF before terminal exchange"
    );
    let cleanup = std::fs::read_to_string(fixture.join("repair-cleanup.txt")).unwrap();
    assert!(
        !cleanup.contains("zombies=[]"),
        "old predicate must reproduce the false reading"
    );
    assert!(r14_cleanup_clean(&cleanup));
    assert!(!r14_cleanup_clean(
        &cleanup.replace("zombies=\"\"", "zombies=\"19571\"")
    ));
    assert!(!r14_cleanup_clean(
        &cleanup.replace("cleanup CLEAN", "cleanup ZOMBIES_ONLY")
    ));
    let evidence =
        PathBuf::from(std::env::var_os("UMBRA_SLATE_R14_EVIDENCE").expect("evidence required"));
    std::fs::create_dir_all(&evidence).unwrap();
    std::fs::write(evidence.join("instrument-replay.txt"),"original EAGAIN=35 reproduced before data release; identical retained HELLO bytes delivered after blocking-mode repair; peer EOF still rejected; original cleanup false reading removed; nonempty zombies and ZOMBIES_ONLY still rejected\n").unwrap();
}

// Replay reviewer bytes unchanged, including nonce and sequence. The second
// exchange omits TERMINAL to prove that dropping shutdown did not mask EOF.
#[test]
fn slate_r14_terminal_repair_replay() {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let source = std::env::var_os("UMBRA_SLATE_R14_REPLAY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            repository().join("experiments/fixtures/umbra-slate-r14-sqlite/terminal-repair")
        });
    let temporary = tempfile::tempdir().unwrap();
    let evidence = std::env::var_os("UMBRA_SLATE_R14_EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| temporary.path().to_path_buf());
    let raw = std::fs::read_to_string(source.join("phases.jsonl")).unwrap();
    let failure = std::fs::read_to_string(source.join("apparatus-failure.txt")).unwrap();
    assert!(failure.contains("Socket is not connected (os error 57)"));
    let lines: Vec<_> = raw.lines().collect();
    let original: Vec<serde_json::Value> = lines
        .iter()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(original.last().unwrap()["kind"], "TERMINAL");
    assert_eq!(original.last().unwrap()["data"]["ok"], true);
    for complete in [true, false] {
        let dir = evidence.join(if complete { "complete" } else { "incomplete" });
        let retained = source.clone();
        let observer = R14Observer::start_with_nonce(
            dir.clone(),
            original[0]["nonce"].as_str().unwrap().to_owned(),
            move |record, _| {
                let bytes =
                    std::fs::read(retained.join(format!("sidecars-{}.json", record["seq"])))
                        .map_err(|e| e.to_string())?;
                serde_json::from_slice(&bytes).map_err(|e| e.to_string())
            },
        );
        let mut peer = std::net::TcpStream::connect(observer.address).unwrap();
        peer.set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let count = lines.len() - usize::from(!complete);
        for line in &lines[..count] {
            peer.write_all(&(line.len() as u32).to_be_bytes()).unwrap();
            peer.write_all(line.as_bytes()).unwrap();
            let end = Instant::now() + Duration::from_secs(3);
            let mut size = [0; 4];
            r14_read_exact(&mut peer, &mut size, end).unwrap();
            let mut ack = vec![0; u32::from_be_bytes(size) as usize];
            r14_read_exact(&mut peer, &mut ack, end).unwrap();
            let ack: serde_json::Value = serde_json::from_slice(&ack).unwrap();
            assert_eq!(ack["kind"], "ACK");
        }
        drop(peer);
        let result = observer.worker.join().unwrap();
        if complete {
            assert_eq!(result.unwrap(), original);
            assert_eq!(
                std::fs::read(dir.join("phases.jsonl")).unwrap(),
                raw.as_bytes()
            );
        } else {
            assert_eq!(result.unwrap_err(), "EOF before terminal exchange");
        }
    }
    std::fs::write(evidence.join("result.txt"), "retained ENOTCONN false reading removed on identical phase bytes; incomplete exchange rejected as EOF before terminal exchange\n").unwrap();
}

// ---- slate-r17: native watcher failure and degraded behavior ----
fn r17_records(bytes: &[u8], nonce: &str, complete: bool) -> Vec<serde_json::Value> {
    let mut tail = bytes;
    let mut records = Vec::new();
    while !tail.is_empty() {
        let colon = tail.iter().position(|b| *b == b':').expect("frame length");
        let len: usize = std::str::from_utf8(&tail[..colon])
            .unwrap()
            .parse()
            .unwrap();
        tail = &tail[colon + 1..];
        assert!(tail.len() > len, "incomplete frame");
        let record: serde_json::Value = serde_json::from_slice(&tail[..len]).unwrap();
        assert_eq!(record["version"], 1);
        assert_eq!(record["nonce"], nonce);
        assert_eq!(record["seq"], records.len());
        assert!(record["pid"].as_u64().unwrap() > 0);
        assert!(record["us"].is_u64());
        assert_eq!(tail[len], b'\n');
        tail = &tail[len + 1..];
        records.push(record);
    }
    assert_eq!(records.first().unwrap()["phase"], "BEGIN");
    if complete {
        assert_eq!(records.last().unwrap()["phase"], "COMPLETE");
        assert_eq!(records.last().unwrap()["data"]["records"], records.len());
    }
    assert_eq!(
        r17_phase(&records, "channel"),
        &serde_json::json!("C17-CHANNEL")
    );
    records
}
fn r17_phase<'a>(records: &'a [serde_json::Value], phase: &str) -> &'a serde_json::Value {
    let found: Vec<_> = records.iter().filter(|r| r["phase"] == phase).collect();
    assert_eq!(found.len(), 1, "{phase}: {records:?}");
    &found[0]["data"]
}
fn r17_assert(records: &[serde_json::Value], case: usize, native: bool, nonce: &str) {
    use serde_json::json;
    let phases: Vec<_> = records
        .iter()
        .map(|r| r["phase"].as_str().unwrap())
        .collect();
    if case == 2 {
        assert_eq!(
            &phases[..10],
            [
                "BEGIN",
                "channel",
                "constructor",
                "registration",
                "READY",
                "mutation",
                "observation-start",
                "observation-end",
                "read",
                "list"
            ]
        );
        assert!(phases[10..phases.len() - 2]
            .iter()
            .all(|phase| *phase == "callback"));
        assert_eq!(&phases[phases.len() - 2..], ["teardown", "COMPLETE"]);
        assert_eq!(
            r17_phase(records, "constructor"),
            &json!({"ok":true,"error":null})
        );
        assert_eq!(
            r17_phase(records, "registration"),
            &json!({"ok":true,"error":null})
        );
        assert_eq!(r17_phase(records, "READY"), &json!(true));
        assert_eq!(r17_phase(records, "mutation")["bytes"], nonce);
        assert_eq!(
            r17_phase(records, "mutation")["ack_us"],
            *r17_phase(records, "observation-start")
        );
        assert_eq!(r17_phase(records, "teardown")["dropped"], true);
    }
    if case == 3 {
        assert_eq!(r17_phase(records, "initial-read"), &json!("SEED"));
        assert_eq!(r17_phase(records, "queue"), &json!(true));
        if !native {
            assert_eq!(
                r17_phase(records, "registration"),
                &json!({"return":1,"errno":0,"flags":16481,"data":9})
            );
            assert_eq!(
                phases,
                [
                    "BEGIN",
                    "channel",
                    "initial-read",
                    "queue",
                    "registration",
                    "mutation",
                    "observation",
                    "read",
                    "list",
                    "teardown",
                    "COMPLETE"
                ]
            );
            assert_eq!(r17_phase(records, "observation"), &json!("NOT_APPLICABLE"));
        }
        let receipt = r17_phase(records, "registration");
        assert_eq!(receipt["return"], 1);
        assert_eq!(
            receipt["flags"].as_u64().unwrap() & libc::EV_ERROR as u64,
            libc::EV_ERROR as u64
        );
        assert_eq!(receipt["data"], if native { 0 } else { libc::EBADF });
        assert_eq!(
            r17_phase(records, "read"),
            &json!(if native { nonce } else { "SEED" })
        );
        assert_eq!(r17_phase(records, "list"), &json!(["seed"]));
        if native {
            let event = r17_phase(records, "event");
            assert_eq!(event["return"], 1);
            assert_eq!(event["filter"], libc::EVFILT_VNODE);
            assert_ne!(
                event["fflags"].as_u64().unwrap() & libc::NOTE_WRITE as u64,
                0
            );
            assert_eq!(event["ident"], event["expected_fd"]);
        } else {
            assert_eq!(r17_phase(records, "mutation"), &json!("NOT_APPLICABLE"));
        }
        assert_eq!(r17_phase(records, "teardown"), &json!(true));
        return;
    }
    assert_eq!(r17_phase(records, "constructor")["ok"], true);
    assert_eq!(r17_phase(records, "teardown")["overflow"], false);
    let callbacks: Vec<_> = records
        .iter()
        .filter(|r| r["phase"] == "callback")
        .collect();
    assert!(callbacks.iter().all(|r| r["data"].get("error").is_none()));
    if case == 1 {
        assert!(callbacks.is_empty());
        return;
    }
    assert_eq!(r17_phase(records, "registration")["ok"], true);
    assert_eq!(r17_phase(records, "read"), &json!(nonce.as_bytes()));
    assert_eq!(r17_phase(records, "list"), &json!([format!("{nonce}.txt")]));
    let begin = r17_phase(records, "observation-start").as_u64().unwrap();
    let end = r17_phase(records, "observation-end").as_u64().unwrap();
    assert!(end >= begin + 5_000_000);
    let matching = callbacks
        .iter()
        .filter(|r| {
            let data = &r["data"];
            let us = data["us"].as_u64().unwrap();
            us >= begin
                && us <= end
                && data["paths"].as_array().unwrap().iter().any(|p| {
                    Path::new(p.as_str().unwrap()).file_name().unwrap()
                        == format!("{nonce}.txt").as_str()
                })
        })
        .count();
    assert_eq!(matching > 0, native, "bounded callback prediction");
}
// #225: these are exact terminal defect
// signatures, not completed event observations. Notify records use an identified
// clean build; absence of serialized callbacks certifies nothing.
fn r17_defect(
    records: &[serde_json::Value],
    case: usize,
    nonce: &str,
    status: Option<i32>,
    stderr: &str,
) {
    use serde_json::json;
    assert_eq!(status, Some(1));
    let phases: Vec<_> = records
        .iter()
        .map(|r| r["phase"].as_str().unwrap())
        .collect();
    if case == 2 {
        assert_eq!(
            phases,
            [
                "BEGIN",
                "channel",
                "constructor",
                "registration",
                "READY",
                "mutation",
                "observation-start",
                "observation-end",
                "read"
            ]
        );
        assert_eq!(
            r17_phase(records, "constructor"),
            &json!({"ok":true,"error":null})
        );
        assert_eq!(
            r17_phase(records, "registration"),
            &json!({"ok":true,"error":null})
        );
        assert_eq!(r17_phase(records, "READY"), &json!(true));
        assert_eq!(r17_phase(records, "mutation")["bytes"], nonce);
        assert_eq!(r17_phase(records, "read"), &json!(nonce.as_bytes()));
        let start = r17_phase(records, "observation-start").as_u64().unwrap();
        assert_eq!(r17_phase(records, "mutation")["ack_us"], start);
        assert!(r17_phase(records, "observation-end").as_u64().unwrap() >= start + 5_000_000);
        assert!(stderr.contains("panicked at src/main.rs:112:24:"));
        assert!(stderr
            .contains("Os { code: 9, kind: Uncategorized, message: \"Bad file descriptor\" }"));
        assert!(stderr.contains("finished: Some(Code(101)) after 1 process exits"));
        assert!(stderr.contains("ProcessFailed during run.child:"));
        assert!(!stderr.contains("fatal signal/exception"));
    } else {
        assert_eq!(case, 3);
        assert_eq!(
            phases,
            [
                "BEGIN",
                "channel",
                "initial-read",
                "queue",
                "registration",
                "mutation",
                "observation",
                "read"
            ]
        );
        assert_eq!(r17_phase(records, "initial-read"), &json!("SEED"));
        assert_eq!(r17_phase(records, "queue"), &json!(true));
        assert_eq!(
            r17_phase(records, "registration"),
            &json!({"return":1,"errno":0,"flags":16481,"data":9})
        );
        assert_eq!(r17_phase(records, "mutation"), &json!("NOT_APPLICABLE"));
        assert_eq!(r17_phase(records, "observation"), &json!("NOT_APPLICABLE"));
        assert_eq!(r17_phase(records, "read"), &json!("SEED"));
        assert!(stderr.contains(
            "Assertion failed: (errno==0), function main, file umbra-slate-r17-vnode.c, line 64."
        ));
        assert!(stderr.contains("Io during tracee stop: fatal signal/exception: T06"));
        assert!(!stderr.contains("finished: Some(Code(0))"));
    }
}
fn r17_case(case: usize) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(evidence) = input("UMBRA_SLATE_R17_EVIDENCE") else {
        return;
    };
    let Some(program) = input(if case == 3 {
        "UMBRA_R17_VNODE_PATH"
    } else {
        "UMBRA_R17_NOTIFY_PATH"
    }) else {
        return;
    };
    let evidence = PathBuf::from(evidence).join(format!("C17-{case:02}"));
    assert!(!evidence.exists(), "never overwrite a reading");
    std::fs::create_dir_all(&evidence).unwrap();
    let program = PathBuf::from(program);
    std::fs::write(
        evidence.join("fixture.sha256"),
        r14_sha256(&std::fs::read(&program).unwrap()),
    )
    .unwrap();
    for (name, path) in [
        (
            "notify-lock",
            repository().join("experiments/fixtures/umbra-slate-r17-notify/Cargo.lock"),
        ),
        ("umbra", binaries().join("umbra")),
        ("platform", binaries().join("umbra-platform-macos")),
        ("storage", binaries().join("umbra-storage-nfs-userspace")),
    ] {
        std::fs::write(
            evidence.join(format!("{name}.sha256")),
            r14_sha256(&std::fs::read(path).unwrap()),
        )
        .unwrap();
    }

    for (key, executable, args) in [
        ("commit", "git", vec!["rev-parse", "HEAD"]),
        ("os", "uname", vec!["-a"]),
        ("toolchain", "rustc", vec!["-Vv"]),
    ] {
        let output = Command::new(executable).args(args).output().unwrap();
        assert!(output.status.success());
        std::fs::write(evidence.join(key), output.stdout).unwrap();
    }
    for native in [true, false] {
        let side = if native { "native" } else { "routed" };
        let scratch = evidence.join(side);
        std::fs::create_dir(&scratch).unwrap();
        let scratch = scratch.canonicalize().unwrap();
        let root = scratch.join("root");
        std::fs::create_dir_all(root.join("work")).unwrap();
        std::fs::create_dir(root.join("evidence")).unwrap();
        if case == 3 {
            std::fs::write(root.join("work/seed"), b"SEED").unwrap();
        }
        let before = routed_startup::snapshot(&root);
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        std::fs::write(scratch.join("nonce"), &nonce).unwrap();
        let state = scratch.join("state");
        std::fs::create_dir(&state).unwrap();
        let registry = registry(&scratch, &host, port);
        let mut config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        // Keep the 12-second IPC deadline below half the writer lease.
        // The platform's whole-session watchdog is a separate budget.
        config["providers"]["platform"]["options"] = serde_json::json!(serde_json::to_vec(
            &serde_json::json!({"timeout_ms": 45000})
        )
        .unwrap());
        std::fs::write(&registry, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
        let mut command = if native {
            Command::new(&program)
        } else {
            assert_no_nfs_mount(&host, port, &[&root], "C17 before");
            let mut c = Command::new(binaries().join("umbra"));
            c.args(["run", "--registry"])
                .arg(&registry)
                .arg("--workspace")
                .arg(&root)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"])
                .arg(&program);
            c
        };
        command
            .arg(if case == 1 {
                "construct"
            } else if case == 2 {
                "register"
            } else {
                "vnode"
            })
            .arg(&root)
            .arg(&nonce);
        let (output, timed) = slate_launch(
            &mut command,
            &scratch.join("launch"),
            std::time::Duration::from_secs(60),
            None,
        );
        let bytes;
        if native {
            bytes = std::fs::read(root.join("evidence/result")).unwrap();
            if case == 1 {
                assert_eq!(
                    r14_snapshot(&root.join("work")),
                    std::collections::BTreeMap::new()
                );
            }
            if case == 2 {
                assert_eq!(
                    std::fs::read(root.join("work").join(format!("{nonce}.txt"))).unwrap(),
                    nonce.as_bytes()
                );
            }
            if case == 3 {
                assert_eq!(
                    std::fs::read(root.join("work/seed")).unwrap(),
                    nonce.as_bytes()
                );
            }
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let id = stderr
                .lines()
                .find_map(|l| {
                    l.strip_prefix("umbra: run ")
                        .and_then(|v| v.strip_suffix(" prepared"))
                })
                .expect("run id");
            let mut run = Run {
                run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
                status: output.status.code(),
                stderr,
                destination: root.join("evidence/result"),
                state,
                workspace: root.clone(),
                registry,
            };
            let observed = read_whole_object_through_client(&host, port, &shadow_path(&run));
            std::fs::write(scratch.join("report-observation"), format!("{observed:?}")).unwrap();
            assert_eq!(
                before,
                routed_startup::snapshot(&root),
                "host roots changed"
            );
            assert_host_write_root_empty(&run);
            bytes = observed.expect("required result channel");
            std::fs::write(scratch.join("result.frames"), &bytes).unwrap();
            if case == 2 {
                run.destination = root.join("work").join(format!("{nonce}.txt"));
                assert_eq!(
                    read_whole_object_through_client(&host, port, &shadow_path(&run)).unwrap(),
                    nonce.as_bytes()
                );
            }
            eprintln!(
                "routed: C17-{case:02} wrapper {:?} {}",
                run.status, run.stderr
            );
            assert_eq!(run.child_exit(), 0, "{}", run.stderr);
            let report = root.join("evidence/result");
            let nonce_file = root.join("work").join(format!("{nonce}.txt"));
            let mut files = vec![report.as_path()];
            if case == 2 {
                files.push(&nonce_file);
            } else {
                run.destination = root.join("work/seed");
                assert!(f302_shadow_is_absent(&host, port, &shadow_path(&run)));
            }
            routed_startup::check_report(&run, &files, "rank-17", &host, port);
            assert_no_nfs_mount(&host, port, &[&root], "C17 after");
        }
        std::fs::write(scratch.join("result.frames"), &bytes).unwrap();
        assert!(!timed, "deadline");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let records = r17_records(&bytes, &nonce, true);
        std::fs::write(
            scratch.join("records.json"),
            serde_json::to_vec_pretty(&records).unwrap(),
        )
        .unwrap();
        slate_finish_cleanup();
        let cleanup = std::fs::read_to_string(scratch.join("launch.cleanup")).unwrap();
        assert!(r14_cleanup_clean(&cleanup), "{cleanup}");
        r17_assert(&records, case, native, &nonce);
        eprintln!("routed: C17-{case:02} {side}: complete");
    }
}
#[test]
fn slate_r17_01_notify_constructor() {
    r17_case(1);
}
#[test]
fn slate_r17_02_notify_registration() {
    r17_case(2);
}
#[test]
fn slate_r17_03_vnode_receipt() {
    r17_case(3);
}

#[test]
fn slate_r17_provenance_matches_fixture_inputs() {
    let fixture = repository().join("experiments/fixtures/umbra-slate-r17-notify");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.join("readings/provenance.json")).unwrap())
            .unwrap();
    for (field, path) in [
        ("source_sha256", "src/main.rs"),
        ("lock_sha256", "Cargo.lock"),
    ] {
        assert_eq!(
            record["notify"][field],
            r14_sha256(&std::fs::read(fixture.join(path)).unwrap()),
            "retained notify provenance differs from {path}"
        );
    }
}

#[test]
fn slate_r17_retained_readings_validate_exact_defects() {
    let root = repository().join("experiments/fixtures/umbra-slate-r17-notify/readings");
    for case in 1..=3 {
        for native in [true, false] {
            let dir = root.join(format!(
                "C17-{case:02}/{}",
                if native { "native" } else { "routed" }
            ));
            let nonce = std::fs::read_to_string(dir.join("nonce")).unwrap();
            let bytes = std::fs::read(dir.join("result.frames")).unwrap();
            let complete = native || case == 1;
            let records = r17_records(&bytes, &nonce, complete);
            if complete {
                r17_assert(&records, case, native, &nonce);
            } else {
                let stderr = std::fs::read_to_string(dir.join("launch.stderr")).unwrap();
                r17_defect(&records, case, &nonce, Some(1), &stderr);
                if case == 2 {
                    let stale =
                        std::fs::read_to_string(root.join("unidentified-C17-02.stderr")).unwrap();
                    assert!(stale.contains("src/main.rs:101:23:"));
                    assert!(std::panic::catch_unwind(|| r17_defect(
                        &records,
                        case,
                        &nonce,
                        Some(1),
                        &stale
                    ))
                    .is_err());
                }
                // The original prediction still rejects the same bytes. This
                // is offline classification, never a retake of a failed run.
                assert!(std::panic::catch_unwind(|| r17_records(&bytes, &nonce, true)).is_err());
                assert!(std::panic::catch_unwind(|| r17_defect(
                    &records,
                    case,
                    &nonce,
                    Some(0),
                    &stderr
                ))
                .is_err());
                let mut wrong = records.clone();
                wrong
                    .iter_mut()
                    .find(|r| r["phase"] == "registration")
                    .unwrap()["data"] = serde_json::json!({"ok":false,"data":0});
                assert!(std::panic::catch_unwind(|| r17_defect(
                    &wrong,
                    case,
                    &nonce,
                    Some(1),
                    &stderr
                ))
                .is_err());
                assert!(std::panic::catch_unwind(|| r17_defect(
                    &records,
                    case,
                    &nonce,
                    Some(1),
                    "unrelated failure"
                ))
                .is_err());
            }
        }
    }
    let ci = root.join("ci-C17-02");
    let nonce = std::fs::read_to_string(ci.join("nonce")).unwrap();
    let bytes = std::fs::read(ci.join("result.frames")).unwrap();
    let stderr = std::fs::read_to_string(ci.join("launch.stderr")).unwrap();
    assert!(!stderr.contains("panicked at src/main.rs:101:23:"));
    let records = r17_records(&bytes, &nonce, false);
    r17_defect(&records, 2, &nonce, Some(1), &stderr);
}

// ---- slate-r15: absolute shadow-only helper alias ----

fn c15_exact_leaf_noent(
    result: &Result<(), umbra_storage_nfs_userspace::error::FacadeError>,
) -> bool {
    use umbra_storage_nfs_userspace::error::{FacadeError, Nfs4Status};
    use umbra_storage_nfs_userspace::transport::OpCode;
    matches!(result, Err(FacadeError::Protocol(error))
        if error.status == Nfs4Status::NOENT && error.op == OpCode::Lookup && error.index == 1)
}

#[test]
fn slate_c15_absence_oracle_rejects_observation_failures() {
    use umbra_storage_nfs_userspace::error::{FacadeError, Nfs4Status, TransportError};
    use umbra_storage_nfs_userspace::transport::{OpCode, Retirement};
    let noent = Err(FacadeError::protocol(Nfs4Status::NOENT, OpCode::Lookup, 1));
    assert!(c15_exact_leaf_noent(&noent));
    // Synthetic retired deadline: only exercises classification, never an RPC.
    let retirement: Retirement =
        serde_json::from_value(serde_json::json!({"token":1,"drained":true})).unwrap();
    for result in [
        Ok(()),
        Err(FacadeError::Transport(TransportError::DeadlineExpired {
            retirement,
        })),
        Err(FacadeError::Transport(TransportError::Connect(
            "unreachable".into(),
        ))),
        Err(FacadeError::protocol(Nfs4Status::ACCESS, OpCode::Lookup, 1)),
        Err(FacadeError::protocol(Nfs4Status::NOENT, OpCode::PutFh, 0)),
    ] {
        assert!(!c15_exact_leaf_noent(&result), "false absence: {result:?}");
    }
}

fn c15_assert_output_absent(host: &str, port: u16, path: &[Vec<u8>], evidence: &Path) {
    let (leaf, parents) = path.split_last().expect("output leaf");
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    config.limits.default_deadline = Deadline { millis: 10_000 };
    let deadline = config.limits.default_deadline;
    let mut transport = LibnfsRawTransport::connect(config).expect("C15 absence connection");
    let mut parent = transport
        .root_filehandle(deadline)
        .expect("C15 absence root");
    for component in parents {
        let name = ComponentName::new(component.clone()).expect("parent component");
        parent = transport
            .lookup(&parent, &name, AttrMask::STAT, deadline)
            .unwrap_or_else(|error| panic!("C15 absence parent {component:?}: {error:?}"))
            .0;
    }
    let name = ComponentName::new(leaf.clone()).expect("output component");
    let result = transport
        .lookup(&parent, &name, AttrMask::STAT, deadline)
        .map(|_| ());
    std::fs::write(
        evidence,
        serde_json::to_vec_pretty(&serde_json::json!({
            "parents_resolved":true,"leaf":leaf,"lookup":result
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(
        c15_exact_leaf_noent(&result),
        "C15 output absence not proven: {result:?}"
    );
}
#[test]
fn slate_c15_01_shadow_alias_exec() {
    slate_c15_absence_oracle_rejects_observation_failures();
    let Some(evidence) = slate_evidence() else {
        return;
    };
    let Some(program) = input("UMBRA_C15_PATH") else {
        return;
    };
    let Some(helper) = input("UMBRA_C15_HELPER") else {
        return;
    };
    let Some((host, port)) = fixture() else {
        return;
    };
    let program = PathBuf::from(program).canonicalize().unwrap();
    let helper = PathBuf::from(helper).canonicalize().unwrap();
    let evidence = std::env::var_os("UMBRA_SLATE_R15_EVIDENCE")
        .map(PathBuf::from)
        .unwrap_or(evidence)
        .join("C15-01");
    assert!(!evidence.exists(), "never overwrite a reading");
    std::fs::create_dir_all(&evidence).unwrap();
    let mut identities = serde_json::Map::new();
    for (name, command, args) in [
        ("source", "git", vec!["rev-parse", "HEAD"]),
        ("os", "uname", vec!["-a"]),
        ("rust", "rustc", vec!["-Vv"]),
        ("clang", "clang", vec!["--version"]),
    ] {
        let out = Command::new(command).args(args).output().unwrap();
        assert!(out.status.success());
        identities.insert(
            name.into(),
            serde_json::json!(String::from_utf8_lossy(&out.stdout)),
        );
    }
    for (name, path) in [
        ("launcher", program.clone()),
        ("helper", helper.clone()),
        ("umbra", binaries().join("umbra")),
        ("platform", binaries().join("umbra-platform-macos")),
        ("storage", binaries().join("umbra-storage-nfs-userspace")),
    ] {
        identities.insert(
            name.into(),
            serde_json::json!({"path":path,"sha256":r14_sha256(&std::fs::read(&path).unwrap())}),
        );
    }
    identities.insert("fixture".into(), serde_json::json!({"host":host,"port":port,"deadline_seconds":60,"cleanup_grace_seconds":10}));
    std::fs::write(
        evidence.join("identities.json"),
        serde_json::to_vec_pretty(&identities).unwrap(),
    )
    .unwrap();
    for mode in ["direct", "alias"] {
        let native = evidence.join(format!("native-{mode}-root"));
        std::fs::create_dir(&native).unwrap();
        let out = slate_bounded(
            Command::new(&program).arg(mode).arg(&native).arg(&helper),
            &evidence.join(format!("native-{mode}")),
        );
        assert!(out.status.success(), "native {mode}: {:?}", out.status);
        assert_eq!(
            std::fs::read(native.join("out.txt")).unwrap(),
            b"C15-01 intended helper\n"
        );
        assert_eq!(
            std::fs::read_link(native.join("helpers/helper")).unwrap(),
            helper
        );
        // Artifact uploads dereference symlinks; retain the native target bytes separately.
        std::fs::write(
            evidence.join(format!("native-{mode}-link-target")),
            std::fs::read_link(native.join("helpers/helper"))
                .unwrap()
                .as_os_str()
                .as_bytes(),
        )
        .unwrap();
        let native_cleanup =
            std::fs::read_to_string(evidence.join(format!("native-{mode}.cleanup"))).unwrap();
        assert!(r14_cleanup_clean(&native_cleanup), "{native_cleanup}");
        slate_finish_cleanup();
        let root = evidence.join(format!("routed-{mode}-root"));
        std::fs::create_dir(&root).unwrap();
        let workspace = root.join("workspace");
        let state = root.join("state");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&state).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let registry = registry(&root, &host, port);
        assert_no_nfs_mount(&host, port, &[&workspace], "C15 before");
        let out = slate_bounded(
            Command::new(binaries().join("umbra"))
                .args(["run", "--registry"])
                .arg(&registry)
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"])
                .arg(&program)
                .arg(mode)
                .arg(&workspace)
                .arg(&helper),
            &evidence.join(format!("routed-{mode}")),
        );
        let stderr = String::from_utf8(out.stderr).unwrap();
        let id = stderr
            .lines()
            .find_map(|l| {
                l.strip_prefix("umbra: run ")
                    .and_then(|s| s.strip_suffix(" prepared"))
            })
            .expect("prepared run");
        let run = Run {
            run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
            status: out.status.code(),
            stderr,
            destination: workspace.join("out.txt"),
            workspace,
            state,
            registry,
        };
        let mut ready = shadow_path(&run);
        *ready.last_mut().unwrap() = b"ready".to_vec();
        let ready = read_through_client(&host, port, &ready);
        // Logical links are regular placeholders plus overlay-owned control records.
        let alias = utility_shadow(&run, &run.workspace.join("helpers/helper"));
        let attrs = attributes_through_client(&host, port, &alias).expect("alias placeholder");
        assert_eq!(attrs.file_type, Some(Nfs4Type::Regular));
        let identity = umbra_storage_nfs_userspace::handle::ObjectIdentity {
            fsid: attrs.fsid.expect("fsid"),
            fileid: attrs.fileid.expect("fileid"),
        };
        let object = umbra_storage_nfs_userspace::identity::object_id(identity);
        let control = vec![
            EXPORT.to_vec(),
            RUN_PARENT.to_vec(),
            run.run_id.0.to_string().into_bytes(),
            b"control".to_vec(),
            b"symlinks".to_vec(),
        ];
        let mut index = control.clone();
        index.extend([b"objects".to_vec(), object.0.to_string().into_bytes()]);
        let logical = read_through_client(&host, port, &index).expect("logical identity index");
        let logical = uuid::Uuid::parse_str(std::str::from_utf8(&logical).unwrap()).unwrap();
        let mut target = control;
        target.extend([b"targets".to_vec(), logical.to_string().into_bytes()]);
        let target = read_through_client(&host, port, &target).expect("logical link target");
        std::fs::write(evidence.join(format!("{mode}-link-target")), &target).unwrap();
        assert_eq!(target, helper.as_os_str().as_bytes());
        let output = if mode == "alias" {
            c15_assert_output_absent(
                &host,
                port,
                &shadow_path(&run),
                &evidence.join("alias-output-lookup.json"),
            );
            None
        } else {
            read_through_client(&host, port, &shadow_path(&run))
        };
        std::fs::write(
            evidence.join(format!("{mode}-disposition.json")),
            serde_json::to_vec_pretty(&serde_json::json!({
                "supervisor":run.status,"stderr":run.stderr,"ready":ready,"output":output,
                "journal_completed":journal_records_completion(&run)
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            ready.as_deref(),
            Some(b"C15-01 alias created; exec next\n".as_slice())
        );
        assert_eq!(
            std::fs::read_dir(&run.workspace).unwrap().count(),
            0,
            "host changed"
        );
        assert_host_write_root_empty(&run);
        if mode == "direct" {
            assert_eq!(run.status, Some(0), "{}", run.stderr);
            assert_eq!(run.child_exit(), 0);
            assert_eq!(
                output.as_deref(),
                Some(b"C15-01 intended helper\n".as_slice())
            );
            assert!(journal_records_completion(&run));
        } else {
            assert!(run.stderr.contains("twin source"), "{}", run.stderr);
            assert!(
                run.stderr.contains("No such file or directory"),
                "{}",
                run.stderr
            );
            assert!(!run.stderr.contains("finished:"));
            assert!(output.is_none());
            assert_eq!(run.status, Some(1));
            assert_eq!(
                run.stderr.lines().last(),
                Some("Io during twin source: No such file or directory (os error 2) (errno: None)")
            );
            assert!(!journal_records_completion(&run));
        }
        assert_no_nfs_mount(&host, port, &[&run.workspace], "C15 after");
        slate_assert_tracee_not_orphaned(&evidence.join(format!("routed-{mode}")));
        let cleanup =
            std::fs::read_to_string(evidence.join(format!("routed-{mode}.cleanup"))).unwrap();
        assert!(r14_cleanup_clean(&cleanup), "{cleanup}");
        slate_finish_cleanup();
    }
}

// ---- slate-r16: hard-link/no-clobber publication (Refs #79) ----
// Revised preparation retains the source File across publication; C16-05
// separately pins the original setup defect (Refs #227), per anchor-ruling-b1.md.
// This reuses the ideation's deferred forced-secondary-link-fallback identifier;
// that forced-fallback case remains deferred.
const C16_SOURCE: &[u8] = b"C16 complete temporary payload\n";
const C16_INCUMBENT: &[u8] = b"C16 incumbent must survive unchanged\n";
fn c16_case(mode: u8) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else {
        return;
    };
    let Some(program) = input("UMBRA_SLATE_R16_PATH") else {
        return;
    };
    let prepared = PathBuf::from(&program).with_file_name("umbra-slate-r16-prepared");
    assert!(prepared.is_file(), "build the rank-16 companion fixture");
    let evidence = root.join(format!("C16-{mode:02}"));
    std::fs::create_dir(&evidence).expect("fresh reading, never overwrite");
    let mut hashes = String::new();
    for file in [
        PathBuf::from(&program),
        prepared.clone(),
        binaries().join("umbra"),
        binaries().join("umbra-platform-macos"),
        binaries().join("umbra-storage-nfs-userspace"),
    ] {
        hashes.push_str(&format!(
            "{}  {}\n",
            r14_sha256(&std::fs::read(&file).unwrap()),
            file.display()
        ));
    }
    std::fs::write(evidence.join("SHA256SUMS"), hashes).unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let native = scratch.path().join("native");
    std::fs::create_dir(&native).unwrap();
    if mode.is_multiple_of(2) {
        std::fs::write(native.join("dst"), C16_INCUMBENT).unwrap();
    }
    let (out, timeout) = slate_launch(
        Command::new(&program).arg(mode.to_string()).arg(&native),
        &evidence.join("native"),
        std::time::Duration::from_secs(30),
        None,
    );
    slate_finish_cleanup();
    assert!(!timeout);
    assert!(out.status.success(), "native: {:?}", out.stderr);
    let native_stderr = String::from_utf8_lossy(&out.stderr);
    assert!(native_stderr.contains("C16 decision-return Ok"));
    if mode == 5 {
        assert!(native_stderr.contains("C16 drop-enter"));
        assert!(native_stderr.contains("C16 drop-return Ok"));
        assert_eq!(std::fs::read(native.join("src")).unwrap(), C16_SOURCE);
        assert!(!native.join("dst").exists());
    } else {
        let operation = if mode <= 2 { "link" } else { "persist" };
        let result = if mode.is_multiple_of(2) {
            "AlreadyExists"
        } else {
            "Ok"
        };
        assert!(native_stderr.contains(&format!("C16 {operation}-return {result}")));
        assert_eq!(
            std::fs::read(native.join("dst")).unwrap(),
            if mode.is_multiple_of(2) {
                C16_INCUMBENT
            } else {
                C16_SOURCE
            }
        );
        if mode <= 2 {
            assert_eq!(std::fs::read(native.join("src")).unwrap(), C16_SOURCE);
        } else {
            assert!(
                !native.join("src").exists(),
                "TempPath publication/drop removes native source"
            );
        }
    }
    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    let registry = registry(scratch.path(), &host, port);
    std::fs::copy(&registry, evidence.join("registry.json")).unwrap();
    assert_no_nfs_mount(&host, port, &[&workspace], "C16 before");
    let (out, timeout) = slate_launch(
        Command::new(if mode.is_multiple_of(2) {
            prepared
        } else {
            binaries().join("umbra")
        })
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .args(["--experimental", "--"])
        .arg(&program)
        .arg(mode.to_string())
        .arg(&workspace),
        &evidence.join("routed"),
        std::time::Duration::from_secs(30),
        None,
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|s| s.strip_suffix(" prepared"))
        })
        .unwrap_or_else(|| panic!("no prepared line in:\n{stderr}"));
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: out.status.code(),
        stderr,
        destination: workspace.join("src"),
        workspace,
        state,
        registry,
    };
    let mut path = shadow_path(&run);
    let src = c12_read(&host, port, &path);
    *path.last_mut().unwrap() = b"dst".to_vec();
    let dst = c12_read(&host, port, &path);
    *path.last_mut().unwrap() = b"ready".to_vec();
    let ready = c12_read(&host, port, &path);
    let completed = journal_records_completion(&run);
    std::fs::write(evidence.join("observed.json"), serde_json::to_vec_pretty(&serde_json::json!({"status":run.status,"timeout":timeout,"completed":completed,"src":src,"dst":dst,"ready":ready})).unwrap()).unwrap();
    fn retain(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                retain(&entry.path(), &to.join(entry.file_name()));
            } else {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
    }
    retain(&run.state, &evidence.join("state"));
    slate_finish_cleanup();
    assert!(!timeout);
    let diagnostic;
    if mode == 5 {
        diagnostic = "C16 drop-return Ok";
        assert_eq!(run.status, Some(0), "{}", run.stderr);
        assert!(completed);
        assert!(run.stderr.contains("C16 drop-enter"));
        assert!(run.stderr.contains("C16 drop-return Ok"));
        assert!(run.stderr.contains("C16 decision-return Ok"));
        assert!(run.stderr.contains("finished: Some(Code(0))"));
        assert!(!run.stderr.contains("IO Safety violation"));
        assert!(!run.stderr.contains("T06"));
        assert!(!run.stderr.contains("C16 ready"));
        assert!(!run.stderr.contains("C16 link-return"));
        assert!(!run.stderr.contains("C16 persist-return"));
    } else {
        assert_eq!(run.status, Some(1));
        assert!(!completed);
        diagnostic = if mode <= 2 {
            "operation requires descriptor or metadata support beyond MVP"
        } else {
            "renameatx_np flags 0x4"
        };
        assert!(run.stderr.contains(diagnostic), "{}", run.stderr);
        assert!(!run.stderr.contains("finished:"));
        assert!(!run.stderr.contains("C16 decision-return"));
        assert!(!run.stderr.contains("C16 link-return"));
        assert!(!run.stderr.contains("C16 persist-return"));
        assert!(run.stderr.contains(&format!("C16 ready mode={mode}")));
        assert!(!run.stderr.contains("IO Safety violation"));
        if mode <= 2 {
            assert!(run.stderr.contains("C16 link-enter"));
            assert!(!run.stderr.contains("C16 fallback-enter"));
        } else {
            assert!(run.stderr.contains("C16 fallback-enter"));
        }
        if mode.is_multiple_of(2) {
            assert!(run.stderr.contains("C16 incumbent seeded before launch:"));
        }
    }
    assert_eq!(src.as_deref(), Some(C16_SOURCE));
    assert_eq!(
        dst.as_deref(),
        if mode.is_multiple_of(2) {
            Some(C16_INCUMBENT)
        } else {
            None
        }
    );
    assert!(
        ready.is_none(),
        "readiness is pipe-only, never a routed marker"
    );
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"seed\n"
    );
    assert_eq!(
        std::fs::read_dir(&run.workspace).unwrap().count(),
        1,
        "host namespace unchanged"
    );
    assert_no_nfs_mount(&host, port, &[&run.workspace], "C16 after");
    scratch.close().unwrap();
    std::fs::write(evidence.join("result.txt"), format!("C16-{mode:02}: native passed; exact expected outcome: {diagnostic}; host unchanged; disposable host data removed; owned process cleanup passed\n")).unwrap();
}
#[test]
fn c16_01_e13_absent() {
    c16_case(1);
}
#[test]
fn c16_02_e13_incumbent() {
    c16_case(2);
}
#[test]
fn c16_03_noclobber_absent() {
    c16_case(3);
}
#[test]
fn c16_04_noclobber_incumbent() {
    c16_case(4);
}

#[test]
fn c16_05_written_file_drop_completes() {
    c16_case(5);
}

// slate-r10-deferred: additive leaves; shared launch/cleanup stays in slate_launch.
// Fix-phase items: C10-09 Refs #242; C10-12 Refs #135.
#[test]
fn slate_r10_deferred_07_independent_opens() {
    r10_deferred(7);
}
#[test]
fn slate_r10_deferred_08_cross_thread_close() {
    r10_deferred(8);
}
#[test]
fn slate_r10_deferred_11_fork_after_join() {
    r10_deferred(11);
}
#[test]
fn slate_r10_deferred_13_poll_helper_alive() {
    r10_deferred(13);
}
#[test]
fn slate_r10_deferred_16_concurrent_tokio() {
    r10_deferred(16);
}

fn r10_deferred(case: u8) {
    let Some(evidence) = slate_evidence() else {
        return;
    };
    let evidence = evidence.join(format!("C10-{case:02}-deferred"));
    std::fs::create_dir(&evidence).expect("fresh reading directory required");
    let scratch = tempfile::tempdir_in(&evidence).unwrap().keep();
    // Prebuilt fixtures keep compilation outside every measurement deadline.
    let key = if case == 16 {
        "UMBRA_R10_TOKIO_PATH"
    } else {
        "UMBRA_R10_DEFERRED_PATH"
    };
    let program = PathBuf::from(std::env::var_os(key).expect("prebuilt fixture path required"));
    assert!(program.is_file());
    let seed: &[u8] = if case == 7 { b"......" } else { b"ABCDEF" };
    let expected: Vec<(&str, &[u8])> = match case {
        7 => vec![("seed.txt", b"BA....")],
        8 => vec![("out.txt", b"FRESH")],
        11 => vec![("out.txt", b"CHILD")],
        13 => vec![],
        16 => vec![("a.txt", b"TASK-A"), ("b.txt", b"TASK-B")],
        _ => unreachable!(),
    };
    let arguments = |cmd: &mut Command, root: &Path| {
        if case == 16 {
            cmd.arg("c10-16")
                .arg(root.join("seed.txt"))
                .arg(root)
                .arg(root.join("unused-record"));
        } else {
            cmd.arg(case.to_string())
                .arg(root.join("seed.txt"))
                .arg(root.join("out.txt"));
        }
    };
    let native = scratch.as_path().join("native");
    std::fs::create_dir(&native).unwrap();
    std::fs::write(native.join("seed.txt"), seed).unwrap();
    let watch = SlateWatch::new(scratch.as_path(), &evidence.join("native"), false);
    let mut command = Command::new(&program);
    arguments(&mut command, &native);
    let (output, timed_out) = slate_launch(
        &mut command,
        &evidence.join("native"),
        std::time::Duration::from_secs(60),
        Some(&watch),
    );
    assert!(
        !timed_out && output.status.success(),
        "native prerequisite failed"
    );
    r10_deferred_records(case, &output.stderr);
    for (name, bytes) in &expected {
        assert_eq!(std::fs::read(native.join(name)).unwrap(), *bytes);
    }
    if case != 7 {
        assert_eq!(std::fs::read(native.join("seed.txt")).unwrap(), seed);
    }
    slate_finish_cleanup();
    let (host, port) = fixture().expect("live Ganesha required");
    let workspace = scratch.as_path().join("workspace");
    let state = scratch.as_path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), seed).unwrap();
    let registry = registry(scratch.as_path(), &host, port);
    assert_no_nfs_mount(&host, port, &[&workspace], "r10-deferred before");
    let mut command = Command::new(binaries().join("umbra"));
    command
        .args(["run", "--registry"])
        .arg(&registry)
        .arg("--workspace")
        .arg(&workspace)
        .arg("--state-dir")
        .arg(&state)
        .args(["--experimental", "--"])
        .arg(&program);
    arguments(&mut command, &workspace);
    let watch = SlateWatch::new(scratch.as_path(), &evidence.join("routed"), false);
    let (output, timed_out) = slate_launch(
        &mut command,
        &evidence.join("routed"),
        std::time::Duration::from_secs(60),
        Some(&watch),
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    let id = stderr
        .lines()
        .find_map(|l| {
            l.strip_prefix("umbra: run ")
                .and_then(|s| s.strip_suffix(" prepared"))
        })
        .expect("prepared run");
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: output.status.code(),
        stderr,
        destination: workspace.join("out.txt"),
        state,
        workspace,
        registry,
    };
    // Retain independent object evidence before asserting the terminal reading.
    let mut observed = std::collections::BTreeMap::new();
    for (name, _) in &expected {
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = name.as_bytes().to_vec();
        observed.insert(*name, read_whole_object_through_client(&host, port, &path));
    }
    std::fs::write(
        evidence.join("objects.json"),
        serde_json::to_vec_pretty(&observed).unwrap(),
    )
    .unwrap();
    std::fs::write(evidence.join("run-id.txt"), run.run_id.0.to_string()).unwrap();
    assert!(!timed_out, "routed deadline");
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert_eq!(run.child_exit(), 0);
    r10_deferred_records(case, run.stderr.as_bytes());
    for (name, bytes) in &expected {
        assert_eq!(observed[name].as_deref(), Some(*bytes), "NFS {name}");
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = name.as_bytes().to_vec();
        assert_eq!(
            stored_size_through_client(&host, port, &path),
            Some(bytes.len() as u64)
        );
    }
    let mut expected_names: Vec<_> = expected
        .iter()
        .map(|(name, _)| name.as_bytes().to_vec())
        .collect();
    expected_names.sort();
    assert_eq!(r10_shadow_names(&host, port, &run), expected_names);
    assert!(journal_records_completion(&run));
    let reopened = slate_bounded(
        Command::new(binaries().join("umbra"))
            .args(["resume", "--registry"])
            .arg(&run.registry)
            .arg("--workspace")
            .arg(&run.workspace)
            .arg("--state-dir")
            .arg(&run.state)
            .arg(run.run_id.0.to_string()),
        &evidence.join("reopen"),
    );
    assert!(reopened.status.success());
    assert!(String::from_utf8_lossy(&reopened.stderr).contains("requires no reconciliation"));
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert_eq!(std::fs::read(run.workspace.join("seed.txt")).unwrap(), seed);
    assert_no_nfs_mount(&host, port, &[&run.workspace], "r10-deferred after");
    slate_finish_cleanup();
    std::fs::write(evidence.join("result.txt"), "supported-and-correct: native and routed semantics; independent NFS bytes/lengths; host pristine; journal complete; writer authority reacquired; cleanup qualified\n").unwrap();
}

fn r10_deferred_records(case: u8, bytes: &[u8]) {
    let text = std::str::from_utf8(bytes).unwrap();
    assert!(
        text.lines().any(|s| s == format!("complete case={case}")),
        "{text}"
    );
    if matches!(case, 7 | 8 | 11 | 13) {
        let main = slate_field(text, "case=", "main_tid");
        let helper = slate_field(text, "helper-ready", "tid");
        assert_ne!(main, helper);
        if case == 7 {
            let opens: Vec<_> = text.lines().filter(|s| s.starts_with("open ")).collect();
            assert_eq!(opens.len(), 2);
            assert_ne!(
                slate_field(opens[0], "open", "fd"),
                slate_field(opens[1], "open", "fd")
            );
            assert_eq!(slate_field(opens[0], "open", "tid"), main);
            assert_eq!(slate_field(opens[1], "open", "tid"), helper);
            assert!(text
                .lines()
                .any(|s| s.starts_with("write ") && s.contains(&format!("tid={main} "))));
            assert!(text
                .lines()
                .any(|s| s.starts_with("write ") && s.contains(&format!("tid={helper} "))));
        }
        if case == 8 {
            assert_eq!(slate_field(text, "close ", "tid"), helper);
            assert_eq!(slate_field(text, "stale-read", "tid"), main);
        }
    }
    if case == 13 {
        let ready = slate_field(text, "c10-13 ready", "child");
        assert_eq!(slate_field(text, "c10-13 poll", "child"), ready);
        assert_eq!(slate_field(text, "c10-13 poll", "result"), "0");
        assert_eq!(slate_field(text, "c10-13 poll", "status"), "1515870810");
        assert_eq!(slate_field(text, "reap", "child"), ready);
        assert_eq!(slate_field(text, "reap", "result"), ready);
        assert_eq!(slate_field(text, "reap", "status"), "0");
        assert_eq!(slate_field(text, "c10-13 pre-poll", "parked"), "1");
        assert_eq!(slate_field(text, "c10-13 pre-poll", "leaving"), "0");
        assert_eq!(slate_field(text, "c10-13 pre-poll", "phase"), "1");
        assert_eq!(
            slate_field(text, "c10-13 pre-poll", "helper_tid"),
            slate_field(text, "helper-ready", "tid")
        );
        assert_eq!(
            slate_field(text, "c10-13 release", "caller_tid"),
            slate_field(text, "case=", "main_tid")
        );
        assert_eq!(text.matches("c10-13 child-post-release=CHILD-G").count(), 1);
        let mut cursor = 0;
        for marker in [
            "c10-13 ready",
            "helper-ready",
            "c10-13 pre-poll",
            "c10-13 poll",
            "helper-leaving",
            "c10-13 helper-joined",
            "c10-13 release=G",
            "c10-13 child-post-release=CHILD-G",
            "reap ",
        ] {
            cursor += text[cursor..].find(marker).expect(marker) + marker.len();
        }
    } else if case == 11 {
        assert_eq!(
            slate_field(text, "reap", "child"),
            slate_field(text, "reap", "result")
        );
        assert_eq!(slate_field(text, "reap", "status"), "0");
        assert!(text.find("helper-joined").unwrap() < text.find("reap ").unwrap());
    } else if case == 8 {
        assert_eq!(slate_field(text, "stale-read", "result"), "-1");
        assert_eq!(slate_field(text, "stale-read", "errno"), "9");
        assert!(text.contains("reuse old="));
    } else if case == 16 {
        for marker in [
            "workers_ready=2",
            "workers_still_alive=2",
            "task=a.txt write=Ok(())",
            "task=b.txt write=Ok(())",
            "owner_joined=1",
        ] {
            assert!(text.contains(marker), "{text}");
        }
        assert_eq!(text.lines().filter(|l| *l == "join=Ok").count(), 2);
    }
}

// A read-only workload need not materialize its logical workspace in the shadow.
// Only explicit NOENT below the existing run root means absent; transport errors fail.
fn r10_shadow_names(host: &str, port: u16, run: &Run) -> Vec<Vec<u8>> {
    let mut config = RawTransportConfig::loopback(port);
    config.host = host.to_owned();
    let deadline = Deadline { millis: 5000 };
    let mut transport = LibnfsRawTransport::connect(config).unwrap();
    let mut handle = transport.root_filehandle(deadline).unwrap();
    let mut path = shadow_path(run);
    path.pop();
    for (index, part) in path.into_iter().enumerate() {
        match transport.lookup(
            &handle,
            &ComponentName::new(part).unwrap(),
            AttrMask::STAT,
            deadline,
        ) {
            Ok((next, _)) => handle = next,
            Err(e) if r10_absent_workspace(index, e.status().map(|s| s.0)) => return Vec::new(),
            Err(e) => panic!("shadow namespace inspection failed: {e:?}"),
        }
    }
    c13_shadow_names(host, port, run)
}

fn r10_absent_workspace(index: usize, status: Option<u32>) -> bool {
    index >= 4 && status == Some(2)
}

#[test]
fn slate_r10_deferred_retained_poll_evidence() {
    // Original run exited successfully, then the old namespace census failed on
    // NOENT. Replay its protocol evidence without relabeling that run qualified.
    for bytes in [
        include_bytes!(
            "../../../experiments/fixtures/umbra-slate-r10-deferred-readings/c10-13-native.stderr"
        )
        .as_slice(),
        include_bytes!(
            "../../../experiments/fixtures/umbra-slate-r10-deferred-readings/c10-13-routed.stderr"
        )
        .as_slice(),
    ] {
        r10_deferred_records(13, bytes);
        let text = std::str::from_utf8(bytes).unwrap();
        for bad in [
            text.replace("status=1515870810", "status=0"),
            text.replace("parked=1", "parked=0"),
            text.replace("child-post-release=CHILD-G", "child-post-release=WRONG"),
        ] {
            assert!(std::panic::catch_unwind(|| r10_deferred_records(13, bad.as_bytes())).is_err());
        }
    }
    assert!(r10_absent_workspace(4, Some(2)));
    assert!(
        !r10_absent_workspace(3, Some(2)),
        "missing run root is an error"
    );
    assert!(
        !r10_absent_workspace(4, None),
        "transport failure is not absence"
    );
    assert!(
        !r10_absent_workspace(4, Some(13)),
        "permission refusal is not absence"
    );
}

// fix-227: public fcntl queries, with a native control before each routed case.
fn fix_227_fdflags(mode: &str) {
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else { return };
    let evidence = root.join(format!("fix-227-{mode}"));
    std::fs::create_dir(&evidence).expect("fresh reading");
    let scratch = tempfile::tempdir().unwrap();
    let program = fixture_binary(
        scratch.path(),
        "umbra-fix-227-fdflags",
        "UMBRA_FIX_227_FDFLAGS_PATH",
    );
    std::fs::write(
        evidence.join("fixture.sha256"),
        r14_sha256(&std::fs::read(&program).unwrap()),
    )
    .unwrap();
    let native_file = scratch.path().join("native-file");
    let (native, timeout) = slate_launch(
        Command::new(&program).arg(mode).arg(&native_file),
        &evidence.join("native"),
        std::time::Duration::from_secs(30),
        None,
    );
    slate_finish_cleanup();
    assert!(!timeout);
    assert!(
        native.status.success(),
        "native status={} stderr={}",
        native.status,
        String::from_utf8_lossy(&native.stderr)
    );
    let native_text = std::fs::read_to_string(scratch.path().join("native-file.records")).unwrap();
    let expected = match mode {
        "fork" => "fork child=0 parent-cloexec=1 parent-live=0 bytes=ABCDE\n",
        "exec" => "exec child=0 parent-cloexec=1 parent-live=0 bytes=ABCDE\n",
        "thread" => "thread-live result=1 errno=0\nthread-closed result=-1 errno=9\n",
        "flags" => "cloexec result=1 errno=0\ninherited result=0 errno=0\n",
        "closed" => "closed result=-1 errno=9\nunissued result=-1 errno=9\n",
        "close" => {
            "close result=0 errno=0\ndouble-close result=-1 errno=9\nreuse-plain equal=1\nclose-nocancel result=0 errno=0\ndouble-nocancel result=-1 errno=9\nreuse-nocancel equal=1\n"
        }
        "refusals" => {
            for name in ["getfl", "setfd", "dupfd", "dupfd-cloexec"] {
                assert_ne!(slate_field(&native_text, name, "result"), "-1");
                assert_eq!(slate_field(&native_text, name, "errno"), "0");
            }
            "getfl result=-1 errno=9\nsetfd result=-1 errno=9\ndupfd result=-1 errno=9\ndupfd-cloexec result=-1 errno=9\n"
        }
        _ => panic!("unknown descriptor case"),
    };
    if mode != "refusals" {
        assert_eq!(native_text, expected);
    }
    if mode == "fork" || mode == "exec" {
        assert_eq!(std::fs::read(&native_file).unwrap(), b"ABCDE");
    }
    let workspace = scratch.path().join("workspace");
    let state = scratch.path().join("state");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&state).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    std::fs::write(workspace.join("seed.txt"), b"seed\n").unwrap();
    let registry = registry(scratch.path(), &host, port);
    assert_no_nfs_mount(&host, port, &[&workspace], "fix-227 before");
    let (out, timeout) = slate_launch(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&registry)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(&state)
            .args(["--experimental", "--"])
            .arg(&program)
            .arg(mode)
            .arg(workspace.join("file")),
        &evidence.join("routed"),
        std::time::Duration::from_secs(30),
        None,
    );
    slate_finish_cleanup();
    assert!(!timeout);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let id = stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("umbra: run ")
                .and_then(|s| s.strip_suffix(" prepared"))
        })
        .expect("prepared run");
    let run = Run {
        run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
        status: out.status.code(),
        stderr,
        destination: workspace.join("file"),
        workspace,
        state,
        registry,
    };
    let object = read_whole_object_through_client(&host, port, &shadow_path(&run));
    std::fs::write(
        evidence.join("observed.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"status": run.status, "object": object}))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        object.as_deref(),
        Some(if mode == "fork" || mode == "exec" {
            b"ABCDE".as_slice()
        } else {
            b"".as_slice()
        })
    );
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert!(run.stderr.contains("finished: Some(Code(0))"));
    assert!(journal_records_completion(&run));
    let mut record_path = shadow_path(&run);
    *record_path.last_mut().unwrap() = b"file.records".to_vec();
    let records =
        read_whole_object_through_client(&host, port, &record_path).expect("routed records");
    std::fs::write(evidence.join("routed-records.txt"), &records).unwrap();
    assert_eq!(String::from_utf8_lossy(&records), expected);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"seed\n"
    );
    assert_eq!(std::fs::read_dir(&run.workspace).unwrap().count(), 1);
    assert_no_nfs_mount(&host, port, &[&run.workspace], "fix-227 after");
}
#[test]
fn fix_227_descriptor_flags() {
    fix_227_fdflags("flags");
}
#[test]
fn fix_227_closed_and_unissued_descriptors() {
    fix_227_fdflags("closed");
}
#[test]
fn fix_227_other_fcntl_commands_remain_refused() {
    fix_227_fdflags("refusals");
}
#[test]
fn fix_227_close_and_number_reuse() {
    fix_227_fdflags("close");
}

#[test]
fn fix_227_fork_flags_and_io() {
    fix_227_fdflags("fork");
}
#[test]
fn fix_227_exec_sweep_and_io() {
    fix_227_fdflags("exec");
}
#[test]
fn fix_227_ordered_cross_thread_close() {
    fix_227_fdflags("thread");
}
#[test]
fn fix_227_native_fcntl_abi_and_cost() {
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else { return };
    let Some(interposer) = input("UMBRA_FIX_227_INTERPOSER_PATH") else {
        return;
    };
    let evidence = root.join("fix-227-native-abi");
    std::fs::create_dir(&evidence).expect("fresh reading");
    let scratch = tempfile::tempdir().unwrap();
    let scratch_path = scratch.path().canonicalize().unwrap();
    let program = fixture_binary(
        &scratch_path,
        "umbra-fix-227-native-fcntl",
        "UMBRA_FIX_227_NATIVE_PATH",
    );
    let host_file = scratch_path.join("host-file");
    std::fs::write(&host_file, b"native ABI control\n").unwrap();
    std::fs::write(
        evidence.join("fixture.sha256"),
        r14_sha256(&std::fs::read(&program).unwrap()),
    )
    .unwrap();
    std::fs::write(
        evidence.join("interposer.sha256"),
        r14_sha256(&std::fs::read(&interposer).unwrap()),
    )
    .unwrap();
    let mut oracle = None;
    for mode in ["native", "inactive", "routed", "rewrite"] {
        let mode_root = scratch_path.join(mode);
        std::fs::create_dir(&mode_root).unwrap();
        let workspace = mode_root.join("workspace");
        let state = mode_root.join("state");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&state).unwrap();
        let destination = workspace.join("records");
        let registry_path = registry(&mode_root, &host, port);
        let store = mode_root.join("store");
        if mode == "rewrite" {
            std::fs::create_dir(&store).unwrap();
            fix_227_rewrite_registry(&registry_path, &store);
        }
        let mut command = if mode == "native" || mode == "inactive" {
            let mut c = Command::new(&program);
            if mode == "inactive" {
                c.env("DYLD_INSERT_LIBRARIES", &interposer);
            }
            c
        } else {
            let mut c = Command::new(binaries().join("umbra"));
            c.args(["run", "--registry"])
                .arg(&registry_path)
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(&state)
                .arg("--experimental");
            if mode == "rewrite" {
                c.arg("--local-dev");
            }
            c.arg("--").arg(&program);
            c
        };
        command.arg(&host_file).arg(&destination);
        let (out, timeout) = slate_launch(
            &mut command,
            &evidence.join(mode),
            std::time::Duration::from_secs(60),
            None,
        );
        slate_finish_cleanup();
        assert!(!timeout, "{mode} timed out");
        assert!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = if mode == "native" || mode == "inactive" {
            std::fs::read_to_string(&destination).unwrap()
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(stderr.contains("finished: Some(Code(0))"));
            let id = stderr
                .lines()
                .find_map(|l| {
                    l.strip_prefix("umbra: run ")
                        .and_then(|v| v.strip_suffix(" prepared"))
                })
                .unwrap();
            let run = Run {
                run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
                status: out.status.code(),
                stderr,
                destination,
                workspace: workspace.clone(),
                state,
                registry: registry_path,
            };
            assert!(!run.destination.exists(), "host workspace unchanged");
            if mode == "routed" {
                assert!(journal_records_completion(&run));
                String::from_utf8(
                    read_whole_object_through_client(&host, port, &shadow_path(&run)).unwrap(),
                )
                .unwrap()
            } else {
                let file = store
                    .join(run.run_id.0.to_string())
                    .join("root")
                    .join(run.destination.strip_prefix("/").unwrap());
                std::fs::read_to_string(file).unwrap()
            }
        };
        std::fs::write(evidence.join(format!("{mode}.records")), &text).unwrap();
        if mode == "native" {
            for name in [
                "getfd",
                "getfl",
                "setfd-clear",
                "getfd-clear",
                "setfd-set",
                "getfd-set",
                "setfl",
                "getfl-nonblock",
                "dupfd",
                "getpath",
                "setlk",
                "unlock",
            ] {
                assert_ne!(slate_field(&text, name, "result"), "-1");
                assert_eq!(slate_field(&text, name, "errno"), "0");
            }
            assert_eq!(slate_field(&text, "unknown", "result"), "-1");
        }
        let abi: Vec<_> = text
            .lines()
            .filter(|l| !l.starts_with("cost "))
            .map(str::to_owned)
            .collect();
        if let Some(expected) = &oracle {
            assert_eq!(&abi, expected, "{mode} ABI mismatch");
        } else {
            oracle = Some(abi);
        }
        for name in ["getfd", "fstat"] {
            let prefix = format!("cost {name} ");
            assert_eq!(slate_field(&text, &prefix, "calls"), "16");
            let ns: u64 = slate_field(&text, &prefix, "elapsed_ns").parse().unwrap();
            eprintln!(
                "fix-227 cost mode={mode} op={name} calls=16 elapsed_ns={ns} ns_per_call={}",
                ns as f64 / 16.0
            );
        }
    }
    assert_eq!(std::fs::read(&host_file).unwrap(), b"native ABI control\n");
}

fn fix_227_rewrite_registry(registry_path: &Path, store: &Path) {
    let mut r: serde_json::Value =
        serde_json::from_slice(&std::fs::read(registry_path).unwrap()).unwrap();
    let mut local: serde_json::Value = serde_json::from_slice(
        &std::fs::read(repository().join("crates/umbra-storage-local/provider.json")).unwrap(),
    )
    .unwrap();
    local["executable"] = serde_json::json!(binaries()
        .join("umbra-storage-local")
        .as_os_str()
        .as_bytes());
    local["capabilities"] =
        serde_json::json!(["local-development-v1", "experimental-open-rewrite-v1"]);
    local["options"] = serde_json::json!(umbra_core::provider::encode(
        &umbra_core::BytePath::new(store.as_os_str().as_bytes().to_vec()).unwrap()
    )
    .unwrap());
    r["providers"]["storage"] = local;
    std::fs::write(registry_path, serde_json::to_vec(&r).unwrap()).unwrap();
}

// Behaviour only: generic thread-state gating does NOT prove a kernel wait.
#[test]
fn fix_227_sibling_progress_without_kernel_wait_proof() {
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else { return };
    let evidence = root.join("fix-227-lock-progress");
    std::fs::create_dir(&evidence).expect("fresh reading");
    let scratch = tempfile::tempdir().unwrap();
    let scratch_path = scratch.path().canonicalize().unwrap();
    let program = fixture_binary(
        &scratch_path,
        "umbra-fix-227-lock-progress",
        "UMBRA_FIX_227_LOCK_PATH",
    );
    std::fs::write(
        evidence.join("fixture.sha256"),
        r14_sha256(&std::fs::read(&program).unwrap()),
    )
    .unwrap();
    for mode in ["native", "routed", "rewrite"] {
        let mode_root = scratch_path.join(mode);
        std::fs::create_dir(&mode_root).unwrap();
        let workspace = mode_root.join("workspace");
        let state = mode_root.join("state");
        let store = mode_root.join("store");
        for dir in [&workspace, &state, &store] {
            std::fs::create_dir(dir).unwrap();
        }
        let lock = mode_root.join("lock");
        std::fs::write(&lock, b"lock\n").unwrap();
        let locator = mode_root.join("locator");
        let registry_path = registry(&mode_root, &host, port);
        if mode == "rewrite" {
            fix_227_rewrite_registry(&registry_path, &store);
        }
        let search = if mode == "routed" {
            state.clone()
        } else {
            store.clone()
        };
        let helper_program = program.clone();
        let helper_evidence = evidence.join(format!("{mode}-helper"));
        let helper_locator = locator.clone();
        let helper_lock = lock.clone();
        let native_shared = mode_root.join("native-shared");
        let helper = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut shared = if mode == "native" {
                native_shared.clone()
            } else {
                loop {
                    let candidates: Vec<_> = std::fs::read_dir(&search)
                        .unwrap()
                        .map(|e| e.unwrap().path())
                        .filter(|p| p.is_dir())
                        .map(|p| p.join(if mode == "routed" { "host" } else { "root" }))
                        .filter(|p| p.is_dir())
                        .collect();
                    if candidates.len() == 1 {
                        break candidates[0].join("ft4-shared");
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "run write allowance not created"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            };
            let rewrite_root = if mode == "rewrite" {
                let root = shared.parent().unwrap().to_owned();
                shared = native_shared;
                Some(root)
            } else {
                None
            };
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&shared)
                .unwrap();
            file.set_len(4096).unwrap();
            drop(file);
            let pending = helper_locator.with_extension("pending");
            std::fs::write(&pending, shared.as_os_str().as_bytes()).unwrap();
            std::fs::rename(pending, &helper_locator).unwrap();
            if let Some(root) = rewrite_root {
                // Initializers are traced in rewrite mode. Wait for the copy-up
                // and map the same physical object the target will mmap.
                shared = root.join(shared.strip_prefix("/").unwrap());
                while !std::fs::metadata(&shared).is_ok_and(|metadata| metadata.len() >= 4096) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "shared mapping copy-up did not reach 4096 bytes"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            let (out, timeout) = slate_launch(
                Command::new(helper_program)
                    .arg("helper")
                    .arg(&shared)
                    .arg(helper_lock)
                    .arg("unused"),
                &helper_evidence,
                std::time::Duration::from_secs(35),
                None,
            );
            slate_finish_cleanup();
            (out, timeout)
        });
        let destination = workspace.join("records");
        let mut command = if mode == "native" {
            Command::new(&program)
        } else {
            let mut c = Command::new(binaries().join("umbra"));
            c.args(["run", "--registry"])
                .arg(&registry_path)
                .arg("--workspace")
                .arg(&workspace)
                .arg("--state-dir")
                .arg(&state)
                .arg("--experimental");
            if mode == "rewrite" {
                c.arg("--local-dev");
            }
            c.arg("--").arg(&program);
            c
        };
        command
            .arg("target")
            .arg(&locator)
            .arg(&lock)
            .arg(&destination);
        let (out, timeout) = slate_launch(
            &mut command,
            &evidence.join(mode),
            std::time::Duration::from_secs(20),
            None,
        );
        slate_finish_cleanup();
        let (helper_out, helper_timeout) = helper.join().expect("helper setup thread");
        assert!(!timeout && !helper_timeout, "{mode} watchdog");
        assert!(
            helper_out.status.success(),
            "helper: {}",
            String::from_utf8_lossy(&helper_out.stderr)
        );
        assert!(
            out.status.success(),
            "target: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let bytes = if mode == "native" {
            std::fs::read(&destination).unwrap()
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert!(stderr.contains("finished: Some(Code(0))"));
            let id = stderr
                .lines()
                .find_map(|l| {
                    l.strip_prefix("umbra: run ")
                        .and_then(|v| v.strip_suffix(" prepared"))
                })
                .unwrap();
            let run = Run {
                run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
                status: out.status.code(),
                stderr,
                destination,
                workspace,
                state,
                registry: registry_path,
            };
            assert!(!run.destination.exists());
            if mode == "routed" {
                assert!(journal_records_completion(&run));
                read_whole_object_through_client(&host, port, &shadow_path(&run)).unwrap()
            } else {
                std::fs::read(
                    store
                        .join(run.run_id.0.to_string())
                        .join("root")
                        .join(run.destination.strip_prefix("/").unwrap()),
                )
                .unwrap()
            }
        };
        std::fs::write(evidence.join(format!("{mode}.records")), &bytes).unwrap();
        assert_eq!(
            bytes,
            b"NOT_KERNEL_WAIT_PROOF sibling=1 request=1 released=1 result=0 joined=2\n"
        );
        assert_eq!(std::fs::read(lock).unwrap(), b"lock\n");
    }
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_deadline() {
    fix_243_fault_reading("fix-243-policy-deadline", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_271_shutdown_journal_and_inheritance() {
    let Some(mut spawn) = slate_spawn("fix-271-shutdown-journal-and-inheritance") else {
        return;
    };
    let mode = "c11-02-attributes";
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(
        native.status.success(),
        "{}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(std::fs::read(root.join("child.txt")).unwrap(), b"CHILD");
    spawn
        .provider_environment
        .push(("UMBRA_FIX_271_MISSING_FINAL".into(), "1".into()));
    let routed = slate_spawn_routed(&spawn, mode, &["child.txt", "parent.txt"]);
    let completed = journal_records_completion(&routed.run);
    // Finish the existing ownership census before asserting the new verdict,
    // preserving evidence even on the expected failing-first reading.
    slate_spawn_finish_reopen(&spawn, &routed, true);
    slate_finish_cleanup();
    assert!(
        routed
            .run
            .stderr
            .contains("injected unconfirmed provider closure"),
        "the closure fault must actually run: {}",
        routed.run.stderr
    );
    assert!(
        !completed,
        "unconfirmed shutdown persisted successful completion"
    );
    assert_ne!(routed.run.status, Some(0), "unconfirmed shutdown succeeded");
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_session_drop() {
    fix_243_fault_reading(
        "fix-243-policy-session-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_backend_drop() {
    fix_243_fault_reading(
        "fix-243-policy-backend-drop",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_policy_terminate() {
    fix_243_fault_reading("fix-243-policy-terminate", "c11-02-attributes", false, b'E');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_guardian_provider_loss() {
    fix_243_fault_reading("fix-243-guardian-loss", "c11-02-attributes", false, b'P');
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_guardian_unregistered() {
    fix_243_fault_reading(
        "fix-243-guardian-unregistered",
        "c11-02-attributes",
        false,
        b'E',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_guardian_copyout_failure_loss() {
    fix_243_fault_reading(
        "fix-243-guardian-copyout-failure-loss",
        "c11-02-attributes",
        false,
        b'P',
    );
}

#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn fix_243_guardian_free_failure_loss() {
    fix_243_fault_reading(
        "fix-243-guardian-free-failure-loss",
        "c11-02-attributes",
        false,
        b'P',
    );
}

// #262: a healthy quiet tracee must outlive the registry request deadline.
fn fix_262_sleep(seconds: &str, renewal: bool) {
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else { return };
    let evidence = root.join(if renewal {
        "fix-262-routed-renewal"
    } else {
        "fix-262-routed-sleep"
    });
    std::fs::create_dir(&evidence).unwrap();
    let (native, timeout) = slate_launch(
        Command::new("/bin/sleep").arg(seconds),
        &evidence.join("native"),
        std::time::Duration::from_secs(25),
        None,
    );
    assert!(
        !timeout && native.status.success(),
        "native sleep: {}",
        native.status
    );
    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let path = registry(scratch.path(), &host, port);
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["timeout_ms"] = serde_json::json!(5000);
    config["providers"]["platform"]["options"] =
        serde_json::json!(serde_json::to_vec(&serde_json::json!({"timeout_ms":60000})).unwrap());
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert_no_nfs_mount(&host, port, &[&workspace], "fix-262 before");
    let (out, timeout) = slate_launch(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&path)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(scratch.path().join("state"))
            .args(["--experimental", "--", "/bin/sleep", seconds]),
        &evidence.join("routed"),
        std::time::Duration::from_secs(28),
        None,
    );
    slate_finish_cleanup();
    assert!(!timeout, "routed sleep exceeded harness bound");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    if renewal {
        assert!(
            stderr.contains("umbra-probe: writer-renewed"),
            "successful renewal observation required: {stderr}"
        );
    }
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
}

#[test]
fn fix_262_routed_sleep() {
    fix_262_sleep("8", false);
}

#[test]
fn fix_262_routed_idle_renewal() {
    fix_262_sleep("17", true);
}

#[test]
fn fix_264_default_idle_survives() {
    let seconds = "35";
    let Some((host, port)) = fixture() else {
        return;
    };
    let Some(root) = slate_evidence() else { return };
    let evidence = root.join("fix-264-default-idle");
    std::fs::create_dir(&evidence).unwrap();
    let (native, timeout) = slate_launch(
        Command::new("/bin/sleep").arg(seconds),
        &evidence.join("native"),
        std::time::Duration::from_secs(40),
        None,
    );
    assert!(
        !timeout && native.status.success(),
        "native sleep: {}",
        native.status
    );
    let scratch = tempfile::tempdir().unwrap();
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let workspace = workspace.canonicalize().unwrap();
    let path = registry(scratch.path(), &host, port);
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["timeout_ms"] = serde_json::json!(5000);
    config["providers"]["platform"]["options"] =
        serde_json::json!(serde_json::to_vec(&serde_json::json!({})).unwrap());
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    assert_no_nfs_mount(&host, port, &[&workspace], "fix-264 before");
    let (out, timeout) = slate_launch(
        Command::new(binaries().join("umbra"))
            .args(["run", "--registry"])
            .arg(&path)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--state-dir")
            .arg(scratch.path().join("state"))
            .args(["--experimental", "--", "/bin/sleep", seconds]),
        &evidence.join("routed"),
        std::time::Duration::from_secs(45),
        None,
    );
    slate_finish_cleanup();
    assert!(!timeout, "routed sleep exceeded harness bound");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("Some(Code(0))"), "{stderr}");
}

// Bind an actual terminal debugger packet to the fixture's descendant PID.
// Neither a done marker nor journal completion establishes this exit status.
fn fix_274_descendant_packets(stderr: &str, identity: &[u8]) -> Vec<String> {
    // The identity is a separately read-back fixture object, never a line in
    // stderr shared by independently writing tracees and the provider.
    let text = std::str::from_utf8(identity).expect("descendant identity is UTF-8");
    let pid: u32 = text
        .strip_suffix('\n')
        .expect("terminated descendant identity")
        .parse()
        .expect("one descendant PID");
    assert!(pid > 1);
    assert_eq!(
        identity,
        format!("{pid}\n").as_bytes(),
        "canonical descendant identity"
    );
    let attach = format!("> vAttach;{pid:x}");
    let connections: Vec<_> = stderr
        .lines()
        .filter_map(|line| {
            let (id, body) = line.strip_prefix("RSP[")?.split_once("] ")?;
            (body == attach).then_some(id)
        })
        .collect();
    assert_eq!(
        connections.len(),
        1,
        "descendant must have one debugger connection"
    );
    let prefix = format!("RSP[{}] < ", connections[0]);
    let bytes: String = stderr
        .lines()
        .filter_map(|s| s.strip_prefix(&prefix))
        .collect();
    bytes
        .split('$')
        .skip(1)
        .filter_map(|packet| {
            let (body, _) = packet.split_once('#')?;
            Some(body.to_owned())
        })
        .collect()
}
fn fix_274_descendant_status(stderr: &str, identity: &[u8], expected: &str) {
    let packets = fix_274_descendant_packets(stderr, identity);
    let exits: Vec<_> = packets
        .iter()
        .filter(|s| s.starts_with('W') || s.starts_with('X'))
        .collect();
    assert_eq!(
        exits.len(),
        1,
        "missing or ambiguous descendant terminal packet: {exits:?}"
    );
    assert_eq!(&exits[0][..3], expected, "actual descendant status");
}

// #274: use the existing paired-run/cleanup instrument for retired slots.
fn fix_274_lifecycle(mode: &str) {
    let Some(mut spawn) = slate_spawn(&format!("fix-274-{mode}")) else {
        return;
    };
    spawn.program = fixture_binary(
        spawn.scratch.path(),
        "umbra-fix-274-lifecycle",
        "UMBRA_FIX_274_LIFECYCLE_PATH",
    );
    spawn.helper = spawn.program.canonicalize().unwrap();
    std::fs::write(
        spawn.evidence.join("fixture.sha256"),
        r14_sha256(&std::fs::read(&spawn.program).unwrap()),
    )
    .unwrap();
    let (bytes, record): (&[u8], &[u8]) = match mode {
        "sibling" => (b"ABCD", b"exec=17 sibling=23 bytes=ABCD\n"),
        "parent" => (b"ABC", b"parent=19 bytes=ABC\n"),
        _ => unreachable!(),
    };
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(
        native.status.success(),
        "native: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    assert_eq!(std::fs::read(root.join("file")).unwrap(), bytes);
    assert_eq!(std::fs::read(root.join("records")).unwrap(), record);
    spawn
        .provider_environment
        .push(("UMBRA_RSP_LOG".into(), "1".into()));
    let observed_mode = if mode.starts_with("parent") {
        format!("{mode}:routed")
    } else {
        mode.into()
    };
    let routed = slate_spawn_routed(
        &spawn,
        &observed_mode,
        &["file", "records", "ready", "done", "descendant.pid"],
    );

    assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
    if mode == "parent" {
        fix_274_descendant_status(
            &routed.run.stderr,
            routed
                .object("descendant.pid")
                .expect("descendant identity object"),
            "W00",
        );
    }
    assert_eq!(routed.object("file"), Some(bytes));
    assert_eq!(routed.object("records"), Some(record));
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}
#[test]
fn fix_274_live_sibling_inheritance() {
    fix_274_lifecycle("sibling");
}
#[test]
fn fix_274_parked_wait_parent_exit() {
    fix_274_lifecycle("parent");
}

// CR-4: a done marker must not disguise a later failing descendant exit.
#[test]
fn fix_274_descendant_exit_status_controls() {
    for (mode, status) in [("parent-nonzero", 7 << 8), ("parent-signal", 9)] {
        let Some(mut spawn) = slate_spawn(&format!("fix-274-{mode}")) else {
            return;
        };
        spawn.program = fixture_binary(
            spawn.scratch.path(),
            "umbra-fix-274-lifecycle",
            "UMBRA_FIX_274_LIFECYCLE_PATH",
        );
        spawn.helper = spawn.program.canonicalize().unwrap();
        let (root, native) = slate_spawn_native(&spawn, mode);
        assert_eq!(
            native.status.code(),
            Some(106),
            "{}",
            String::from_utf8_lossy(&native.stderr)
        );
        assert!(String::from_utf8_lossy(&native.stderr).contains(&format!("exit-status={status}")));
        assert!(!root.join("records").exists());
        spawn
            .provider_environment
            .push(("UMBRA_RSP_LOG".into(), "1".into()));
        let observed_mode = if mode.starts_with("parent") {
            format!("{mode}:routed")
        } else {
            mode.into()
        };
        let routed = slate_spawn_routed(
            &spawn,
            &observed_mode,
            &["file", "records", "ready", "done", "descendant.pid"],
        );

        if status == 9 {
            // Existing backend policy refuses the fatal signal stop before a
            // terminal exit packet. It must never be accepted as completion.
            assert_eq!(routed.run.status, Some(1), "{}", routed.run.stderr);
            assert!(routed.run.stderr.contains("fatal signal/exception: T09"));
            assert!(fix_274_descendant_packets(
                &routed.run.stderr,
                routed
                    .object("descendant.pid")
                    .expect("descendant identity object")
            )
            .iter()
            .any(|s| s.starts_with("T09")));
            assert!(!journal_records_completion(&routed.run));
        } else {
            assert_eq!(routed.run.status, Some(0), "{}", routed.run.stderr);
            fix_274_descendant_status(
                &routed.run.stderr,
                routed
                    .object("descendant.pid")
                    .expect("descendant identity object"),
                "W07",
            );
            assert_eq!(
                routed.object("records"),
                Some(b"parent=19 bytes=ABC\n".as_slice())
            );
        }
        assert!(
            std::panic::catch_unwind(|| fix_274_descendant_status(
                &routed.run.stderr,
                routed
                    .object("descendant.pid")
                    .expect("descendant identity object"),
                "W00"
            ))
            .is_err(),
            "a failing descendant must fail the normal lifecycle status oracle"
        );
        slate_spawn_finish(&spawn, &routed);
        slate_finish_cleanup();
    }
}

// Retained runner reading: tracee stderr split a concurrent RSP log line.
#[test]
fn fix_274_interleaved_identity_regression() {
    let stderr = std::env::var_os("UMBRA_FIX274_RETAINED_RSP")
        .map(|path| std::fs::read_to_string(path).unwrap())
        .unwrap_or_else(|| {
            "RSP[2] > vAttach;13b6d\nRSP[f274 descendant-pid=80749\n1] < $OK#00\nRSP[2] < $W07#00\n"
                .into()
        });
    fix_274_descendant_status(&stderr, b"80749\n", "W07");
}

#[test]
fn fix_274_identity_and_status_controls() {
    let log = "RSP[2] > vAttach;13b6d\nRSP[2] < $W07#00\n";
    for identity in [
        b"".as_slice(),
        b"80749",
        b"80749\n80749\n",
        b"garbage\n",
        b"80748\n",
    ] {
        assert!(
            std::panic::catch_unwind(|| fix_274_descendant_status(log, identity, "W07")).is_err()
        );
    }
    for invalid in [
        log.replace("vAttach;13b6d", "vAttach;13b6c"),
        format!("{log}RSP[2] > vAttach;13b6d\n"),
        log.replace("$W07#00", "$OK#00"),
        format!("{log}RSP[2] < $W07#00\n"),
        log.replace("$W07#00", "$W00#00"),
        log.replace("$W07#00", "$X09#00"),
    ] {
        assert!(std::panic::catch_unwind(|| fix_274_descendant_status(
            &invalid, b"80749\n", "W07"
        ))
        .is_err());
    }
    fix_274_descendant_status(log, b"80749\n", "W07");
    assert!(
        std::panic::catch_unwind(|| fix_274_descendant_status(log, b"80749\n", "W00")).is_err()
    );
}

// #196: each native/routed pair crosses a replay-capacity boundary. The
// existing slate harness retains both raw readings and proves writer release.
fn fix_196_writes(mode: &str, count: usize, size: usize, exits: usize) {
    fix_196_writes_for(mode, count, size, exits, std::time::Duration::from_secs(60));
}
fn fix_196_writes_for(
    mode: &str,
    count: usize,
    size: usize,
    exits: usize,
    timeout: std::time::Duration,
) {
    let Some(mut spawn) = slate_spawn(&format!("fix-196-{mode}")) else {
        return;
    };
    spawn.program = fixture_binary(
        spawn.scratch.path(),
        "umbra-fix-196-writes",
        "UMBRA_FIX_196_WRITES_PATH",
    )
    .canonicalize()
    .unwrap();
    spawn.helper = spawn.program.clone();
    let digest = Command::new("/usr/bin/shasum")
        .args(["-a", "256"])
        .arg(&spawn.program)
        .output()
        .unwrap();
    assert!(digest.status.success());
    std::fs::write(
        spawn.evidence.join("fix-196-fixture-hash.txt"),
        digest.stdout,
    )
    .unwrap();
    let mut expected = b"BEGIN\n".to_vec();
    for i in 0..count {
        // Each side of the transition writes its own 80-record sequence.
        let sequence = if matches!(mode, "fork" | "spawn" | "exec") {
            i % 80
        } else {
            i
        };
        expected.extend(std::iter::repeat_n(b'a' + (sequence % 26) as u8, size));
    }
    expected.extend_from_slice(b"END\n");
    let (root, native) = slate_spawn_native(&spawn, mode);
    assert!(native.status.success(), "native {mode}: {}", native.status);
    assert_eq!(
        std::fs::read(root.join("out.txt")).unwrap(),
        expected,
        "native bytes"
    );
    eprintln!(
        "fix-196-{mode}: native exact bytes={} exit=0",
        expected.len()
    );
    let started = std::time::Instant::now();
    let routed = slate_spawn_routed_for(&spawn, mode, &["out.txt"], timeout);
    let routed_elapsed = started.elapsed().as_secs_f64();
    let complete = routed.run.status == Some(0)
        && routed.run.stderr.contains(&format!(
            "finished: Some(Code(0)) after {exits} process exits"
        ));
    let intact = routed.object("out.txt") == Some(expected.as_slice());
    slate_record(
        &spawn,
        if complete && intact {
            "SUPPORTED-AND-CORRECT"
        } else {
            "NOT QUALIFIED"
        },
        serde_json::json!({"mode": mode, "expected_bytes": expected.len(),
            "routed_comparison_seconds": routed_elapsed, "writes": count,
            "actual_bytes": routed.object("out.txt").map(<[u8]>::len),
            "complete": complete, "intact": intact, "run_id": routed.run.run_id.0.to_string()}),
    );
    assert!(complete, "routed {mode}: {}", routed.run.stderr);
    assert!(intact, "routed {mode}: exact byte stream differs");
    assert!(journal_records_completion(&routed.run));
    slate_spawn_finish(&spawn, &routed);
    slate_finish_cleanup();
}

#[test]
fn fix_196_four_hundred_small_writes_complete() {
    fix_196_writes_for("many", 400, 6, 1, FOUR_HUNDRED_WRITES_EXECUTION_LIMIT);
}
#[test]
fn fix_196_cumulative_payload_exceeds_replay_budget() {
    fix_196_writes("payload", 8, 786432, 1);
}
#[test]
fn fix_196_fork_inherits_descriptor_across_retirement() {
    fix_196_writes("fork", 160, 6, 2);
}
#[test]
fn fix_196_spawn_inherits_descriptor_across_retirement() {
    fix_196_writes("spawn", 160, 6, 2);
}
#[test]
fn fix_196_exec_preserves_only_surviving_descriptors() {
    fix_196_writes("exec", 160, 6, 1);
}

fn assert_collision_history(run: &Run, suffix: &[u8]) {
    assert!(journal_records_completion(run));
    let (state, records) = journal_records(run);
    assert!(state.clean);
    let mut pending = std::collections::HashSet::new();
    let mut target_creates = 0;
    for r in &records {
        match &r.payload {
            JournalPayload::Prepare { intent } => {
                assert!(pending.insert(r.operation_id));
                if let umbra_core::JournalIntent::Create { path, .. } = intent {
                    if path.as_bytes().ends_with(suffix) {
                        target_creates += 1;
                    }
                }
                if let umbra_core::JournalIntent::CopyUp { path, .. } = intent {
                    assert!(
                        !path.as_bytes().ends_with(suffix),
                        "collision must not copy up"
                    );
                }
            }
            JournalPayload::Commit | JournalPayload::Abort { .. } => {
                assert!(pending.remove(&r.operation_id));
            }
            _ => {}
        }
    }
    assert_eq!(
        target_creates, 1,
        "only the successful first creation may be journaled"
    );
    assert!(pending.is_empty(), "dangling prepare");
    assert_eq!(
        journal_records(run).1,
        records,
        "reopen/replay changed records"
    );
}

#[test]
fn routed_readlink_file_answers_einval() {
    if declared_probe().is_some() {
        eprintln!("SKIP: UMBRA_MUTATION_PROBE names a mutated binary");
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let run = routed_metadata(scratch.path(), &host, port, "readlink-file");
    assert_readlink_answer_completed(&run, &host, port, "readlink-file");
}

fn writer_cases(name: &str, cases: &[&str]) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let mut bad = Vec::new();
    for &case in cases {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        let program = if case == "first" {
            rust_fixture_binary(&root, "umbra-writer-first", "UMBRA_WRITER_FIRST_PATH")
        } else {
            fixture_binary(&root, "umbra-writer", "UMBRA_WRITER_PATH")
        };
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let refusal = matches!(case, "blocking" | "flags" | "busy" | "dir");
        if !refusal && case != "unlink" {
            let seed = root.join("native-seed");
            std::fs::write(&seed, b"seed\n").unwrap();
            let (output, timeout) = c13_launch(
                Command::new(&program)
                    .arg(case)
                    .arg(seed)
                    .arg(&nonce)
                    .arg(root.join("native-out")),
                &root.join("native"),
                std::time::Duration::from_secs(30),
                None,
            );
            eprintln!(
                "routed: native {case}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!timeout);
            assert_eq!(output.status.code(), Some(0));
            slate_finish_cleanup();
        }
        let ws = root.join("workspace");
        std::fs::create_dir(&ws).unwrap();
        let seed = ws.join("seed.txt");
        std::fs::write(&seed, b"seed\n").unwrap();
        assert!(!ws.join("out.txt").try_exists().unwrap());
        let registry = registry(&root, &host, port);
        let state = root.join("state");
        std::fs::create_dir(&state).unwrap();
        let destination = ws.join("out.txt");
        let (output, timeout) = c13_launch(
            Command::new(binaries().join("umbra"))
                .args(["run", "--registry"])
                .arg(&registry)
                .arg("--workspace")
                .arg(&ws)
                .arg("--state-dir")
                .arg(&state)
                .args(["--experimental", "--"])
                .arg(program)
                .arg(case)
                .arg(&seed)
                .arg(&nonce)
                .arg(&destination),
            &root.join("routed"),
            std::time::Duration::from_secs(30),
            None,
        );
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        eprintln!("routed: observed {case}\n{stderr}");
        assert!(!timeout);
        let id = stderr
            .lines()
            .find_map(|l| l.strip_prefix("umbra: run ")?.strip_suffix(" prepared"))
            .unwrap();
        let run = Run {
            run_id: RunId(uuid::Uuid::parse_str(id).unwrap()),
            status: output.status.code(),
            stderr,
            destination,
            state,
            workspace: ws,
            registry,
        };
        slate_finish_cleanup();
        assert_eq!(std::fs::read(&seed).unwrap(), b"seed\n");
        assert!(!run.destination.try_exists().unwrap());
        assert_workspace_pristine(&run);
        assert_host_write_root_empty(&run);
        eprintln!("routed: {case} host out.txt absent before and after, seed intact, workspace pristine, write root empty");
        if refusal {
            if !run
                .stderr
                .contains(&format!("routed: mark=refusing {case}"))
                || !run.stderr.contains("UnsupportedCapability during flock")
                || run.stderr.contains("unexpected-return")
                || run.status != Some(1)
            {
                bad.push(case);
            }
        } else {
            if run.child_exit() != 0 || run.status != Some(0) {
                bad.push(case);
                continue;
            }
            if case == "first" {
                let bytes = read_through_client(&host, port, &shadow_path(&run)).unwrap();
                assert_eq!(bytes, nonce.as_bytes());
                eprintln!(
                    "routed: independent client read {nonce} in {} shadow",
                    run.run_id.0
                );
            }
        }
    }
    assert!(bad.is_empty(), "wrong lock answers {bad:?}");
    eprintln!("routed: {name} verified");
}
#[test]
fn routed_writer_first_try() {
    writer_cases("first_try", &["first"])
}
#[test]
fn routed_writer_alias_lifetime() {
    writer_cases("alias_lifetime", &["alias"])
}
#[test]
fn routed_writer_fork_lifetime() {
    writer_cases("fork_lifetime", &["fork"])
}
#[test]
fn routed_writer_modes() {
    writer_cases("modes", &["copyr", "copyw", "modes", "errors", "readonly"])
}
#[test]
fn routed_writer_refusal() {
    writer_cases("refusal", &["blocking", "flags", "busy", "dir"])
}

#[test]
fn routed_session_flag_alone() {
    routed_session_pair("alone");
}
#[test]
fn routed_session_caller_group() {
    routed_session_pair("own");
}
#[test]
fn routed_session_shell_pipes() {
    routed_session_pair("shape");
}
#[test]
fn routed_session_group_zero() {
    routed_session_pair("zero");
}
#[test]
fn routed_session_unavailable_group() {
    routed_session_pair("absent");
}

fn routed_session_count() {
    let z = Command::new("/bin/ps")
        .args(["-axo", "stat="])
        .output()
        .unwrap();
    assert!(z.status.success());
    println!(
        "routed: exited count {}",
        String::from_utf8_lossy(&z.stdout)
            .lines()
            .filter(|l| l.trim().starts_with('Z'))
            .count()
    );
}
fn routed_session_pair(mode: &str) {
    routed_session_count();
    let Some(mut sp) = slate_spawn(&format!("session-{mode}")) else {
        return;
    };
    let dir = sp.scratch.path().join("births");
    std::fs::create_dir(&dir).unwrap();
    sp.provider_environment.extend([
        ("UMBRA_GROUP_PHASE".into(), "normal".into()),
        ("UMBRA_GROUP_DIR".into(), dir.display().to_string()),
    ]);
    sp.provider_environment
        .push(("UMBRA_FIX_243_REGION_TRACE".into(), "1".into()));
    sp.helper = sp.program.canonicalize().unwrap();
    let (root, n) = slate_spawn_native(&sp, mode);
    let failed = matches!(mode, "zero" | "absent");
    let expected = if failed {
        "caller errno=1 EPERM"
    } else {
        "status=0"
    };
    let native = String::from_utf8_lossy(&n.stdout);
    println!("routed: native {native}");
    assert!(n.status.success() && native.contains(expected));
    assert_eq!(
        std::fs::read(root.join("session-out")).ok(),
        (!failed).then(|| b"X".to_vec())
    );
    let r = slate_spawn_routed(&sp, mode, &["session-out", "seed.txt"]);
    let got = String::from_utf8_lossy(&r.output.stdout);
    routed_session_count();
    println!("routed: caller {got}");
    for line in r
        .run
        .stderr
        .lines()
        .filter(|l| l.contains("spawn unsupported"))
    {
        println!("routed: {line}");
    }
    assert_eq!(
        std::fs::read(r.run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_eq!(
        std::fs::read_dir(r.run.workspace.join("target"))
            .unwrap()
            .count(),
        0
    );
    assert!(!r.run.workspace.join("session-out").exists());
    println!(
        "routed: pristine host; independent client {:?}",
        r.object("session-out")
    );
    slate_spawn_finish(&sp, &r);
    slate_finish_cleanup();
    assert!(!r.run.stderr.contains("spawn unsupported attribute SETSID"));
    assert_eq!(r.run.status, Some(0));
    if dir.join("observed").exists() {
        std::fs::copy(dir.join("observed"), sp.evidence.join("observed")).unwrap();
    }
    let ids: Vec<(i32, (u64, u64))> =
        serde_json::from_slice(&std::fs::read(dir.join("observed")).unwrap()).unwrap();
    assert_eq!(ids.len(), 1);
    assert!(!dir.join("handoff").exists());
    let (pid, start) = ids[0];
    assert!(slate_pidinfo_with_zombies(pid, true)
        .unwrap()
        .is_none_or(|p| p.start != start));
    println!("routed: stopped {ids:?}, no handoff");
    assert!(got.contains(expected));
    assert_eq!(r.object("seed.txt"), Some(b"vBCDEF".as_slice()));
    if failed {
        assert!(got.contains("ECHILD and later spawn ok"));
        // Only the lifecycle provider records releases of packed spawn backing.
        #[cfg(feature = "mutation-probe-spawn-lifecycle")]
        assert_eq!(
            r.run
                .stderr
                .lines()
                .filter(|l| l.starts_with("spawn-mapping ") && l.contains("\"absent\":true"))
                .count(),
            2
        );
    }
    assert_eq!(
        r.object("session-out"),
        (!failed).then_some(b"X".as_slice())
    );
    if !failed {
        assert!(
            got.contains("parent reopened X") && got.contains("child descriptors and write ok")
        );
    }
}
fn session_case(case: &str, point: &str) {
    routed_session_count();
    let phase = if point == "normal" {
        "normal"
    } else {
        "acquired"
    };
    let Some(mut sp) = slate_spawn(&format!("session-{case}-{phase}-{point}")) else {
        return;
    };
    let fenced = matches!(
        point,
        "missing"
            | "disagree"
            | "no-connection-missing"
            | "connected-missing"
            | "connected-disagree"
            | "sent-disagree"
            | "sent-lost-missing"
    );
    sp.helper = PathBuf::from("routed");
    let mode = if matches!(case, "force" | "branch" | "split") {
        "new"
    } else {
        case
    };
    let root = sp.scratch.path().join("native");
    std::fs::create_dir(&root).unwrap();
    let watch = SlateWatch::new(sp.scratch.path(), &sp.evidence.join("native"), false);
    let n = slate_watched(
        Command::new(&sp.program).arg(mode).arg(&root).arg("native"),
        &sp.evidence.join("native"),
        &watch,
    );
    let out = String::from_utf8_lossy(&n.stdout);
    println!("routed: native {out}");
    assert!(n.status.success(), "native {}", n.status);
    let leave = matches!(case, "leave" | "exec");
    let name = if leave { "after-exit" } else { "group-answer" };
    assert_eq!(std::fs::read(root.join(name)).unwrap(), b"child");
    if leave {
        assert!(out.contains("reader saw child") && out.contains("stored after parent exit"));
    }
    let dir = sp.scratch.path().join("births");
    std::fs::create_dir(&dir).unwrap();
    sp.provider_environment.extend([
        ("UMBRA_TEARDOWN_LOG".into(), "1".into()),
        ("UMBRA_GROUP_PHASE".into(), phase.into()),
        ("UMBRA_GROUP_DIR".into(), dir.display().to_string()),
    ]);
    if phase == "acquired" {
        sp.provider_environment
            .push(("UMBRA_SESSION_POINT".into(), point.into()));
    }
    let sock = dir.join("p");
    let stage = "task-acquired";
    if phase == "acquired" {
        sp.provider_environment.extend([
            (
                "UMBRA_FIX_243_PROBE_SOCKET".into(),
                sock.display().to_string(),
            ),
            ("UMBRA_FIX_243_PROBE_PHASE".into(), stage.into()),
            ("UMBRA_FIX_243_PROBE_TRIGGER".into(), "terminate".into()),
        ]);
    }
    let r = slate_spawn_routed(&sp, case, &["group-answer", "after-exit"]);
    routed_session_count();
    let err = &r.run.stderr;
    let got = String::from_utf8_lossy(&r.output.stdout);
    if dir.join("observed").exists() {
        std::fs::copy(dir.join("observed"), sp.evidence.join("observed")).unwrap();
    }
    let ids: Vec<(i32, (u64, u64))> = if dir.join("observed").exists() {
        serde_json::from_slice(&std::fs::read(dir.join("observed")).unwrap()).unwrap()
    } else {
        vec![]
    };
    println!(
        "routed: {case}/{phase} status={:?} ids={ids:?} {got}",
        r.run.status
    );
    for line in err.lines().filter(|l| l.contains("spawn unsupported")) {
        println!("routed: {line}");
    }
    assert!(
        !err.contains("spawn unsupported attribute SETPGROUP"),
        "spawn unsupported attribute SETPGROUP"
    );
    println!("routed: handoff={}", dir.join("handoff").exists());
    assert!(!err.contains("probe rescue"), "stopped child needed rescue");
    assert!(!dir.join("handoff").exists());
    for &(pid, start) in &ids {
        assert!(slate_pidinfo_with_zombies(pid, true)
            .unwrap()
            .is_none_or(|p| p.start != start));
    }
    slate_spawn_finish_reopen(&sp, &r, fenced);
    slate_finish_cleanup();
    assert_eq!(err.contains("unconfirmed obligations"), fenced, "{err}");
    if !fenced {
        assert!(!err.contains("cleanup also failed"), "{err}");
    }
    assert!(!err.contains("spawn unsupported attribute SETSID"));
    if phase == "acquired" {
        std::fs::copy(dir.join("phase"), sp.evidence.join("phase")).unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("phase")).unwrap()).unwrap();
        assert_eq!(data["phase"], stage);
        assert_eq!(data["watchdog_registered"], !point.ends_with("-register"));
        assert_ne!(r.run.status, Some(0));
        assert_eq!(
            ids.len(),
            if matches!(case, "branch" | "split") {
                2
            } else {
                1
            }
        );
        let (pid, start) = *ids.last().unwrap();
        if fenced {
            assert!(!err
                .lines()
                .any(|line| line.contains("tracee exit confirmed")
                    && line.contains(&format!("pid={pid} "))));
        }
        assert!(!err.contains("no failure owner at attach"));
        if point == "end-success" {
            assert!(err.contains(&format!("end requested during successful attach pid={pid}")));
        } else {
            assert!(err.contains(&format!("forced fault point {point} pid={pid}")));
        }
        if !fenced {
            assert!(
                err.lines().any(|l| l.contains("tracee exit confirmed")
                    && l.contains(&format!("pid={pid} identity=Some({start:?})"))),
                "{err}"
            );
        }
        let cleanup = std::fs::read_to_string(sp.evidence.join("routed.cleanup")).unwrap();
        assert!(
            cleanup.starts_with("cleanup CLEAN")
                && cleanup.lines().next().unwrap().contains("group_kills=0")
        );
        println!("routed: {point} child={pid} fenced={fenced} no harness kills");
    } else {
        if matches!(case, "branch" | "split") {
            assert!(
                got.contains("held peer=") && err.contains("spawn unsupported attribute RESETIDS")
            );
            assert_eq!(ids.len(), 2);
            for (pid, start) in ids {
                assert!(err.contains(&format!(
                    "tracee exit confirmed: pid={pid} identity=Some({start:?})"
                )));
            }
            return;
        }
        if case == "force" {
            assert!(
                got.contains("held peer=") && err.contains("spawn unsupported attribute RESETIDS"),
                "{err}"
            );
        } else {
            assert_eq!(r.run.status, Some(0), "{err}");
        }
        assert_eq!(r.object(name), Some(b"child".as_slice()));
        if leave {
            assert!(got.contains("reader saw child") && got.contains("stored after parent exit"));
        }
        if leave || case == "force" {
            let pid = got
                .split("leader=")
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap();
            let start = ids.iter().find(|(id, _)| id.to_string() == pid).unwrap().1;
            let line = err
                .lines()
                .find(|l| {
                    l.contains(&format!(
                        "TeardownReport {{ pid: {pid}, identity: Some({start:?})"
                    ))
                })
                .expect("teardown");
            let action = if leave { "KillSkipped" } else { "KillSent" };
            let confirmed = line
                .split_once(action)
                .unwrap()
                .1
                .split_once("Barrier(Confirmed(")
                .unwrap()
                .1
                .split_once("TracerReaped(true)")
                .unwrap()
                .0;
            assert!(
                line.contains("unconfirmed: false") && (!leave || confirmed.contains("W00")),
                "{line}"
            );
        }
        let expected = if case == "force" { 1 } else { 2 };
        assert_eq!(ids.len(), expected, "missing stopped receipt for {got}");

        for line in got.lines().filter(|l| {
            l.contains("running pid=") || l.contains("waited=") && !l.contains("waited=-1")
        }) {
            let pid: i32 = line
                .split('=')
                .nth(1)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap();
            assert!(ids.iter().any(|id| id.0 == pid));
        }
    }
}

#[test]
fn routed_session_ordinary_exit() {
    session_case("new", "normal");
}
#[test]
fn routed_session_parent_exits_first() {
    session_case("leave", "normal");
}
#[test]
fn routed_session_forced_teardown() {
    session_case("force", "normal");
}
#[test]
fn routed_session_spawned_descendant() {
    session_case("branch", "normal");
}
#[test]
fn routed_session_forked_descendant() {
    session_case("split", "normal");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_registered() {
    session_case("new", "registered");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_no_connection() {
    session_case("new", "no-connection");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_no_connection_missing_start() {
    session_case("new", "no-connection-missing");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_connected_no_lookup() {
    session_case("new", "connected-no-lookup");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_connected_missing() {
    session_case("new", "connected-missing");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_connected_disagree() {
    session_case("new", "connected-disagree");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_attempt_no_lookup() {
    session_case("new", "attempt-no-lookup");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_sent_no_lookup() {
    session_case("new", "sent-no-lookup");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_sent_disagree() {
    session_case("new", "sent-disagree");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_sent_lost() {
    session_case("new", "sent-lost");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_sent_lost_missing() {
    session_case("new", "sent-lost-missing");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_lost_reply() {
    session_case("new", "lost-reply");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_unexpected() {
    session_case("new", "unexpected");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_attached() {
    session_case("new", "attached");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_deadline_register() {
    session_case("new", "deadline-register");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_end_register() {
    session_case("new", "end-register");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_deadline_attach() {
    session_case("new", "deadline-attach");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_end_attach() {
    session_case("new", "end-attach");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_forked() {
    session_case("split", "forked");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_spawned() {
    session_case("branch", "spawned");
}

#[test]
fn routed_session_exec_after_parent_exit() {
    session_case("exec", "normal");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_bound() {
    session_case("new", "bound");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_send() {
    session_case("new", "send");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_read() {
    session_case("new", "read");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_missing() {
    session_case("new", "missing");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_disagree() {
    session_case("new", "disagree");
}
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_session_fault_end_success() {
    session_case("new", "end-success");
}

fn check_low_alias(case: &str, admit: bool) {
    if declared_probe().is_some() {
        return;
    }
    let Some((host, port)) = fixture() else {
        return;
    };
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("workspace");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("seed.txt"), b"abcd").unwrap();
    let binary = fixture_binary(root.path(), "umbra-low-alias", "UMBRA_ALIAS_PROGRAM");
    let run = if case == "failed_exec" {
        let image = unexecutable_image(root.path());
        let entry = format!("UMBRA_EDGE_NOEXEC={}", image.display());
        launch_seeded(root.path(), &host, port, &binary, &[case], &[&entry])
    } else {
        launch_seeded(root.path(), &host, port, &binary, &[case], &[])
    };
    assert_workspace_pristine(&run);
    assert_eq!(std::fs::read(work.join("seed.txt")).unwrap(), b"abcd");
    if admit {
        eprintln!(
            "routed: {case} low alias refusals={}",
            run.stderr
                .matches("exec or spawn with a routed alias below the descriptor fence")
                .count()
        );
        assert_eq!(run.status, Some(0));
        assert!(run.stderr.contains("child 255=-1 254=-1"));
        assert!(run.stderr.contains("reopened B255"));
        assert_eq!(
            read_through_client(&host, port, &shadow_path(&run)).unwrap(),
            b"B255"
        );
        eprintln!("routed: {case} NFS B255 host unchanged");
        if case == "forked" {
            assert!(run.stderr.contains("waited exit=0 parent=c offset=3"));
        }
        if matches!(case, "plain" | "packed") {
            assert!(run.stderr.contains("waited exit=0 parent=b offset=2"));
        }
    } else if case == "clofork_word" {
        assert_eq!(run.status, Some(1));
        assert!(run
            .stderr
            .contains("UnsupportedCapability during fcntl: unsupported low alias flags"));
    } else {
        let refused = run.stderr.contains("UnsupportedCapability during dup2: exec or spawn with a routed alias below the descriptor fence");
        eprintln!("routed: {case} low alias refusals={}", usize::from(refused));
        assert_eq!(run.status, Some(1));
        assert!(refused);
    }
    assert!(run.stderr.contains("marked get=1 pipe=1"));
    match case {
        "replace" | "clear" | "reuse" => {
            assert!(run.stderr.contains(&format!("{case} get=0 pipe=0")))
        }
        "mismatch" => assert!(run.stderr.contains("mismatch get=1 pipe=0")),
        "ioctl" => assert!(
            run.stderr.contains("off get=0 pipe=0") && run.stderr.contains("on get=1 pipe=1")
        ),
        "failed_exec" => assert!(run.stderr.contains("after failure get=1 pipe=1")),
        "packed_survivor" => assert!(run.stderr.contains("packed_survivor get=1 pipe=0")),
        _ => (),
    }
}

#[test]
fn routed_low_alias_marked() {
    check_low_alias("marked", true);
}

#[test]
fn routed_low_alias_forked() {
    check_low_alias("forked", true);
}

#[test]
fn routed_low_alias_clear() {
    check_low_alias("clear", false);
}

#[test]
fn routed_low_alias_mixed() {
    check_low_alias("mixed", false);
}

#[test]
fn routed_low_alias_both() {
    check_low_alias("both", true);
}

#[test]
fn routed_low_alias_replace() {
    check_low_alias("replace", false);
}

#[test]
fn routed_low_alias_plain() {
    check_low_alias("plain", true);
}

#[test]
fn routed_low_alias_packed() {
    check_low_alias("packed", true);
}

#[test]
fn routed_low_alias_mismatch() {
    check_low_alias("mismatch", false);
}

#[test]
fn routed_low_alias_ioctl() {
    check_low_alias("ioctl", true);
}

#[test]
fn routed_low_alias_reuse() {
    check_low_alias("reuse", true);
}

#[test]
fn routed_low_alias_parent_exec() {
    check_low_alias("parent_exec", true);
}

#[test]
fn routed_low_alias_recycled_pipe() {
    check_low_alias("recycled_pipe", true);
}

#[test]
fn routed_low_alias_clofork_word() {
    check_low_alias("clofork_word", false);
}

#[test]
fn routed_low_alias_failed_exec() {
    check_low_alias("failed_exec", true);
}

#[test]
fn routed_low_alias_packed_survivor() {
    check_low_alias("packed_survivor", false);
}

fn check_device_fd(mode: &str, refusal: Option<&str>) {
    let Some(mut sp) = slate_spawn(&format!("exec-env-{mode}")) else {
        return;
    };
    sp.helper = sp.program.canonicalize().unwrap();
    routed_session_count();
    let bytes: &[u8] = if mode == "substitution" { b"X" } else { b"AB" };
    if refusal.is_none() {
        let (root, native) = slate_spawn_native(&sp, mode);
        routed_session_count();
        assert!(
            native.status.success(),
            "{mode}: {:?}",
            native.status.code()
        );
        assert_eq!(std::fs::read(root.join("answer")).unwrap(), bytes);
    }
    let r = slate_spawn_routed(&sp, mode, &["answer"]);
    routed_session_count();
    println!(
        "routed: {mode} one_leaf={} reason={} store={}",
        u8::from(r.run.stderr.contains("routed device requires one leaf")),
        u8::from(refusal.is_some_and(|reason| r.run.stderr.contains(reason))),
        u8::from(r.object("answer") == Some(bytes))
    );
    assert!(!r.run.workspace.join("answer").exists());
    assert_eq!(
        std::fs::read(r.run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_eq!(
        std::fs::read_dir(r.run.workspace.join("target"))
            .unwrap()
            .count(),
        0
    );
    slate_spawn_finish(&sp, &r);
    slate_finish_cleanup();
    if let Some(reason) = refusal {
        assert_eq!(r.run.status, Some(1));
        assert!(r.run.stderr.contains(reason), "expected {reason}");
    } else {
        assert_eq!(r.run.status, Some(0));
        assert_eq!(r.object("answer"), Some(bytes));
    }
    println!("routed: {mode} checked=1");
}

#[test]
fn routed_device_fd_substitution() {
    check_device_fd("substitution", None);
}

#[test]
fn routed_device_fd_pipe() {
    check_device_fd("fd-pipe", None);
}

#[test]
fn routed_device_fd_closed() {
    check_device_fd("fd-closed", None);
}

#[test]
fn routed_device_fd_low() {
    check_device_fd("fd-low", Some("routed descriptor binding"));
}

#[test]
fn routed_device_fd_high() {
    check_device_fd("fd-high", Some("routed descriptor binding"));
}

#[test]
fn routed_device_fd_stdin() {
    check_device_fd("fd-stdin", Some("requires literal /dev/fd/N"));
}

#[test]
fn routed_device_fd_zeros() {
    check_device_fd("fd-zeros", Some("requires canonical decimal"));
}

#[test]
fn routed_device_fd_dir() {
    check_device_fd("fd-dir", Some("requires AT_FDCWD"));
}

#[test]
fn routed_device_fd_cwd() {
    check_device_fd("fd-cwd", None);
}

fn routed_exec_pair(mode: &str) {
    let Some(mut sp) = slate_spawn(&format!("exec-env-{mode}")) else {
        return;
    };
    if mode == "deadline" {
        sp.provider_environment
            .push(("UMBRA_TEST_EXEC_LOOKUP_EXPIRED".into(), "1".into()));
    }
    sp.helper = if mode == "failed" {
        unexecutable_image(sp.scratch.path())
    } else {
        sp.program.canonicalize().unwrap()
    };
    routed_session_count();
    let (root, native) = slate_spawn_native(&sp, mode);
    println!("routed: {mode} native exit {:?}", native.status.code());
    assert!(native.status.success());
    assert_eq!(std::fs::read(root.join("answer")).unwrap(), b"X");
    let r = slate_spawn_routed(&sp, mode, &["answer"]);
    routed_session_count();
    let missing = r.run.stderr.contains("was never mapped into the tracee");
    let image = if mode == "bash" { "Bash" } else { "writer" };
    println!(
        "routed: {mode} {image} missing interposer={} exit={:?} store={}",
        u8::from(missing),
        r.run.status,
        u8::from(r.object("answer").is_some())
    );
    assert!(!r.run.workspace.join("answer").exists());
    assert_eq!(
        std::fs::read(r.run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_eq!(
        std::fs::read_dir(r.run.workspace.join("target"))
            .unwrap()
            .count(),
        0
    );
    slate_spawn_finish(&sp, &r);
    slate_finish_cleanup();
    let refusal = match mode {
        "spawn" => Some("was never mapped into the tracee"),
        "conflict" | "duplicate" => Some("conflicting exec interposer"),
        "limit" => Some("exec interposer exceeds ARG_MAX"),
        "deadline" => Some("script preparation timed out"),
        _ => None,
    };
    if let Some(reason) = refusal {
        assert_eq!(r.run.status, Some(1));
        assert!(r.run.stderr.contains(reason), "expected {reason}");
        assert_eq!(r.object("answer"), None);
    } else {
        assert_eq!(r.run.status, Some(0));
        assert_eq!(r.object("answer"), Some(b"X".as_slice()));
        assert!(String::from_utf8_lossy(&r.output.stdout).contains("insert=1"));
    }
    println!("routed: exec-env-{mode} checked=1");
}

#[test]
fn routed_exec_env_direct() {
    routed_exec_pair("direct");
}

#[test]
fn routed_exec_env_bash() {
    routed_exec_pair("bash");
}

#[test]
fn routed_exec_env_exact() {
    routed_exec_pair("exact");
}

#[test]
fn routed_exec_env_conflict() {
    routed_exec_pair("conflict");
}

#[test]
fn routed_exec_env_duplicate() {
    routed_exec_pair("duplicate");
}

#[test]
fn routed_exec_env_limit() {
    routed_exec_pair("limit");
}

#[test]
fn routed_exec_env_oversize() {
    routed_exec_pair("oversize");
}

#[test]
fn routed_exec_env_failed() {
    routed_exec_pair("failed");
}

#[test]
fn routed_exec_env_alias() {
    routed_exec_pair("alias");
}

#[test]
fn routed_exec_env_spawn() {
    routed_exec_pair("spawn");
}

#[test]
fn routed_exec_env_deadline() {
    routed_exec_pair("deadline");
}

/// One native and one routed run of a routed-spawn-env mode. `files` are the
/// objects its children write. Where the child cannot get the interposer the
/// routed run ends before the parent has an answer, so none of them exists.
/// `None` without an evidence directory: the caller then prints no marker.
fn spawn_env_pair(
    case: &str,
    mode: &str,
    files: &[&str],
    ends: bool,
    settings: &[(&str, &str)],
) -> Option<SlateRouted> {
    let mut sp = slate_spawn(&format!("spawn-env-{case}"))?;
    sp.helper = sp.program.canonicalize().unwrap();
    for (name, value) in settings {
        sp.provider_environment
            .push((name.to_string(), value.to_string()));
    }
    routed_session_count();
    let (root, native) = slate_spawn_native(&sp, mode);
    assert!(
        native.status.success(),
        "{case}: {}",
        String::from_utf8_lossy(&native.stderr)
    );
    let answers = std::fs::read_to_string(root.join("parent")).unwrap();
    for file in files {
        assert_eq!(std::fs::read(root.join(file)).unwrap(), b"X", "{file}");
    }
    let names: Vec<&str> = files.iter().copied().chain(["parent"]).collect();
    let r = slate_spawn_routed(&sp, mode, &names);
    routed_session_count();
    let missing = r
        .run
        .stderr
        .lines()
        .any(|l| l.contains("was never mapped into") && l.contains("/routed-spawn-env"));
    println!(
        "routed: spawn-env {case} missing interposer={} exit={:?} parent={}",
        u8::from(missing),
        r.run.status,
        u8::from(r.object("parent").is_some())
    );
    for name in &names {
        assert!(!r.run.workspace.join(name).exists(), "{name} on the host");
    }
    assert_eq!(
        std::fs::read(r.run.workspace.join("seed.txt")).unwrap(),
        b"ABCDEF"
    );
    assert_eq!(
        std::fs::read_dir(r.run.workspace.join("target"))
            .unwrap()
            .count(),
        0
    );
    slate_spawn_finish(&sp, &r);
    slate_finish_cleanup();
    assert_eq!(missing, ends, "{case}: {}", r.run.stderr);
    if ends {
        assert_eq!(r.run.status, Some(1), "{case}");
        for name in &names {
            assert_eq!(r.object(name), None, "{case}: {name}");
        }
    } else {
        assert_eq!(r.run.status, Some(0), "{case}: {}", r.run.stderr);
        for file in files {
            assert_eq!(r.object(file), Some(b"X".as_slice()), "{case}: {file}");
        }
        // Every answer, errno and wait status is the native one.
        assert_eq!(r.text("parent"), answers, "{case}");
    }
    Some(r)
}

/// The shape of #582: CHDIR, three DUP2 records, a new group, SIGPIPE back to
/// its default and an environment holding one unrelated entry.
#[test]
fn routed_spawn_replaced_env() {
    if spawn_env_pair("drop", "drop", &["answer"], false, &[]).is_some() {
        println!("routed: spawn-env-drop checked=1");
    }
}

#[test]
fn routed_spawn_env_entries() {
    let files = [
        "empty",
        "repeated",
        "no-chdir",
        "inherits",
        "attributes",
        "no-group",
    ];
    if spawn_env_pair("entries", "entries", &files, false, &[]).is_some() {
        println!("routed: spawn-env-entries checked=1");
    }
}

/// An entry of the setting's name stays the caller's, whatever its value.
#[test]
fn routed_spawn_env_keep() {
    for (mode, ends) in [
        ("keep-exact", false),
        ("keep-empty", true),
        ("keep-repeated", false),
        ("keep-different", true),
        ("keep-list", false),
    ] {
        if spawn_env_pair(mode, mode, &["answer"], ends, &[]).is_none() {
            return;
        }
    }
    println!("routed: spawn-env-keep checked=1");
}

#[test]
fn routed_spawn_env_actions() {
    if spawn_env_pair("actions", "actions", &["answer"], false, &[]).is_some() {
        println!("routed: spawn-env-actions checked=1");
    }
}

/// The kernel answers a list Umbra cannot read. A null list has no entries, and
/// its child gets no setting.
#[test]
fn routed_spawn_env_invalid() {
    for (mode, ends) in [("malformed", false), ("null", true)] {
        if spawn_env_pair(mode, mode, &["answer"], ends, &[]).is_none() {
            return;
        }
    }
    println!("routed: spawn-env-invalid checked=1");
}

/// Lists the kernel takes as they are, so the native child runs. An entry that
/// is not `name=value` reaches the child unchanged, before the setting. Without
/// arguments the call is left alone (`ends`), and the run ends as without it.
fn spawn_env_unusual(mode: &str, ends: bool) {
    if spawn_env_pair(mode, mode, &["answer"], ends, &[]).is_some() {
        println!("routed: spawn-env-{mode} checked=1");
    }
}

#[test]
fn routed_spawn_env_entry_no_equals() {
    spawn_env_unusual("entry-no-equals", false);
}

#[test]
fn routed_spawn_env_entry_no_name() {
    spawn_env_unusual("entry-no-name", false);
}

#[test]
fn routed_spawn_env_entry_empty() {
    spawn_env_unusual("entry-empty", false);
}

#[test]
fn routed_spawn_env_args_null() {
    spawn_env_unusual("args-null", true);
}

#[test]
fn routed_spawn_env_args_empty() {
    spawn_env_unusual("args-empty", true);
}

/// Lists around the size of the free tail pass unchanged with the setting
/// present. Without it, a large list that fits gets the setting, and one byte
/// too many leaves the call as it was.
#[test]
fn routed_spawn_env_region() {
    for (mode, files, ends) in [
        ("region", &["below", "at", "over"][..], false),
        ("region-large", &["answer"], false),
        ("region-over", &["answer"], true),
    ] {
        if spawn_env_pair(mode, mode, files, ends, &[]).is_none() {
            return;
        }
    }
    println!("routed: spawn-env-region checked=1");
}

/// A spent lookup budget leaves the call as it was; it is not a new refusal.
#[test]
fn routed_spawn_env_expired() {
    let expired = [("UMBRA_TEST_EXEC_LOOKUP_EXPIRED", "1")];
    if let Some(r) = spawn_env_pair("expired", "drop", &["answer"], true, &expired) {
        assert!(!r.run.stderr.contains("script preparation timed out"));
        println!("routed: spawn-env-expired checked=1");
    }
}

/// One allocation and one release for each spawn: with the setting added, with
/// a failed action, with the setting kept, and with a list that does not fit.
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_spawn_env_lifetime() {
    let trace = [("UMBRA_FIX_243_REGION_TRACE", "1")];
    let Some(r) = spawn_env_pair("lifetime", "lifetime", &["answer", "keep"], false, &trace) else {
        return;
    };
    let mut spawns = std::collections::BTreeMap::<String, Vec<String>>::new();
    for line in r.run.stderr.lines() {
        let (json, event) = if let Some(json) = line.strip_prefix("spawn-region ") {
            (json, None)
        } else if let Some(json) = line.strip_prefix("spawn-mapping ") {
            (json, Some("mapping"))
        } else {
            continue;
        };
        let v: serde_json::Value = serde_json::from_str(json).unwrap();
        let event = event.unwrap_or_else(|| v["event"].as_str().unwrap());
        match event {
            "release-result" => assert_eq!(v["result"], 0),
            "mapping" => assert_eq!(v["absent"], true),
            _ => (),
        }
        spawns
            .entry(format!("{} {}", v["parent"], v["sequence"]))
            .or_default()
            .push(event.to_owned());
    }
    assert_eq!(spawns.len(), 4, "{spawns:?}");
    for events in spawns.values() {
        assert_eq!(events, &["allocated", "release-result", "mapping"]);
    }
    println!("routed: spawn-env-lifetime checked=1");
}

/// The overlap probe reads both held regions back and expects the added list.
#[cfg(feature = "mutation-probe-spawn-lifecycle")]
#[test]
fn routed_spawn_env_overlap() {
    let probe = [
        ("UMBRA_FIX_243_REGION_TRACE", "1"),
        ("UMBRA_FIX_243_OVERLAP_PARENTS", "2"),
    ];
    let files = ["first", "second"];
    let Some(r) = spawn_env_pair("overlap", "overlap", &files, false, &probe) else {
        return;
    };
    let verified = r
        .run
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("spawn-region "))
        .map(|json| serde_json::from_str::<serde_json::Value>(json).unwrap())
        .filter(|region| region["event"] == "overlap-verified")
        .count();
    assert_eq!(verified, 2);
    println!("routed: spawn-env-overlap checked=1");
}

#[cfg(feature = "test-routed-park")]
fn park_pair(case: &str, refusal: Option<&str>) {
    let (host, port) = fixture().expect("routed park needs the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-park", "UMBRA_ROUTED_PARK");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    if case == "interrupt" {
        assert!(control.contains("routed: first=-1 errno=EINTR status=0 handler=1"));
    }
    let files = matches!(case, "exec_reply" | "competing" | "nested");
    if files {
        assert_eq!(std::fs::read(root.join("control")).unwrap(), b"ABCD");
    }
    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    assert_workspace_pristine(&run);
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"seed\n"
    );
    if matches!(case, "ordinary_handler" | "seek" | "poll") {
        if case == "poll" {
            let (_, deferred) = log.split_once("routed: defer W25").unwrap();
            let (_, forwarded) = deferred
                .split_once("routed: ordinary T14 pending=0")
                .unwrap();
            assert!(forwarded.contains("routed: handler poll ready="));
        }
        for stream in [control.as_ref(), log.as_str()] {
            // The handler reaps the child. The fixture checks ECHILD on its next poll.
            let mark =
                "routed: handler WNOHANG matched status=37 close=0 EBADF ECHILD mask restored";
            assert_eq!(stream.matches(mark).count(), 1, "{mark}");
        }
        assert_park_completion(&run, &host, port, root);
        return;
    }
    if let Some(position) = case.strip_prefix("spawn_") {
        let mark = format!("routed: forward kind=packed position={position} repeat=false");
        assert_eq!(log.matches(&mark).count(), 1);
        assert_eq!(run.status, Some(0), "spawn did not complete");
    }
    assert!(log.contains(&format!("routed: fixture={case} ")));
    if let Some(reason) = refusal {
        assert_eq!(run.status, Some(1));
        assert!(log.contains(reason));
        assert!(!log.contains("routed: wanted="));
        return;
    }
    if case == "nested" {
        for mark in [
            "inner inherited C closed EBADF reopened ABC fd=4096",
            "middle inherited closed EBADF reopened ABCD fd=4096",
            "sibling AB D close EBADF reopen ABCD fd=4096",
            "routed: enrolled child=2",
            "routed: retiring child=2",
            "routed: enrolled child=1",
            "routed: retiring child=1",
        ] {
            assert_eq!(log.matches(mark).count(), 1, "{mark}");
        }
        assert_eq!(
            read_through_client(&host, port, &shadow_path(&run)).unwrap(),
            b"ABCD"
        );
        assert_eq!(log.matches("fork: resume waiter tid=").count(), 1);
        assert_eq!(log.matches("routed: saved child=1").count(), 1);
        for stream in [control.as_ref(), log.as_str()] {
            assert!(
                stream
                    .lines()
                    .any(|l| l.split_once("nested calls=").is_some_and(|(_, v)| v
                        .split_once(" alarm=0 rc=-1 errno=4 restored=1")
                        .is_some_and(|(n, _)| n.parse::<u32>().unwrap_or(0) > 0))),
                "lost nested notification or mask"
            );
        }
    }
    let answer = control
        .lines()
        .find(|line| line.starts_with("routed: wins="))
        .unwrap();
    if case == "handler_ack" {
        assert_eq!(answer, "routed: wins=0 losses=1 handler=1");
        assert!(log.contains("routed: wins=1 losses=0 handler=1"));
    } else if case == "siginfo" {
        for stream in [control.as_ref(), log.as_str()] {
            assert!(stream.lines().any(|l| l
                .split_once("wins=1 losses=0 handler=")
                .is_some_and(|(_, n)| n.parse::<u32>().unwrap_or(0) > 0)));
        }
    } else if matches!(case, "all_parked" | "overlap" | "reverse") {
        // The numbers of waits won and lost are compared. The program requires ECHILD
        // and at least two handler calls; SIGCHLD is not queued, so no count is equal.
        let (answers, _) = answer.split_once(" handler=").unwrap();
        assert!(log.contains(answers), "{answers}");
        assert!(log.contains("routed: finished ECHILD"));
    } else {
        assert!(log.contains(answer));
    }
    let owners = match case {
        "single" => 0,
        "competing" | "all_parked" => 2,
        _ => 1,
    };
    assert_eq!(log.matches("routed: saved child=1").count(), owners);
    assert_eq!(log.matches("fork: resume waiter tid=").count(), owners);
    assert_eq!(
        log.matches("routed: injecting T14").count(),
        usize::from(case == "exec_reply")
    );
    assert!(!log.contains("forced SIGCHLD inside window"));
    if case == "single" {
        assert_eq!(log.matches("routed: singleton waiting child=").count(), 1);
        assert_eq!(
            log.matches("routed: singleton cleared session wait")
                .count(),
            1
        );
        assert!(!log.contains("routed: disposition"));
    } else {
        assert!(log.contains("routed: disposition"));
    }
    if case == "change" {
        assert!(log.contains("routed: sibling changed"));
    }
    if files {
        let mut rest = log.as_str();
        let mut require = |mark: &str| {
            rest = rest
                .split_once(mark)
                .unwrap_or_else(|| panic!("missing {mark}"))
                .1;
        };
        require("routed: saved child=1");
        require("handler sibling=1 count=1");
        require(&format!("op=3 task=0 exec=1 held={owners} fd=4096"));
        if case == "nested" {
            for (op, task, fd) in [
                (3, 2, 4096),
                (4, 2, 4096),
                (2, 2, 4096),
                (1, 2, 0),
                (2, 2, 4096),
                (4, 2, 4096),
                (4, 1, 4096),
                (2, 1, 4096),
                (3, 0, 4096),
                (4, 0, 4096),
                (2, 0, 4096),
                (1, 0, 0),
                (2, 0, 4096),
                (4, 0, 4096),
                (1, 1, 0),
                (2, 1, 4096),
                (4, 1, 4096),
            ] {
                let exec = usize::from(task == 0);
                let call = format!("op={op} task={task} exec={exec} held=1 fd={fd}");
                if op == 2 && task != 2 {
                    page_read(&mut require, &call);
                } else {
                    // Task 2 was forked, so it has no page and its reads stop.
                    require(&format!("{call}\n"));
                }
            }
        } else {
            if case == "exec_reply" {
                require("injecting T14 pending=1 ready=false");
                require("window continued with saved owner intact");
            }
            require("pipe read end closed after AB");
            for (op, task) in [
                (3, 1),
                (4, 1),
                (3, 0),
                (4, 0),
                (2, 0),
                (1, 0),
                (2, 0),
                (4, 0),
                (1, 1),
                (2, 1),
                (4, 1),
            ] {
                let call = format!("op={op} task={task} exec=1 held={owners} fd=4096");
                if op == 2 {
                    page_read(&mut require, &call);
                } else {
                    require(call.strip_suffix("fd=4096").unwrap());
                }
            }
            require("exec inherited C reopen ABCD");
        }
        assert!(log.contains("sibling AB D close EBADF reopen ABCD"));
        assert_eq!(
            read_through_client(&host, port, &shadow_path(&run)).unwrap(),
            b"ABCD"
        );
    }
    assert_eq!(log.matches("routed: finished ECHILD").count(), 1);
    assert_park_completion(&run, &host, port, root);
}

/// A read of an image that has a slot page. It is accepted and answered while the
/// wait is held, before the program's next call.
#[cfg(feature = "test-routed-park")]
fn page_read(require: &mut impl FnMut(&str), call: &str) {
    require(&format!("{call} page\n"));
    let reader = call.strip_prefix("op=2 ").unwrap();
    let reader = reader.strip_suffix(" fd=4096").unwrap();
    require(&format!("routed: page read answered {reader}\n"));
}

#[cfg(feature = "test-routed-park")]
fn assert_park_completion(run: &Run, host: &str, port: u16, root: &Path) {
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    for mark in ["routed: enrolled child=1", "routed: retiring child=1"] {
        assert_eq!(run.stderr.matches(mark).count(), 1, "{mark}");
    }
    assert_no_nfs_mount(host, port, &[root], "after");
    assert!(journal_records_completion(run));
    let reopened = Command::new(binaries().join("umbra"))
        .args(["resume", "--registry"])
        .arg(&run.registry)
        .arg("--workspace")
        .arg(&run.workspace)
        .arg("--state-dir")
        .arg(&run.state)
        .arg(run.run_id.0.to_string())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        reopened.status.success()
            && String::from_utf8_lossy(&reopened.stderr).contains("requires no reconciliation")
    );
}

/// Several waits of one process and the `SIGCHLD` calls around them (#603, #609).
/// The routed run must print the native run's lines, in their order: each answer with
/// its status and errno, each handler call with its details. `checked` is the platform
/// check point that must have acted once.
#[cfg(feature = "test-routed-park")]
fn waits_pair(case: &str, checked: Option<&str>) {
    fn lines(log: &str) -> Vec<&str> {
        let own = |line| str::strip_prefix(line, "routed: waits ");
        log.lines().filter_map(own).collect()
    }
    let (host, port) = fixture().expect("routed waits need the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-waits", "UMBRA_ROUTED_WAITS");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    let wanted = lines(&control);
    let last = format!("case={case} left=none");
    assert_eq!(wanted.last(), Some(&last.as_str()));

    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    // The first parked wait made the call this case is about, not libc's choice.
    let call = if case.ends_with("nocancel") { 400 } else { 7 };
    if let Some(first) = log.lines().find(|line| line.starts_with("fork: Park tid=")) {
        assert!(first.contains(&format!(" call={call} ")), "{case}: {first}");
    }
    assert_eq!(
        lines(log),
        wanted,
        "{case}: the routed run differs from the native run"
    );
    if let Some(point) = checked {
        let mark = format!("routed: check point {point}");
        assert_eq!(log.matches(&mark).count(), 1, "{mark}");
    }
    // Each owed call has its own notice, once. The `sigwait` for another signal met its check point.
    let notices = |text: &str| log.lines().filter(|l| l.contains(text)).count();
    match case {
        "lost_twice_behind" => {
            assert_eq!(notices("is owed a SIGCHLD handler call, which waits"), 1);
            assert_eq!(
                notices("is owed one more SIGCHLD handler call, which waits"),
                1
            );
        }
        "lost_taken_usr1" => assert_eq!(notices("routed: sigwait began alone tid="), 1),
        _ => {}
    }
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    assert_no_nfs_mount(&host, port, &[root], "after");
    assert!(journal_records_completion(&run));
}
/// A held thread takes the signal between the platform's look and its resume, which answers
/// it. The signal is lost, and the run must say so instead of waiting for ever.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_beside_busy_gap_usr1() {
    signal_lost("beside_busy_gap_usr1", GAP);
}
/// The same with one wait.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_single_busy_gap_usr1() {
    signal_lost("single_busy_gap_usr1", GAP);
}
/// Another thread takes a signal of its own before the platform looks again. That signal
/// says nothing about the lost one.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_single_busy_gap_then_usr1() {
    signal_lost("single_busy_gap_then_usr1", GAP);
}
/// The same, and the other thread waits too.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_beside_busy_gap_then_usr1() {
    signal_lost("beside_busy_gap_then_usr1", GAP);
}
/// The first thread loses the signal while another one, which it blocks, is pending on it
/// since before its wait. That one explains nothing.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_beside_busy_gap_old_usr1() {
    let reason = "already pending on it are pending: [31]";
    signal_lost("beside_busy_gap_old_usr1", ["signal 30 gap", reason]);
}
/// Every thread blocks the signal, and it comes again while it is still pending. Nothing is
/// lost, but the platform cannot tell that, so the run ends and says so.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_beside_busy_blocked_old_usr1() {
    let reason = "already pending on it are pending: [30]";
    signal_lost("beside_busy_blocked_old_usr1", ["signal 30 beside", reason]);
}
/// The next thing the platform does is its own interrupt, for the other wait's answer.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_beside_busy_gap_wake_usr1() {
    signal_lost("beside_busy_gap_wake_usr1", GAP);
}
/// The helper never names the thread that took the signal: the run ends and says so.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_single_busy_never_usr1() {
    signal_lost(
        "single_busy_never_usr1",
        [
            "signal 30 beside",
            "park: the helper named no thread for signal 30 within ",
        ],
    );
}
/// Two children end just before SIGUSR1's handler call, which takes the kernel's details of the
/// last end. The platform cannot tell which child the next SIGCHLD call is for, so the run ends.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_near_two_return_two_usr1() {
    let reason = "Umbra cannot tell which end this SIGCHLD call is for: children [";
    signal_lost("near_two_return_two_usr1", ["signal 30 look", reason]);
}
/// The same when both children end while the running program is stopped with SIGUSR1.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_held_two_usr1() {
    let reason = "Umbra cannot tell which end this SIGCHLD call is for: children [";
    signal_lost("held_two_usr1", ["signal 30 held", reason]);
}
/// The native run of a case prints this line.
#[cfg(feature = "test-routed-park")]
fn native_prints(case: &str, line: &str) {
    let scratch = tempfile::tempdir().unwrap();
    let prog = fixture_binary(scratch.path(), "routed-waits", "UMBRA_ROUTED_WAITS");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(scratch.path().join("control"))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    let line = format!("routed: waits {line}");
    assert!(control.lines().any(|l| l == line), "{case}: no {line}");
}
/// A second ordinary signal's call follows the one that took the details of a child's end.
/// Natively the child can end before or after that second call, and the SIGCHLD call has its
/// details only in the second order. The platform cannot tell the two apart, so the run ends.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_held_again_usr1() {
    native_prints("held_again_usr1", "call1=child1 code=1 status=11");
    native_prints("held_again_late_usr1", "call1=zero code=0 status=0");
    let reason = "Umbra cannot tell whether this SIGCHLD call has the details of that end";
    signal_lost("held_again_usr1", ["signal 30 held", reason]);
}
/// Two children end while the platform holds the program at an ordinary signal's stop. Both are
/// collected, and then the program sends itself SIGCHLD. Natively that call has the details of
/// the last end, and the platform cannot tell which of the two that was. So the run ends.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_held_sent_two_usr1() {
    native_prints("held_sent_two_usr1", "calls=1");
    let reason = "Umbra cannot tell which end this SIGCHLD call is for";
    signal_lost("held_sent_two_usr1", ["signal 30 held", reason]);
}
/// The check point and the reason of a signal that comes between a look and its resume.
#[cfg(feature = "test-routed-park")]
const GAP: [&str; 2] = [
    "signal 30 gap",
    "park: a parked thread took a signal just as another thread's stop",
];
#[cfg(feature = "test-routed-park")]
fn signal_lost(case: &str, [point, reason]: [&str; 2]) {
    let log = run_ends(case, &[reason]);
    let mark = format!("routed: check point {point}");
    assert_eq!(log.matches(&mark).count(), 1, "{mark}");
    eprintln!("\nrouted: routed_waits_{case} verified");
}
/// Two threads wait, and one of them runs an ordinary handler whose frames do not show that it
/// is open. The other one's SIGCHLD handler needs it. The run ends instead of holding it for ever.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_cross_hidden() {
    run_ends(
        "cross_hidden",
        &["park: cannot tell whether thread", "is in a signal handler"],
    );
    eprintln!("\nrouted: routed_waits_cross_hidden verified");
}
/// The only waiting thread's SIGCHLD handler needs a thread that is held inside its own handler
/// (#242). The run ends at the limit and names both.
#[cfg(feature = "test-routed-park")]
fn needs_held(case: &str) {
    run_ends(
        case,
        &[
            "park: the SIGCHLD handler of waiting thread",
            "did not return within the limit of 5.0 s, while thread",
            "is held inside its own signal handler",
            "(#242)",
        ],
    );
    eprintln!("\nrouted: routed_waits_{case} verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_one_needs() {
    needs_held("one_needs");
}
/// The same with both handlers on alternate stacks.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_waits_one_needs_alt() {
    needs_held("one_needs_alt");
}
/// A thread took a SIGCHLD that a resume dropped, and it cannot get the signal again as it did
/// natively. The run ends and says why.
#[cfg(feature = "test-routed-park")]
macro_rules! lost_ends {
    ($($name:ident: $case:literal, $reason:literal;)*) => {$(
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            run_ends($case, &["call_entry ended=1", $reason]);
            eprintln!("\nrouted: {} verified", stringify!($name));
        }
    )*};
}
#[cfg(feature = "test-routed-park")]
lost_ends! {
    routed_waits_lost_ended: "lost_ended", "ended before its lost SIGCHLD could be sent again";
    routed_waits_lost_exit: "lost_exit", "the program ended before a lost SIGCHLD could be sent again";
    routed_waits_lost_exec_blocked: "lost_exec_blocked", "an exec came before the handler call for a lost SIGCHLD";
    routed_waits_lost_exit_blocked: "lost_exit_blocked", "the program ended before the handler call for a lost SIGCHLD";
    routed_waits_lost_sent_sigwait: "lost_sent_sigwait", "the program ended before the handler call for a lost SIGCHLD";
    routed_waits_lost_taken_collected: "lost_taken_collected", "that thread blocks the signal";
    routed_waits_lost_taken_collected_more: "lost_taken_collected_more", "that thread blocks the signal";
    routed_waits_lost_taken_before: "lost_taken_before", "that thread blocks the signal";
    routed_waits_lost_taken_own_collected: "lost_taken_own_collected", "sigwait would take the signal that was sent again";
    routed_waits_lost_removed: "lost_removed", "the program removed its handler before a lost SIGCHLD could be sent again";
    routed_waits_lost_replaced: "lost_replaced", "another handler is installed than when the SIGCHLD was lost";
    routed_waits_mixed_changed: "mixed_changed", "another handler is installed than when the SIGCHLD was lost";
    routed_waits_lost_unknown: "lost_unknown", "could not learn which handler was installed";
}
/// The run gives no answer and says why. Returns what it printed.
#[cfg(feature = "test-routed-park")]
fn run_ends(case: &str, reasons: &[&str]) -> String {
    let (host, port) = fixture().expect("routed waits need the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-waits", "UMBRA_ROUTED_WAITS");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    for reason in reasons {
        assert!(log.contains(reason), "{reason}");
    }
    assert!(!log.contains("routed: waits "), "no answer may follow");
    assert_ne!(run.status, Some(0));
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[root], "after");
    run.stderr.clone()
}
#[cfg(feature = "test-routed-park")]
macro_rules! waits_tests {
    ($($name:ident: $case:literal, $checked:expr;)*) => {$(
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            waits_pair($case, $checked);
            eprintln!("\nrouted: {} verified", stringify!($name));
        }
    )*};
}
#[cfg(feature = "test-routed-park")]
waits_tests! {
    routed_waits_two_owners: "two_owners", None;
    routed_waits_two_owners_reverse: "two_owners_reverse", None;
    routed_waits_two_owners_nocancel: "two_owners_nocancel", None;
    routed_waits_three_owners: "three_owners", None;
    routed_waits_all_owners: "all_owners", None;
    routed_waits_mixed_first: "mixed_first", None;
    routed_waits_mixed_last: "mixed_last", None;
    routed_waits_mixed_three: "mixed_three", None;
    routed_waits_mixed_late: "mixed_late", None;
    routed_waits_signalled_children: "signalled_children", None;
    routed_waits_any: "any", None;
    routed_waits_nocancel: "nocancel", None;
    routed_waits_running_child: "running_child", None;
    routed_waits_late_child: "late_child", Some("wait_return ended=1");
    routed_waits_near_child: "near_child", None;
    routed_waits_near_child_first: "near_child_first", Some("call before the report");
    routed_waits_near_other: "near_other", Some("end decided");
    routed_waits_near_left: "near_left", Some("end decided");
    routed_waits_near_all: "near_all", Some("end decided");
    routed_waits_near_two: "near_two", None;
    routed_waits_near_two_shown: "near_two_shown", Some("signal 20 look");
    routed_waits_near_two_step_usr1: "near_two_step_usr1", Some("signal 30 look");
    routed_waits_near_two_return_usr1: "near_two_return_usr1", Some("signal 30 look");
    routed_waits_held_usr1: "held_usr1", Some("signal 30 held");
    routed_waits_held_blocked_usr1: "held_blocked_usr1", Some("signal 30 held");
    routed_waits_held_sent_usr1: "held_sent_usr1", Some("signal 30 held");
    routed_waits_held_sent_early_usr1: "held_sent_early_usr1", None;
    routed_waits_held_exec_usr1: "held_exec_usr1", Some("signal 30 held");
    routed_waits_self_sent: "self_sent", None;
    routed_waits_used_blocked: "used_blocked", Some("rise");
    routed_waits_used_other_usr1: "used_other_usr1", Some("rise");
    routed_waits_ended_one_child: "ended_one_child", Some("signal 20 look");
    routed_waits_ended_one_usr1: "ended_one_usr1", Some("signal 30 look");
    routed_waits_ended_two_usr1: "ended_two_usr1", Some("signal 30 look");
    routed_waits_near_inner: "near_inner", None;
    routed_waits_near_exec: "near_exec", Some("call before the report");
    routed_waits_nested: "nested", None;
    routed_waits_nested_unblock: "nested_unblock", None;
    routed_waits_nested_blocked: "nested_blocked", None;
    routed_waits_nested_sibling: "nested_sibling", None;
    routed_waits_return_waiting: "return_waiting", Some("wait_return ended=1");
    routed_waits_return_ready: "return_ready", Some("wait_return ended=2");
    routed_waits_early_poll: "early_poll", Some("poll held");
    routed_waits_early_poll_any: "early_poll_any", Some("poll held");
    routed_waits_details_exit: "details_exit", None;
    routed_waits_details_signal: "details_signal", None;
    routed_waits_details_two: "details_two", None;
    routed_waits_details_pick: "details_pick", None;
    routed_waits_unblocked: "unblocked", None;
    routed_waits_unblocked_last: "unblocked_last", None;
    routed_waits_signal_before_usr1: "signal_before_usr1", Some("signal 30 before");
    routed_waits_signal_before_alrm: "signal_before_alrm", Some("signal 14 before");
    routed_waits_signal_after_usr1: "signal_after_usr1", Some("signal 30 after");
    routed_waits_signal_after_alrm: "signal_after_alrm", Some("signal 14 after");
    routed_waits_eintr_action_usr1: "eintr_action_usr1", Some("signal 30 action");
    routed_waits_eintr_mask_usr1: "eintr_mask_usr1", Some("signal 30 mask");
    routed_waits_eintr_mask_alrm: "eintr_mask_alrm", Some("signal 14 mask");
    routed_waits_eintr_mask_two_usr1: "eintr_mask_two_usr1", Some("signal 30 mask");
    routed_waits_eintr_woken_usr1: "eintr_woken_usr1", Some("signal 30 woken");
    routed_waits_signal_woken_usr1: "signal_woken_usr1", Some("signal 30 woken");
    routed_waits_signal_action_usr1: "signal_action_usr1", Some("signal 30 action");
    routed_waits_signal_mask_usr1: "signal_mask_usr1", Some("signal 30 mask");
    routed_waits_signal_mask_alrm: "signal_mask_alrm", Some("signal 14 mask");
    routed_waits_signal_port_usr1: "signal_port_usr1", Some("signal 30 port");
    routed_waits_sibling_call: "sibling_call", None;
    routed_waits_sent_while_ready: "sent_while_ready", Some("signal taken");
    routed_waits_last_call: "last_call", Some("signal taken");
    routed_waits_in_a_row: "waits_in_a_row", None;
    routed_waits_sigwait: "sigwait_handler", None;
    routed_waits_sigwait_sibling: "sigwait_sibling", None;
    routed_waits_sigwait_parked: "sigwait_parked", None;
    routed_waits_sigwait_unreadable: "sigwait_unreadable", None;
    routed_waits_sigwait_merged: "sigwait_merged", None;
    routed_waits_sigwait_merged_unreadable: "sigwait_merged_unreadable", None;
    routed_waits_sigwait_late: "sigwait_late", Some("call_return ended=1");
    routed_waits_sigwait_late_changed: "sigwait_late_changed", Some("call_return ended=1");
    routed_waits_sigwait_other: "sigwait_other", None;
    routed_waits_idle_restart_alrm: "idle_restart_alrm", Some("signal 14 idle");
    routed_waits_idle_eintr_alrm: "idle_eintr_alrm", Some("signal 14 idle");
    routed_waits_idle_other_restart_usr1: "idle_other_restart_usr1", Some("signal 30 idle");
    routed_waits_idle_other_eintr_usr1: "idle_other_eintr_usr1", Some("signal 30 idle");
    routed_waits_idle_sent_restart_usr1: "idle_sent_restart_usr1", None;
    routed_waits_idle_sent_eintr_usr1: "idle_sent_eintr_usr1", None;
    routed_waits_idle_late_restart_usr1: "idle_late_restart_usr1", Some("signal 30 idle");
    routed_waits_beside_restart_usr1: "beside_restart_usr1", Some("signal 30 beside");
    routed_waits_beside_eintr_usr1: "beside_eintr_usr1", Some("signal 30 beside");
    routed_waits_beside_busy_restart_usr1: "beside_busy_restart_usr1", Some("signal 30 beside");
    routed_waits_beside_busy_eintr_usr1: "beside_busy_eintr_usr1", Some("signal 30 beside");
    routed_waits_beside_busy_early_restart_usr1: "beside_busy_early_restart_usr1", Some("early");
    routed_waits_beside_busy_early_eintr_usr1: "beside_busy_early_eintr_usr1", Some("early");
    routed_waits_idle_helper_other_usr1: "idle_helper_other_usr1", Some("helper held=2");
    routed_waits_single_busy_restart_usr1: "single_busy_restart_usr1", Some("signal 30 beside");
    routed_waits_single_busy_eintr_usr1: "single_busy_eintr_usr1", Some("signal 30 beside");
    routed_waits_beside_busy_late_restart_usr1: "beside_busy_late_restart_usr1", Some("late");
    routed_waits_single_busy_late_eintr_usr1: "single_busy_late_eintr_usr1", Some("late");
    routed_waits_beside_busy_restart_vtalrm: "beside_busy_restart_vtalrm", Some("signal 26 beside");
    routed_waits_beside_busy_blocked_usr1: "beside_busy_blocked_usr1", Some("blocked pending=");
    routed_waits_beside_busy_blocked_left_usr1: "beside_busy_blocked_left_usr1", Some("signal 31 left");
    routed_waits_single_busy_restart_prof: "single_busy_restart_prof", Some("signal 27 beside");
    routed_waits_cross: "cross", None;
    routed_waits_cross_ready: "cross_ready", None;
    routed_waits_cross_call: "cross_call", None;
    routed_waits_cross_nested: "cross_nested", Some("signal 30 cross");
    routed_waits_cross_first: "cross_first", Some("signal 30 cross");
    routed_waits_cross_own_before: "cross_own_before", Some("signal 30 cross");
    routed_waits_cross_own_before_owed: "cross_own_before_owed", Some("signal 30 cross");
    routed_waits_cross_own_after: "cross_own_after", Some("signal 30 cross");
    routed_waits_cross_own_after_owed: "cross_own_after_owed", Some("signal 30 cross");
    routed_waits_one_wait_sigwait: "one_wait_sigwait", Some("signal 30 leaving");
    routed_waits_both_own: "both_own", None;
    routed_waits_both_third: "both_third", None;
    routed_waits_one_returned: "one_returned", None;
    routed_waits_one_left: "one_left", None;
    routed_waits_one_open: "one_open", None;
    routed_waits_one_flag: "one_flag", None;
    routed_waits_one_again: "one_again", None;
    routed_waits_one_again_exec: "one_again_exec", None;
    routed_waits_child_left: "child_left", None;
    routed_waits_one_jumps: "one_jumps", None;
    routed_waits_one_jumps_late: "one_jumps_late", Some("alone look");
    routed_waits_beside_restart_hup: "beside_restart_hup", Some("signal 1 beside");
    routed_waits_blocked_two_alrm: "blocked_two_alrm", Some("signal 14 idle");
    routed_waits_children_queues: "children_queues", None;
    routed_waits_gone_child: "gone_child", None;
    routed_waits_gone_alrm: "gone_alrm", Some("signal 14 gone");
    routed_waits_left_wait: "left_wait", Some("signal 14 before");
    routed_waits_inner_wait: "inner_wait", Some("signal 30 woken");
    routed_waits_inner_open: "inner_open", Some("handler open notice=");
    routed_waits_inner_open_eintr: "inner_open_eintr", Some("handler open notice=");
    routed_waits_unseen_call: "unseen_call", Some("call_return ended=1");
    routed_waits_unseen_sigwait: "unseen_sigwait", Some("call_return ended=1");
    routed_waits_lost_unseen: "lost_unseen", Some("call_entry ended=1");
    routed_waits_lost_sigwait: "lost_sigwait", Some("call_entry ended=1");
    routed_waits_lost_beside_wait: "lost_beside_wait", Some("call_entry ended=1");
    routed_waits_lost_beside_blocked: "lost_beside_blocked", Some("call_entry ended=1");
    routed_waits_lost_all_parked: "lost_all_parked", Some("call_entry ended=1");
    routed_waits_kept_second: "kept_second", None;
    routed_waits_kept_in_handler: "kept_in_handler", Some("call_entry ended=1");
    routed_waits_lost_exec: "lost_exec", Some("call_entry ended=1");
    routed_waits_lost_then_replaced: "lost_then_replaced", Some("call_entry ended=1");
    routed_waits_lost_exec_fails: "lost_exec_fails", Some("call_entry ended=1");
    routed_waits_exec_loses: "exec_loses", Some("exec ended=1");
    routed_waits_lost_collects: "lost_collects", Some("call_entry ended=1");
    routed_waits_lost_again_runs: "lost_again_runs", Some("held for a check alone=false");
    routed_waits_lost_again_reads: "lost_again_reads", Some("held for a check alone=false");
    routed_waits_open_call: "open_call", Some("call open");
    routed_waits_open_call_two: "open_call_two", Some("call open");
    routed_waits_open_call_calls: "open_call_calls", Some("behind told");
    routed_waits_open_call_returns: "open_call_returns", Some("call open");
    routed_waits_open_call_again: "open_call_again", Some("call open");
    routed_waits_open_call_parked: "open_call_parked", Some("behind told");
    routed_waits_open_flag_stays: "open_flag_stays", Some("handler beside a call");
    routed_waits_open_flag_stays_woken: "open_flag_stays_woken", Some("handler beside a call");
    routed_waits_open_flag_ends: "open_flag_ends", Some("handler beside a call");
    routed_waits_open_flag_ends_woken: "open_flag_ends_woken", Some("handler beside a call");
    routed_waits_lost_again_closes: "lost_again_closes", Some("lost again");
    routed_waits_lost_again_alone: "lost_again_alone", Some("held for a check alone=true");
    routed_waits_lost_again: "lost_again", Some("lost again");
    routed_waits_lost_inside_wait: "lost_inside_wait", Some("sent at the wait's entry");
    routed_waits_lost_inside_wait_ends: "lost_inside_wait_ends", Some("sent at the wait's entry");
    routed_waits_lost_twice: "lost_twice", None;
    routed_waits_lost_twice_behind: "lost_twice_behind", Some("behind told");
    routed_waits_lost_taken_own: "lost_taken_own", Some("call_entry ended=1");
    routed_waits_lost_taken_blocked: "lost_taken_blocked", Some("call_entry ended=1");
    routed_waits_lost_taken_inside: "lost_taken_inside", Some("call_entry ended=1");
    routed_waits_lost_taken_ends: "lost_taken_ends", Some("sigwait waits");
    routed_waits_lost_taken_later: "lost_taken_later", Some("call_entry ended=1");
    routed_waits_lost_taken_cancel_sets: "lost_taken_cancel_sets", Some("call_entry ended=1");
    routed_waits_lost_taken_cancel_child: "lost_taken_cancel_child", Some("call_entry ended=1");
    routed_waits_lost_taken_cancel_collected: "lost_taken_cancel_collected", Some("call_entry ended=1");
    routed_waits_lost_taken_cancel_leaves: "lost_taken_cancel_leaves", Some("call_entry ended=1");
    routed_waits_lost_taken_waits: "lost_taken_waits", Some("sigwait waits");
    routed_waits_lost_taken_usr1: "lost_taken_usr1", None;
    routed_waits_lost_taken_set: "lost_taken_set", Some("sigwait set changed");
    routed_waits_lost_taken_unreadable: "lost_taken_unreadable", Some("sigwait set changed");
    routed_waits_lost_taken_kept: "lost_taken_kept", Some("sigwait interrupted");
    routed_waits_lost_taken_early: "lost_taken_early", Some("sigwait interrupted");
    routed_waits_lost_taken_waits_seen: "lost_taken_waits_seen", Some("sigwait interrupted");
    routed_waits_lost_taken_asleep: "lost_taken_asleep", None;
    routed_waits_lost_own_sent: "lost_own_sent", Some("signal 20 own");
    routed_waits_lost_two: "lost_two", Some("signal 20 own");
    routed_waits_two_signals_held_usr1: "two_signals_held_usr1", Some("signal 30 held");
    routed_waits_two_signals_held_child: "two_signals_held_child", Some("signal 20 held");
    routed_waits_two_signals_usr1: "two_signals_usr1", Some("signal 30 held");
    routed_notice_merged: "notice_merged", Some("call_return ended=2");
    routed_notice_call_return: "notice_call_return", Some("call_return ended=1");
    routed_notice_call_entry: "notice_call_entry", Some("call_entry ended=1");
    routed_notice_installed_late: "installed_late", None;
}

/// A SIGCHLD handler that makes its own calls while a passthrough close (or,
/// for `nest_wait_owner_*`, a wait4) is interrupted (#508). The routed run
/// must print the native run's answer line exactly, or end with `refusal`
/// before the handler or the interrupted call answers.
#[cfg(feature = "test-routed-park")]
fn handler_pair(case: &str, refusal: Option<&str>) {
    let (host, port) = fixture().expect("routed handler needs the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-park", "UMBRA_ROUTED_PARK");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    let ok = format!("routed: handler case={case} ok ");
    assert_eq!(control.matches(&ok).count(), 1, "{ok}");
    let native_answer = control.lines().find(|l| l.starts_with(&ok)).unwrap();
    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    assert_workspace_pristine(&run);
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"seed\n"
    );
    if case.starts_with("nest_closewait_") || case.starts_with("nest_extended_") {
        assert_eq!(log.matches("routed: handler close ok").count(), 1);
    }
    if case.starts_with("nest_extended_") {
        let saved = case.ends_with("gate");
        let tail = log.split_once("routed: handler close ok").unwrap().1;
        assert!(tail.contains(&format!("selection stub=7 parent=0 saved={saved} count=1")));
        assert!(tail.contains("want=-1 flags=19"));
        assert!(tail.contains(&format!("ownership saved={saved} parked=0")));
        if saved {
            assert!(
                !tail.contains("disposition pid=")
                    && !tail.contains("selection exit check")
                    && !tail.contains("selection consumed")
                    && !tail.contains("terminal reap")
            );
        } else {
            assert!(tail.contains("caught=true") && tail.contains("terminal reap"));
        }
    }
    // The notice reached the run once, at the named position.
    let position = if case.ends_with("_free") {
        None
    } else if case.starts_with("nest_wait_owner") {
        Some("wait")
    } else if case.contains("_gate") {
        Some("gate")
    } else {
        Some("entry")
    };
    let marks = log.matches("routed: check point notice position=").count();
    assert_eq!(marks, usize::from(position.is_some()));
    if let Some(position) = position {
        assert!(log.contains(&format!("routed: check point notice position={position}")));
    }
    // The notice was forwarded to the owner: at the protected wait's entry,
    // or at the close's entry or gate where it was sent.
    if let Some(position) = position {
        let (kind, position) = if case.starts_with("nest_wait_owner") {
            ("wait", "entry")
        } else {
            ("call", position)
        };
        let forward = format!("routed: forward kind={kind} position={position}");
        // Another child is alive here, so the thread is first asked about its
        // pending signals.
        // It takes this one then, and its handler runs before the wait begins.
        let before = case == "nest_wait_owner_wait_entry";
        assert_eq!(log.contains(&forward), !before, "{forward}");
        assert!(!before || log.contains("routed: handler call begins named=Some(1)"));
    }
    if case.ends_with("_gate_sig") {
        assert!(log.contains("routed: check point SIGUSR1 at the handler step"));
    }
    // The helper's own close returns natively; routed, the run ends first.
    if case.starts_with("nest_helper_") {
        let mark = format!("routed: handler case={case} helper closed");
        assert_eq!(control.matches(&mark).count(), 1, "{mark}");
        assert!(!log.contains(&mark), "{mark}");
    }
    let open = {
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = b"handler-open.txt".to_vec();
        path
    };
    if let Some(reason) = refusal {
        assert_eq!(run.status, Some(1));
        assert!(log.contains(reason), "{reason}");
        // Nothing answered after the refusal: neither the rest of the
        // handler nor the interrupted call.
        assert!(!log.contains(&ok));
        assert!(!log.contains(&format!("routed: handler case={case} after")));
        assert_eq!(read_through_client(&host, port, &open), None);
        if case.starts_with("nest_dup2_") {
            assert_eq!(
                read_through_client(&host, port, &shadow_path(&run)).unwrap(),
                b""
            );
        }
        assert_no_nfs_mount(&host, port, &[root], "after");
        return;
    }
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    assert_eq!(log.matches(&ok).count(), 1, "{ok}");
    let routed_answer = log.lines().find(|l| l.starts_with(&ok)).unwrap();
    assert_eq!(routed_answer, native_answer);
    if case.starts_with("nest_sibling_") {
        assert!(log.contains(&format!("routed: handler case={case} sibling advanced=0")));
    }
    if case.starts_with("nest_repeat_") {
        assert_eq!(
            log.matches(&format!("routed: handler case={case} repeat"))
                .count(),
            1
        );
    }
    if case.starts_with("nest_io_") {
        assert_eq!(std::fs::read(root.join("control")).unwrap(), b"AB");
        assert_eq!(
            read_through_client(&host, port, &shadow_path(&run)).unwrap(),
            b"AB"
        );
    }
    if case.starts_with("nest_open_") {
        assert_eq!(read_through_client(&host, port, &open).unwrap(), b"");
    }
    assert_no_nfs_mount(&host, port, &[root], "after");
    assert!(journal_records_completion(&run));
}

macro_rules! handler_tests {
    ($($name:ident: $case:literal, $refusal:expr;)*) => {$(
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            handler_pair($case, $refusal);
            eprintln!(concat!("\nrouted: ", stringify!($name), " verified"));
        }
    )*};
}

#[cfg(feature = "test-routed-park")]
const WRONG_RETURN: &str = "traced call or wrong return during SIGCHLD handler";

handler_tests! {
    routed_park_nest_close_entry: "nest_close_entry", None;
    routed_park_nest_close_gate: "nest_close_gate", None;
    routed_park_nest_close_gate_err: "nest_close_gate_err", None;
    routed_park_nest_same_entry: "nest_same_entry", None;
    routed_park_nest_same_gate: "nest_same_gate", None;
    routed_park_nest_same_gate_sig: "nest_same_gate_sig", Some("signal stop during SIGCHLD handler call");
    routed_park_nest_socket_entry: "nest_socket_entry", None;
    routed_park_nest_wait_entry: "nest_wait_entry", None;
    routed_park_nest_wait_gate: "nest_wait_gate", None;
    routed_park_nest_poll_gate: "nest_poll_gate", None;
    routed_park_nest_nochild_gate: "nest_nochild_gate", None;
    routed_park_nest_io_entry: "nest_io_entry", None;
    routed_park_nest_io_gate: "nest_io_gate", None;
    routed_park_nest_sibling_gate: "nest_sibling_gate", None;
    routed_park_nest_repeat_gate: "nest_repeat_gate", None;
    routed_park_nest_live_gate: "nest_live_gate", None;
    routed_park_nest_park_gate: "nest_park_gate", Some("handler wait would park");
    routed_park_nest_nested_gate: "nest_nested_gate", Some("signal stop during SIGCHLD handler call");
    routed_park_nest_open_gate: "nest_open_gate", Some("handler call outside the served set");
    routed_park_nest_dup2_entry: "nest_dup2_entry", Some("handler call outside the served set");
    routed_park_nest_wait_owner_entry: "nest_wait_owner_entry", Some("handler call during a protected wait or creation");
    routed_park_nest_wait_owner_wait_entry: "nest_wait_owner_wait_entry", None;
    routed_park_nest_spawn_gate: "nest_spawn_gate", Some("handler call outside the served set");
    routed_park_nest_wrong_return_entry: "nest_wrong_return_entry", Some(WRONG_RETURN);
    routed_park_nest_helper_entry: "nest_helper_entry", Some(WRONG_RETURN);
    routed_park_nest_write_gate: "nest_write_gate", None;
    routed_park_nest_close_free: "nest_close_free", None;
    routed_park_nest_wait_free: "nest_wait_free", None;
    routed_park_nest_open_free: "nest_open_free", None;
}

/// Every line the fixture printed that starts with `prefix`, sorted, repeats
/// kept. Each is one write, so a line of another process can only stand before it.
#[cfg(feature = "test-routed-park")]
fn printed(log: &str, prefix: &str) -> Vec<String> {
    let mut lines: Vec<_> = log
        .lines()
        .filter_map(|l| l.find(prefix).map(|at| l[at..].to_owned()))
        .collect();
    lines.sort();
    lines
}

/// A child's rewritten path stat or access check stops at its entry, its
/// parent then stops at an entry of its own, and only after that does the
/// child's return arrive
/// (#520). The parent's call is served as if nothing were pending (#608). An
/// answered case prints the native run's lines exactly (in either order), with
/// one reap and ECHILD after it. An ended case stops with `refusal` at the
/// child's return: the child prints no answer. The parent was released from its
/// entry by then, but the run can stop before it prints, so its line is absent
/// or is the native one, once. Neither the host's workspace nor the store
/// changes.
#[cfg(feature = "test-routed-park")]
fn stat_order_pair(case: &str, refusal: Option<&str>) {
    let (host, port) = fixture().expect("routed stat order needs the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-park", "UMBRA_ROUTED_PARK");
    std::fs::write(root.join("seed.txt"), b"seed\n").unwrap();
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    // The child exits 0 whatever its check answers, so a check the host
    // refuses is told apart here from a wrong routed answer.
    if case.contains("_existence") {
        assert!(
            control.contains("routed: stat_order child access rc=0 errno=0\n"),
            "precondition not met: the native existence check did not answer 0"
        );
    }
    let answers = |log: &str| printed(log, "routed: stat_order ");
    let native_answers = answers(&control);
    assert_eq!(native_answers.len(), 3);
    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    eprintln!("routed: {case} run exit {:?}", run.status);
    let busy = log
        .lines()
        .find(|l| l.contains("transaction pending") || l.contains("during pending stat"));
    assert_eq!(busy, None, "the parent's call was refused");
    // The forced order was reached, once each and in this order.
    // The parent's entry is the call the case names: a descriptor path query
    // for `_free`, a direct close or close_nocancel for the close cases, an
    // fstatfs for `_fstatfs`, a direct directory read, a read through the interposer, a close
    // through the interposer for `_release`, otherwise a direct stat.
    let parent = format!(
        "routed: check point parent entry call={}",
        match case {
            c if c.ends_with("_free") => "getpath",
            c if c.ends_with("_fstatfs") => "346",
            c if c.ends_with("_close_nocancel") => "399",
            c if c.ends_with("_close") => "6",
            c if c.ends_with("_release") => "close",
            c if c.ends_with("_getdirentries") => "344",
            c if c.ends_with("_read") => "read",
            c if c.ends_with("_getcwd") => "getcwd",
            _ => "470",
        }
    );
    let marks = [
        "routed: check point child stat entry",
        &parent,
        "routed: check point child return",
    ];
    assert_eq!(
        log.contains("call=read waits in its slot"),
        case == "stat_order_read"
    );
    let at: Vec<usize> = marks
        .iter()
        .map(|mark| {
            assert_eq!(log.matches(mark).count(), 1, "{mark}");
            log.find(mark).unwrap()
        })
        .collect();
    assert!(
        at.windows(2).all(|w| w[0] < w[1]),
        "check points out of order"
    );
    assert_workspace_pristine(&run);
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
    assert_eq!(
        std::fs::read(run.workspace.join("seed.txt")).unwrap(),
        b"seed\n"
    );
    // The store holds neither the destination nor a copy of the file both
    // calls stat. The directory case stats the workspace directory itself;
    // the store is checked only at these two names inside it.
    for leaf in [None, Some(b"seed.txt".as_slice())] {
        let mut path = shadow_path(&run);
        if let Some(leaf) = leaf {
            *path.last_mut().unwrap() = leaf.to_vec();
        }
        assert_eq!(read_through_client(&host, port, &path), None, "{leaf:?}");
    }
    assert_no_nfs_mount(&host, port, &[root], "after");
    // The platform control records each resume the supervisor asks for: the
    // child's release from its return stop (after the resume that ran its
    // rewritten stat) and the parent's release from its entry.
    let child_release = "routed: check point child resumed from return";
    let parent_release = "routed: check point parent resumed from entry";
    if let Some(reason) = refusal {
        assert_eq!(run.status, Some(1));
        assert!(log.lines().any(|l| l.contains(reason)), "{reason}");
        // The parent's call was served before the child's return was due.
        let served = log.find(parent_release).expect("the parent was not served");
        assert_eq!(log.matches(parent_release).count(), 1);
        assert!(served < log.find(marks[2]).unwrap(), "release order");
        // The made-up signal is refused inside the resume that would deliver
        // it, which the control has already printed. The others never get there.
        let asked = usize::from(case.ends_with("_signal"));
        assert_eq!(log.matches(child_release).count(), asked, "{child_release}");
        let parent = native_answers
            .iter()
            .filter(|l| l.starts_with("routed: stat_order parent "));
        let parent: Vec<_> = parent.cloned().collect();
        assert_eq!(parent.len(), 1);
        let seen = answers(log);
        assert!(
            seen.is_empty() || seen == parent,
            "only the parent's native answer, once: {seen:?}"
        );
        return;
    }
    // Each thread is released once: the parent from its entry while the
    // child's return is still withheld. Only a read that waits in its slot page
    // comes after it, because the platform accepts none while a call is open.
    for release in [child_release, parent_release] {
        assert_eq!(log.matches(release).count(), 1, "{release}");
    }
    let child_first = log.find(child_release) < log.find(parent_release);
    assert_eq!(child_first, case == "stat_order_read", "release order");
    assert_eq!(run.status, Some(0));
    assert_eq!(run.child_exit(), 0);
    assert_eq!(answers(log), native_answers);
    assert!(journal_records_completion(&run));
}

#[cfg(feature = "test-routed-park")]
const NO_AUTHORITY: &str = "signal-stop-identity: missing, stale, or consumed delivery authority";

macro_rules! stat_order_tests {
    ($($name:ident: $case:literal, $refusal:expr;)*) => {$(
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            stat_order_pair($case, $refusal);
            eprintln!(concat!("\nrouted: ", stringify!($name), " verified"));
        }
    )*};
}

stat_order_tests! {
    routed_stat_order: "stat_order", None;
    routed_stat_order_fault: "stat_order_fault", None;
    routed_stat_order_dir: "stat_order_dir", None;
    routed_stat_order_free: "stat_order_free", None;
    // Another process closes a routed descriptor while the child's stat
    // waits for its return (#520).
    routed_stat_order_close: "stat_order_close", None;
    routed_stat_order_close_nocancel: "stat_order_close_nocancel", None;
    // Any other routed call from another process: a directory read on the
    // traced stub, a read through the interposer.
    routed_stat_order_getdirentries: "stat_order_getdirentries", None;
    // The read waits in its slot page until the child's return. With the page
    // closed it stops at its call site and is served there.
    routed_stat_order_read: "stat_order_read", None;
    routed_stat_order_stopped_read: "stat_order_stopped_read", None;
    // The pending stat does not follow links (0x20), or is relative to an open
    // directory descriptor.
    routed_stat_order_nofollow: "stat_order_nofollow", None;
    routed_stat_order_nofollow_close_nocancel: "stat_order_nofollow_close_nocancel", None;
    routed_stat_order_nofollow_fstatfs: "stat_order_nofollow_fstatfs", None;
    routed_stat_order_atfd: "stat_order_atfd", None;
    // A working-directory query asks the overlay before the ordinary binding.
    routed_stat_order_getcwd: "stat_order_getcwd", None;
    // The pending call is an existence check with flags 0x30, or a check for
    // reading (`_access`) (#597).
    routed_stat_order_existence_access: "stat_order_existence_access", None;
    routed_stat_order_existence_access_release: "stat_order_existence_access_release", None;
    routed_stat_order_access: "stat_order_access", None;
    routed_stat_order_parent_nofollow: "stat_order_parent_nofollow", None;
    // An idle poll while the check is pending means nothing (#600).
    routed_stat_order_idle: "stat_order_idle", None;
    routed_stat_order_existence_access_idle: "stat_order_existence_access_idle", None;
    // The control makes every register read fail once the return is due. None
    // is made for the return of a call the kernel answered, so nothing fails.
    routed_stat_order_lost: "stat_order_lost", None;
    routed_stat_order_existence_access_lost: "stat_order_existence_access_lost", None;
    // Events the control makes up; the kernel sends none of these. A return
    // from an unknown thread cannot be resumed.
    routed_stat_order_wrong: "stat_order_wrong", Some("unknown or exited thread");
    routed_stat_order_existence_access_wrong: "stat_order_existence_access_wrong", Some("unknown or exited thread");
    // A return with the right thread and the root's task: the thread is found.
    // This says nothing about ownership, only that the event is not misused.
    routed_stat_order_task: "stat_order_task", None;
    // The return is replaced with a second entry of the same call, with the
    // return's registers. After an answer of 0 the kernel leaves 0 where the
    // path was, and a null path ends the run (#126). A real third process is in
    // the `routed_entries_*` cases.
    routed_stat_order_third: "stat_order_third", Some("null or overflowing pointer");
    routed_stat_order_existence_access_third: "stat_order_existence_access_third", Some(
        "null or overflowing pointer"
    );
    // A signal stop for which the platform issued no delivery authority.
    routed_stat_order_signal: "stat_order_signal", Some(NO_AUTHORITY);
    routed_stat_order_existence_access_signal: "stat_order_existence_access_signal", Some(NO_AUTHORITY);
    // The platform's own failures end the run as before.
    routed_stat_order_poll: "stat_order_poll", Some("check point poll failure");
    routed_stat_order_provider_deadline: "stat_order_provider_deadline", Some(
        "check point stop deadline expired"
    );
}

/// The root's existence check runs in the kernel while one child's close through
/// the interposer and then another child's fstat64 arrive, or the fstat64 and
/// then the close (`root_third_reverse*`) (#601). The platform forces that
/// order. Each child's call is served when it arrives (#608). An answered case
/// prints the native run's lines, each once. The made-up signal ends the run at
/// the check's return: the check has no answer. Umbra has answered both children
/// by then: the platform prints each one's release from its return before it
/// delivers the signal. The run can stop before a child prints, so each child's
/// line is absent or is the native one, once.
#[cfg(feature = "test-routed-park")]
fn root_third(case: &str, refusal: Option<&str>) {
    let (host, port) = fixture().expect("routed root third needs the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-park", "UMBRA_ROUTED_PARK");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    for folder in [root, workspace.as_path()] {
        std::fs::write(folder.join("seed.txt"), b"seed\n").unwrap();
        std::fs::write(folder.join("check.txt"), b"check\n").unwrap();
    }
    let answers = |log: &str| printed(log, "routed: root_third ");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    let kind = if case.ends_with("_pipe") {
        "type=10000 size=0"
    } else {
        "type=100000 size=5"
    };
    let expected = [
        "routed: root_third check rc=0 errno=0".to_owned(),
        "routed: root_third close rc=0 errno=0 gone=-1 errno=9".to_owned(),
        "routed: root_third done".to_owned(),
        format!("routed: root_third fstat rc=0 errno=0 {kind}"),
    ];
    assert!(
        native.status.success() && answers(&control) == expected,
        "precondition not met: the native run did not give the expected answers"
    );
    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    eprintln!("routed: {case} run exit {:?}", run.status);
    let points: Vec<_> = log
        .lines()
        .filter_map(|l| l.strip_prefix("routed: check point "))
        .collect();
    let calls = if case.starts_with("root_third_reverse") {
        ["fstat", "close"]
    } else {
        ["close", "fstat"]
    };
    let mut order = vec![
        "deliver check entry".to_owned(),
        "check runs".to_owned(),
        "check ran in the kernel".to_owned(),
    ];
    for call in calls {
        order.push(format!("deliver {call} entry"));
        order.push(format!("{call} runs"));
        order.push(format!("{call} is released"));
    }
    order.push("deliver check return".to_owned());
    // The made-up signal is refused inside this resume, once it is printed.
    order.push("check is released".to_owned());
    // The kernel answers for a pipe, so that return may come after the check's.
    let own = |points: &mut Vec<String>| {
        let released = |p: &String| case.ends_with("_pipe") && p == "fstat is released";
        let at = points.iter().position(released);
        at.map(|at| (at, points.remove(at)))
    };
    let mut points: Vec<_> = points.into_iter().map(str::to_owned).collect();
    let (seen, asked) = (own(&mut points), own(&mut order));
    assert_eq!(
        seen.is_some(),
        asked.is_some(),
        "the pipe's fstat was released"
    );
    if let Some((at, _)) = seen {
        let runs = points.iter().position(|p| p == "fstat runs");
        assert!(
            runs.is_some_and(|runs| runs < at),
            "the pipe's fstat ran first"
        );
    }
    if let Some(reason) = refusal {
        assert!(log.lines().any(|l| l.contains(reason)), "{reason}");
        assert_eq!(run.status, Some(1));
        let seen = answers(log);
        let once = seen.windows(2).all(|pair| pair[0] != pair[1]);
        let children = [&expected[1], &expected[3]];
        assert!(
            once && seen.iter().all(|line| children.contains(&line)),
            "only the children's native answers, each once: {seen:?}"
        );
    } else {
        assert_eq!(run.status, Some(0));
        assert_eq!(run.child_exit(), 0);
        assert_eq!(answers(log), expected);
        assert!(journal_records_completion(&run));
    }
    assert_eq!(points, order, "check points");
    let mut names: Vec<_> = std::fs::read_dir(&run.workspace)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["check.txt", "seed.txt"], "the workspace changed");
    for (leaf, bytes) in [
        ("seed.txt", b"seed\n".as_slice()),
        ("check.txt", b"check\n"),
    ] {
        assert_eq!(std::fs::read(run.workspace.join(leaf)).unwrap(), bytes);
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = leaf.as_bytes().to_vec();
        assert_eq!(read_through_client(&host, port, &path), None, "{leaf}");
    }
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[root], "after");
}

macro_rules! root_third_tests {
    ($($name:ident: $case:literal, $refusal:expr;)*) => {$(
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            root_third($case, $refusal);
            eprintln!(concat!("\nrouted: ", stringify!($name), " verified"));
        }
    )*};
}

root_third_tests! {
    routed_stat_order_root_third_file: "root_third_file", None;
    routed_stat_order_root_third_pipe: "root_third_pipe", None;
    routed_stat_order_root_third_signal: "root_third_signal", Some(NO_AUTHORITY);
    routed_stat_order_root_third_reverse_file: "root_third_reverse_file", None;
    routed_stat_order_root_third_reverse_signal: "root_third_reverse_signal", Some(NO_AUTHORITY);
}

/// Calls of other processes that arrive while one process's path check is
/// pending in the kernel (#608). A case is `<pending>[@child]:<kinds>:<turn>`,
/// see `experiments/fixtures/routed-entries.c`: one more process per kind, all
/// answered, printed and acknowledged before the pending call's return is
/// delivered. `native/entry_order.rs` forces that order and checks each caller,
/// its call and the pending call's arguments. It delivers an answer Umbra gives
/// itself first, wherever that is in the queue, so these cases do not show which
/// event production picks when an older one is queued (#622).
#[cfg(feature = "test-routed-park")]
fn entries(case: &str) {
    let (host, port) = fixture().expect("routed entries need the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-entries", "UMBRA_ROUTED_ENTRIES");
    const FILES: [(&str, &[u8]); 2] = [("data.txt", b"0123456789"), ("gate.txt", b"gate\n")];
    let tree = |folder: &Path| {
        std::fs::create_dir_all(folder.join("d")).unwrap();
        for (name, bytes) in FILES {
            std::fs::write(folder.join(name), bytes).unwrap();
        }
        for name in ["d/a", "d/b"] {
            std::fs::write(folder.join(name), b"").unwrap();
        }
    };
    // Every name with its size and change times: nothing may touch the tree.
    let snapshot = |folder: &Path| {
        use std::os::unix::fs::MetadataExt;
        let mut seen: Vec<_> = [folder.to_owned(), folder.join("d")]
            .iter()
            .flat_map(|part| std::fs::read_dir(part).unwrap())
            .map(|entry| {
                let path = entry.unwrap().path();
                let meta = path.symlink_metadata().unwrap();
                let times = (
                    meta.mtime(),
                    meta.mtime_nsec(),
                    meta.ctime(),
                    meta.ctime_nsec(),
                );
                (path, meta.mode(), meta.len(), times)
            })
            .collect();
        seen.sort();
        seen
    };
    // Each of these lines is one write. A line that another process writes in
    // pieces may surround it, so it is looked for anywhere in a line.
    let lines = |log: &str| {
        let mut found: Vec<_> = log
            .lines()
            .filter_map(|l| l.find("routed: entries ").map(|at| &l[at..]))
            .map(|l| l.trim_end().to_owned())
            .collect();
        found.sort();
        found
    };

    let mut parts = case.split(':');
    let (owner, kinds, turn) = (
        parts.next().unwrap(),
        parts.next().map_or(vec![], |k| k.split('+').collect()),
        parts.next(),
    );
    // The answers, written down here and not taken from either run.
    let mut expected = Vec::new();
    // The control's lines; `true` marks a call the kernel answers.
    let mut calls = Vec::new();
    for (at, kind) in kinds.iter().enumerate() {
        let (label, kernel, answer) = match *kind {
            "open" => ("i1", false, "rc=0 errno=0 reads 10 <0123456789>"),
            "read" => ("i2", false, "rc=2 errno=0 <01>"),
            "write" => ("i3", false, "rc=3 errno=0"),
            "close" => ("i4", false, "rc=0 errno=0 then getfd=-1 errno=9"),
            "getfd" => ("i5", false, "rc=0 errno=0"),
            "getcwd" => ("i6", false, "rc=0 errno=0 absolute=1"),
            "seek" => ("i9", false, "rc=3 errno=0 then 2 <34>"),
            "fstat" => ("c339", false, "rc=0 errno=0 type=100000 size=10"),
            "list" => ("c344", false, "rc=0 errno=0 entries=411"),
            "readlink" => ("c58", false, "rc=8 errno=0 <data.txt>"),
            "stat" => ("c470", true, "rc=0 errno=0 type=100000 size=10"),
            "access" => ("c466", true, "rc=0 errno=0"),
            "pipe" => ("c339", true, "rc=0 errno=0 type=10000 size=0"),
            // Its call enters before the pending one; what arrives is the return.
            "return" => ("return", false, "rc=0 errno=0 type=10000 size=0"),
            "fork" => ("fork", false, "rc=0 errno=0 status=500"),
            "spawn" => ("spawn", false, "rc=0 errno=0 status=500"),
            "signal" => (
                "signal",
                false,
                "rc=0 errno=0 handled=1 handler fstat rc=0 size=10",
            ),
            "end" => ("end", false, ""),
            other => panic!("unknown kind {other}"),
        };
        let index = at + 1;
        let status = if *kind == "end" { "700" } else { "0" };
        expected.push(format!("routed: entries exit {index} status={status}"));
        if *kind != "end" {
            expected.push(format!("routed: entries other {index} {kind} {answer}"));
        }
        calls.push((index, label, kernel));
    }
    let shape = match owner.split_once('@') {
        Some((shape, "child")) => shape,
        _ => owner,
    };
    let mut order = Vec::new();
    if turn.is_some() {
        let (gate, answer) = match shape {
            "exist" => ("c466 folder=current name=gate.txt flags=0x30 mask=0x0", ""),
            "readok" => ("c466 folder=current name=gate.txt flags=0x0 mask=0x4", ""),
            "execok" => ("c466 folder=current name=gate.txt flags=0x10 mask=0x1", ""),
            "stat" => (
                "c470 folder=current name=gate.txt flags=0x0 mask=0x0",
                " type=100000 size=5",
            ),
            "dirstat" => (
                "c470 folder=descriptor name=gate.txt flags=0x0 mask=0x0",
                " type=100000 size=5",
            ),
            other => panic!("unknown pending call {other}"),
        };
        // gate.txt has mode 0644: the check for running it answers EACCES.
        let result = if shape == "execok" {
            "rc=-1 errno=13"
        } else {
            "rc=0 errno=0"
        };
        expected.push(format!("routed: entries pending {shape} {result}{answer}"));
        expected.push("routed: entries done".to_owned());
        let backward = turn == Some("b");
        if backward {
            calls.reverse();
        }
        order.push(format!("arm others={} backward={backward}", calls.len()));
        order.push(format!("enter pending {gate}"));
        for (index, label, kernel) in &calls {
            order.push(format!("enter {index} {label}"));
            // These three name an event, not a call that waits for an answer.
            if !kernel && !matches!(*label, "return" | "fork" | "spawn" | "signal" | "end") {
                order.push(format!("answer {index} by Umbra"));
            }
        }
        for (index, ..) in calls.iter().rev().filter(|(_, _, kernel)| *kernel) {
            order.push(format!("answer {index} by the kernel"));
        }
        order.push("answer pending by the kernel".to_owned());
    } else {
        expected.push("routed: entries last call follows".to_owned());
    }
    expected.sort();

    // Printed before each run: a run that hangs prints nothing after it.
    eprintln!("\nrouted: native {case} starts");
    let control = root.join("control");
    tree(&control);
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(control.join("out.txt"))
        .output()
        .unwrap();
    let native_log = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{native_log}");
    assert!(
        native.status.success() && lines(&native_log) == expected,
        "precondition not met: the native run did not give the expected answers"
    );

    let workspace = root.join("workspace");
    tree(&workspace);
    let before = snapshot(&workspace.canonicalize().unwrap());
    assert_no_nfs_mount(&host, port, &[root], "before");
    eprintln!("routed: supervised {case} starts");
    let run = launch_seeded(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    eprintln!("routed: {case} run exit {:?}", run.status);
    assert!(
        !log.contains("precondition not met"),
        "the order's setup failed"
    );
    let refusal = log
        .lines()
        .find(|l| l.contains("InvalidState during ") || l.contains("transaction pending"));
    assert_eq!(refusal, None, "{case}: the run was refused");
    let (acknowledged, points): (Vec<_>, Vec<_>) = log
        .lines()
        .filter_map(|l| Some(l.split_once("routed: entry order ")?.1))
        .partition(|l| l.starts_with("acknowledged "));
    assert_eq!(points, order, "{case}: order of calls and answers");
    let answered = kinds.iter().filter(|kind| **kind != "end").count();
    assert_eq!(acknowledged.len(), answered, "{case}: acknowledgements");
    assert_eq!(run.status, Some(0), "{case}: run exit");
    assert_eq!(run.child_exit(), 0, "{case}: program exit");
    assert_eq!(lines(log), expected, "{case}: answers");
    // The pending caller had no answer while the others printed theirs.
    if let Some(pending) = log.find("routed: entries pending ") {
        let last = log.rfind("routed: entries other ");
        assert!(
            last < Some(pending),
            "{case}: the pending call answered early"
        );
    }
    assert!(journal_records_completion(&run));

    assert_eq!(snapshot(&run.workspace), before, "the workspace changed");
    for (name, bytes) in FILES {
        assert_eq!(std::fs::read(run.workspace.join(name)).unwrap(), bytes);
    }
    let made: Option<&[u8]> = match (turn, kinds.contains(&"write")) {
        (None, _) => None,
        (_, true) => Some(b"abce\n"),
        _ => Some(b"made\n"),
    };
    for (name, bytes) in [("gate.txt", None), ("data.txt", None), ("made.txt", made)] {
        let mut path = shadow_path(&run);
        *path.last_mut().unwrap() = name.as_bytes().to_vec();
        let stored = read_through_client(&host, port, &path);
        assert_eq!(stored.as_deref(), bytes, "{name}");
    }
    assert_host_write_root_empty(&run);
    assert_no_nfs_mount(&host, port, &[root], "after");
}

macro_rules! entries_tests {
    ($($(#[$note:meta])* $name:ident: $($case:literal),+;)*) => {$(
        $(#[$note])*
        #[cfg(feature = "test-routed-park")]
        #[test]
        fn $name() {
            for case in [$($case),+] {
                entries(case);
            }
            eprintln!(concat!("\nrouted: ", stringify!($name), " verified"));
        }
    )*};
}

entries_tests! {
    routed_entries_seek_open: "exist:seek+open:f", "exist:seek+open:b";
    routed_entries_open_close: "exist:open+close:f", "exist:open+close:b";
    routed_entries_fstat_seek: "exist:fstat+seek:f", "exist:fstat+seek:b";
    routed_entries_close_fstat_open: "exist:close+fstat+open:f";
    routed_entries_fstat_close_open: "exist:fstat+close+open:f";
    routed_entries_mixed:
        "exist:open+read+write+seek+close+getfd+getcwd+fstat+stat+access+readlink+list:f";
    routed_entries_mixed_reverse:
        "exist:open+read+write+seek+close+getfd+getcwd+fstat+stat+access+readlink+list:b";
    routed_entries_mixed_child_owner:
        "dirstat@child:open+read+write+seek+close+getfd+getcwd+fstat+stat+access+readlink+list:f";
    /// #604: a process starts.
    routed_entries_start: "exist:open+fork:f", "exist:open+spawn:f";
    /// #604: a process ends.
    routed_entries_end: "exist:open+end:f";
    /// #605: another process's kernel call returns.
    routed_entries_return: "exist:open+return:f";
    /// #606: a call on a host descriptor, which Umbra does not answer.
    routed_entries_host_descriptor: "exist:open+pipe:f";
    routed_entries_getcwd: "exist:getcwd:f";
    /// Two processes in all.
    routed_entries_two_processes: "exist:open:f", "stat:close:f";
    routed_entries_folder_stat_counts: "dirstat:open:f", "dirstat:open+seek:f",
        "dirstat:open+read+seek+close+fstat+getfd+stat+access:f";
    routed_entries_access_mask_counts: "readok:open:f", "execok:open+seek:f",
        "readok:open+read+seek+close+fstat+getfd+stat+access:f";
    /// A real signal whose handler makes a call of its own.
    routed_entries_signal: "exist:open+signal:f";
    routed_entries_last_call: "last_call";
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_single() {
    park_pair("single", None);
    eprintln!("\nrouted: routed_park_single verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_exec_reply() {
    park_pair("exec_reply", None);
    eprintln!("\nrouted: routed_park_exec_reply verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_competing() {
    park_pair("competing", None);
    eprintln!("\nrouted: routed_park_competing verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_all_parked() {
    park_pair("all_parked", None);
    eprintln!("\nrouted: routed_park_all_parked verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_reverse() {
    park_pair("reverse", None);
    eprintln!("\nrouted: routed_park_reverse verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_overlap() {
    park_pair("overlap", None);
    eprintln!("\nrouted: routed_park_overlap verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_handler_ack() {
    park_pair("handler_ack", None);
    eprintln!(
        "\nrouted: routed_park_handler_ack verified: sibling held during SIGCHLD; outer wait reaps instead of handler (#242)"
    );
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_two_children() {
    park_pair("two", None);
    eprintln!("\nrouted: routed_park_two_children verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_siginfo() {
    park_pair("siginfo", None);
    eprintln!("\nrouted: routed_park_siginfo verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_caught_close() {
    park_pair(
        "caught_close",
        Some("park: traced call during SIGCHLD handler"),
    );
    eprintln!("\nrouted: routed_park_caught_close verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_worker_close() {
    // The kernel gives the signal to the first thread. Its handler closes a descriptor
    // while the worker's wait stays parked, as natively.
    park_pair("worker_close", None);
    eprintln!("\nrouted: routed_park_worker_close verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_disposition() {
    for case in ["default", "caught", "worker", "change"] {
        park_pair(case, None);
    }
    for case in ["ignored", "nocldwait"] {
        park_pair(case, Some("park: SIGCHLD ignored or no-child-wait"));
    }
    park_pair("unavailable", Some("park: SIGCHLD action unavailable"));
    park_pair("interrupt", Some("park: caught SIGCHLD without SA_RESTART"));
    eprintln!("\nrouted: routed_park_disposition verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_nested_suspend() {
    park_pair("nested", None);
    eprintln!("\nrouted: routed_park_nested_suspend verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_spawn_entry() {
    park_pair("spawn_entry", None);
    eprintln!("\nrouted: routed_park_spawn_entry verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_spawn_gate() {
    park_pair("spawn_gate", None);
    eprintln!("\nrouted: routed_park_spawn_gate verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_ordinary_handler() {
    park_pair("ordinary_handler", None);
    eprintln!("\nrouted: routed_park_ordinary_handler verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_ordinary_seek() {
    park_pair("seek", None);
    eprintln!("\nrouted: routed_park_ordinary_seek verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_park_ordinary_poll() {
    park_pair("poll", None);
    eprintln!("\nrouted: routed_park_ordinary_poll verified");
}

#[cfg(feature = "test-routed-park")]
fn selection_pair(case: &str, refusal: Option<&str>) {
    let (host, port) = fixture().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "routed-park", "UMBRA_ROUTED_PARK");
    let native = Command::new(&prog)
        .args(["native", case])
        .arg(root.join("control"))
        .output()
        .unwrap();
    let control = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native {case}\n{control}");
    assert!(native.status.success());
    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &["routed", case], &[]);
    let log = &run.stderr;
    for line in log.lines() {
        eprintln!("routed: {line}");
    }
    assert_workspace_pristine(&run);
    assert!(!run.destination.exists());
    assert_host_write_root_empty(&run);
    let nested = matches!(
        case,
        "sel_queued" | "sel_nested" | "sel_recorded" | "sel_null"
    );
    let stub = if case == "sel_stub" { 7 } else { 400 };
    let count = match case {
        "sel_multi" | "sel_mixed" => 2,
        "sel_miss" => 0,
        _ => 1,
    };
    let flags = match case {
        "sel_two" => 2,
        "sel_sixteen" => 16,
        "sel_bits" => 65,
        _ => 19,
    };
    let who = match case {
        "sel_positive" | "sel_miss" => 1,
        "sel_group" => 0,
        _ => -1,
    };
    let start = format!(
        "selection stub={stub} parent={} saved=false count={count}",
        usize::from(nested)
    );
    let tail = log.split_once(&start).unwrap().1;
    assert!(tail.contains(&format!("want={who} flags={flags}")));
    let require = |m: &str| assert!(tail.contains(m), "{case}: missing {m}");
    if count == 1 && flags == 19 && who == -1 && case != "owner" {
        require("ownership saved=false parked=0 pending=0");
        require("disposition pid=");
        if !matches!(case, "sel_ignore" | "sel_nowait" | "sel_unavailable") {
            require(if nested {
                "caught=true"
            } else {
                "caught=false"
            });
        }
    }
    match case {
        "owner" => {
            require("ownership saved=false parked=1");
            assert!(!tail.contains("disposition pid="));
        }
        "sel_stop" => {
            require("held control T11");
            require("stopped=true waking=false");
        }
        "sel_wake" => {
            require("wake sent outstanding=true");
            require("stopped=false waking=true");
        }
        "sel_empty" => {
            assert!(
                control.contains("answer got=0 status=123 ")
                    && control.contains("released and reaped expected child status=9472")
            );
            require("selection child=1 ready=false caught=false stopped=false waking=false");
            assert!(
                !tail.contains("held control")
                    && !tail.contains("wake sent")
                    && !tail.contains("checking terminal")
            );
            assert!(tail
                .split_once("selection exit check")
                .unwrap()
                .1
                .contains(refusal.unwrap()));
        }
        "sel_mixed" => require("multiple done=false true"),
        "sel_multi" => require("multiple done=true true"),
        "sel_ignore" => assert!(log.contains("action ignore=1 nowait=0")),
        "sel_nowait" => assert!(log.contains("action ignore=0 nowait=1")),
        "sel_signal" | "sel_pipe" | "sel_term" | "sel_queued" | "sel_x_report" => {
            let number = match case {
                "sel_signal" => {
                    assert!(log.contains("test forwarding T09"));
                    9
                }
                "sel_term" => 15,
                _ => 13,
            };
            let (child, ordered) = if case == "sel_queued" {
                let mut rest = tail;
                for mark in [
                    "target=2 recorded=false kind=queued",
                    "ready=false caught=true",
                    "selection exit check",
                    "selection consumed exit=true",
                ] {
                    rest = rest.split_once(mark).unwrap().1;
                }
                (2, rest)
            } else {
                (
                    1,
                    tail.split_once("target=1 recorded=true kind=X").unwrap().1,
                )
            };
            let proof = format!("proof child={child} kind=X number={number}\n");
            let after = ordered.split_once(&proof).unwrap().1;
            assert!(control.contains(&format!("answer matched=1 status={number}\n")));
            assert!(control.contains("repeat result=-1 errno=10 status=123"));
            if run.status == Some(1)
                && after.contains("wait process-group/stopped/continued selection")
            {
                assert!(!log.contains("routed: answer") && !tail.contains("terminal reap"));
                assert_eq!(
                    tail.matches("selection exit check").count(),
                    usize::from(child == 2)
                );
                assert_eq!(
                    tail.matches("selection consumed").count(),
                    usize::from(child == 2)
                );
                panic!("{case}: wait process-group/stopped/continued selection after X{number}");
            }
            if case == "sel_x_report" {
                assert!(after
                    .split_once("supplied normal status 9472")
                    .unwrap()
                    .1
                    .contains("selection unexpected report"));
            } else {
                assert!(after.contains("answer matched=1"));
            }
        }
        "sel_nested" => {
            require("target=2 recorded=false kind=queued");
            require("ready=false caught=true");
            require("selection consumed exit=true");
        }
        "sel_recorded" | "sel_null" => {
            require("target=2 recorded=true kind=W");
            require("ready=true caught=true");
        }
        "sel_group" | "sel_positive" | "sel_bits" | "sel_miss" => (),
        _ => require("target=1 recorded=true kind=W"),
    }
    assert_eq!(
        tail.matches("selection exit check").count(),
        usize::from(matches!(case, "sel_nested" | "sel_queued" | "sel_empty"))
    );
    assert_eq!(
        tail.matches("selection consumed").count(),
        usize::from(matches!(case, "sel_nested" | "sel_queued"))
    );
    let forced = matches!(
        case,
        "sel_echild" | "sel_zero" | "sel_wrong" | "sel_report" | "sel_x_report"
    );
    if forced || (refusal.is_none() && case != "sel_miss") {
        require(&format!("checking terminal null={}", case == "sel_null"));
    }
    if case == "sel_zero" {
        require("outcome=Success { return_value: 0 }");
    }
    if let Some(reason) = refusal {
        assert_eq!(run.status, Some(1));
        require(reason);
        assert!(
            !log.contains("routed: answer")
                && !tail.contains("terminal reap")
                && !tail.contains("terminal resume")
        );
        return;
    }
    if case != "sel_miss" {
        assert_eq!(tail.matches("terminal reap").count(), 1);
        require("terminal resume");
        require(&start.replace("count=1", "count=0"));
    }
    assert_eq!(
        run.status,
        Some(0),
        "selection refused: {}",
        log.contains("wait process-group/stopped/continued selection")
    );
    for line in control.lines() {
        assert_eq!(log.matches(line).count(), 1, "{line}");
    }
    assert_park_completion(&run, &host, port, root);
    if nested {
        for mark in ["enrolled child=2", "retiring child=2"] {
            assert_eq!(log.matches(mark).count(), 1, "{mark}");
        }
        assert_eq!(
            read_through_client(&host, port, &shadow_path(&run)).unwrap(),
            b"ABCD"
        );
        eprintln!("routed: two children NFS ABCD host absent");
    } else if case == "sel_any" {
        assert!(log.contains("target=1 recorded=true"));
    }
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_terminal_any() {
    selection_pair("sel_any", None);
    eprintln!("routed: routed_wait_terminal_any verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_terminal_nested() {
    selection_pair("sel_nested", None);
    eprintln!("routed: routed_wait_terminal_nested verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_handler_control() {
    handler_pair("nest_closewait_entry", None);
    handler_pair("nest_closewait_free", None);
    eprintln!("routed: routed_wait_handler_control verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_selection_limits() {
    let reason = "wait process-group/stopped/continued selection";
    selection_pair("sel_stub", None);
    selection_pair("sel_miss", None);
    selection_pair("sel_unavailable", Some("park: SIGCHLD action unavailable"));
    selection_pair("owner", Some("selection owner conflict"));
    handler_pair("nest_extended_gate", Some("selection owner conflict"));
    for case in [
        "sel_group",
        "sel_positive",
        "sel_bits",
        "sel_mixed",
        "sel_multi",
        "sel_stop",
        "sel_wake",
        "sel_empty",
    ] {
        selection_pair(case, Some(reason));
    }
    eprintln!("routed: routed_wait_selection_limits verified");
}

#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_recorded() {
    for c in ["sel_recorded", "sel_null"] {
        selection_pair(c, None);
    }
    eprintln!("routed: routed_wait_recorded verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_extended_free() {
    handler_pair("nest_extended_free", None);
    eprintln!("routed: routed_wait_extended_free verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_return_checks() {
    for (c, r) in [
        ("sel_echild", "selection ECHILD after proof"),
        ("sel_zero", "selection unexpected PID or zero"),
        ("sel_wrong", "selection unexpected PID or zero"),
        ("sel_report", "selection unexpected report"),
        ("sel_x_report", "selection unexpected report"),
    ] {
        selection_pair(c, Some(r));
    }
    eprintln!("routed: routed_wait_return_checks verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_two() {
    selection_pair(
        "sel_two",
        Some("wait process-group/stopped/continued selection"),
    );
    eprintln!("routed: routed_wait_two verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_sixteen() {
    selection_pair(
        "sel_sixteen",
        Some("wait process-group/stopped/continued selection"),
    );
    eprintln!("routed: routed_wait_sixteen verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_signal() {
    selection_pair("sel_signal", None);
    eprintln!("routed: routed_wait_signal verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_signal_pipe() {
    selection_pair("sel_pipe", None);
    eprintln!("routed: routed_wait_signal_pipe verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_signal_term() {
    selection_pair("sel_term", None);
    eprintln!("routed: routed_wait_signal_term verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_signal_queued() {
    selection_pair("sel_queued", None);
    eprintln!("routed: routed_wait_signal_queued verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_ignore() {
    selection_pair("sel_ignore", Some("park: SIGCHLD ignored or no-child-wait"));
    eprintln!("routed: routed_wait_ignore verified");
}
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_wait_nowait() {
    selection_pair("sel_nowait", Some("park: SIGCHLD ignored or no-child-wait"));
    eprintln!("routed: routed_wait_nowait verified");
}

/// Trivial routed calls answer as they do natively: fstatfs and close successes,
/// their EBADF failures, the order of successes and failures, the values the program
/// keeps in callee-saved registers across the calls, and a signal handler's own
/// calls. Only the fstatfs answer differs, because it describes the run's store.
#[cfg(feature = "test-routed-park")]
#[test]
fn routed_call_floor_parity() {
    let (host, port) = fixture().expect("routed call floor parity needs the NFS fixture");
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let prog = fixture_binary(root, "callparity", "UMBRA_CALLPARITY");
    let parity_lines = |stream: &str| -> Vec<String> {
        stream
            .lines()
            .filter(|l| l.starts_with("routed: parity "))
            .map(str::to_owned)
            .collect()
    };

    let native_dir = root.join("native");
    std::fs::create_dir_all(&native_dir).unwrap();
    std::fs::write(native_dir.join("seed.txt"), b"seed\n").unwrap();
    let native = Command::new(&prog)
        .arg(native_dir.join("out.txt"))
        .output()
        .unwrap();
    let native_log = String::from_utf8_lossy(&native.stderr);
    eprintln!("\nrouted: native\n{native_log}");
    assert!(native.status.success(), "the native run failed");
    let native_lines = parity_lines(&native_log);

    assert_no_nfs_mount(&host, port, &[root], "before");
    let run = launch(root, &host, port, &prog, &[], &[]);
    for line in run.stderr.lines() {
        eprintln!("routed: {line}");
    }
    let routed_lines = parity_lines(&run.stderr);
    let kinds = [
        "fstatfs-ok",
        "close-ok",
        "refusals",
        "order",
        "preserved",
        "handler",
        "done",
    ];
    for lines in [&native_lines, &routed_lines] {
        let seen: Vec<&str> = lines
            .iter()
            .map(|l| l["routed: parity ".len()..].split(' ').next().unwrap())
            .collect();
        assert_eq!(seen, kinds, "parity lines missing or out of order");
    }
    let fstatfs = &routed_lines[0];
    assert!(
        fstatfs.starts_with("routed: parity fstatfs-ok n=200 nonzero_rc=0 distinct_answers=1 ")
            && fstatfs.ends_with(" fstypename=umbra"),
        "routed fstatfs answers: {fstatfs}"
    );
    assert_eq!(
        routed_lines[1..],
        native_lines[1..],
        "routed answers differ from the native run"
    );
    assert_eq!(routed_lines[6], "routed: parity done failed_mask=0");
    assert_eq!(run.status, Some(0), "the routed run failed");
    assert_workspace_pristine(&run);
    assert_host_write_root_empty(&run);
    eprintln!("routed: routed_call_floor_parity verified");
}
