# Routed appends

Current state: a checked model of where a routed write lands and what the
descriptor's offset is after it, with `O_APPEND` and without. Scope: this directory.

Two or three processes write to one file. Each has its own open file description,
or they share one. The question is whether a write on an append descriptor is at the
file's current end, whole, while another process writes too.

## How the two layers are compared

`RoutedAppend.tla` gives each native call in one step. Umbra gives it in several:
the entry, the size read, one or more storage writes, the exit. The variable `nat` is
the set of all native states that fit the answers so far. An answer that no native
state allows makes it empty. Between calls, the file, each offset and each append
flag must also equal those of one native state.

| Property | Meaning |
| --- | --- |
| `AsNative` | Every answer, the file, the offsets and the append flags are native, or the run ended. |
| `NoAppendRefusal` | No run ends because a file is opened with `O_APPEND`. |
| `OnlyNeeded` | A run ends only for a lost storage reply over a file that did change, or for a storage write that failed. |
| `PrefixOnly` | A run that ended inside a call leaves the first bytes of that call, once, at the native place. The next run changes nothing. |
| `Settled` | Every call gets its answer, or the run ends. |

A byte in the model is its writer, its call and its place in the record. So a record
that is lost, split or written twice is a different file.

## Native rules

Measured on macOS with a check program that forces every order by acknowledgement.
The last column names its cases.

| Rule | Native answer | Step | Case |
| --- | --- | --- | --- |
| An append write of at least one byte | Lands at the current end, whole. The offset becomes the end of the write. | `write` | `bare`, `two-ab`, `two-ba` |
| A plain write | Lands at the offset. The offset becomes the end of the write. | `write` | `control`, `other` |
| `lseek` on an append descriptor | Moves the offset. The next write still lands at the end. | `rewind` | `seek` |
| `pwrite`, with `O_APPEND` or without | Lands at its own offset. The descriptor's offset stays. | `pwrite` | `pwrite`, `plain-pwrite` |
| A write of no bytes | Answers 0. The offset stays. | `zero` | `zero` |
| `F_SETFL` | Changes the open file description, so copies of the descriptor see it. | `add`, `drop` | `setfl-shared`, `fork-setfl`; `setfl-remove` for `drop` |
| A copy by `dup`, `fork` or `exec` | Shares the offset and the append flag. | `Copied` | `dup`, `fork`, `exec` |
| `ftruncate` | Sets the size. No offset moves. | `cut` | `ftruncate`, `other-trunc` |
| A write above 1 MiB | One write, one answer, whole. | `big` | `big`, `two-big` |

The case `each` releases eight writers together. It forces no particular overlap, so it
only supplements the cases above. Its records are compared by offset and bytes.

## Actions and source

`sites.json` names the functions of each action. `check.py` fails if one is gone.

| Action | Source |
| --- | --- |
| `Open` | `resolve_operation`. Before the change it refuses an open with `O_APPEND`, also when no write follows. |
| `Enter`, `Descriptor` | The supervisor takes a call's entry. `admit_during_routed_effect` refuses any other event until the exit. |
| `Resolve` | `resolve_routed_write` reads the size from the run's store and fixes the offset. |
| `Put` | The write arm of the overlay's `prepare`: one storage write at a time, until all bytes have landed. |
| `LoseReply`, `Recover` | A storage write whose reply is lost, and the provider's decision from its recorded state. |
| `Stop` | A storage write that fails between two pieces. `prepare` ends the run, and the program gets no answer. |
| `NextRun` | `reconcilable_on_reopen`: a store whose last write has no result is refused. The model starts it only after `Stop`, not after a lost reply that ended the run. |
| `Answer` | `apply_routed_effect` moves the position at the exit. |
| `OutsideWrite` | A second writer of the run's store. `acquire` lets in one. |

## Configurations

The design is every configuration whose name starts with `append-`. Each is checked
for all five properties. Offset source: the size read inside the call. No storage
operation is added.

Before the change:

| Configuration | What it shows |
| --- | --- |
| `as-built`, `as-built-open-only` | The refusal at the open, with writes and without. |
| `as-built-setfl` | `F_SETFL` answers `EBADF`. |

An assumption about code that exists, removed:

| Configuration | Assumption |
| --- | --- |
| `stat-then-write` | No other call is admitted between the size read and the write. |
| `no-one-run` | The run's store has one writer. |
| `exit-keeps-interval` | The exit lets the next call in. |

One rule of the design, changed:

| Configuration | Change |
| --- | --- |
| `size-from-open`, `at-position` | The size is kept from the open, or the offset is used. |
| `position-adds` | The offset grows by the count and does not become the end. |
| `flag-per-descriptor` | The append flag is not shared. |
| `pwrite-at-end`, `zero-moves` | `pwrite` goes to the end; an empty write moves the offset. |
| `short-answer` | A large write answers after its first piece. |
| `stop-says-whole` | A write that stopped between pieces answers its full count. |
| `next-run-resends` | The next run writes a stopped call again. |

The provider has two rules for a lost reply: the write keeps its offset, and it is
sent again only over an unchanged file. `lost-offset-only` and `lost-look-only` each
remove one and still pass, so with one writer either rule alone is enough. The model
does not show that both are needed.

Two other designs, not used:

| Configuration | Result |
| --- | --- |
| `compare-then-write` | Another call is admitted, and the storage write checks the size. Nothing is lost, but the run ends without need. |
| `end-chosen-by-store` | The store picks the end and has neither rule for a lost reply. The record is there twice. |

## Not in the model

- A plain write above one storage transfer. Umbra answers it short; the native call
  writes it whole. Every write above 1 MiB in the model is an append.
- A program outside Umbra that changes the store's files directly. NFSv4.0 has no
  write that lands at the end, and the server may run another client's request between
  two operations of one compound. This limit holds for every routed write.
- Two runs of one store at the same time.
- A program's buffer that cannot be read to its end, and all error orders.
- The numbers of descriptors, `fsync` and file times.
- `F_GETFL` bits other than `O_APPEND`.
- Copy-up, times, modes and the file's removal.

`Settled` says that an answer or the end comes at last, not when. It assumes weak
fairness of `Next`: something that can happen does happen.
