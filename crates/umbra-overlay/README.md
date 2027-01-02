# umbra-overlay

Storage-independent MVP overlay. Runtime dependencies are `umbra-core`,
`umbra-storage`, `umbra-journal`, `rustix`, `serde`, `tracing`, and `uuid`.
`umbra-storage-local`, `umbra-journal-file`, and `tempfile` are dev-dependencies
for real-filesystem tests. This document covers the manifest, namespace contract,
engine, provider protocol, and tests. The library selects no backend and performs no direct host filesystem I/O, except for the local copies
of mapped files in the folder given to `set_mapped_views`; storage and journal access use injected contracts.

`standard_namespace(storage, journal)` returns `Box<dyn NamespaceSession + Send>`;
`Overlay::new(Box<dyn Storage>, Box<dyn Journal>)` exposes the same engine directly.
Construction does no I/O. The owner must call `NamespaceSession::bind` with:

- `SessionConfig`: the opened shadow run's `RunBinding`, fenced `RequestContext`
  (with a unique session idempotency prefix), the journal's `RecoveryState`, and
  the `WriterLease` those sessions mutate under. The lease lives here so that one
  owner renews, releases and mutates through the same storage session, rather than
  a second mutable session being opened just to hold authority.
- An approved, immutable `Box<dyn Base>`. `StorageBase` adapts another opened
  `Storage` run to this read-only contract. The owner freezes that base for the
  session and validates its fingerprint; the overlay never opens arbitrary host
  paths or chooses a base/storage implementation.

For supervised runs, the base also supplies a platform mount snapshot and no-follow
host entry facts. Resolution walks the whole operand, following logical links
between ordinary and special mounts. The longest mount point on a component
boundary wins; the only production selection rule is filesystem type `devfs`.
`LocalHost` carries the original operation and resolved operands to the supervisor
without preparation, storage mutation or journaling. Resume captures new mount
facts and has no delegated device work to replay. Routed runs select a single resolved devfs
character device, excluding paths relative to a directory descriptor. The
initial open walk can reuse exact store misses but always selects the device anew. The native
operation uses the resolved name, so changing the original link cannot redirect it.
The other supported open is literal `/dev/fd/N` with `open` or
`openat(AT_FDCWD, ...)`. N must be decimal without leading zeros (except `0`)
and absent from the caller's routed table. Links such as `/dev/stdin`, relative
spellings, `/../dev/fd/N`, real directory descriptors, high routed descriptors and low aliases
cannot use this handoff.

On routed regular files, seek and positional read check the open file against
the current object. Copy-up records both IDs for that name so a reader opened
before a write can see the copied bytes. Removal or replacement ends the run
if a later seek or positional read can no longer identify the open file. These
checks do not provide general access to unlinked files. At open, the supervisor
uses the same verified pair to bind a copy to the original for whole-file
locks. For a file created in the run, reopens share the ID of the creation
operation until the name is retired. Each open description retains its own
binding through the last reference, even if the server recycles the file ID.

Cross-boundary rename/link operations validate the ordinary operand first and
then answer `EXDEV`; they do not reproduce the host's competing special-operand
error order. Terminal `/dev/fd/N` aliases retain the program's descriptor identity,
while any suffix falls back to existing resolution. Mount topology is assumed
stable for the run. The local development cwd rules below apply to native
`chdir` and `fchdir` (Refs #133). Operations relative to special directory descriptors still need
recorded provenance; a LocalHost open alone does not provide it.

The owner opens the injected Journal against `binding.control` with the same run
and writer epoch. Binding validates matching identities, then classifies the
recovery inventory it was handed
([#65](https://github.com/invakid404/umbra/issues/65)). A journal carrying
unfinished operations is accepted: `bind` reads each one's `Prepare` intent and
*discards* an entry only where its intent implies no prepare-time creation **and**
its kernel outcome was an observed failure — together, proof that `prepare`
finished and `commit` never ran. Every other entry *poisons* the session, as does
a previous session having *declared* the run unrecoverable by journaling
`JournalLifecycle::RecoveryRequired`, which is carried out of the log as
`RecoveryState.recovery_required`. Replayed Armed, FinishPrepared or Failed
custody independently poisons the session; a candidate writer claim cannot
authorize ordinary mutation or resume while that custody remains unresolved.
It returns `Ok` either way,
so a run that cannot serve can still be opened and inspected. A checkpoint or a torn tail is still
refused outright, with `UnsupportedCapability`. Reconciling a nonempty recovery —
repairing the tree rather than detecting that it cannot be trusted — remains
unimplemented. The supervisor's `run` composition supplies this initialization.
Unbound engines return `InvalidState`.

<!-- memoria:section id="mvp-behavior" files="src/engine.rs" guidance="../../docs/guides/reviewing-provider-ops.md" -->
## MVP behavior

The transaction behavior below applies to ordinary-volume namespace operations.
Local selected-mount operations return `LocalHost` before these handlers;
`prepare` explicitly refuses that outcome.

### Mapped files

For a routed `mmap` the supervisor asks `lend_mapping` which local file the program
maps. A descriptor that cannot write, on a file the run has not changed and has no view
of, gets the host file itself. Every other one gets the file's *view*: one local file
per routed file, in the run's state directory, made from its current bytes. A directory
has no bytes, so an empty local folder is lent, for the kernel's errno. Umbra keeps the
names of views and opens one only for a use, so the number of its open files does not grow with the files a run maps. From then
on reads and sizes come from the view. A write, a new length or a truncating open goes
to the store first and then to the view. If the view cannot follow, the run ends.

The program's report, `mapping_reported`, decides what the loan of a host file meant. A
call that failed mapped nothing. A shared one that worked marks the file as mapped, unless it
moved to its view meanwhile: the mapping then follows. For a private one the file is looked
up again: if the run changed it or made a view of it after the loan, the bytes can be from
outside, and the answer is to map again, now from the view. If its name went
meanwhile, or shows another file, the run ends with that reason.

A shared mapping through a descriptor that can write makes the file *due*, also if the
mapping itself is only for reading at first. Before the file is lent, a
`JournalLifecycle::MappedStoresOpen` record with its object, name and view is flushed,
and a second copy keeps the bytes that the store is known to have. A sync compares the
two, sends the pieces that differ and flushes them once. `fsync` and its variants find the
due file by the open descriptor: its object, or the host's object that the run copied. They
do not look at the file's name, which can lead nowhere by then. `finish_run` and `prepare_finish`
do this for every due file, then flush a record that settles them, and only then
complete the run. In a sync, a piece that the store takes
nothing of, or a failed flush, answers `EIO`, and the next sync of that range sends it again,
also if a sync of another range worked meanwhile. A storage error on a write ends the run. `bind` never serves a
run with unsettled files: `RecoveryState::mapped_stores` names each one and its view,
which is kept. Nothing is restored, because only the user can tell which bytes are wanted.

The first change of a host file that is mapped shared, or lent for that, cannot be prepared at once.
`mapping_to_move` then names the file and a new view, the platform moves all shared
mappings to it, `mapping_moved` adopts it, and the supervisor resolves the call again. The copy
into the store is read from the view, so an outside change after the move cannot
appear in it. Removing the name with `unlinkat` only records a whiteout. While a host file that the run has not changed has been
mapped shared, or is lent for that, copies of other host files are staged from one checked handle,
and the source is checked again before intent is recorded.

These cases are refused by name. For an `mmap` the kernel first answers a call that is not
valid; a refused change does not ask it. A file with several names cannot be mapped shared
through a descriptor that can write, nor changed once it was mapped shared, even after the
unmap: the run's copy would change one name only (#685). An `mmap` is also refused if the
file's name went or shows another file, because Umbra finds the file to map only by its
name. Shared access that can write is refused if the record before the loan cannot be
kept, for example because the log is full. A view that does not fit the local volume is refused with the bytes needed
and free, except for a plain private read, which gets an anonymous copy instead. That needs
no room there, not even for a new entry.

The supervisor answers a zero length, or an unaligned offset or fixed address, before it asks
for a file. Another call that fails on a descriptor that can write can leave the view and its
record, as if a program had mapped the file. The run settles them at its end. If it is cut
off before that, reopening it is refused.

Existing-target exclusive creates, mkdirs and symlink creates answer `EEXIST`
through `ResolvedAction::Deny`, including when the target is the namespace root.
Symlink target-length validation still precedes collision handling. Other root
mutations retain their refusal. The answer precedes operation-ID allocation and
prepare, so it leaves the existing object unchanged and adds no journal intent.
Local and routed collision tests require subsequent writes and clean completion;
local tests also resume the completed run and compare journal and object bytes.
Resume does not restore a lost process or promise exactly-once syscall delivery.


`resolve` performs lookups and plans actions without mutating storage or journal,
with one exception: a sync of a file with mapped stores sends and flushes them there.
Only the most recently resolved plan can be prepared. Calls are serialized through
`resolve -> prepare -> observe_result -> commit` (or `abort`); logical reads and
new resolutions are blocked while a transaction is pending.

- `FsOp::GetDescriptorFlags` is a bound-session, non-mutating descriptor-table
  query. The supervisor supplies the process context and fences kernel-range
  descriptors before calling it. A live entry returns its descriptor-local
  `close_on_exec` bit; an absent entry is `Deny(EBADF)`. It uses no pathname,
  backend operation, memory write or journal intent, and does not move an OFD
  offset. Success still participates in `prepare -> observe_result -> commit`.
- Read/stat chooses the shadow first, rejects whiteouted base paths, and otherwise
  uses the approved immutable base. Path operations return validated runtime
  rewrites. `NamespaceSession::read_at` provides typed bounded reads; it propagates
  backend errors and falls through only on `NotFound`.
- `list` merges base and shadow into a byte-sorted snapshot, hides whiteouts and
  duplicate base names, and returns repeatable session/directory-bound cursors.
  Existing pages retain their snapshot across later mutations. Snapshot storage is
  in memory and retained for the session; bounded snapshot eviction is future work.
- Routed `FsOp::GetCwd` checks the directory and ancestor identities pinned at
  launch or a successful directory change. A shadow copy of a base directory
  retains its origin. A removed directory stays deleted after recreation.
  Removing a replacement at the old name hides that name, but does not
  invalidate a pin on the moved directory.
  A move within a verified parent can be located by identity; an unresolved
  location stops the run. Directory rename itself still requires subtree
  materialisation and remains refused.
- `FsOp::ReadDir` validates its tracked directory descriptor and uses an injected
  `DirectoryEncoder` to translate merged entries into native records and writes to
  the stopped syscall's buffer. Install it with `set_directory_encoder`. The core
  `FsOp` has no buffer address or native directory layout, so this boundary must be
  supplied by the caller's ABI adapter. Darwin refills include `.` and `..`
  and return bytes; bulk attribute reads return a record count.
  A fresh routed NFS refill uses the last listed entry for each visible name,
  with store entries taking precedence. Once the parent chain tests clear,
  this merge needs only each base child's own hidden marker. A proven clear
  marker can answer again until the next possible name change. Store files
  still go through the logical
  link index. A later replacement does not change the saved kind, identity or
  file link count, even for a bulk read through a duplicate. Directories have
  no bulk link count. A fresh bulk listing still looks up each child. Each call
  checks the directory binding, including at EOF.
  The overlay checks output bounds and whole
  entry progress, retains a snapshot per open in the process, and advances it
  only after observed success and commit. Duplicates share the remainder,
  including EOF, even across exec when both survive. A bulk read skips any
  remaining dot entries. Inherited aliases share a fresh cursor within the
  child, separate from the parent (#194). Successful close or `dup2` replacement detaches the old
  binding before reuse; surviving duplicates retain their position. A refused
  close leaves the binding intact so a partial listing cannot restart. Without an
  encoder, callers can use typed `list`; native ReadDir fails with
  `UnsupportedCapability`.
- Create/mkdir creates shadow parents through `Storage::create`. Exclusive create
  checks the merged namespace; the prepared open clears create/exclusive flags
  because creation has already happened through Storage.
- Writable opens copy existing base regular files through bounded reads/writes,
  including short I/O, then rewrite the open to shadow. Existing shadow bytes win.
  Truncation is performed by the prepared shadow open. Copy-up preserves file
  bytes and requests the base permission bits **widened by `SHADOW_OWNER_BITS`**,
  for the reason ancestors are — copy-up reopens the object it just created to
  write the content in, and a `0o444` base file cannot be reopened write-only
  even by its owner. So a `0o444` base file materialises `0o744` — the same
  divergence #56 accepted for ancestors, discussed with `SHADOW_OWNER_BITS`
  under *Journal and whiteouts*. Owner and group are carried from the base
  where the backend advertises `ownership-fidelity-v1` and privilege permits it
  ([#61](https://github.com/invakid404/umbra/issues/61)); timestamps, ACLs and
  xattrs still need richer backend support, and umask still applies to the
  create.
- Unlink removes an existing shadow object through Storage and prepares a base
  whiteout, including for base-only targets. `rmdir` is the same operation with
  `directory: true`; it is refused with `Denied` unless the merged view of the
  directory is empty, and `commit` removes it with `remove_directory` rather than
  `unlink`. Recreating a file or a symlink clears its exact whiteout. Recreating
  a directory deliberately does not: `prepare`'s `FsOp::Mkdir` arm keeps the
  surviving marker as an opaque-base marker, so the recreated directory is
  visible and the base contents underneath it stay hidden.
- `FsOp::Access` is a read-through probe of the merged namespace: it rewrites to
  the shadow object when one exists and to the base otherwise, and it never
  copies up, not even for a `W_OK` probe. Nothing is journaled, because a probe
  reports current permissions rather than authorizing a later mutation. In a
  routed run with NFS persistence, a `Stat` or `Access` that resolves to a
  `Rewrite` keeps no plan and starts no transaction (#608): it names a base
  object, which no call of the run changes, and the kernel answers it. The
  resolver now separates the two absence shapes at its own boundary, and one
  ownership limit remains invisible from its answer alone:
  - A **truly-absent** target resolves to `Deny(Errno::ENOENT)` in a routed run:
    Umbra answers it, because the program's own call cannot be resumed there. In
    other runs it resolves to `NotFound`. The supervisor turns a
    non-mutating `NotFound` into a plain resume, so the tracee's own unrewritten
    syscall runs unchanged. This branch also accepts storage-origin NotFound;
    it does not prove equivalence with the overlay view. A relative native
    operand uses the actual directory descriptor, including a store-backed one.
    `FsOp::Stat`, a read-only `FsOp::Open` and `FsOp::ReadLink` share this branch.
  - A **whiteout-hidden** target — a base object a `.wh` marker deletes, whether
    at the final component or at any ancestor directory — resolves to
    `Deny(Errno::ENOENT)`. The supervisor emulates that denial: the backend steps
    the tracee past the trapped syscall, so the tracee observes `ENOENT` and the
    still-present base object is never revealed. This closes
    [#49](https://github.com/invakid404/umbra/issues/49). A backend whose
    `emulate_result` cannot skip the trap — the Linux stub — fails closed here
    rather than resuming into a host-visible read.
  - `W_OK` against a base-only object is answered from the **base** file's
    ownership, because that is the path the probe rewrites to. Copy-up carries
    the base object's uid/gid onto the shadow where privilege allows, and falls
    back to umbra's where it does not, so a base file owned by another user can
    fail `access(W_OK)` and still be writable through a later open, which copies
    it into a shadow object this run owns. The probe and the write disagree in
    that case.
- `FsOp::Fchownat` resolves to a shadow rewrite, then copies the target up after
  a flushed `JournalIntent::Chown` Prepare, so the kernel applies the ownership
  to the shadow object and never to the immutable base. Two shapes are refused at
  `resolve`, before any journal record exists, rather than half-performed:
  - A **base-only** target with an unchanged-ID sentinel in either position,
    **where copy-up cannot take ownership of that object**. The kernel sets only
    the IDs the tracee supplied, so on a shadow object that does not wear the
    base object's ownership the ID the tracee asked to leave alone would
    silently become ours. The sentinel means "unchanged", and such a copy cannot
    honour it. Setting **both** IDs is allowed, because the copy contributes
    nothing to the result, and so is a sentinel against an object already in the
    shadow, where copy-up is a no-op.

    A backend refusing the carry — for want of privilege, or because the store
    itself declines an ownership update — leaves the object with umbra's
    ownership and lets the operation stand rather than ending the run. That is
    safe for the sentinel specifically, because the sentinel is admitted only
    where the base object already wears the identity a shadow `create` produces,
    so a refused carry there is a refused *no-op*.

    Copy-up is ownership-preserving since
    [#61](https://github.com/invakid404/umbra/issues/61): `CreateOptions` still
    carries `mode` and not uid/gid, so the engine emits a `SetMetadata` naming
    the base object's uid/gid immediately after the `create`, against a backend
    that advertises `ownership-fidelity-v1`. So the refusal above is no longer
    about a missing mechanism — that half is closed
    ([#60](https://github.com/invakid404/umbra/issues/60)). What remains is
    **privilege, per object**: a non-root process cannot give an object away to
    another uid, and a base tree owned by root is the ordinary case for an
    overlay. Where the carry holds, the sentinel is honourable and the operation
    is admitted; where it cannot, the shadow keeps umbra's ownership — the run
    continues rather than failing, because `parents` and `copy_up` run inside
    `prepare`, where a failure poisons the run — and this refusal stands. It is
    decided per object rather than per run because privilege to chown is: umbra
    may own one base file and not the one beside it. A backend that does not
    advertise `ownership-fidelity-v1` carries nothing, and the refusal applies
    to every base-only target on it.

    The identity a shadow `create` produces is read from the object's
    **prospective parent**, not assumed to be the store's root, since
    [#84](https://github.com/invakid404/umbra/issues/84). Where the backend
    advertises `storage-parent-identity-v1` — unconditionally for `umbra-storage-tar`,
    and for local-storage runs whose per-run probe qualifies parent inheritance —
    **and the shadow parent already exists**, the
    sentinel is compared against that parent's *observed* identity — an object
    created under it will inherit it, so a base object wearing it is a true no-op
    to carry. On a backend that does not advertise the name, including a local run
    whose probe does not qualify it, the predicate falls back to `shadow_identity()` as before
    #84.
    Where the parent is not yet materialised (the usual case at `resolve`,
    before `parents` runs) or the backend stays silent, it falls back to the
    shadow root, which is the conservative answer that predates #84. The
    widening is therefore only ever against an identity already on disk, never a
    prediction of one: reading the *base* parent instead would admit the
    sentinel in exactly the case where the eventual carry is `Denied` and
    swallowed, silently re-owning the object. One corner is **reduced, not
    closed**: a setgid base directory can still hand a new child a gid the base
    object does not wear, and where its shadow parent is not yet materialised the
    fallback keeps today's exposure — tracked as a follow-up, not fixed here.
  - A **base-only directory**, because recursive directory copy-up is deferred.
    A directory already in the shadow needs no copy-up and chowns normally.

  Refusing at `resolve` keeps the journal and the overlay session clean, but it
  does **not** hand the tracee an errno: it ends the run. `Fchownat` is
  `Materialise`, so `mutation` is true, and the non-mutating outcomes above have
  no equivalent for these ownership refusals — their `resolve` errors propagate and
  mark the run recovery-required, and the `!mutation` guard on the whiteout
  denial keeps it off this path. Link-loop refusals are answered by `hidden_or`
  on the mutation path too because a denial mutates nothing. That covers both
  refusals above plus an absent
  target, and it is sharper than a non-mutating probe, which either resumes as
  host passthrough (truly absent) or is answered with a clean `ENOENT`
  (whiteout-hidden). The shapes ordinary
  tooling reaches are not exotic: `chown -R` over a base tree meets the directory
  refusal on its first directory, and `tar -x`, `cp -p`, `install -o` and `rsync`
  routinely issue `chown(-1, gid)` or `chown(uid, -1)`, which is exactly the
  sentinel shape. This is not a regression — before these operations were typed,
  every `fchownat` ended the run at decode — but it is the current ceiling on how
  useful mediated `fchownat` is, and lifting it needs ownership-preserving
  copy-up.

  Existing-target creation collisions separately answer `EEXIST` before prepare.

  The journaled `JournalIntent::Chown` carries the logical path and a `copy_up`
  flag, not just an object id: `object` is read before copy-up, so for a base-only
  target it names the pre-materialisation object. A copied-up file gets a new
  identity, so `object` no longer locates what the kernel chowned; a copied-up
  logical symlink keeps the base identity, so it still does. The path is what
  stays resolvable in both cases, for the same reason `CopyUp` carries one.

  A chown the **kernel** rejects is reconciled, not fatal: the `Abort` is
  journaled and `abort` returns `Ok`, so the supervisor resumes the tracee with
  the errno already in its return register
  ([#53](https://github.com/invakid404/umbra/issues/53)). That is the shared
  `Materialise` contract, not something specific to ownership, but `fchownat` is
  the first operation to route a routinely-failing syscall into it — an
  unprivileged tracee chowning to another uid gets `EPERM`, which most programs
  shrug off and which used to end the whole run. `FsOp::Chmod`
  and `FsOp::Link` remain unimplemented at `resolve`.
- Routed `FsOp::Fchmod` resolves the descriptor's name as `Write` does. A
  missing descriptor gets `EBADF`. A non-regular file stops the run. On a
  regular file the overlay ignores the file type bits (`0170000`) in the
  request. Set-user-ID, set-group-ID or sticky bits stop the run with their
  octal value. The `fstat` owner must match the supervisor's effective uid
  or the caller gets `EPERM`. With the writer lease, `prepare`
  flushes `Chmod`, copies up if necessary, then asks the store to set and
  confirm the exact permission bits. An unfinished `Chmod` poisons recovery
  because the mode may already have changed.
- `FsOp::SetTimes` is the **second** metadata mutation wired through, and it is
  modelled on the chown above: `resolve` refuses an absent target, a base-only
  directory and a backend that cannot set times; `prepare` copies up and then
  issues the `SetMetadata` itself, because `resolve` answered `Emulate` and there
  is no kernel call behind it; `JournalIntent::SetTimes` carries the
  pre-materialisation `object` and the `path` that stays resolvable, exactly as
  `Chown` does, and `replay_must_poison` classifies it reconcilable for the same
  reason — the arm creates no object. It is reached from `utimensat`, which on
  Darwin carries no syscall of its own and arrives as `setattrlistat`(524).
  The backend check is `STORAGE_TIMESTAMP_FIDELITY_V1` and it is made at
  `resolve`, before any journal record exists: three of the four storage
  backends refuse a timestamp update, and reaching that refusal from inside
  `prepare` would flush an intent for a change that never happened and stop the
  run.
- Rename materializes a regular-file or logical-symlink source, creates shadow destination parents,
  and returns source/destination kernel rewrites for one native shadow rename.
  On observed success the source whiteout is set and destination whiteout cleared.
  A same-path rename is a validated no-op. The local backend does not implement
  `StorageOperation::Rename`; the test caller executes the prepared native rename.
  Kernel rewrites require trusted, qualified runtime bindings and caller execution.

`NamespaceSession` typed reads, readlink, stat, and directory pages also have provider IPC
request/response variants. `set_readlink_buffer` is available through IPC as well, and so are
the three run-lifecycle calls: `RenewWriter`, `FinishRun` and `FailRun`. Provider factories bind the engine and install any ABI encoder
before entering `serve_provider`; trait objects are not serialized over IPC.

## Userspace-routed operations

`query_routed_cwd` consumes a sizing or output request immediately. The
namespace verifies the directory and checks the length of the answer rather
than treating the caller's capacity as a read request. No mutation is prepared.

A storage backend that exposes no kernel-visible path -- `RunBinding.root` with
`physical_path: None` -- cannot be handed a rewrite target, because `physical()`
has nothing to build one from. For such a run the engine answers the tracee's
descriptor operations itself, through `Storage`, and the switch is the binding
rather than a setting: `Overlay::routed` reads `physical_path.is_none()`.

`Open` resolves to `Emulate` carrying the descriptor
number, `Read` fetches its bytes during `resolve` and returns them as
`memory_writes`, `Write` plans during `resolve` and performs the write inside
`prepare` -- after the `Prepare` record is appended *and flushed*, and after
`copy_up`, so a write to a base-only object never mutates the base -- and `Close`
answers zero. `dispatch` already classified all four correctly, so their policy
did not change: only `Write` is a journaled mutation. `GetDescriptorFlags`
also returns an emulated result, but reads only the descriptor table and never
accesses storage.

Four things a routed operation needs that an ABI-independent `FsOp` cannot
carry travel together in `RoutedRequest`, bound with `set_routed_request` and
consumed by `resolve` exactly like `set_readlink_buffer`: the descriptor number
to answer an `Open` with, the tracee buffer a `Read` fills, the bytes a `Write`
persists, and whether those bytes are the whole call, may be answered short, or
stop at a byte that cannot be read. The caller allocates the descriptor because it owns
`ProcessContext::fds`; it reads the resulting binding back with
`routed_descriptor` after `prepare` and inserts it only on observed success,
because a creating open has no object identity until `prepare` makes one.

An emulated answer must be observed as it was prepared, with one exception: a
read's bytes can meet a bad page after the answer is ready. `observe_result` then
admits errno 14 in its place, and the call is aborted without a change. This
applies to positioned reads, and to sequential reads only when the run routes them
(`set_routed_chdir`).

On interposed NFS without a physical root, a committed sequential read of a
regular base file proves the store had neither a copy nor a hiding marker.
Only the next resolution can use that answer. It must read at the positive end
of the previous read on the same task, exec generation, descriptor and object,
with the same root, logical and resolved names and store generation. Names
must be shorter than 1023 bytes and the request within the transfer bound. The overlay still
checks the host file and fetches the requested bytes on each call.

Any intervening resolution consumes the answer, even a refusal, seek or
positioned read. Alias changes, exec and exit discard it. Mutating prepare
advances the generation before copy-up, including on abort. No read bytes
or host descriptor pass from one call to the next. `routed_base_read_work`
checks the store counts through commit, including short reads and EOF.

How descriptor calls are answered, with a refusal rather than a wrong answer in
every case the engine cannot represent:

- A descriptor absent from `ProcessContext::fds`, or one opened for the other
  direction, answers `Deny(EBADF)` -- a denial the caller returns to the tracee,
  not an error that stops the run. `ftruncate` without write access answers `EINVAL`.
- A `write` or `writev` of at least one byte on a descriptor with the append flag
  lands at the size read in the same call (#161). No second writer of the run can
  come between: the supervisor admits no other routed call until this one has its
  exit. The position becomes the end of the write. A write of zero bytes leaves the
  position where it is. A positioned write uses its own offset, also with the append
  flag, and keeps the position. `spec/routed-append` models appends of two and three
  processes.
- An open with the append flag but without write access, creation or truncation
  changes nothing. It is served as a read, also while the file is mapped shared.
- A write whose buffer cannot be read to its end answers `EFAULT` where natively no
  byte lands. A `pwrite` that starts past the end then still grows the file to its
  offset, and that growth has its own `Truncate` record. Where natively some bytes
  land, their number depends on the kernel's copy steps, and the call stops the run
  with a refusal that names the call, its offset, the file's size and the readable
  bytes. A plain `write` keeps answering `EFAULT`.
- `Sync` answers success only for a `Remote` receipt of the whole of this run, in
  this epoch. Any other receipt stops the run. So does a failed flush, except on a file
  with mapped stores, where it answers `EIO`. It never answers
  `EBADF` for a live descriptor.
- `SetDescriptorTimes` names no path. Like a write and an `Ftruncate`, it finds the
  file by the name it was opened with. After an unlink and a new file under that name,
  the old descriptor therefore reaches the new file, where natively it keeps the old
  one (#459). It was measured at this crate's boundary for an append and a times call,
  by a test that is not in the tree; for `Ftruncate` it follows from the source. No
  live run has shown it. A caller that
  does not own the file gets `EPERM`. A store that cannot set times stops the run with
  a refusal that says so. When a call by descriptor or by path leaves the
  modification time out and has to copy the host's file first, the copy gets the
  host file's modification time.
- **Access times are not reported (#676).** `BlobStat` has one time, the modification
  time, so `fstat` shows it as the access time too. A set access time still reaches
  the store. For the same reason a call that sets only the modification time of a file
  that only the host has cannot keep the host's access time: the copy has the time of
  the copying, and `fstat` shows the modification time. The call forms are `utimensat`
  and `futimens` with `UTIME_OMIT` for the access time, and `setattrlistat` and
  `fsetattrlist` with the modification time alone. `futimes` always sets both times.
  `utimes`, and `setattrlist` with a path, are not served: they answer `EPERM` and
  change nothing.
- One call can need many storage pieces: a vector read, a whole write, a copy-up and
  the change that follows it. Before each further piece the engine checks whether the
  lease is due for renewal, at the supervisor's own interval (`renewal_interval`: half
  the lease, at least 100 ms), and renews it only then. If that fails, no further
  piece is sent and the run ends. Creating the copy and its folders is not counted
  as a piece: no check comes between that and the first write.
- A routed `Open` of a *writable* directory is refused: the descriptor could not
  keep the contract it would be handing out. A **read-only** directory open is
  served -- `getattrlistbulk` and `getdirentries64` use the merged view, with
  `fchdir` and both `close` forms beside it -- and a directory read on a
  descriptor that is not bound, or that is not a directory, answers
  `Deny(EBADF)`/`Deny(ENOTDIR)` rather than stopping the run.
- A directory read whose caller asks for an attribute set this ABI cannot encode
  is refused with `ENOTSUP`, and **only after the caller's descriptor test**: the
  attribute bitmap is the layout of the reply, but a descriptor umbra does not
  own is none of umbra's business, and refusing before that test regressed
  `ls -l` on the rewrite-backed registries from exit 0 to a stopped run.
- Following a link drops the current walk's results and restarts on the
  target. A routed NFS `Open` or `ReadDir` can still use an exact store miss
  for a name reached there. The overlay remembers absent shadow paths and
  absent whiteout markers separately. A shadow hit says nothing about a
  marker. It retains no object or base answer across calls. Each listing
  continuation checks the binding again.
- This reuse requires a routed request, routed working directories, a root
  without a physical path and the same run, view, writer and name generation.
  It covers resolution and the matching nonmutating open's identity lookup.
  Every potentially mutating prepare clears the set before effects, even if
  it fails or aborts. The set skips the root and keys over 4096 bytes and
  clears before inserting a new miss when it holds 4096 entries.
- Routed NFS close uses the binding even after rename, replacement or removal.
  Only successful commit retires it. Read, seek and fstat reuse a successful
  absolute path walk for the same task, image, descriptor, object, root and
  name. They still check the final object. Any potentially mutating prepare
  invalidates walks, even if it later fails or aborts.
  The supervisor is the only writer to the run's store. A changed base
  prefix or link may go unnoticed until the next prepare that can change
  names.
  After invalidation the logical *path* can be missing or name a replacement;
  read, seek and fstat do not reliably follow the original object. This is the
  handle-based-`Storage` gap `docs/design/syscall-matrix.md` records.
  `GetDescriptorFlags` reads the descriptor-local bit without re-resolving that
  path.

`umbra-overlay` carries four mutation features, `mutation-probe-read`,
`mutation-probe-write`, `mutation-probe-fstat` and `mutation-probe-dircache`.
The first two break one routing direction each; `mutation-probe-fstat` answers a
virtual descriptor `EBADF` instead of the emulated metadata, which is what the
tracee received before that call was routed; `mutation-probe-dircache` removes
`Engine::commit`'s eviction of a closed descriptor's residual directory page, so
a second enumeration of a reopened directory is answered from the first one's
empty remainder instead of going back through `merged` -- it reports nothing and
still exits 0, which is why the case that detects it asserts on entry names
rather than on status. Each exists so a test can prove an end-to-end fixture
depends on the thing it breaks. They are compile-time only: no product build
contains any of these branches. Never enable one outside a mutation test.

## Journal and whiteouts

Each mutation appends and flushes a typed Prepare intent before effects, then an
ObservedResult, then a Commit. Record IDs and epochs are explicit; each storage
primitive gets a distinct idempotency key. Reusing a completed operation ID is
rejected. Physical mount paths never enter journal payloads.
The one host path in a payload is the local copy named by `MappedStoresOpen`.

Whiteout marker files are stored through injected Storage at
`<run_root>/control/whiteouts/`. Each logical byte component becomes `c/<hex>`
(with long hex encodings split into 120-byte chunks), followed by a terminal `.wh`.
This preserves arbitrary bytes, distinguishes ancestors from exact markers, and
keeps control entries outside tracee directory listings. An ancestor whiteout
suppresses base descendants; actual shadow entries still take precedence.

A rename's single journal Rename intent describes both source/destination changes;
its Commit is the logical publication boundary. Marker writes and native rename
are **not one filesystem transaction**. The engine blocks observers during these
steps, flushes storage before Commit, and poisons the session on an ambiguous
failure. Crash-atomic recovery requires replay/reconciliation of the intent and
both markers. Reopening such a journal no longer refuses: since #65 `bind`
classifies the inventory and discards an unfinished transaction only when its
intent implies no creation *and* its kernel outcome was an observed failure.
Anything else poisons — `commit` applies the marker writes and the object removal
*before* it records `Commit`, so a missing `Commit` means it may not have
finished rather than never started. Binding such a journal rather than refusing it is deliberate, and what it exposes
is narrower than "the state": a poisoned session serves nothing — every entry
point gates on `poisoned` through `idle()`, `stat` and `read_link` included, which
reach it via `typed_path`. What the owner gets is a bound session carrying a
structured verdict it can act on, instead of an error that leaves it unable to
distinguish an unreconcilable journal from a failed bind.

The injected Journal owns persistence. The shipped `umbra-journal-file` backend
implements append and fsync-backed flush; the record payload carries
`JournalPayload::Commit`. This engine calls those methods and propagates failures.
Unit tests inject an in-memory Journal to model ordering and failure boundaries;
restart recovery still requires reconciliation that this engine does not implement.

Abort never claims that copy-up, unlink, or a kernel mutation was undone, and
claims a creation was undone only where it actually removed it (below).
An aborted mutation requires recovery and leaves the session stopped, with one
structurally distinct exception: `AbortReason::KernelRefused(errno)`. That reason
says the rewritten syscall reached the kernel and the kernel refused it, so the
effects are exactly the ones `prepare` journaled, the verdict is the one
`observe_result` journaled, and the tracee is owed the errno. Such an abort
returns `Ok` and leaves the session usable, which is what lets an ordinary
`EPERM`/`ENOSPC` reach the tracee instead of ending the run
([#53](https://github.com/invakid404/umbra/issues/53)).

It writes its `Abort` record *after* the rollback below, and
[#65](https://github.com/invakid404/umbra/issues/65) narrows #53's guarantee to
say so: a mutating abort journals its reason **when its rollback succeeds**, and
an abort whose rollback fails journals none. That is not a dropped guarantee, it
is a sharpened one. The record asserts that every removal the transaction
recorded was performed *and* reached the store's durability boundary — the undo
is followed by a `storage.flush(EntireRun)` whose receipt is validated exactly as
`commit` validates its own, `Durability::None` included — so writing it after a
failed or uncertifiable undo would put a false invariant on disk where the next
reader has no way to doubt it. Withholding it leaves `Prepare` with no terminal
record, which is exactly what `bind` reopens and poisons on. The failure is loud
twice over — this session poisons, and so does the next one to open the journal.

The flush is skipped when the rollback list is empty, and that gate is what keeps
it affordable: an abort that recorded no removal removed nothing, so the claim is
vacuous and #53's hot path — a refused `chown`, a refused write-open onto a base
file — pays nothing. What pays is a refused creating `Open`, `Mkdir` or
`Symlink`, and `commit` already pays a flush for those same transactions when
they stand. The claim's scope is likewise the *recorded* removals, not the tree:
an ancestor `copy_up` materialised was never on the list, and the surviving-residue
paragraph below is where that is accounted for.
The uncorroborated path below keeps its `Abort` record unconditional and exactly
where it was -- it never reaches a rollback, so there is no undo for that record to
wait on. It is not otherwise unchanged: since #65 it writes a
`JournalLifecycle::RecoveryRequired` record *ahead* of that `Abort`, because the
`Abort` alone would clear the operation from a later reopen's inventory while the
creation `prepare` made was never undone. The declaration is what makes that reopen
poison; see the `bind` paragraph above, and note the ordering is load-bearing --
declaring after the `Abort` would leave a crash window in which the `Abort` is
durable and the declaration is not.

The reason is a claim by
the caller, so it is honoured only when `Pending.outcome` — the failure this
session itself observed — carries the same errno; an unobserved or mismatched
claim is an interception inconsistency and takes the poison path. `Cancelled`,
`Failed` and `RecoveryRequired` are unchanged: they mean the interception broke
down, and neither mode widens to cover the other.

Reconciling *does* undo what `prepare` created. `Pending.rollback` lists every
prepare-time logical creation — files; directories since
[#64](https://github.com/invakid404/umbra/issues/64); and, since
[#69](https://github.com/invakid404/umbra/issues/69), a logical symlink's three
objects as one entry — each carrying the removal(s) that undo it, and a reconciled
abort walks the *list* in reverse creation order, before the `Abort` record,
performing each entry's removal(s). Reverse creation order governs the list, not
the inside of an entry: the symlink entry's own three paths go in the order given
below, which is deliberately not the order they were created in. A rollback that
itself fails poisons rather than reporting a
reconciliation it did not perform, and is the one `abort` path whose error kind
is the storage backend's rather than `InvalidState`. A refused creating `Open` at
a path whose ancestors were all already present therefore leaves no trace: the
shadow file is gone, the path reads `NotFound` again, and the `O_CREAT|O_EXCL`
retry that the lock-file and atomic-temp-file idioms depend on succeeds instead
of answering `AlreadyExists` forever
([#55](https://github.com/invakid404/umbra/issues/55)). Nothing has to be
restored alongside the object: `whiteouts` and `retired_index` are `commit`-only
plans a reconciled abort never applied, and since the shadow object outranks even
a stale whiteout marker, removing it restores that marker's rank by itself.

One thing does survive, and the "no trace" above is deliberately scoped to
exclude it. Where an ancestor *was* materialised and reconciling was still
allowed — it shadowed a live base directory — that ancestor stays, and it carries
#56's widened owner bits, so a base directory at `0o555` reads back as `0o755`.
That mode divergence is not new and not what this gate is about: `copy_up` has
left it behind on the same walk since #56, and the commit path accepts it
deliberately. The gate is about *paths*, and no path the run did not already
expose survives a reconciled abort.

Since [#61](https://github.com/invakid404/umbra/issues/61) the same divergence
reaches copied-up **files**, not only the ancestors above them, and for the same
reason: `copy_up` reopens the file it just created to write the content in, so a
`0o444` base file materialises `0o744` rather than `0o444`. The
`SHADOW_OWNER_BITS` discussion below covers both. Nothing about this gate
changes for it: a copied-up file is not a creation, `copy_up` records no
rollback entry for it, and it publishes no path the run did not already expose.

The rollback list carries directories as well as files, each entry carrying the
removal that undoes it, and unwinds in reverse creation order so every `rmdir`
meets an empty directory. That is not an ordering to maintain by hand: `parents`
walks root-to-leaf and `create` runs it before creating the object, so one
transaction's entries are already strictly increasing in depth. Only ancestors
materialised over *nothing* go on the list; one that shadows a live base
directory stays standing, because it publishes no path the run did not already
expose. And `parents` returns them rather than recording them itself — `copy_up`,
`write_control` and `set_whiteout` all reach that walk while deliberately keeping
their own object off the list, so a `parents` that recorded would queue a
directory whose contents are not queued and turn an ordinary `EPERM` into a dead
run.

A removal that fails poisons, a non-empty directory included. The engine does not
match on the error's kind and could not usefully: the same refusal is `Io` with
`ENOTEMPTY` from `LocalStorage`, `InvalidState` from the tar backend and the
kernel's errno from the NFS backends. Nor is the alternative a recursive remove —
a shadow directory that is non-empty at that point is non-empty because of
something *this* prepare did not create, so emptying it would delete committed
state to undo an uncommitted one.

A logical symlink is the one entry that is not a single removal. `create_symlink`
writes a Control target blob, a placeholder and a backing index keyed on the
placeholder's *backend* object ID — and reaching the placeholder through `create`
also materialises its shadow ancestors, so it is **four** objects to undo, not the
three the set names. The ancestors are ordinary `Directory` entries the arm queues
before its own, so they unwind leaf-first like every other materialised ancestor;
the other three are one `RollbackEntry::Symlink`, because they are not
independently reachable.

That entry's three `unlink`s run **in its field order: backing index, target blob,
placeholder** — three steps, and the two orderings between them are not equally
forced. Index-first is a
constraint. The index's name is `symlinks/objects/<backend object id>`, derived
from whatever the shadow assigned the placeholder, so once the placeholder is gone
nothing can derive it; and the rule stated under *Logical symlinks* below — a
retired index is removed so backend inode reuse cannot inherit a deleted link —
makes a stale index the one residue that can make a later, unrelated object read
back as a logical symlink. Blob-before-placeholder is a **tiebreak, not a
constraint**: once the index is gone nothing points at either, so either order is
correct, and what decides it is residue quality on a rollback that *fails*. The
placeholder `unlink` is the one of the three that can plausibly fail on an
otherwise healthy backend — it is Root-anchored, inside the tracee-visible shadow
tree, subject to that tree's own directory permissions — so putting it last leaves
the two-object residue on the rare failure rather than the common one. Stated as a
rule for future entries: *remove the piece whose name depends on another piece
before that piece; among name-independent pieces, remove the one most likely to
fail last.*

No step tolerates `ENOENT`. A missing index or blob at rollback time is not a
tidier world, it is evidence that something outside this transaction is writing
the control tree, so it propagates and poisons like any other failed removal — the
same rule a `File` entry has followed since #55. The rollback deliberately does
not reuse `remove_symlink_index`, which re-derives the index from a live
`shadow_stat` of the placeholder and silently skips when absent: the recorded path
is authoritative, and silence is the opposite of what this path wants.

**Nothing latches any more.** `Pending.created` was what was left when rollback ran
out: a transaction that materialised something `abort` could not take back kept
the pre-#53 poison behaviour. #64 took the directory arms off it, and #69 took the
last one — `Symlink` — with the entry above, retiring the field and its conjunct in
`abort`'s gate. The gate is now corroboration alone: a mutating abort reconciles
iff the reason is a `KernelRefused` naming the errno this session observed, and
poisons if any recorded removal then fails. What replaces the latch is a rule
rather than a flag: *every prepare-time logical creation records an entry.* A
latch nothing sets cannot fail closed, and would only give a future author the
false impression that an unrecorded creation would be caught.

The rollback list is in-memory and dies with the session, and
[#65](https://github.com/invakid404/umbra/issues/65) prices that rather than
deferring it. `bind` no longer refuses a journal carrying unfinished operations:
it classifies each one and discards it only where the intent implies no
prepare-time creation *and* the kernel outcome was an observed failure. The first
conjunct is because the list that would have taken a creation back is gone; the
second is the transaction's *stage*, which no intent carries: anything earlier may
have stopped inside `copy_up`, anything later may have stopped inside `commit`,
and a durable `ObservedResult` is what proves `prepare` returned at all. The evidence is positive and already durable — `prepare` fsyncs its
`Prepare` record before any creating arm runs, so no creation is ever on disk
without its intent — which is why #65 needed no new journal payload, no format
bump and no on-disk byte change at all. The classifier is a single wildcard-free
`match` in `engine.rs` (`replay_must_poison`), sited beside the `prepare` arms it
restates so that a new `JournalIntent` variant is a compile error rather than a
silent verdict.

Two of `bind`'s four refusal predicates remain. A checkpoint belongs to
checkpoint-based recovery, which is unimplemented — `Supervisor::resume` reopens a
run and classifies it, and refuses a checkpoint-bearing recovery for this reason
rather than despite it; a torn tail may have eaten the very
terminal record the classification reads, and `open` has already truncated those
bytes, so "don't know" is the honest answer and poisoning — a claim about a
*specific* transaction — is not how to give it.

What makes an operation's *absence* from the recovery inventory meaningful is
where each terminal record sits relative to the effects it describes, and both
records have to earn it. `commit` flushes the shadow, validates the receipt and
writes `Commit` last. `abort` now does the same: unwind, flush, then `Abort`. So
an operation gone from the inventory was ended by a transaction whose effects had
reached the store before its record did — not by one that merely attempted them.
The scope of the abort half is the removals the transaction recorded; see the
#53 paragraph above for the empty-rollback gate and what it leaves uncovered.

#69's sharper reason for the symlink case stands and is why this poisons rather
than replays: the backing index's key is the *backend* object ID the shadow
assigned the placeholder, and the journal carries the link path and the logical
identity but never that, so a durable replay could not rebuild a symlink undo from
durable state at all — not merely "less precisely", but not at all. A record rich
enough would have to be written after the placeholder existed, so a crash in that
window lands back on the poison path regardless.

This classification is reachable. `Supervisor::resume` (and `Supervisor::recover`,
which is the same call) opens a run with `OpenRunIntent::OpenExisting`, reacquires
writer authority, replays the journal, binds, reports the verdict and closes
again; `umbra resume <run-id>` is its operator surface and exits nonzero on a
recovery-required run. It reports; it does not repair, and reconciling a reopened
run remains unimplemented.

The `run` path is unaffected and keeps its own, stricter gate: a `CreateNew` that
comes back with anything other than a pristine journal is a storage/journal
disagreement, not recovery, and is still refused outright. The reopen path has a
parallel gate that refuses exactly what `bind` refuses — a checkpoint, or a torn
tail — and lets `bind` classify everything else.

Copy-up is deliberately not counted as a creation, so a refused `fchownat`, or a
refused write open on an object the base already holds, reconciles. The content
view is unchanged, and counting it would poison the run on the first write into
any not-yet-shadowed base subdirectory — a large share of the ordinary `EPERM`
cases this contract exists to survive.

**"The content view is unchanged" is a statement about a copy-up that finished**,
and a reopen cannot assume one did. `copy_up` is `create`, then a `write_at`
loop, then `carry_ownership`; `create_symlink` is the target blob, then the
placeholder, then the backing index. Stopping inside either leaves a truncated
shadow copy of a base file, or a `0o444` placeholder with no `symlinks/objects/`
entry — which reads back as an empty *regular file*, not a logical symlink — and
`lookup` prefers the shadow, so that is wrong content at a path the run already
exposed. No committed copy-up produces it. Within a live session the window is
closed by `prepare` poisoning on any error in its closure; across a reopen it is
closed by `reconcilable_on_reopen` requiring an observed *failure*, since
`observe_result` refuses a poisoned session and a durable `ObservedResult` is
therefore proof that `prepare` returned. That is **not** a claim that copy-up is
invisible: it materialises shadow ancestors, and those are new objects in the
shadow whether or not the operation that needed them was allowed to stand. What
they are no longer is *wrong*: `parents` used to give every one of them a
hardcoded `0o755` rather than the base directory's mode, so a base directory at
`0700` was reported as `0755` afterwards, including after a syscall the tracee
was told had failed. That was a fidelity defect in `parents` rather than a
property of this contract, and it is fixed
([#56](https://github.com/invakid404/umbra/issues/56)): a shadow ancestor now
carries the **group and other bits of the base directory it shadows, exactly,
with its owner bits widened to at least `rwx`** — on the success path and the
reconciled-abort path alike.

The widening is not a rounding error, it is the point. The engine must be able
to create inside every ancestor it materialises, and POSIX decides that from the
shadow ancestor's **owner** bits whenever umbra owns it — which it did
unconditionally until
[#60](https://github.com/invakid404/umbra/issues/60), and still does wherever
the ownership carry below does not fire. A base directory
without owner-write is the ordinary case rather than an exotic one — read-only
artifact trees are exactly what an overlay exists to make writable — and copying
`0o555` verbatim yields an ancestor the next create cannot enter. Since `parents`
runs inside `prepare`, which poisons the run on any error, that would kill the
session for an operation POSIX itself permits: writing `d/f` needs write on the
file, not on `d`. Forcing the owner bits never widens group or other beyond what
the base granted, so against a hardcoded `0o755` this is strictly more faithful
there: a base at `0o500` yields `0o700` rather than leaking `g+rx,o+rx` the base
never gave. It is *less* restrictive in one direction only — a base at `0o077`
yields `0o777`, faithful to that base's own `o+rwx`.

Mode is not ownership, and #56 was a mode-only fix: `CreateOptions` carries a
mode and no owner field, so the shadow ancestor belonged to whoever ran umbra
regardless of whose base directory it shadowed.
[#60](https://github.com/invakid404/umbra/issues/60) closed that half. Against a
backend advertising `ownership-fidelity-v1`, `parents` follows the `create` with
a `SetMetadata` naming the base directory's own uid/gid, so an ancestor that
shadows a live base directory now wears that directory's ownership as well as
its group and other bits. An ancestor that shadows nothing — the four cases
below — is a new directory and keeps umbra's.

The widening above survives that, and is **more** load-bearing after it rather
than less. Once the ancestor wears the base's uid, umbra is no longer its owner,
so POSIX judges umbra's writes into it by the *other* bits: a `0o555` base
directory carried to root would leave the next `create` inside it with `r-x` and
an `EACCES` that poisons the run. Ordering is what makes the two compose — the
chown is emitted after the `create` has already used the widened mode, and a
successful `chown(2)` by an unprivileged process clears setuid and setgid and
nothing else, so the owner bits survive it. `SHADOW_OWNER_BITS` is therefore
kept unconditionally, and was not split into a carry-path constant and a
fallback-path one: under every live policy it is required.

Where privilege refuses the chown — a base tree owned by root, the ordinary case
for an overlay — the carry answers `Denied`, the ancestor keeps umbra's
ownership, and the run continues rather than failing: `parents` runs inside
`prepare`, where failing would not degrade the session but end it. That
fallback is byte-for-byte the behaviour described above it. A backend that does
not advertise `ownership-fidelity-v1` carries nothing at all, and this whole
section reads exactly as it did before #60.

Four ancestors keep the default `0o755` instead: a Control-anchored one — a
symlink blob, a whiteout marker — which shadows nothing; one the base does not
hold, or holds as something other than a directory; one whose logical path is
whiteouted **at any level**, since a whiteouted directory is logically deleted
and what replaces it is a different directory; and one whose base stat *fails*,
which is a live base directory whose bits are merely not legible, not an absent
one. The whiteout check scans every prefix, not just the ancestor being
materialised: a shadow directory and a whiteout marker for the same path coexist
by design — that is what `mkdir` keeps one for, as an opaque-base marker — and
`parents` skips ancestors already in the shadow, so a marker above the first
materialised ancestor would otherwise go unseen.

The creation verdict used to be shadow-shaped: `parents` decided it from the shadow alone,
so a cross-path `rename` onto a destination parent that existed in the base but
had not been copied up yet was counted as a creation and poisoned. That was
fail-closed and under-delivered for `rename`, and it is now narrowed. `parents`
answers logically, off evidence it was already gathering and discarding —
`shadow_parent_mode` stats the base for the mode (#56) and carries a whiteout
scan across the walk, which is exactly what distinguishes a shadow of a directory
the run already exposes from a directory that logically did not exist. Only the
second is recorded. The base stat's **error swallow does not widen the benign side**:
it exists so that an illegible base cannot fail a `create` that succeeds today,
and it is deliberately not read as "no base directory, therefore benign" — every
arm but a corroborated live base directory fails closed. So a refused `rename`
onto a base-only destination parent reconciles, while one that had to invent a
destination directory still poisons.

Commit-time effects are never applied by `abort`: `pending.whiteouts`,
`retired_index` and `destroy` are consumed in `commit` alone, so a reconciled
`rename` sets no whiteout and retires no symlink index, and a reconciled `unlink`
destroys nothing. That is a property of this engine rather than an end-to-end
guarantee, because most of the class cannot reach a kernel
refusal at all yet. `FsOp::Unlink` — the whole `Whiteout` half — and also
`FsOp::Symlink`, `FsOp::Mkdir` and a same-path `rename` resolve to `Emulate`, and
`observe_result` refuses an outcome that differs from the emulated one; a
cross-path `rename` resolves to a two-path `Rewrite` that, as `apply_rewrite`
stands in `umbra-supervisor` today, is refused before the tracee ever reaches a
syscall exit — a fact owned by that crate, not this one. The surface that can reach a *kernel
refusal* is a write-mode `Open` and `FsOp::Fchownat`; the emulated operations are
executed by the supervisor now rather than refused, but an emulation runs no
kernel call and so has no kernel verdict to reconcile. The behaviour is keyed on the
dispatch class, not on a variant list, so the rest of the class inherits it as
those paths are wired — with two caveats to settle first. `Unlink`'s `prepare`
used to *destroy* the shadow object outright, which made it the one
`Whiteout`-class transaction carrying an effect outside `commit`: any abort of one
arrived after shadow-only data was already discarded. An abort was the better case
and not the reachable one, which is worth stating plainly because it makes the fix
larger rather than smaller. The supervisor's entry path used to refuse an `Emulate` only
*after* `prepare` had run, so every intercepted `unlink(2)` reached `prepare` and
abandoned the run into recovery — `pending` still set, a dangling `Prepare` record,
and no `Abort` record to describe any of it — and every one whose target had been
materialised in the shadow had it destroyed on the way. Both destructive steps sat
behind `shadow_stat(path).is_some()`, so a base-only target lost nothing and still
ended the run. That is closed
([#66](https://github.com/invakid404/umbra/issues/66)), and closed structurally
rather than defended. `prepare` records the removal as `Pending.destroy` and
`commit` performs it — the backing symlink index first, then the object — between
the whiteout markers and the flush, so the whole `Whiteout` class is now
plan-shaped, and `abort` restores nothing because nothing was destroyed. Neither
half of the remedy this section used to predict was built, and for separate
reasons. No destroyed-state flag: a flag no arm sets is the dead latch #69
removed. And no restore either, which is the more interesting half — a shadow-only
object's bytes exist nowhere else in the run, and even a byte-exact restore would
re-`create` the object and hand the tracee a *new* backend object ID for a syscall
it was told had failed, which is a quieter divergence than the one it repairs. See
`Pending.destroy`, which carries that argument in full. The commit-side order is
load-bearing in both directions — a shadow object outranks its own whiteout, so a
destruction that
fails leaves the path visible and the object standing for recovery, where the
other order would resurrect a base object at a path the tracee was told is
deleted; and the index goes before the placeholder because its name is derived
from a live stat of the placeholder. The directory half of the class is settled
too ([#77](https://github.com/invakid404/umbra/issues/77)): `rmdir` used to be
refused outright as "awaiting backend directory removal support", a premise that
had been false since [#64](https://github.com/invakid404/umbra/issues/64) gave
`LocalStorage` its `RemoveDirectory` arm — `abort` had been calling
`storage.remove_directory` on the reconcile path throughout. A directory `Unlink`
is `Dispatch::Whiteout` like a file one and inherits the plan shape verbatim;
`Pending.destroy` tells `commit` which storage operation to use: `Destroy::File`
selects `unlink` and `Destroy::Directory` selects `remove_directory`. That
choice alone needs no second `stat`. The `Directory` arm skips
`remove_symlink_index` because a directory's object ID never keys a
`symlinks/objects/` entry. One `Option<Destroy>` rather than a second
field, so "both set" — a silent double-destroy of two paths in one transaction —
is unrepresentable rather than merely documented. The commit-side order is the
same, but its *residue* argument is not, and the comment there says so: a failed
`remove_directory` leaves the directory standing while the marker already written
makes `merged` skip the base half, so recovery finds "still there, but its base
children hidden" rather than the pre-transaction view. The order stays anyway,
because reversing it would let a successful destroy followed by a failed
`set_whiteout` expose the entire base directory at a path the tracee was told it
had removed.

At `resolve`, a directory must be empty in the merged view. At `commit`, the
routed overlay also checks the directory’s identity before hiding the name.
If it cannot verify the target, commit fails. Only after recording `Commit`
does it mark matching working-directory pins deleted.

Two cases point opposite ways and rule out consulting the base listing
separately: a base directory whose children were all unlinked in-run is empty
although `Base::list` still reports them, and an opaque recreated directory is
empty although the base is full. A third rules out the other cheap predicate in
the other direction — a shadow-half-only check calls a base-only directory
vacuously empty and would let any base directory be `rmdir`ed whatever it holds,
which is the permissive failure only a test asserting a *refusal* can catch.
Only one implementation of the merged view knows all three rules, and it is the
one `ReadDir` answers the tracee from. The gate refuses with
`Err(ErrorKind::Denied)`, joining the sibling POSIX refusals in the same function,
rather than `Emulate(Failure(ENOTEMPTY))`: an `Emulate` is produced by `resolve`
and executed after `prepare` has journaled, so a failure-shaped emulation would
leave a dangling `Prepare` for an rmdir that never happened, and the engine has no
view of the tracee ABI, where `ENOTEMPTY` is 39 on Linux and 66 on macOS/BSD. Upgrading it
to `ResolvedAction::Deny(Errno::ENOTEMPTY)` waits on an ABI-owned errno channel;
`events.rs` already handles `Deny` generically, before an `OperationId` is minted
and with no journal record. The gate also pays a full enumeration to answer a
one-entry question, which is the cost `ReadDir` already pays through the same
function rather than a new one; narrowing it wants an entry limit honoured
*inside* `merged`, not an early-out at the call site, and is likewise left as a
follow-up. What is left to settle is the dispatch class: if
`Unlink` is later wired as a `Rewrite`, with the *kernel* performing the shadow
unlink between `prepare` and `commit`, then `commit`'s destruction must become
conditional on the class the engine itself performs, and
`an_unlink_prepare_destroys_nothing_before_commit` will not catch that — it pins
that `prepare` destroys nothing, not who destroys it. Deferring also rests on a
precondition this crate cannot enforce: `commit` runs *before* the tracee is
resumed, as `umbra-supervisor`'s `events.rs` does today by observing, committing
and only then resuming. A supervisor that ever resumed first would have to revisit
this, because a tracee could then observe the path still present after being told
its `unlink` succeeded. `FsOp::Link` is a different
shape — `resolve` refuses it as beyond-MVP, so `prepare` is never entered for it
and the `_ => {}` arm it would fall to materialises nothing; when it *is* wired it
will need an arm of its own doing `copy_up` of the source and `parents` of the
destination, exactly as `rename` does, and that is where **recording an undo** is
easy to forget — there is no longer a latch to forget to set, and nothing fails
closed on an arm that creates and records nothing. Whoever
wires either path has to revisit the gate rather than assume the inheritance;
noted on [#57](https://github.com/invakid404/umbra/issues/57).

Checkpoint flushes storage and journal, takes whiteouts from authoritative control
markers, and publishes a logical checkpoint with `clean: false`. Only the
supervisor can establish the broader clean-handoff conditions.

## Byte resolution

Resolution walks raw byte components from `ProcessContext::cwd`, logical root, or
tracked dirfd logical anchors. It checks directory prefixes, validates dirfd object
identity, ignores dirfd for absolute paths, preserves non-UTF-8 names, and rejects
`..` above the logical root, with one exception. In a routed run whose process root
is `/`, a `..` part in a program's own path operand, or in a link that operand
follows, stays at `/`, as on macOS. This covers rename destinations, `chdir` and the
device check on opens. The public resolver, the recheck of an open descriptor's
saved name, the start folder of a relative operand, typed reads and directory
pages, a lower process root, and local and mounted runs still refuse it.
Resolution does not use UTF-8 conversion or `canonicalize` to
establish containment. Runtime path composition happens only after anchored
storage/base validation.

## Logical symlinks

Symlinks use the component-wise logical resolver from handoff §4.3. Creation is
emulated through injected Storage after a flushed `JournalIntent::Symlink` Prepare;
ObservedResult and Commit follow the existing transaction protocol. Shadow entries
are empty regular files requested with mode `0444`. They contain no physical
symlink, so unchecked kernel traversal cannot follow their target or descend
through them. Readlink, no-follow stat and a no-follow `FsOp::Access` never
expose the placeholder as a file: the probe is answered from the `0o777` the
overlay reports for every logical symlink, not from the placeholder's `0444`.
That is a resolver-layer property. Each of those answers is a
`ResolvedAction::Emulate`, which the supervisor executes through the platform's
emulation interface. Filesystem metadata results include validated memory
writes. A backend that cannot install that result and skip the
trapped call fails closed.
An operation must still reach the resolver through a supported syscall entry.

Control metadata lives outside tracee listings:

- `control/symlinks/targets/<logical-object-uuid>` contains the exact raw target
  bytes, without UTF-8 conversion, escaping, or a NUL terminator. New symlinks use
  their journal operation UUID as logical object identity.
- `control/symlinks/objects/<backend-object-uuid>` contains the logical UUID as
  ASCII. This index identifies placeholders across rename and exposes the same
  logical identity in stat and merged directory entries. Unlink and successful
  replacement remove the retired index so backend inode reuse cannot inherit a
  deleted link. Target records for *committed* symlinks are immutable and remain
  for future journal reconciliation.

A **reconciled abort removes both blobs**, which is what
[#69](https://github.com/invakid404/umbra/issues/69) added and the reason the
immutability above is scoped to committed symlinks. A `symlink(2)` the kernel
refused leaves no target record and no index: the abort unlinks the index first
(its name is derived from the placeholder's backend object ID, so the placeholder
has to outlive it), then the blob, then the placeholder, and poisons if any of the
three fails. See the rollback-list section above for the ordering rule.

The iterative resolver expands at most **40 symlinks per lookup**, including cwd
or dirfd anchor expansion, and returns structured `SymlinkLoop` on overflow — a
distinct `ErrorKind` in `umbra-core/src/lib.rs`, kept separate so a caller can
tell a link loop from a containment failure without reading an error message;
containment failures stay `InvalidPath`.

**The overflow is answered to the tracee as `ELOOP`, and the errno is what
carries it — not the kind.** The refusal attaches `Errno(62)` to the error it
raises in `resolve_path_follow` and `Overlay::hidden_or` turns an errno-carrying
`SymlinkLoop` into `Ok(ResolvedAction::Deny(errno))`, which the supervisor
answers through `deny_to_tracee`. That is
[#177](https://github.com/invakid404/umbra/issues/177) item (a), giving the
expansion bound the disposition
[#167](https://github.com/invakid404/umbra/issues/167) gave the `O_NOFOLLOW`
symlink-leaf refusal.

**Neither half answers anything alone, which is why there are two.** The distinct
kind is still not a wired errno path: nothing in production maps `SymlinkLoop` to
a number, and the tree's only `ErrorKind::SymlinkLoop => Errno(62)` mapping
remains `umbra-platform-macos`'s own test fixtures. Routing the kind to a number
at the translator is what would have reproduced #167 under a new name. The ordinary
walker and special-mount probe attach the same errno at their expansion limits.
The errno is equally inert by
itself: the supervisor does not unwrap errnos from a `resolve` failure — its arm
is `Err(e) => return Err(e)` — so an errno with no translator never leaves
`resolve` as anything but an `Err` that ends the run.

**`hidden_or` gates on the kind as well as the errno, deliberately.**
`resolve_path_follow` reaches the backing store, and every `Storage`
implementation attaches the host's errno to its io errors, so an errno-only
predicate there would answer the tracee for an unreachable store, a stale handle
or a backing-store `EIO`. None of those is the program's problem and they all
still stop the run — the same narrowing the `NotFound` arm beside it makes. The
remaining raises that an errno-only predicate would have swept up therefore still
end the run by design. One is worth naming: the typed `read_at`/`list` callers
resolve through `typed_path`, which returns `Result<StoragePath>` into callers
returning `Result<usize>` and `Result<DirectoryPage>`, so neither can express a
`Deny` at all. That class is unfiled, because answering there needs those
signatures changed rather than one call site rewired, and it is not among #177's
own remaining items, which are documentation and fixture-precision follow-ups.

The rename destination operand was the other and is no longer: it reached
`resolve_path_follow` through a bare `?` and so no translator at all, and
[#180](https://github.com/invakid404/umbra/issues/180) rewired it through
`hidden_or` with the same `mutation` argument the main operand resolution
already passes. #180 stays open for the second site it names,
`Overlay::routed_binding`, whose own resolve failure is gated to `NotFound`
alone and so still ends the run on a link loop.

Tracee-visible errnos are produced at the refusal site instead, as
`Ok(ResolvedAction::Deny(Errno(N)))` — the dominant idiom inside
`Overlay::resolve`: `Errno(62)` for the `O_NOFOLLOW` symlink leaf at
the open check, and `Errno(45)` for unsupported timestamps by path and routed rewrites. An
existence check (`F_OK`) on an object in a routed run's store is not refused: the walk
found the object, so the answer is 0. Of `resolve`'s two
outcomes only a `Deny` reaches `deny_to_tracee` and resumes the tracee; an `Err`
does not.

Absolute targets restart at `ProcessContext::root`; relative targets start at the
link's containing logical directory. Expansion precedes `..` processing, and a
parent above the logical root returns the existing containment error before any
physical operation is prepared, except where a routed operand stays at `/` (see
[Byte resolution](#byte-resolution)). Non-UTF-8 bytes, repeated separators, and dots are
preserved in stored targets. Typed reads and directory pages use the same resolver
from the storage logical root; native calls honor their process root and dirfd.

Open and following stat resolve the final link; readlink, unlink, rename operands,
and symlink creation preserve the final object. No-follow open rejects a final
link; exclusive create detects even dangling links. Renaming a base logical link
copies its target and identity into a safe shadow placeholder. `Base::read_link`
provides logical target access; `StorageBase` understands this control format and
can also use a backend's typed logical ReadLink operation. Base/storage contracts
still prohibit unchecked physical symlink traversal.

`NamespaceSession::read_link` returns the complete logical `BytePath`.
`FsOp::ReadLink` covers both readlink and readlinkat: bind the next stopped syscall's
buffer with `set_readlink_buffer(address, len)`. The supervisor binds both syscall
forms in local and routed modes. Resolution consumes the binding before its idle
check on every attempt, including failures and unrelated operations. A non-symlink
answers EINVAL before target lookup; typed lookups retain their existing errors.
A symlink returns up to `len` target bytes without a NUL and reports the copied
byte count. Zero capacity returns zero without writing. Readlink adds no journal
record. Wrapping address ranges remain unbound and preserve resolution precedence;
an ordinary symlink with such a buffer still ends the run.
The core FsOp has no output address, so a native call without a binding fails with
`UnsupportedCapability`. Typed `stat(path, follow)` exposes logical symlink kind,
identity, and target length. Native no-follow stat of a link requires an injected
`StatEncoder` via `set_stat_encoder`, analogous to the directory ABI boundary;
without it the operation fails explicitly and ends the run. Only tests install
one today. The supervisor installs the directory encoder for routed runs.

Physical rewrites assume a trusted immutable base and serialized namespace;
race-proof native dirfd execution still needs platform qualification. A symlink
transaction left unfinished in a reopened journal is the classifier's
most-argued arm and poisons (#65): the backing index is keyed by the backend
object ID the shadow assigned the placeholder, which no intent carries, so its
undo cannot be rebuilt from durable state at all.

Directory subtree rename, hard links, unsupported metadata mutations,
renamed or unlinked directory handles, and restart recovery fail
explicitly or require future caller integration. Routed read/write and close
already participate in the supervisor's descriptor lifecycle; successful close
detaches the directory binding before the number can be reused. This is an
executable regular-file MVP, not complete POSIX coverage.
<!-- /memoria:section -->

<!-- memoria:section id="validation" files="src/engine/tests.rs src/engine/tests/**" guidance="../../docs/guides/reviewing-test-sections.md" -->
## Validation

`cargo test -p umbra-overlay --lib -- prefix_` uses the in-process fixture.
Repeated routed opens and listings must recheck the base but issue no store
stats for already proven misses. The tests cover the root, links, capacity,
empty listings, short buffers, changes and aborts. Local and mounted modes
must keep their original work on a second lookup.

`cargo test -p umbra-overlay --lib mapped_` records the order of store writes, flushes
and journal records for mapped files, and fails each of them in turn.

`cargo test -p umbra-overlay --lib routed_copy_` uses controlled storage and
provider frames. For the 16 MiB pattern the framed write requests must total
less than four times the input, with identical shadow bytes. Separate short,
zero and failed writes and journal failures check the accepted prefix, write
offsets, receipts and record order. The raw NFS job counts storage requests.

`cargo test -p umbra-overlay --lib routed_base_read_work` uses the in-process
fixture. Consecutive pieces at positive offsets through EOF must issue zero
store requests. After an empty file read or a zero-length read at offset zero,
the next read at zero must issue both store requests. The first eligible read
after an interruption must issue store requests.

`cargo test -p umbra-overlay --lib -- routed_close_ routed_guard_` uses
the in-process fixture. Close must issue no requests even after a parent
move, and abort must keep the directory cursor. Read, fstat and seek share
one walk until a possible mutation. The tests check the next walk and its
answers after copy-up, moves, replacement, removal and recreation.

`cargo test -p umbra-overlay --lib routed_fchmod` requires `EPERM` without
copy-up for a different owner with or without file type bits. It checks
special bits before ownership and refuses recovery after an interrupted
mode change. Both cases use the in-process storage fixture.

`cargo test -p umbra-overlay --lib -- routed_exists_ routed_parent_` uses the
in-process fixture. A routed existence check on a stored file or directory,
including `/`, must answer 0 while permission checks on those paths answer
`ENOTSUP`. A `..` part at `/` must stay
there for a routed operand, and must still be refused by the public resolver,
typed reads, a saved name, a start folder, a lower process root and a store with a
physical path.

`cargo test -p umbra-overlay --lib custody::cleanup_` uses local files and a
file journal. It checks bytes, rollback, replay and writer release after a
known result, and no operation records for a cancelled read. Unknown changes
must keep their files and require recovery. Invalid proof, exhausted sequence
numbers, failed settlement and lost journal replies must never yield Complete.

`cargo test -p umbra-overlay --lib routed_getcwd_moved_parent` moves a
directory's parent and puts a replacement at the old name. The answer must be
the new path with its terminating NUL. Parent and child relative reads must
reach that directory, and the child's create must land there alone. The same
selector covers deleted cwd bindings, a held directory across replacement,
and existing and inaccessible prefixes during long lookups. No live NFS
fixture is needed.

`cargo test -p umbra-overlay --lib chdir_origin_and_pending_operation`
checks that a pending operation stops lookup, a materialized directory retains
its base identity through an alias, and a replaced base or lost origin selects
the store directory. It needs no supervised child.

`cargo test -p umbra-overlay --test special_mount_resolution` exercises the
injected mount snapshot, logical traversal, descriptor-alias boundary, ordinary
error ordering, and absence of storage/journal effects for native outcomes.
It requires no devfs mount or supervised program. Native qualification belongs
to the CLI special-mount fixture.

Run `cargo test -p umbra-overlay`. By default, tests inject real
`umbra-storage-local` base and shadow runs, with no NFS requirement. Selected
custody tests also accept `UMBRA_CUSTODY_STORAGE_DESCRIPTOR` to exercise an actual
routed storage provider with a host-side file journal. Set
`UMBRA_CUSTODY_REGISTRY_REQUIRED=1` to require that descriptor. Those tests verify
retained authority and recovery-only custody, including refusal of concurrent
writers; the ordinary local run does not qualify routed storage. The optional
`a_local_run_through_a_proxy_turns_on_the_parent_identity_branch` test locates the
local provider through `UMBRA_BIN_DIR` or the normal build output and skips when
that binary is absent; its positive ownership branch also depends on the host
providing the required distinct parent identity. They exercise copy-up,
shadow/stat precedence, create parents, the mode a materialised shadow ancestor
takes from its base counterpart — including a read-only base directory, whose
owner bits must be widened or the run would be poisoned — whiteouts and
recreation, `rmdir` across the shapes the merged-view emptiness gate has to tell
apart — shadow-only, base-only, a base directory whose children were all
unlinked, and an opaque recreated one whose base counterpart is still full — the
directory whiteout that survives a recreation so the base contents stay hidden,
and the abort and commit-failure mirrors that pin a directory destroy as a
commit-time plan, merged snapshot pages,
native-encoder continuation, rename journal grouping, containment, non-UTF-8
bytes, logical symlink creation/readlink/traversal, absolute and relative targets,
loop bounds, symlink escape and unchecked physical-link rejection, rename identity,
base symlink copy-up, journal failures, transaction ordering and checkpoints.
Mode assertions are made against the mode the engine *requests*, through a
recording `Storage` wrapper, because `mkdir(2)` applies the process umask to what
lands on disk; the on-disk checks alongside them account for the measured umask.
APFS configurations that reject non-UTF-8 filenames still run byte resolver and
marker checks; actual raw-name filesystem I/O is conditional on native support.
<!-- /memoria:section -->

<!-- memoria:section id="run-lifecycle" files="src/lib.rs src/provider.rs" -->
## Run lifecycle

`NamespaceSession` adds three lifecycle methods, each defaulting to a refusal so a
provider that does not implement them cannot be handed a run. Each has a provider
IPC request/response pair, so `Proxy` forwards them instead of inheriting the
refusal, and `serve_provider` dispatches them to the backend. A forwarded
`finish_run` is checked before it is believed: the receipt and the storage flush
receipt inside it must both name the run that was asked about, or the proxy
returns a protocol error rather than accepting another run's durability evidence.
`serve_provider`
still advertises an empty capability set, so nothing in this repo offers
`umbra_core::capabilities::NAMESPACE_RUN_LIFECYCLE_V1`. That name is the
forward-looking gate, not today's guard: the supervisor refuses every
namespace-role registry before anything is opened, because it still binds this
crate's `standard_namespace` and never opens a namespace descriptor.

- `renew_writer` renews the injected lease through this session's own storage. A
  refused or epoch-advanced renewal is `LeaseLost`: authority is gone or unproven,
  and the caller must stop resuming tracees rather than retry into a mutation.
  Renewal is permitted while a transaction is pending. A failed renewal latches
  the session poisoned, and an already-poisoned session refuses renewal.
- `finish_run` durably completes an unarmed fresh command run: send mapped stores, flush run data,
  settle the mapped files, append and flush a `RunCompleted` record, remove the local copies of
  mapped files, close the journal, release the writer, close storage. The storage flush receipt must match the run and writer epoch and
  report non-None durability before completion is recorded. Once completion is
  durable, the session is terminal: each cleanup
  stage is attempted once, errors retain stage context, and bindings are cleared.
  A subsequent `fail_run` does not repeat those closed stages. Failures before
  durable completion retain the binding for `fail_run` cleanup. A receipt is
  returned only when every step succeeded; it authorizes no takeover.
- `fail_run` leaves the run explicitly failed. It writes no completion record and
  publishes no checkpoint, and it releases the writer lease only when the request
  carries evidence that the supervised tree is gone and no unresolved managed
  custody remains. Without that evidence the
  writer marker is retained and the session is poisoned, so a later writer cannot
  take over a run whose effects are uncertain.

`stop_providers` is separate and does nothing by default. The overlay forwards it to its
storage session, then to its journal, even if the first panics. The supervisor calls it
in its own process just before a routed worker ends itself, so `Proxy` does not forward
it. It neither closes the journal nor releases the writer.

The `arm_custody`, `prepare_finish`, `commit_custody` and `fail_custody`
operations are exposed through `NamespaceSession` and its provider protocol.
The managed supervisor uses them to retain writer authority until cleanup and
durable completion are confirmed.
The caller must hold the bound writer claim. Arming accepts only an Armed-phase
record, then appends and flushes it;
an uncertain append/flush retains custody conservatively. Preparation requires
validated ledger Final, provider parent collection, terminal creators and
confirmed cleanup. Before flushing run data and FinishPrepared, a usable
session with local descriptors and durable Armed custody can settle an
interrupted call. It checks the proof, generation and space for both custody
records first. A recorded success commits; a recorded refusal rolls back with
the same errno. Without a result, a read with no effects can be cancelled.
For a change, the overlay flushes RecoveryRequired before Abort, keeps the
file and journal history and refuses completion. A failed settlement stops
the session. Nonlocal sessions still reject pending calls before checking
the proof.

Preparation sends and settles mapped stores too. It retains authority. The storage receipt must match the run and writer epoch, report
nonzero durability, and cover `FlushScope::EntireRun`; a partial-scope receipt
cannot authorize preparation. It prevents further ordinary namespace operations. Commit accepts
only the exact prepared generation and certificate, flushes Complete, then
closes the journal, releases the writer and closes storage. Accepted Failed
custody prevents completion. A missing completion acknowledgement is resolved
by replaying the exact generation, never by starting another transaction.
After replay confirms Complete, a newly bound invocation can mutate and use
ordinary `finish_run` while retaining that completion as history. It may instead
arm a distinct generation at sequence one under a strictly newer writer epoch.
An uncertain append or flush of that new Armed record retains its obligation,
even though the preceding generation was Complete. Nonterminal and Failed
custody still refuse normal continuation.

Unarmed finalization keeps its existing records, ordering and release timing.
The managed supervisor supplies bounded outer supervision; these storage
operations do not establish process collection by themselves. The
[core contract](../umbra-core/README.md) describes its accepted notification-loss,
custody-loss and late-creation residuals. Such outcomes remain failed or
unconfirmed and never authorize a clean resume.

Each storage request derives its own `OperationId` from the pending transaction's
identity (or the session's) plus a serial. One logical transaction issues several
storage requests — a copy-up, its parent directories, the create itself — and a
backend may bind an operation ID to the single idempotency key it was first used
with, refusing a second, different request under it. Derivation is deterministic,
so requests stay attributable to the operation the journal recorded.

`umbra_supervisor` is the in-process owner that supplies all of the above. The
protocol now carries the lifecycle calls, but `umbra_supervisor` still binds
`standard_namespace` and refuses a namespace-role registry, so an alternative
namespace provider cannot yet own a run.
<!-- /memoria:section -->

## Filesystem metadata queries

The in-process overlay advertises `namespace-filesystem-metadata-v1` through
`filesystem_metadata_capabilities`. `filesystem_metadata` accepts descriptor
queries only and uses the
immutable filesystem binding captured at open, so removing a pathname does
not invalidate filesystem metadata. This does not repair the separate
pathname-dependent descriptor byte-I/O limitation.
The namespace IPC proxy inherits the default metadata refusal; `serve_provider`
still advertises an empty capability set. This contract adds no namespace IPC
operation.

All namespace-tracked objects share the `overlay-v1` filesystem, including base-only
and copied-up objects. Metadata is reconstructed from the run key, independent
of the provider instance or writer epoch. Aggregate capacity, free space,
inode counts, block size and optimal I/O size are undefined. No storage
capacity request or storage protocol change is involved.

Routed rename still returns ENOTSUP. Live tests separately verify descriptor
metadata after successful unlink and after an exact rename refusal with an
unchanged namespace. A deterministic namespace test renames the backing
namespace directly and verifies the retained descriptor binding, old-path
absence and the new backing-file contents. It does not claim live routed rename support.

## Local directory provenance

Only local development sessions enable native descriptor records. Resolution
carries the logical pathname and directory
object identity through the plan into `PreparedAction::local_open` without
repeating the lookup in prepare. Resolution follows the open's
symbolic-link policy. Provenance is gathered before journaling or changing
storage; the supervisor does no extra lookup after successful preparation.

When local development materializes a base directory as a store ancestor,
the overlay links the store object returned by creation to the base identity
read before creation. A verified descriptor still works if another spelling
reaches that same store directory. Matching descriptor records must still
agree on one logical path. Successful removal retires the link before the
store can reuse the object ID. Rollback leaves ancestors over live base
directories in place. Renamed or unlinked open-directory lifetime remains
a limitation of path-based resolution.

`base_script` lets the supervisor check an absolute launch path without
preparing a mutation. It follows base and shadow links in both local and
routed runs. For a shadow file or a file reached through a shadow link,
the provider checks the first two bytes for `#!`. A shadow link that
reaches no file, including a link to a whiteout, gets the non-script
answer. So do a directory absent on the host and a shadow file used as
a directory. A whiteout on the original path is answered as removed, not as
changed.
A path absent from both views is unchanged, so the platform can
preserve a missing-path answer. An unchanged path that leads to no file has an
answer of its own: a folder, a name below a file, or links without an end. A
folder of the run in the place of a host file stays unverified. The lookup binds no descriptor.

`starting_directory` walks a spawn path through links and whiteouts
without preparing a mutation. It checks search access to
each selected directory before advancing, even for `..`. At the root, `..`
stays there. The walk returns the logical directory and the kernel
directory to use. In local development, for a materialized directory it selects the base only if
the recorded origin still matches the base object. Without that proof it
uses the visible store copy. In routed runs the kernel directory is `/`.
The walk keeps each logical ancestor identity. For a copied parent it checks
the recorded base identity and asks the base for search access. For a new
directory it checks the owner and the mode from the committed `mkdir`. An uncertain answer stops
the run. A pending operation or recovery state stops the
lookup; neither is a missing name.

`local_cwd_path` supplies a candidate without preparing a mutation.
In local development mode, failed native `chdir` or `fchdir` keeps the prior cwd state. Success publishes a verified logical cwd when available. Any other success marks cwd unverified and later cwd-relative access stops. Store-only cwd changes, native
directory listings and non-mutating NotFound fallback retain their existing
limitations; descriptor anchoring does not make those views identical.
