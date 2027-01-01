# Routed file mappings

Current state: a checked model of how Umbra serves `mmap`, `msync` and the first
change of a routed file.
Scope: one file of three cells (two on one page), three processes, one run.

## Native rules and where each comes from

| Rule in the model | Source |
| --- | --- |
| A shared mapping is the file, both ways | check program: `second-map`, `two-same-page` |
| A private mapping is the file at one moment of the call | `write-then-private-map`; 64 pages changed on either side of the map, acknowledged, from cached and uncached pages; on a second volume from cached pages only |
| Private stores never reach the file | `private-write-final` |
| Bytes of one page can have different writers | `same-page-store-first`, `same-page-write-first` |
| `mprotect` adds write access to a shared mapping only if the descriptor could write | `raise-shared`, `none-raise-shared`, `none-raise-ro` |
| `mprotect` always can on a private mapping | `mprotect-raise-private-ro` |
| Stores reach the file without a sync, after unmap and exit | `raise-unmap-exit`, `store-unmap-exit` |
| A fork copies the memory map | `fork-outlives`, `fork-private` |
| A private mapping is one moment also while another program stores through a mapping; a clone is not | 60 single copies each: clone mixed 60, private mapping 0, clone corrected from it 0 |
| Bytes are stable when `msync` or `fsync` returns | `man 2 msync` (MS_SYNC: synchronous writes), `man 2 fsync`, docs/design/syscall-matrix.md:75; not a reading: a new open shows visible bytes, not stable ones |
| A hold ends with the process that took it | a mover ended while holding six programs: all six went on |
| A held program ended by signal 9 runs nothing more | 16 failed moves, six programs each |
| A range without access faults, and a replaced one shows the new file | mover ended after each of 24 steps, programs run on: two files in 0; replaced one by one: 7 |

Names in this table are cases of the check program used for the design, which is not in the
tree, and `same-page-*` also of `umbra-userspace-mapping.c`. The `routed_mapping_*` tests check
most of these rules natively before each routed run.

## Umbra

`H` host file, `S` store, `D` its flushed state, `V` the view, `B` the bytes
known to be in the store, `log` the intent of a first copy and the list of open
mapped stores. A sync has no entry of its own. One call is served at
a time. Stores, `munmap`, `mprotect` and the program's own `mmap` on a lent file
are not calls Umbra sees. Another program changes the host file without any sign.

A private mapping of an unchanged file is made from the host file, and the program reports it.
If the run has changed the file since the loan, the bytes can be from outside, so the program
drops that mapping and maps the run's file before its call returns (`PrivateReport`).
`outside-private-writes` holds with this rule, and `private-unchecked` fails without it.

`expectations.tsv` lists every configuration and its result. `view-*`, `stops-*`, `outside-*`
and `sends-all`: the design holds, except `view-fails-and-goes-on`, where a run goes on after
its view could not follow a write. `as-built-*`: one refusal text each, and the
mixed snapshot. `too-long*`: the
move is refused before any hold, and holds. `with-X` is configuration X with its safeguard
back, and holds. Of the rest, those that hold are `refused-change`, `releases-before-ending`
and `managed-*` except `managed-misses-send`; every other one removes a safeguard and names
the property that breaks. `managed-*` and `with-managed-misses-send` end the run through
prepare and commit, the others through one call. `no-block*`
replaces ranges one by one. `lost-store` has no other writer, so the run reaches its end and only the
store is short.

## Limits

`Finishes` assumes weak fairness and gives no time bound. Left out: file length,
exec, several files or names, short writes, the provider's own
replay. Executable tests cover these. `sites.json` names the function that does
each step; the checker proves the names exist, not what the functions do.

Each program has two ranges of the file. `no-block-fails` and `no-seal-fails` remove a
safeguard and also release programs before they end.
`releases-before-ending` holds: once ranges are blocked first, the order of ending
and releasing no longer matters.
