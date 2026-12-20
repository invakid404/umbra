# umbra-storage-nfs

Live NFSv4 storage backend for Umbra. This README covers this crate's mounted
provider, binary, and tests. Direct Umbra dependencies are
`umbra-core` and `umbra-storage`; native access via `libc`, IDs via
`uuid`, provider options via `serde_json`, and
probe-timeout warnings via `tracing`.

`NfsStorage` implements run lifecycle, bounded file I/O, directory paging
and supported mutations through `umbra_storage::Storage` against an
externally managed NFSv4 mount. Hard links, logical symlinks, xattrs,
kernel-shadow qualification and strict remote persistence are unsupported.

`connect` validates an existing exact NFSv4 mount before any run I/O. A backend
built with `new` advertises `mounted-nfsv4-v1` only after `open_run` performs that
validation; configuration alone never earns the capability. `experimental-open-rewrite-v1` is
advertised alongside it, since runs supply real physical paths for kernel syscall
rewriting and the sandbox write root. `ownership-fidelity-v1` is advertised only
after `open_run` **probes the live export** and the probe succeeds: whether an
ownership update is honoured belongs to the export, not to this crate, so the
syscall being available proves nothing. The probe creates a fresh `0o700`
scratch directory at `<run_parent>/.umbra-probes/<uuid>`, outside every run, and
sets it to the ownership it already has — a real SETATTR on the wire that
changes nothing, deliberately not `chown(-1, -1)`, which carries no owner
attribute and which a client may answer locally — then removes it. Keeping it out
of the run means a late probe can never disturb a flush, which stamps and
revalidates everything under the run directory and would otherwise treat the
probe's ctime change as a barrier violation. The scratch directory must share the
run directory's device or the probe answers "not qualified", and the probe needs
write access to `run_parent`, so a reopen-only deployment whose `run_parent` is
read-only is not qualified. Any failure, including the
`ENOTSUP` an export that refuses chown returns, answers "not qualified" and the
name is omitted; the probe never fails `open_run`. `open_run` waits at most
1.5 seconds for the probe, which runs on its own thread: an export that has not
answered by then is likewise not qualified, with a `tracing` warning, and the
stalled SETATTR is left to complete on its own. At most sixteen probe threads run
per backend at once; once that many are outstanding a further open answers
silently without starting another, so a wedged mount strands at most sixteen. Only
the probe is bounded by that wait. The mount validation and run-layout I/O before it
(walking to `run_parent`, creating and validating the run directory, reading its
manifest) run on a separate thread too, and `open_run` waits at most 3 seconds
for them: past that, `open_run` fails with `StorageUnavailable` and a `tracing` warning,
publishes no binding, and does not mark the provider's retained failure state. The
stalled thread finishes on its own, with its own failure state, which is discarded.
Nothing is rolled back. Late layout work stays inside `<run_parent>/<run-id>/`, and a
run whose layout never completed is refused on reopen, because the manifest is written
last. At most four stalled layout threads are allowed per provider instance. During
an NFSv4 server grace period, `open_run` may fail at three seconds instead of
succeeding later. The layout and probe bounds are sized to fit inside the default
IPC deadline, so when the provider is reached over IPC their outcome surfaces first
rather than the transport killing the provider. A read-only run is never
probed and never advertises it, since the probe is itself a mutation that run
would refuse. The qualification is per run and is dropped by `close_run`.
Nothing here advertises remote durability:
`strict_remote_persistence` stays false and `durability` stays `Local`, because
the boundary reached is the client fsync.
Construction does not mount anything. `NfsStorage::new` retains the config and
defers validation to `open_run`; `NfsStorage::connect` validates eagerly.

## Public API

- `NfsStorage::new(NfsStorageConfig)` — lazy, retains config; validation
  runs on `open_run`.
- `NfsStorage::connect(NfsStorageConfig)` — eager, validates config +
  negotiated NFSv4 before returning (used by the provider `main.rs`).
- `NfsStorage::mount_root()` — current runtime mount point.
- `NfsStorageConfig { mount_root, run_parent, root_anchor, control_anchor }`
  with `NfsStorageConfig::new(mount)` and
  `NfsStorageConfig::from_options(json_bytes)` for the provider handshake.

<!-- memoria:section id="shipped-behavior" files="src/operations.rs src/mount.rs src/native.rs" guidance="../../docs/guides/reviewing-provider-ops.md" -->
## Shipped behavior

- **Mount validation** (`src/mount.rs`): parses `/sbin/mount` output with
  byte-preserving octal-escape unescaping, and on macOS reads
  `/usr/bin/nfsstat -m` for the *Current mount parameters* scoped to the
  exact mount path. Requires negotiated NFSv4 (`vers=4`, `nfsvers=4`, or
  `4.X`); rejects wrong filesystem, a different mount path, and downgraded
  `vers=3` even when v4 was originally requested. Two unit tests
  (`darwin_current_options_are_scoped_to_mount`,
  `exact_mount_and_protocol`) guard the parser.
- **Path resolution** (`src/native.rs::walk`, `parent`): byte-preserving,
  descriptor-relative, `O_NOFOLLOW` on every component. Absolute paths and
  `..` escape from the logical anchor are rejected by `StoragePath`'s
  constructor before they reach this crate.
- **Atomic operations** (`src/operations.rs`, `src/native.rs`):
  - `create` — `mkdir -p` parents through `walk(create=true)`, then
    `openat` with `O_CREAT|O_EXCL|O_NOFOLLOW`.
  - `rename` — `renameat` with anchor descriptors; `RenameMode::NoReplace`
    routed to the underlying flag.
  - `unlink` / `RemoveDirectory` — `unlinkat` with `AT_REMOVEDIR` selection.
  - `stat` — `fstatat(AT_SYMLINK_NOFOLLOW)`; does not follow the final
    symlink.
  - `set_metadata` — `fchownat(AT_SYMLINK_NOFOLLOW)` for uid/gid, with the
    POSIX `(uid_t)-1` sentinel for an absent one, and `fchmodat` for the mode.
    A symlink leaf is refused outright rather than followed: Linux has no
    `lchmod` and refuses `AT_SYMLINK_NOFOLLOW` on `fchmodat` with `ENOTSUP`, so
    the leaf is checked with `stat` first. An update naming nothing or a mode
    outside 07777 is `InvalidInput`; one naming a timestamp is
    `UnsupportedCapability` and applies none of the update. This is a native
    syscall backend over a mounted NFS filesystem — the kernel's NFS client is
    what turns these into SETATTR on the wire, and nothing here encodes one.
  - `list` — bounded pages through opaque cursor tokens keyed by run,
    invalidated on `(ino, mtime+nsec, ctime+nsec)` directory-stamp change.
  - `atomic_swap` — `renameatx_np(RENAME_SWAP)` is implemented, but
    `capabilities().atomic_swap` is currently `false` and
    `umbra_storage::validate_request` rejects `StorageOperation::AtomicSwap`
    before dispatch. Rationale in `capabilities`: *NFSv4 RENAME has no
    atomic exchange; native exchange is implemented but cannot be advertised
    for an unqualified export.* Native code is retained for future
    qualification.
- **Persistence barrier** (`src/native.rs::flush`): blocking `flush()` supports
  only `FlushScope::EntireRun`; object scopes return `UnsupportedCapability`
  before I/O. It synchronizes regular files, directories after their children
  (including the root, control, and provider-private trees), and the pinned run
  parent last, using `File::sync_all`.
  It does not follow symlinks. Device boundaries, changed entries and directory
  stamps, excessive depth, mount replacement, and lost writer authority fail
  the barrier. These checks detect some races; the caller must keep writers
  and writable mappings quiescent for a coherent checkpoint.
  An observed concurrent external write deliberately returns `InvalidState`
  ("persistence outcome unknown; entry changed during barrier") and retains
  the failure. This is the intended contract, covered by
  `native::tests::concurrent_external_write_during_barrier_is_rejected_and_retained`.
  Only a completed OS sync barrier with all final checks passing returns
  `Durability::Local`. Its evidence states that NFS WRITE/COMMIT and verifier
  recovery belong to the kernel and cannot be independently checked through
  `File`, and remote stable storage is unqualified. Local does
  not promise a durable client replica. There is no separate COMMIT RPC,
  `fdatasync` follow-up, or qualified Remote mode.
  The existing stronger `Durability::Remote` would require a qualified client,
  server/export/storage deployment and complete write-error coverage; no such
  qualification or Remote-returning path ships here. Success acknowledges only
  the requested run, writer epoch, and scope at the barrier, not later writes,
  an atomic checkpoint, or safe takeover. Reusing a flush idempotency key runs
  the barrier again and cannot bypass retained errors.
  Exposed transport errors retain their errno and use `StorageUnavailable`;
  stale filehandles use `StaleHandle`. Failed barriers and known mutation I/O
  failures are retained for the provider instance, blocking further mutations,
  lease release, and close/reopen. A failed OS sync returns an error, not a
  Local receipt. Hard-mounted NFS can block in the kernel; an IPC timeout does
  not cancel writeback or authorize takeover. External tracee error collection
  and recovery across process restart still require supervisor integration;
  a fresh tree walk cannot recover already-lost writes. Same-device bind mounts
  and server failover/storage configuration are not independently qualified.
<!-- /memoria:section -->

<!-- memoria:section id="writer-authority" files="src/lib.rs" -->
## Writer authority and runtime config

- **Writer authority**: `acquire_writer` / `renew_writer` / `release_writer`
  use a 60-second lease with epoch fencing via `.provider/writer.lock`
  and `.provider/epoch`. Takeover is refused; epoch checks do not fence
  existing kernel descriptors or mappings. Exact retries with the same
  idempotency key recover recorded results from `.provider/retries`;
  reusing an operation ID with a different key is rejected, and incomplete
  intents require reconciliation.
- **Runtime config**: mount root, `run_parent`, `root_anchor`,
  `control_anchor` all flow through `NfsStorageConfig`. The mount root is
  supplied at runtime; `root`/`control` are configurable library defaults,
  and `.provider` is reserved internal state, as is `.umbra-probes` under
  `run_parent`. Shipped provider options carry
  only the mount root as a JSON-encoded `BytePath`; custom layout fields
  are available through the library config.
<!-- /memoria:section -->

<!-- memoria:section id="provider-binary" files="src/main.rs" guidance="../../docs/guides/reviewing-provider-binary.md" -->
## Provider binary

`src/main.rs` calls `umbra_storage::provider::serve_provider("nfs",
|options| NfsStorage::connect(NfsStorageConfig::from_options(options)?))`.
The eager `connect` runs the mount validation during the handshake so a
misconfigured export fails fast. Register it via `umbra providers
--registry <path> --role storage`. See `provider.json` template and
`docs/providers.md`.
<!-- /memoria:section -->

<!-- memoria:section id="test-coverage" files="tests/** src/tests.rs src/flush_tests.rs" guidance="../../docs/guides/reviewing-test-sections.md" -->
## Test coverage

`mounted_frame_refusal` starts the mounted provider with an ordinary temporary
directory. The handshake fails at `mount`: `StorageUnavailable` when the
directory is absent from the mount table, or `NotFound` with `ENOENT` when
`/sbin/mount` itself is absent.

`mounted_frame_open_run_policy_refusal` uses a controlled peer with `NfsStorage::new`.
After `Welcome`, it sends a framed `OpenRun` requiring kernel shadow. The mounted
backend refuses that policy before layout. The test checks `UnsupportedCapability`,
the operation and the mounted backend's error context in the reply.

For `mounted_frame_control`, which uses the local storage provider, build
`cargo build -p umbra-storage-local`, set `UMBRA_FRAME_CONTROL` to the absolute
path of `target/debug/umbra-storage-local`, and run `cargo test -p umbra-storage-nfs
--test mounted mounted_frame_ -- --show-output`. Without that variable the
control returns early. CI requires `routed: controlled storage proxy verified`
after a duplicate create returns `AlreadyExists` and four bytes round-trip.
Only the mounted suite exercises live mounted writes.

Unit tests inject sync failures and authority loss, check child-before-parent
ordering and symlink containment, and reject namespace changes, stale identities,
depth overflow, concurrent external writes, and retries after a persistence
failure. Exposed transport and writeback errors are injected to verify error
classification and retention. These tests do not qualify server storage or
exercise NFS wire recovery.

`tests/mounted.rs` contains eleven ordinary tests and three automated fault tests
that are ignored by default. Three ordinary tests always run:

- `absent_mount_rejected_without_creating_it`
- `mounted_frame_refusal`
- `mounted_frame_open_run_policy_refusal`

`mounted_frame_control` returns early without `UMBRA_FRAME_CONTROL`. The other
seven return early without `UMBRA_TEST_NFS_MOUNT`; an explicitly supplied
mount that is not writable fails the fixture:

- `flush_external_writes_reports_kernel_boundary_and_rechecks_repeated_key`
- `open_run_qualifies_a_new_backend_after_mount_validation`
- `provider_protocol_handshake_and_crud`
- `crud_bytes_pagination_and_durability`
- `containment_nofollow_and_request_bounds`
- `retries_conflicts_and_cursor_invalidation`
- `competing_writers_persistent_epochs_and_no_takeover`

The external-write test synchronizes the original writable descriptor and
quiesces the writer before flushing. It checks Local evidence, receipt identity,
and fresh traversal on a repeated key. A green run with the mount unset is not
evidence of NFS coverage; inspect `--nocapture` output for skips.

Verified on the scratch mount on 2026-09-09: 13 library tests and seven ordinary
mounted tests passed; both opt-in fault tests also ran and passed individually
(22 passing tests across those runs, zero failures).
<!-- /memoria:section -->

## Verification

```sh
cargo check -p umbra-storage-nfs
UMBRA_TEST_NFS_MOUNT=/absolute/path/to/mount cargo test -p umbra-storage-nfs -- --nocapture
```

### Automated scratch fault tests

The transport and server-crash tests have the historical results recorded above.
Run fault tests individually with explicit
opt-in, only on the idle scratch export. They validate the scratch mount,
Compose identity, and export volume before disrupting `umbra-nfs-nfs-1`.

1. Quiesce all external writers and avoid concurrent mounted test runs. Use only
   `~/umbra-scratch/nfs/mnt/umbra-nfs` and container `umbra-nfs-nfs-1`.
2. Run the transport test alone:

   ```sh
   UMBRA_TEST_NFS_FAULTS=1 UMBRA_TEST_NFS_MOUNT=~/umbra-scratch/nfs/mnt/umbra-nfs cargo test -p umbra-storage-nfs -- --ignored --test-threads=1 scratch_transport_outage_recovers_to_local_without_remote_claim
   ```

3. Immediately inspect the server, even if the test fails or is interrupted:

   ```sh
   docker inspect --format '{{.State.Status}} {{.State.Paused}} {{.State.Health.Status}}' umbra-nfs-nfs-1
   ```

   If paused, run `docker unpause umbra-nfs-nfs-1`. If stopped, run
   `docker start umbra-nfs-nfs-1`. Repeat inspection until
   `running false healthy` before continuing.
4. Only after that healthy check, run the crash test alone:

   ```sh
   UMBRA_TEST_NFS_FAULTS=1 UMBRA_TEST_NFS_MOUNT=~/umbra-scratch/nfs/mnt/umbra-nfs cargo test -p umbra-storage-nfs -- --ignored --test-threads=1 scratch_server_killed_after_flush_preserves_export_bytes
   ```

5. Immediately repeat step 3 and leave the server `running false healthy`.

The third ignored test, `provider_drop_after_deadline_miss_returns_promptly`,
pauses the same scratch server, requires a provider flush to fail its IPC deadline,
and checks that dropping the proxy returns within five seconds. It resumes the
server before asserting the elapsed bound. Run it separately, then repeat step 3:

```sh
UMBRA_TEST_NFS_FAULTS=1 UMBRA_TEST_NFS_MOUNT=~/umbra-scratch/nfs/mnt/umbra-nfs cargo test -p umbra-storage-nfs -- --ignored --test-threads=1 provider_drop_after_deadline_miss_returns_promptly
```

This test exercises the legacy storage proxy's drop path; it does not qualify
managed process-tree cleanup or remote durability.

The transport test synchronizes and closes the external writer, pauses the
server, and checks that the barrier does not return during a two-second outage.
After unpause it checks Local evidence and matching payload bytes. This exercises
transparent kernel transport recovery, not an exposed transport errno or a
controllable userspace gap between fsync and COMMIT.

The crash test SIGKILLs and restarts the NFS-Ganesha process after a successful
Local flush, before any subsequent payload read or provider sync. Once healthy,
it compares both a direct server export read (bypassing the original client's
NFS data cache) and a mounted read with the payload. The OrbStack VM and backing
volume survive. This does not prove power-loss durability, verifier-change replay,
or Remote qualification, and does not authorize abandoned-run takeover.

### Deferred stronger qualification

Stronger qualification remains deferred. On a dedicated disposable deployment,
quiesce writers, write a known payload, retain its expected digest outside the
tested storage, collect the original writer's sync errors, and flush. Interrupt
the storage VM/power or exercise controlled failover before any read; restore it
and verify bytes and namespace directly on the server or through a fresh client.
Capture NFS WRITE/COMMIT/verifier changes and replay, and exercise lost replies
and writeback errors separately. A server-process SIGKILL with the backing
volume still powered cannot substitute for these checks or qualify Remote.

`new` advertises no mounted capability. Successful mount validation in either
`connect` or `open_run` enables `mounted-nfsv4-v1`; a returned run binding therefore
reflects validation performed by `open_run` too.
