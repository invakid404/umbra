# Runtime providers

Build installed executables with `cargo build --workspace --bins`. Each of the nine
implementation packages supplies a `provider.json` installation template. Copy the
selected descriptors into a JSON registry keyed by contract role, set each executable
to an explicit absolute path, and configure opaque options. No PATH scan or Rust backend
import is used by the CLI. IDs are open strings; roles name the five contracts.

For example, create a registry for the local development storage provider:

```python
import json
from pathlib import Path
root = Path.cwd()
descriptor = json.loads((root / "crates/umbra-storage-local/provider.json").read_text())
descriptor["executable"] = list(bytes(root / "target/debug/umbra-storage-local"))
# Options are bytes containing provider-specific JSON, opaque to the CLI.
descriptor["options"] = list(json.dumps(list(b"/tmp/umbra-local-dev")).encode())
Path("/tmp/umbra-providers.json").write_text(json.dumps({
    "timeout_ms": 5000, "providers": {"storage": descriptor}
}))
```

Run `target/debug/umbra providers --registry /tmp/umbra-providers.json --role storage`.
The command uses the real contract proxy and handshake, then closes the provider.
It starts no tracee or run; constructing local storage creates its configured directory.
Without `--role`, the same command calls supervisor assembly and requires platform
and agent descriptors. Standard overlay assembly also requires storage and journal;
a configured namespace provider replaces that branch and owns those connections.
Alternative namespace providers can decode the core
`NamespaceConnections` DTO from their options, connect its storage/journal descriptors
through the contracts re-exported by overlay, and inject their own engine. This avoids
opening duplicate role sessions in CLI assembly.

Storage-nfs-userspace speaks NFSv4.0/TCP/AUTH_SYS from user space, so it needs no mount.
It opens and creates runs, resolves paths, stats, enumerates, reads, writes, creates,
renames, removes and sets metadata, and acquires product admission (one-session-one-Umbra)
before it publishes a run binding. Rename is replacing only: NFSv4.0 has no atomic
no-replace rename, so `RenameMode::NoReplace` is refused with `UnsupportedCapability`
rather than emulated with a check-then-rename. An open run advertises
`fencing: ReadOnly` and its qualified durability:
`Remote` only when the transport declares a remote-server boundary and the run's
WRITE/COMMIT probe succeeds, otherwise `Local`. `flush` issues a receipt at that
same level over already-committed writes; no termination verifier is qualified.
`require_strict_remote_persistence`, a stronger promise than that barrier,
is still refused. It exposes opaque handles and no physical path. `umbra run` selects it through
the experimental userspace-routing capability with the interposing macOS platform;
the host-side journal must be retained under `--state-dir` for resume. This path
qualifies individual operations and refusals, not arbitrary application support:
the fresh and seeded rank-14 SQLx WAL cases fail at connect with SQLite 3850
(disk I/O error). Neither store has a lock directory at the observation point
or after teardown. The live transport is behind the off-by-default `transport-raw`
feature; a default build binds none. See its
[README](../crates/umbra-storage-nfs-userspace/README.md).

Storage-local and storage-nfs options encode a physical-root BytePath as JSON byte arrays.
Storage-tar options encode an absolute archive filename BytePath in the same format.
Its parent directory must exist; no mount, service, or environment variables are needed.

| Storage provider | Options (JSON BytePath) | Persistence |
| --- | --- | --- |
| `local` | Local directory | Local filesystem |
| `nfs` | Existing NFSv4 mount root | Client fsync; remote durability unqualified |
| `nfs-userspace` | JSON `NfsUserspaceConfig` (server host/port, server-relative export and run parent, anchors, deadline) | Matched-verifier `COMMIT` or recovery `COMMIT` followed by matching readback; `flush` issues a receipt at the run's qualified `Remote` or `Local` durability over already-committed writes (no claim about hardware, `fsync` policy, media, fencing, or persistence after power loss) |
| `tar` | Absolute tar archive filename | Indexed run with persistent staging; flush publishes a locally fsynced tar. Retry budget allows ~3 MiB cumulative written bytes per archive for three-digit byte values (capacity varies with payload/metadata); not reclaimed by flush or reopen. |

For tar, use `crates/umbra-storage-tar/provider.json` and the
`target/debug/umbra-storage-tar` executable in the registration example above, and
encode an archive filename such as `/tmp/umbra-run.tar` as options. See the
[tar provider README](../crates/umbra-storage-tar/README.md) for its format and limits.

Codex options encode `CodexConfig`; the template's `UNQUALIFIED` version is a placeholder
requiring replacement and qualification before runtime use. Claude, file journal and
the Linux platform stub require empty options. The macOS provider accepts JSON
`Options { debugserver, twin_cache, timeout_ms }`, or empty options for defaults;
`timeout_ms` is an optional platform lifetime, disabled when omitted or null.
Explicit values 1..=3,600,000 ms opt in; they are separate from registry RPC bounds.
The executable monitors authenticated supervisor exit and socket EOF, with no
inactivity detector. See the [macOS provider](../crates/umbra-platform-macos/README.md#session-lifetime-and-supervisor-loss)
for awake-time operation budgets, resume and cleanup limits.

This provider option differs from the registry's top-level `timeout_ms`, whose
5,000 ms default bounds each provider request. Large executable preparation
can exceed that request budget; choose an explicit value based on measured
launch time while preserving the writer-lease and renewal constraints.
For Codex-sized programs, use an explicit 29,999 ms with local storage, or
14,999 ms with userspace NFSv4 when its writer renewal interval is 30,000 ms.
The latter must stay strictly below 15,000 ms to pass the renewal guard.
On macOS 27.2.1, individual Codex 0.174.0 version runs returned their launch
handles in 6,437.2 ms locally and 6,566.6 ms over userspace NFSv4, with protocol
logging off; both exited 0. These observations guide the starting budgets,
not a worst-case guarantee. Measure on the target host; no default or lease
changes are needed.

A passthrough call blocked while sibling threads are held, such as a pipe read
whose only writer is a frozen sibling, waits until it returns, supervising umbra
goes away (including when the user stops umbra), or an opt-in lifetime expires;
there is no default bound for this known residual ([#242](https://github.com/invakid404/umbra/issues/242)).

The macOS provider implements experimental arm64 tracing and advertises `darwin-arm64-abi-v1`.
Descriptor capabilities are required open
capability names, verified against the provider handshake. Stubs advertise no runtime
support. An empty capability requirement permits connection testing, never authorization
to run a tracee. The supervisor runs and reopens qualified routed workloads; unqualified operations remain refused.

Each role's `provider` module owns Request/Response types, a generic `serve_provider`
harness and a proxy (`connect` returns paired platform proxies). A new backend package
implements its existing contract, calls that harness from main, and installs a descriptor.
No established trait, CLI branch, backend dependency or feature must be edited.
Common registration and framing are implemented in `umbra-core::provider`, independent
of role implementations. Implementation packages normally depend only on core
and their own contract. The macOS provider also uses `umbra-isolation` for
managed resource admission and cancellation.

The transport uses a Unix socket in a private temporary directory, a version/identity/
role/capability handshake, monotonically increasing request IDs, owned JSON DTOs and
big-endian four-byte length prefixes. Frames are capped at 32 MiB before allocation;
individual storage writes and trace-memory transfers are capped at 1 MiB. The frame
limit includes JSON's byte-array expansion and transport envelope overhead. Only one
ordinary request is outstanding per connection, providing backpressure. Configured I/O
deadlines are bounded to 1–60000 ms; malformed, disconnected or timed-out connections
are invalidated. This per-request deadline is authoritative: storage backends size
their own probe and layout bounds to fit inside it. Transport or protocol failure
invalidates the connection; a well-formed operation error leaves it open. Dropping
an ordinary owning client kills and collects its provider. Managed platform ownership
instead notifies the separate cleanup owner, which retains the provider process
through bounded cleanup and actual parent collection. No failed ordinary call is
retried automatically or redirected to host writes.
Private IPC descriptors use Rust's non-inheritable Unix descriptors. Provider processes
are trusted components, not tracees; future launch implementations must still sanitize
all inherited resources and independently enforce controller/provider-death behavior.

Platform decode supports at most 256 memory callbacks per request. No client borrow or
connection lock is held while TraceMemory runs. A callback may issue nested read-only
control requests on the paired proxy; the server services them while awaiting the
callback result. Mutating nested requests are rejected. Journal replay uses an exclusive
session cursor and one bounded record per page, propagates streaming errors and releases
the cursor on early iterator drop. Records never accumulate unboundedly in the proxy.

CI checks Rust targets and doctests on Linux and macOS. These checks do not qualify
production tracing coverage, kernel enforcement, remote NFS durability or vendor
agent behavior. The Rust macOS tracer and NFS/local storage are implemented;
the Linux tracer remains a stub. The file journal supports the routed lifecycle;
agent workflow qualification remains separate. Environment-gated
fixture and mounted-NFS tests require explicit executed verdicts for qualification.

The common transport is version 4. Installation descriptors must set
`protocol_version` to 4; an older peer is refused during handshake rather than at
decoding a message it does not know. Version 2 added the required sandbox launch
policy and the rewrite messages; version 3 added the platform's `IoBuffer`
request and the `interpose` and `descriptor_limit` fields of the launch policy,
both of which a version-2 provider would deserialize as absent -- launching a
tracee that is neither interposed nor descriptor-fenced, which is exactly the
silently-wrong start the version exists to prevent.

Version 4 carries request and callback payloads and successful replies as JSON
strings for UTF-8 bytes without C0 controls. Other bytes use arrays of numbers.
Errors retain their structured fields. Upgrade both peers and their descriptors
together. The 32 MiB limit applies to encoded frames, so more data can fit;
the inner message and storage limits still apply. The change does not alter
journal records or the format of an existing run.

Platform clients require `bounded-event-poll-v1` and
`platform.shutdown-ledger.v1` before Launch. `PollEvent`
requests bound the wait to at most 100ms and a quarter of the registry deadline;
Idle lets the supervisor renew the writer before re-issuing. Legacy
NextEvent/Event messages remain unchanged. The macOS
session watchdog is an independent opt-in absolute limit, and its 1ms debugger-read
floor means tiny registry timeouts can still fail closed.

`BeginShutdown` freezes all resource reservations. Correlated `PollShutdown`
requests receive Pending while the original owner destroys the platform, or
Final after destruction completes. Polling preserves the existing owner cleanup
envelope; it does not renew it. Accepted, an ordinary Terminate response, and EOF
are not closure proof. The client validates every final obligation. In the
managed path, the cleanup owner collects the provider and sends the collection
evidence; an RPC disconnect alone cannot authorize completion. The supervisor
requires both closure and collection before recording durable completion.
Older providers lacking the shutdown capability are refused before launch;
the shutdown capability does not change the journal format.

## Root launch streams

Provider processes keep null stdin/stdout and inherited diagnostic stderr.
The platform alone negotiates `launch-stdio-v1`: a typed `AdoptStdio` request
transfers three owned descriptors over its private Unix connection. The response
acknowledges ownership. Storage, journal and debugserver receive no launch
copies. Transfer errors invalidate the connection and release owned copies.

The macOS platform duplicates those descriptions into root slots 0/1/2 with
explicit spawn actions and closes its copies after spawn. CLOEXEC_DEFAULT fences
all other provider handles. Fork and exec inherit the resulting standard
streams normally. Endpoints are validated by descriptor metadata, with a
no-follow `/dev/null` reference for device identity; this grants no permission
to reopen host paths. The CLI releases stdin/stdout after adoption, while
embedding callers retain their originals. No endpoint metadata or bytes are
persisted in run state.
