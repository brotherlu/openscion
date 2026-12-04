# graftwood-server

The Graftwood server: the authoritative tier. In the full design it owns the
changeset log, the refs, and the derived-data indexes, and it is the only
component that creates changesets or moves refs (see
[`docs/specs/graftwood-architecture.md`](../../docs/specs/graftwood-architecture.md)).

It serves the object, changeset, and ref operations, and the history,
snapshot, and diff queries, and rebase, revert, and land, over an in-memory
repository. A restart starts
from an empty repository.

```sh
cargo run -p graftwood-server                       # listens on 127.0.0.1:7878
cargo run -p graftwood-server -- --listen 0.0.0.0:7878
GRAFTWOOD_LISTEN=127.0.0.1:9000 cargo run -p graftwood-server
```

| Method | Path | Response |
| --- | --- | --- |
| `GET` | `/healthz` | `ok` while the process is serving |
| `GET` | `/v1/version` | `{ "server_version": "…", "protocol_version": [major, minor] }` |
| `POST` | `/v1/blobs` | upload blob frames (`id ‖ u64 len ‖ bytes`); answers `{ "ids": [...] }` |
| `POST` | `/v1/objects` | `{ "ids": [...] }` in; tree and blob frames out, in request order |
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
plan under the read lock and take the write lock only to append; land retries
after every lost race, taking the write lock only for one append and one ref
swap per attempt.

Failures answer with `{ "code", "message" }`: `404 NotFound` (an unknown
changeset, ref, object, or path, or no common ancestor), `409 RefConflict` (a lost
swap, or a land that ran out of attempts), `409 MergeConflict` with the
conflicting `paths` in the body, or `400` for anything the caller sent wrong, including `LimitExceeded` and
`NotOnFirstParentLine`. Uploaded blobs are re-hashed and
rejected with `CorruptObject` if an id does not match.
The server shuts down gracefully on Ctrl-C or SIGTERM: it stops accepting
connections and finishes in-flight requests before exiting.
