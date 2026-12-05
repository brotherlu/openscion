# graftwood-server

The Graftwood server: the authoritative tier. In the full design it owns the
changeset log, the refs, and the derived-data indexes, and it is the only
component that creates changesets or moves refs (see
[`docs/specs/graftwood-architecture.md`](../../docs/specs/graftwood-architecture.md)).

It serves the object, changeset, and ref operations, and the history,
snapshot, and diff queries, and rebase, revert, and land. By default the
repository is in memory and a restart starts from an empty one; with
`--data-dir` it is kept on disk and survives a restart or a crash.

```sh
cargo run -p graftwood-server                       # in memory, on 127.0.0.1:7878
cargo run -p graftwood-server -- --listen 0.0.0.0:7878
GRAFTWOOD_LISTEN=127.0.0.1:9000 cargo run -p graftwood-server
cargo run -p graftwood-server -- --data-dir /var/lib/graftwood   # durable
GRAFTWOOD_DATA_DIR=/var/lib/graftwood cargo run -p graftwood-server
```

## Keeping the repository on disk

`--data-dir PATH` (or `GRAFTWOOD_DATA_DIR`) keeps the repository in a data
directory (see [`graftwood-store`](../graftwood-store/README.md) for its
layout and what a crash can leave). The server creates the directory if it is
missing or empty, and refuses one it did not create, leaving it untouched. It
opens the directory, replays and checks the log, and only then listens, so a
directory that cannot be opened stops the server before it serves anything,
with the reason on standard error and a non-zero exit. Only one server can hold
a directory at a time; a second exits naming the lock.

The first line of output is still `graftwood-server listening on http://…`, so
scripts that read the address from it keep working. The second says whether the
server is durable: `data directory PATH`, or `in memory, a restart starts
empty`.

Every write that was acknowledged is on disk when the response is sent, so the
server can be stopped by SIGTERM, or killed outright, and a restart serves the
same refs, history, and files. If a write to the store fails (a full disk, an
I/O error) the request answers `500 StorageError` and the repository refuses
every later write, answering `500 StorageError` that names the first failure,
while reads and the health check keep working; restarting re-establishes what
is on disk.

| Method | Path | Response |
| --- | --- | --- |
| `GET` | `/healthz` | `ok` while the process is serving |
| `GET` | `/v1/version` | `{ "server_version": "…", "protocol_version": [major, minor] }` |
| `POST` | `/v1/blobs` | upload blob frames (`id ‖ u64 len ‖ bytes`); answers `{ "ids": [...] }` |
| `POST` | `/v1/objects` | `{ "ids": [...] }` in; tree and blob frames out, in request order; at most 4,096 ids and about 64 MiB out, else `400 LimitExceeded` (one id is always answered) |
| `POST` | `/v1/changesets` | `CreateChangeset` in; `{ "id", "lsn", "root_tree" }` out |
| `GET` | `/v1/changesets/{id}` | the changeset and its summary |
| `GET` | `/v1/refs/{name}` | `{ "name", "target", "version" }` |
| `POST` | `/v1/refs/{name}` | `{ "expected", "new" }` compare-and-swap; `409 RefConflict` if it lost |
| `GET` | `/v1/log?from=…[&until=…][&path=…][&limit=…]` | `{ "changesets": [ChangesetSummary], "next"? }`, newest first on the first-parent line |
| `GET` | `/v1/ancestry/is-ancestor?ancestor=…&descendant=…` | `{ "is_ancestor": bool }` |
| `GET` | `/v1/ancestry/merge-base?a=…&b=…` | `{ "merge_base": id }` |
| `POST` | `/v1/diff` | `DiffRequest` in; `{ "changes": [Change], "next"? }` out |
| `GET` | `/v1/changesets/{id}/stat/{*path}` | `{ "kind", "id" }` |
| `GET` | `/v1/changesets/{id}/tree[/{*path}][?recursive=true][&limit=…][&after=…]` | `{ "entries": [{ "path", "kind", "id" }], "next"? }` |
| `GET` | `/v1/changesets/{id}/files/{*path}` | the file's bytes, `application/octet-stream` |
| `POST` | `/v1/rebase` | `{ "changeset", "onto" }` in; `{ "id", "created" }` out |
| `POST` | `/v1/revert` | `{ "changeset", "onto", "author", "message" }` in; `{ "id", "created" }` out |
| `POST` | `/v1/land` | `{ "changeset", "ref", "max_attempts"? }` in; `{ "landed", "ref_version", "moved", "attempts" }` out |

Query-string arguments are named as the protocol request's fields, and paths
in the URL are percent-encoded. Paged answers carry `next` while more remain:
pass it back as `from` to `/v1/log` and as `after` to the tree and diff
routes. Reads run under a shared read lock, side by side. Rebase and revert
plan under the read lock and take the write lock only to append. Land runs
whole, planning included, as one write under the write lock, after every
landing queued ahead of it, so it sees the tip they left and never loses a race
on one server.

Failures answer with `{ "code", "message" }`: `404 NotFound` (an unknown
changeset, ref, object, or path, or no common ancestor), `409 RefConflict` (a lost
swap, or a land that ran out of attempts), `409 MergeConflict` with the
conflicting `paths` in the body, `500 StorageError` when the store fails (see
above), `500 CorruptObject` when a stored object no longer hashes to its id, or
`400` for anything the caller sent wrong, including `LimitExceeded` and
`NotOnFirstParentLine`. Uploaded blobs are re-hashed and a batch with one that
does not match its id is rejected whole with `400 CorruptObject`, storing none
of it.
The server shuts down gracefully on Ctrl-C or SIGTERM: it stops accepting
connections and finishes in-flight requests before exiting.
