# Graftwood API

- **Status:** Draft
- **Owner:** Maintainers
- **Parent spec:** [`graftwood-architecture.md`](graftwood-architecture.md)
- **Data model:** [`graftwood-data-model.md`](graftwood-data-model.md)

This spec defines the operations every Graftwood component exposes, their
inputs, outputs, and errors, the object fetch protocol, and server-side rebase
and landing. It is transport-independent: the payload types live in
`crates/graftwood-proto`, and the in-process engine, the daemon, the cache, and
the server all speak them.

## Problem

CI jobs, bisect and revert pipelines, review tools, and agents mostly need
answers — what changed, where did this line come from, is this an ancestor of
that — not a working copy. And clients that do need files should fetch exactly
the files they read. Both require the server to own the computation and expose
it as a stable API.

## Goals

- One operation per question a tool asks, answered without a checkout.
- An object fetch that names only what the client wants, so every response is
  cacheable by id at every tier.
- Writes that never take a global lock: create changesets freely, rebase on the
  server, and land with a compare-and-swap retry loop.

## Non-goals

- A transport. The wire framing is an open question in the architecture spec.
- Authentication. The API receives an authenticated principal from its
  transport; how that principal is established is out of scope here.
- Line-level operations (blame, three-way content merge) in the first phases.

## Conventions

- Every operation takes one request struct and returns one response struct, so
  fields can be added compatibly. Request and response types are
  `#[non_exhaustive]` serde types in the protocol crate.
- Ids travel as 64-character lowercase hex strings, paths as strings, bytes as
  standard padded base64 (RFC 4648) strings.
- Adding an optional field or a new operation is compatible and bumps the minor
  protocol version. Removing or renaming a field or operation, or changing a
  type, is breaking and bumps the major version.
- `PROTOCOL_VERSION` is a `(major, minor)` pair. A client binds to a server when
  the majors match and the server's minor is at least the client's.
- Errors are a closed, typed set (see [Errors](#errors)). An error never carries
  file contents.

## Operations

Operations fall into two groups. **Object operations** read immutable data and
are answered identically by every tier; lower tiers serve them from cache.
**Repository operations** read or write mutable state and are always forwarded
to the server.

### Object operations

| Operation | Request | Response |
| --- | --- | --- |
| `GetObjects` | `ids: [ObjectId]` | `objects: [{ id, kind, data }]`, `missing: [ObjectId]` |
| `HasObjects` | `ids: [ObjectId]` | `missing: [ObjectId]` |
| `PutBlobs` | `blobs: [bytes]` | `ids: [ObjectId]` in request order |

- `GetObjects` returns every id it can and lists the rest in `missing`; a
  missing object is not an error, because a lower tier must be able to forward
  exactly the misses. Every answer is bounded, because it is built whole: at
  most 4,096 ids (`MAX_FETCH_OBJECTS`) and about 64 MiB of response
  (`MAX_FETCH_BYTES`). A request past either bound is refused with
  `LimitExceeded`, except a request for one object, which is always answered
  however large it is. The client splits a refused request in two and asks
  again until each part is answered, so the bound costs round trips, never
  objects. An id named twice is answered, and counted, twice. (An earlier
  draft deferred ids within the response; refusing keeps the response format
  unchanged.)
- `PutBlobs` is idempotent: uploading content that already exists returns its
  id and stores nothing. Clients call `HasObjects` first to skip uploading what
  the server already holds. Writes always go to the server; a lower tier
  forwards them.
- `PutBlobs` accepts blobs only. Trees are derived by the server and changesets
  are created through `CreateChangeset`.

### Writing changesets

| Operation | Request | Response |
| --- | --- | --- |
| `CreateChangeset` | `parents`, `changes`, `author`, `message`, `metadata` | `{ id, lsn, root_tree, created_at }` |
| `GetChangesets` | `ids: [ChangesetId]` | `changesets: [Changeset]`, `missing` |

`CreateChangeset` validates the request against the rules in the data-model
spec, assigns `created_at`, appends the changeset to the log, derives its eager
data, and returns once all of that is durable. It never touches a ref: a
changeset that no ref points at is still a first-class, fetchable, rebasable
changeset. That is how work in progress is represented.

### Refs

| Operation | Request | Response |
| --- | --- | --- |
| `ResolveRef` | `name` | `{ target, version }` or `NotFound` |
| `ListRefs` | `prefix?` | `refs: [{ name, target, version }]` |
| `UpdateRef` | `name`, `expected: Option<ChangesetId>`, `new: ChangesetId` | `{ version }` or `RefConflict { actual }` |

`expected: None` means the ref must not exist yet. Deleting refs is not part of
the first phases.

### Reading snapshots

| Operation | Request | Response |
| --- | --- | --- |
| `Stat` | `changeset`, `path` | `{ kind, id }` or `NotFound` |
| `ListTree` | `changeset`, `path?`, `recursive: bool`, `limit?`, `after?` | `entries: [{ path, kind, id }]`, `next?` |
| `ReadFile` | `changeset`, `path` | the blob's bytes, or `NotFound` |

These resolve a path against a changeset's root tree on the server, so a tool
can read a handful of files without fetching trees. `ListTree` is paginated and
lists entries in path order; `after` is the last path of the previous page and
`next` is the path to pass as `after` for the following one. Recursive listings
are capped per page so a request for the root cannot ask the server to
materialize the repository. `ReadFile` returns raw bytes, not JSON, so large
files need no encoding; a caller that needs the entry's kind asks `Stat`.

- A non-recursive `ListTree` returns the directory's children, subdirectories
  included. A recursive one returns every file, executable, and symlink beneath
  it, and no directories: they are implied by the paths. Listing directories
  too would break path order, because a directory `foo` and its children sort
  on either side of a sibling such as `foo.rs`.
- A path that does not exist, or that names the wrong kind of entry, is
  `NotFound`: `ListTree` of a file, `ReadFile` of a directory, and any path
  that passes through a file.
- `ReadFile` of a symlink returns the blob that holds the link's target.

### History and ancestry

| Operation | Request | Response |
| --- | --- | --- |
| `Log` | `from`, `until?`, `path?`, `limit?` | `changesets: [ChangesetSummary]`, `next?` |
| `IsAncestor` | `ancestor`, `descendant` | `{ is_ancestor: bool }` |
| `MergeBase` | `a`, `b` | `{ merge_base: ChangesetId }` or `NotFound` (no common ancestor) |
| `Diff` | `from`, `to`, `paths?: [prefix]`, `limit?`, `after?` | `changes: [Change]`, `next?` |

A `ChangesetSummary` is `{ id, lsn, generation, author, message, created_at }`:
enough to render a history without fetching each changeset.

- `Log` walks the first-parent line from `from` back to (but excluding)
  `until`, newest first. With `path`, it uses path history and returns only the
  changesets that changed that path. A range plus `IsAncestor` is what an
  automated bisect needs. `next` is the changeset id to pass as `from` to
  continue where the page ended. If `until` is not on `from`'s first-parent
  line, `Log` fails with `NotOnFirstParentLine` instead of walking to the root.
  - A changeset changed `path` when one of its changes is at `path` or beneath
    it, by whole components, so a directory's `Log` holds every changeset that
    changed a file inside it. Only changes relative to the first parent count:
    a merge changes what it brings in from its other parents in no path.
  - With `path`, a page ends as soon as it is full, and `next` is the first
    parent of its last changeset. The page after may be empty: learning
    whether any older changeset changed the path could mean walking to the
    root, and a page costs the distance to the changes it returns, not the
    length of history.
- `IsAncestor` considers all parents; generation numbers prune the search.
- `MergeBase` returns the common ancestor with the highest generation, breaking
  ties by the lowest LSN. When a criss-cross merge leaves several best common
  ancestors, that is a deterministic choice, not the only valid one.
- `Diff` returns the file-level changes that turn `from`'s snapshot into `to`'s,
  as `Upsert` and `Delete` changes in path order, restricted to the given path
  prefixes. It compares any two changesets' snapshots; the two need not be
  related by ancestry, and subtrees with equal ids on both sides are skipped.
  `after` is the last path of the previous page, and `next` is the path to pass
  as `after` for the following one. `Diff` against `MergeBase(head, main)` is
  how CI selects targets without a checkout.
  - A prefix matches the path it names and every path beneath it, by whole
    components: `src` matches `src` and `src/lib.rs`, not `src2/lib.rs`.
  - A file replaced by a directory, or the reverse, is a `Delete` of the file
    and an `Upsert` for each file in the directory. A change of kind alone, such
    as a file becoming executable, is an `Upsert`.
  - Applied as a changeset on top of `from`, the changes reproduce `to`'s
    snapshot exactly.

### Paging and limits

Every operation that returns a list takes an optional `limit` and returns a
`next` cursor when more remain. An absent `limit` means the default; a `limit`
of zero or above the maximum fails with `LimitExceeded`.

| Operation | Default `limit` | Maximum |
| --- | --- | --- |
| `Log` | 1,000 | 10,000 |
| `ListTree` | 1,000 | 10,000 |
| `Diff` | 10,000 | 100,000 |

### Rebase, revert, and landing

| Operation | Request | Response |
| --- | --- | --- |
| `Rebase` | `changeset`, `onto` | `{ id, created }` or `MergeConflict { paths }` |
| `Revert` | `changeset`, `onto`, `author`, `message` | `{ id, created }` or `MergeConflict { paths }` |
| `Land` | `changeset`, `ref`, `max_attempts?` | `{ landed, ref_version, moved, attempts }` |

**Rebase** replays a changeset's changes onto another changeset, with
file-level conflict detection, at a cost that tracks the number of changes.
**Revert** rebases a changeset's inverse. **Land** moves a ref to include a
changeset with a compare-and-swap retry loop, rebasing onto the new tip after
each lost race, so landing never blocks other writers. A conflict fails the
whole operation, lists every conflicting path, and creates nothing.
Semantic breakage that file-level rebase cannot see is caught by post-merge and
pre-deploy testing, by design.

The exact rules — what conflicts, what is created and with which parents and
metadata, the retry loop, and the lock scope — are in
[`graftwood-rebase-landing.md`](graftwood-rebase-landing.md).

## Fetch protocol

Git negotiation tells the server what the client already has. Graftwood asks
the client to name only what it wants:

1. Resolve the target (`ResolveRef`, or a changeset id the caller already
   holds) and read its `root_tree` (`GetChangesets`).
2. Look the root tree up in the local store; request it with `GetObjects` if
   missing.
3. For each entry under the paths the checkout includes, collect the subtree ids
   the local store lacks and request them in batches. Repeat level by level.
4. Collect the blob ids under the included paths that the local store lacks and
   request them in batches.
5. Verify every received object against its id before storing it.

Every request is for immutable objects, so any tier's cache can answer it and
any interrupted fetch resumes by asking for what is still missing. A sparse
checkout is the same procedure with a narrower path set; nothing about the
protocol changes. Updating a checkout from one changeset to another is a
`Diff` followed by fetching the blobs it names.

## Access control

- **Write.** The server holds a list of rules mapping path prefixes to the
  principals allowed to change them. `CreateChangeset`, `Rebase`, `Revert`, and
  `Land` fail with `PermissionDenied { path }` when any changed path is
  disallowed for the caller. `UpdateRef` is restricted per ref name.
- **Read.** Path-addressed reads (`Stat`, `ListTree`, `ReadFile`, `Diff`, `Log`
  with a path) filter or reject restricted paths. Content-addressed reads cannot
  be restricted by path, because the same blob may appear under several paths;
  read restriction for `GetObjects` is an open question.

### Daemon operations

A node daemon serves every route above, and three of its own. A server does not
serve them and answers `NotFound`. Their rules, and what the journal promises,
are in [`graftwood-client-daemon.md`](graftwood-client-daemon.md).

| Operation | Route | Request | Response |
| --- | --- | --- | --- |
| `DaemonInfo` | `GET /v1/daemon` | none | `{ upstream, instance }` |
| `Watch` | `POST /v1/daemon/watch` | `root` | `{ token }` |
| `Changes` | `POST /v1/daemon/changes` | `root`, `since` | `{ paths, dirs, token }` or `{ rescan, token }` |

A `token` is `{ instance, root, sequence }`. `rescan` is one of
`other_instance`, `unregistered`, `overflow`, `platform_rescan`, `watch_limit`,
`journal_bound`, `unconfirmed`. They arrived with protocol version 1.3.

`Watch` of a root that is not an absolute path to a directory answers `400` with
code `InvalidPath`; one the platform cannot watch for another reason answers
`500` with code `WatchFailed`. Reaching the platform's limit on watches is not
an error: the root is registered and every `Changes` for it answers
`watch_limit`.

## Errors

| Error | When |
| --- | --- |
| `NotFound { what }` | a named changeset, ref, or path does not exist |
| `InvalidPath { path, reason }` | a path breaks the path rules |
| `InvalidChange { path, rule }` | a changeset request breaks a validity rule |
| `UnknownParent { id }` | a parent is not in the log |
| `RefConflict { name, current }` | a compare-and-swap or `Land` lost the race |
| `MergeConflict { paths }` | a rebase, revert, or land found conflicting paths; the error body lists them |
| `PermissionDenied { path }` | the caller may not change or read a path |
| `LimitExceeded { limit }` | a batch, blob, page, or change-count limit was exceeded |
| `NotOnFirstParentLine { until }` | `Log`'s `until` is not on `from`'s first-parent line |
| `CorruptObject { id }` | stored or received bytes do not hash to their id |
| `StorageError { operation }` | a store failed to read or write; after a failed write the repository refuses writes until it is restarted |
| `CorruptStore { reason }` | opening a data directory found the log or the refs inconsistent; a startup failure, never a response |
| `Unavailable` | a tier is shedding load or its upstream is unreachable; retry with backoff |
| `IncompatibleProtocol { server }` | the client and server protocol versions do not bind |

Phases 1 to 4 implement every error but three. A parent that is not in the log
is reported as `NotFound`, which the engine treats as one case with every other
missing id. `PermissionDenied` waits for access control, and `Unavailable` for
the network tiers. `IncompatibleProtocol` is raised by the client, from the
bind rule, and never travels as a server error body. On the wire an error body
carries `code` and `message`, plus `paths` for a `MergeConflict`.

## Invariants

- Object operations return the same result at every tier for the same ids.
- No operation other than `UpdateRef` and `Land` moves a ref, and each moves at
  most one.
- No operation takes a lock that spans more than one ref or blocks other
  writers.
- `Rebase` and `Revert` either create exactly one changeset or create nothing.
- Every response is bounded in size by a documented limit.

## Acceptance criteria

Phase 1 is complete when, against the in-process engine with in-memory stores:

- `PutBlobs` → `CreateChangeset` → `UpdateRef` → `ResolveRef` →
  `GetChangesets` → `GetObjects` round-trips a small repository, and a fetch of
  the root tree and its subtrees reproduces every uploaded file.
- `PutBlobs` of existing content stores nothing and returns the same id.
- Each error the phase-1 operations can return has a test that produces it.
- Every request and response type pins its serde form in a unit test.

Phases 2 and 3 add acceptance criteria for their operations in their own plans,
including: `Log` with a path returns exactly the changesets that touched it;
`MergeBase` and `IsAncestor` agree with a brute-force walk on randomized
histories; two concurrent `Land` calls on disjoint files both succeed with the
ref ending on a changeset that contains both; and concurrent lands on the same
file produce exactly one `MergeConflict`. Phase 3's are in
[`graftwood-rebase-landing.md`](graftwood-rebase-landing.md#acceptance-criteria).

## Open questions

- **Read ACLs on objects.** Restricting `GetObjects` needs either per-object
  ownership or a path-scoped capability issued by a path-addressed read.
- **Streaming large responses.** Whether `GetObjects` streams objects as they
  arrive, or returns whole batches, depends on the transport choice.
