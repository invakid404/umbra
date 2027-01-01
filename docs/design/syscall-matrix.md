# Userspace NFS: M2 syscall contract

Design, 2026-09-09; no implementation or qualification claim. Repository reference: `4e58ae4a`. M1 builds the storage provider; M2 supplies the filesystem execution path below; M3 qualifies remote durability and crash takeover. See [failure model](failure-model.md), [fencing](fencing-survey.md), and [M1 spike](managed-lifecycle-spike.md).

## Interpretation and visibility

Statuses are intended M2 behavior for run-backed files: **emulated** through the logical namespace/storage; **passthrough** only for explicitly classified kernel resources; **rejected** before effects; **TODO** is a design gate, never permission to pass an unknown operation to the host. Unsupported flags/suboperations return a platform-appropriate error. Linux-only names describe later Linux ABI coverage. libc wrappers are listed because applications use them; intercept their actual kernel calls, including Darwin nocancel/64-bit aliases and direct syscalls.

- **P (pathname):** fresh anchored lookup reflects server-visible edits, creation, removal and replacement. Never follow physical server symlinks outside the anchor. Logical symlinks remain overlay-owned.
- **H (handle):** reads/stat reference the opened object, including after rename/unlink/replacement. In-place edits are visible on subsequent reads; a replacement affects new opens, not old handles. Pin object identity, not only its pathname.
- **D (directory):** a fresh enumeration sees current server names plus overlay rules. Continuing cursors may be invalidated explicitly; never return an indefinitely cached snapshot on reopening. Already delivered entries/application buffers cannot be recalled.
- **V (virtual):** descriptor offsets, flags, cwd and aliasing are Umbra state, not remote metadata.
- These guarantees begin after the external writer's bytes/metadata reach the server and exclude concurrent conflicting mutations. Read through/revalidate all relevant positive, negative, data and overlay caches. Do not promise cross-client linearizability or automatic repair of externally modified `control/`/`.provider`. External mutation of an approved immutable base invalidates that base contract; run-shadow files remain coherent.
- No remote file operation is passed to a fabricated local path. Pipe/socket/terminal operations may use kernel descriptors under independent enforcement; provider sockets and credentials never reach tracees. Every supported mutation retains the run/operation/epoch and replay semantics from the failure model.

## File and namespace surface

| Calls | Status | Required semantics / external visibility |
| --- | --- | --- |
| `open`, `openat` | emulated | P→H; resolve cwd/dirfd, access and create/exclusive/truncate flags before effects. Routed NFS opens can reuse exact shadow and marker misses; any mutating prepare clears them before effects. Truncation is a mutation. Allocate a virtual open-file description, not an NFS socket FD. |
| `close` | emulated | H/V reference release and explicit close-error reporting; last alias closes server state. Closing does not silently certify durability. |
| `read`, `write` | emulated | H; share offset across dup/fork aliases; correct short I/O, EINTR and partial effects. Append serialized among Umbra writers; no atomic-append promise against outside writers. Routed NFS may skip the store lookup only on the next consecutive base read. It checks the host and reads fresh bytes. Name changes retain the existing limits on open descriptors. |
| `pread`, `pwrite` | emulated | Target: H; explicit offset, bounded data, no shared seek change. Routed macOS serves public `pread` on regular files. `pwrite` still gets `EBADF`. |
| `lseek` | emulated | Target: V; server-fresh size for END. Routed macOS serves public SET/CUR/END on regular files using the current overlay size, with no external freshness guarantee. DATA/HOLE return `ENOTSUP`. |
| `stat`, `fstatat`, `lstat` | emulated | P; translated logical identity/mode/owner/size/times. Respect nofollow flags; lstat reports logical symlink itself. |
| `fstat` | emulated | H; reflect in-place size/metadata changes without switching to a replacement. |
| `mkdir`, `mkdirat` | emulated | P; exclusive creation, logical umask/mode and parent checks. |
| `unlink`, `unlinkat`, `rmdir` | emulated | P/H; correct directory flag/type; preserve open objects and other links. Whiteouts stay overlay policy. |
| `rename`, `renameat` | emulated | P/H; atomic supported replacement within the qualified filesystem; journal whiteout/publication recovery. Cross-anchor moves rejected. |
| `renameat2` | emulated | Linux flags=0 as rename. NOREPLACE only if qualified atomically; EXCHANGE/WHITEOUT rejected initially. Never check-then-rename as atomic no-replace. |
| `link`, `linkat` | rejected | M2 initial capability false. No copy-as-link substitution; real-agent acceptance must verify fallback or trigger a scoped capability addition. |
| `symlink`, `symlinkat` | emulated | P; byte target and logical metadata through overlay; no physical escape-capable symlink. |
| `readlink`, `readlinkat` | emulated | P; exact logical target bytes, correct truncation/no terminating NUL semantics. |
| `chmod`, `fchmodat` | emulated | P; supported mode/flag semantics through SETATTR; reject unsupported nofollow combinations. |
| `fchmod` | emulated | H is the target. Routed macOS public calls currently resolve the name again like `write`, so replacement can redirect the change. Regular files only. Ignore file type bits (`0170000`), then accept `0000` through `0777`; special bits stop the run with their octal value. The routed owner must match the supervisor's effective uid or the call returns `EPERM`. |
| `chown`, `fchownat` | emulated | P; server permission/squash checks; explicit numeric/domain identity mapping, unchanged-ID sentinel handling. **Implementation note (M1):** `fchownat` decodes the sentinel and honours it by refusing the shapes that cannot preserve it. Since [#60](https://github.com/invakid404/umbra/issues/60) that refusal is per object rather than blanket: copy-up carries the base object's uid/gid onto the shadow where the backend advertises `ownership-fidelity-v1` and privilege permits, and the unchanged-ID refusal stands only where the overlay cannot guarantee the carry. Identity mapping is still not built, so raw uid/gid reach the kernel against the shadow object. |
| `fchown` | emulated | H; same identity mapping, no false ownership success. |
| `utimensat`, `futimens` | emulated | P/H respectively; NOW/OMIT flags, precision limits documented; never silently update a replaced pathname for futimens. |
| `access`, `faccessat` | emulated | P; correct real/effective identity and nofollow flags; ACCESS is a current probe, not authorization for a later mutation. |
| `opendir`, `readdir`, `closedir` | emulated | libc wrappers over emulated open/enumerate/close; D/H. Bounded buffers, byte names, stable object identity; no host DIR pointer on the wire. |
| `getdents64` | emulated | Linux D; ABI-encoded complete records and opaque cookies, correct EOF/buffer bounds. |
| `fstatfs` | emulated | Routed descriptors report synthetic per-run identity and undefined aggregate statistics; native descriptors pass through. |
| `statfs` | native | Host pathname mount view is preserved and may disagree with routed descriptor metadata. Host mounts remain visible. |
| `getcwd`, `chdir`, `fchdir` | emulated | V/P/H; logical cwd and pinned directory identity. Revalidate renamed/unlinked cwd; report failure when no valid logical path exists. Routed macOS spawn CHDIR uses the checked logical directory with `/` as the kernel directory. Bare `unlink` and `rmdir` are not routed (#158). Spawn FCHDIR remains refused. |
| `dup`, `dup2`, `dup3` | emulated | Target: V/H; shared open-file description, atomic dup2 replacement, CLOEXEC, valid platform flags. Routed macOS serves public dup and dup2. Low routed aliases survive fork. Exec and spawn require marked file aliases and a kernel check that the new image has closed those numbers. Kernel-resource aliases remain kernel-backed and tracked. |
| `fcntl` | emulated | Target: V/H; GET/SETFD, GET/SETFL, duplication and supported record locks. Routed macOS serves GETFD, GETPATH and GETLK (unlocked; no record lock acquisition). Unknown commands rejected. Lock design must match per-process/OFD distinctions and NFS lock-owner mapping; no local-only locks advertised as cross-client locks. |
| `flock` | Partial | Public routed shared and exclusive locks follow the open description within one run. Nonblocking conflicts give `EWOULDBLOCK`. Blocking conflicts, exclusive directory locks and mixed flags are refused. Direct kernel calls bypass the wrapper. M2 still requires external lock coordination, including fcntl interaction and NFS mapping with git/agent runtimes. |
| `fsync`, `fdatasync` | emulated | H; explicit data/metadata barrier, original write errors and verifier recovery; receipts limited by qualification. No host fdatasync surrogate. |
| `pipe` (and `pipe2`) | passthrough | Kernel pipe only; track descriptors, inheritance, poll and read/write dispatch. No persistent file content. |
| `mmap`, `munmap`, `msync` | Partial | Routed macOS serves private and shared mappings of regular files; see the routed answers in the mmap section. Local and mounted modes are unchanged. Anonymous mappings pass through. |

## Darwin-facing surface

| Calls | Status | Required semantics / external visibility |
| --- | --- | --- |
| `getdirentriesattr` | rejected | Legacy bulk directory API; explicit unsupported response, no fabricated records. |
| `getattrlist`, `getattrlistbulk` | emulated | P/H and D respectively; bounded native attribute packing, returned-attribute masks, fresh size/identity/name. Reject unsupported requested attributes/options honestly. |
| `getxattr`, `setxattr`, `listxattr`, `removexattr` | rejected | Initial xattr capability false, including fd/nofollow forms. Report unsupported, not an empty successful list or discarded write. |
| `exchangedata` | rejected | No qualified atomic data exchange. Several writes/renames are not a substitute. |
| `fclonefileat` | rejected | No reflink/clone guarantee; applications may use ordinary copy fallback. |
| `fcopyfile` | emulated | Library API: qualify its constituent descriptor I/O for data-only copying (H). Metadata/xattr/ACL and clone flags unsupported unless separately qualified; do not promise whole-copy rollback when a library wrapper performs several calls. |
| `getdirentries`, `getdirentries64` | emulated | D; a fresh routed NFS `getdirentries64` uses listed metadata. Each call checks its binding; unchanged names can reuse exact store misses. Duplicates share remaining entries with bulk reads, including file link counts. |

## mmap design gate (required before M2 implementation)

File-backed mmap remains in scope; leaving it permanently rejected does not complete M2. The [Darwin mmap contract](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/mmap.2) motivates separate private/shared behavior. Syscall interception alone does not observe CPU loads/stores to resident pages.

| Mapping | Required design decision and acceptance |
| --- | --- |
| Anonymous | Native mappings allowed under normal platform memory policy; never attach a remote object accidentally. |
| File-backed MAP_PRIVATE | Pin H; initial/faulted bytes and truncation behavior specified. Private COW stores never write back. After COW, do not overwrite private bytes with external changes. Define freshness of clean resident pages; mmap does not inherit a blanket “next read RPC” rule. |
| File-backed MAP_SHARED | Shared aliases and inherited mappings reference H. Design a pager/write-fault mechanism, dirty-range tracking, bounded buffering and remote writeback. A one-time anonymous copy is insufficient. |
| External in-place edit | Define revalidation/invalidation of clean mapped pages and a conflict rule for overlapping dirty ranges. No silent lost dirty data. Require a bounded coherence point (fault, explicit refresh/msync, or documented polling interval); do not promise instantaneous visibility to arbitrary CPU loads. |
| Replacement/unlink | Existing mappings remain on H. New opens/maps use P. Specify unlinked-object retention, truncate-below-mapping/SIGBUS, holes and partial last-page handling. |
| `msync` | MS_SYNC waits for relevant dirty writeback and the advertised barrier; MS_ASYNC queues bounded work with retained errors. Specify INVALIDATE behavior and error reporting. |
| `munmap`, exit, fork, `mprotect` | Define dirty-data ownership after unmap/exit, inherited/shared versus COW behavior, MAP_FIXED replacement and permission transitions. No success path may silently discard promised dirty shared bytes. Quiescence includes dirty mappings. |

Answers of routed macOS runs (#613), where a mapped file is a local file that the kernel maps:

| Mapping | Routed macOS |
| --- | --- |
| MAP_PRIVATE | The kernel's own private mapping, taken from the file's bytes at one moment of the call, also if the run and another program change the file during the call. Later changes by others do not show; its stores never leave the program. If the local volume has no room for the copy of a changed file, a plain read-only form gets anonymous memory with the file's bytes instead. |
| MAP_SHARED | All programs of the run map one local copy (the view), or the host file while the file has no view: the run has not changed it, and the descriptors that mapped it cannot write. Routed reads use the view. The first change moves every shared mapping to the view with all programs held; it is refused before the hold for a file over 4 GiB or whose pages do not stay in memory. What the file grows by after that check is checked the same way right before the hold and under it. Growth past these bounds under the hold, or a size change while the copy is corrected, ends the run there. |
| External in-place edit | Shows in a shared mapping while the run still follows the host file, as for a native program. A file with a view no longer follows it. |
| Replacement/unlink | Mappings keep their bytes. A routed rename is still refused (#158, #475). A load past the last page ends the run and is not handed to the program (#684). |
| `msync` | The kernel answers first. Then the changed pieces of the range are sent and flushed; a failed flush, or a write that the store takes nothing of, gives `EIO`, and the next sync that covers those pieces sends them again; any other storage error ends the run. MS_ASYNC does the same work before it answers, so nothing is queued. |
| `munmap`, exit, fork, `mprotect` | The kernel's own. Stores stay in the view and are sent before the run completes. A file is recorded before it is lent for a shared mapping through a descriptor that can write, also if the mapping only reads at first; without a flushed record it is not lent. A private mapping is not recorded. Reopening a run with recorded files that were not settled is refused and names each file and its kept view; nothing is restored automatically. |

A shared mapping that can write, and the first change of a file mapped shared, are refused for a
file with several names (#685).

M2 design artifact must select a mechanism feasible on supported macOS with the existing security posture, prove controller-loss behavior, and state CPU/page-size/executable-map limits. If a new kernel extension, privileged service or FUSE dependency is required, return for scope approval; do not add it as an implementation detail. File-backed `execve`/`posix_spawn` and dynamic loading require a separate executable materialization/pager decision consistent with this table.

## Notifications decision and real-agent acceptance

**M2 remote file-change notifications are out of scope.** External changes are visible to filesystem operations; notification delivery is a separate facility. NFS reads do not yield a complete change-event stream. Do not watch the dangerous kernel mount, manufacture a local mirror, or claim FSEvents history for remote state.

- `kqueue`/`kevent` for permitted sockets/pipes/timers may pass through. `EVFILT_VNODE` registration on virtual remote descriptors is explicitly rejected. See [XNU kqueue](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/man/man2/kqueue.2).
- FSEvents is a library/daemon service, not just a syscall. Do not grant tracees that service to observe a fabricated remote path. Agent adapters must disable native remote watchers/use polling; preflight rejects a required watcher mode with no fallback. Later Linux inotify requires the same explicit decision.
- M2 qualification pins exact Codex and Claude Code versions, launch flags, runtime, macOS/architecture, and base fingerprint before coding. At least one real coding-agent workflow must run→edit/build/git→checkpoint→resume on host B; qualify each advertised adapter separately. Polling-mode limitations are product-visible.
- M2 contract design must supply provider-owned open-object tokens and handle-based I/O/metadata/close, with bounded IPC lifetimes. Today's pathname-only Storage convenience methods cannot represent an unlinked open object. Prefer new typed operations under `execute` while preserving the synchronous object-safe trait shape; generic core/storage contracts and overlay consumers own this extension, never a backend-specific CLI branch. M1's internal pinned handles are preparation, not a claim that this public M2 contract already exists.
- Add missing operations found by a source/trace audit before implementing: `readv/writev/preadv/pwritev`, truncate/ftruncate, fcntl subcommands, Darwin `renameatx_np`/`renamex_np`, copy/sendfile, `mprotect`, fork/exec/spawn, FD passing and poll/select readiness. Unknown regular-filesystem access fails closed. Required TODOs (locking, mmap, executable files) must resolve before declaring M2 complete.
- External-client acceptance cases: modify/truncate an open file, atomic pathname replacement, add/remove/rename a directory entry, and change metadata. Verify fresh typed Storage results in M1, then actual tracee syscalls and overlay caches in M2. These are future tests; none runs during design.

### Native notification characterization boundary

The two #225 directory iteration failures are archived results. In the routed
rank-17 cases, construction and registration succeed. The nonce is written,
read back and listed. Only the native control sees a matching callback in the
observation window. The routed vnode probe receives EV_ERROR with EBADF,
reads SEED, lists just `seed` and completes. Both routed reports now reach
teardown and completion. These results do not qualify watch delivery or
change the requirement for explicit degraded or preflight behavior. See
`crates/umbra-storage-nfs-userspace/README.md` and `tests/userspace_run.rs`
in that crate.
