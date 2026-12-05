# Graftwood persistence

- **Status:** Implemented (phase 4)
- **Owner:** Maintainers
- **Parent spec:** [`graftwood-architecture.md`](graftwood-architecture.md#storage-ports)
- **Data model:** [`graftwood-data-model.md`](graftwood-data-model.md)
- **Phase:** 4 of the [delivery phases](graftwood-architecture.md#delivery-phases)

This spec defines what it means for the server to survive a restart: the two
storage ports, the durable implementations behind them, the order in which a
write reaches disk, and what the server checks when it opens a data directory.
The data model and the API do not change; this spec is about where the bytes
live and which of them can be lost.

## Problem

Through phase 3 the server keeps everything in memory. A restart starts from an
empty repository, so the server is an authority only until the process ends.
Memory is also the wrong home for the bulk of the data: blobs and trees are
immutable, content-addressed, and read in pieces, which is exactly what a disk
serves well, while the log, the refs, and the derived indexes are small, hot,
and need transactions.

Durability is also where a source control system earns trust. The invariants in
the data model — a reader that sees a changeset can always fetch its snapshot;
a ref only points at a changeset in the log — are easy while everything lives
and dies together, and they are the first thing a crash breaks if writes reach
disk in the wrong order.

## Goals

- **A restart loses nothing that was acknowledged.** A write whose response was
  sent survives the process being killed and, if the disk honors `fsync`, the
  machine losing power.
- **A crash at any point leaves a consistent repository.** No changeset without
  its snapshot's objects, no ref to a missing changeset, no gap in the log.
  What a crash can leave behind is harmless: unreferenced objects, or a
  changeset that was created but never landed.
- **Objects are read from disk on demand.** Memory holds the log, the refs, and
  the derived indexes, not file contents.
- **One data directory, one flag.** `graftwood-server --data-dir PATH` makes the
  server durable. Without it, nothing changes: it stays in memory.
- **Callers do not change.** The API, the protocol, and `Repository`'s query
  and write methods keep their meaning. Only a few signatures that could not
  fail before now can (see [API changes](#api-changes-in-the-engine)).

## Non-goals

- **Garbage collection or repacking.** Unreferenced objects stay. The design
  principle is that no maintenance pass is needed; a store that is merely
  larger than strictly necessary is correct.
- **Compression.** The object file format reserves room for it; no phase-4 code
  compresses.
- **Demand-loaded log.** The whole log is held in memory, written through to
  the store. See [Open questions](#open-questions) for when that stops being
  acceptable.
- **Persisted derived data.** Generation numbers and skip lists are pure
  functions of the log, so they are recomputed when the server opens.
- **More than one writer.** One process opens a data directory at a time.
  Replication, sharding, and a distributed `MetadataStore` are not here.
- **Backup tooling, encryption, and online migration.**
- **Protocol changes.** No operation is added and `PROTOCOL_VERSION` stays as it
  is.

## Proposed behavior

### The ports

Both ports are synchronous traits in `graftwood-core`, with `Send + Sync`
bounds so one repository serves many readers. `Repository` stays a plain,
non-generic type that owns one of each behind a trait object, so no caller
needs a type parameter.

**`ObjectStore`** holds blobs and trees by id.

| Operation | Meaning |
| --- | --- |
| `put_all(objects)` | Store each `(id, kind, payload)` that is not already present. Idempotent. **Durable when it returns**, as a batch. |
| `get(id)` | The payload, or `NotFound`. Fails with `CorruptObject` if the stored bytes do not hash to `id`. |
| `contains(id)` | Whether the object is present. |

`put_all` takes a batch rather than one object because the cost of durability
is per `fsync`, and a batch lets an implementation pay it once per file but
together: an upload of thousands of blobs, or the trees one changeset writes.
A single `put` is a batch of one.

**`MetadataStore`** holds the changeset log and the refs.

| Operation | Meaning |
| --- | --- |
| `replay(each)` | Hand every log record, in LSN order, then every ref, to the caller. Called once, when a repository opens. |
| `append(record)` | Add a log record. Its LSN must be exactly one more than the last. **Durable when it returns.** |
| `swap_ref(name, expected, new)` | Move a ref by compare-and-swap, creating it when `expected` is `None`. Returns the new `RefValue` with its version incremented, or `RefConflict` with the current target. **Durable when it returns.** |

A **log record** is the changeset, its LSN, and its root tree id. Nothing
needs a transaction across records, which is what lets a later store shard.

The in-memory implementations stay in `graftwood-core`: `MemoryObjectStore`
and a new `MemoryMetadataStore`. A `Repository` built with `new()` or
`with_clock()` uses them, and behaves exactly as before.

### The durable implementations

They live in a new crate, `graftwood-store`, so that `graftwood-core` stays a
dependency-light library with no native code.

**`SegmentObjectStore`**, the store a new data directory gets, appends each
batch to the end of a segment file as one hashed frame and syncs once, so a
batch costs one flush however many objects it holds; an in-memory index from id
to location is rebuilt when it opens, a torn tail of the last segment (a bad
frame that no whole frame follows) is cut off, any other damaged frame fails the
open without changing the file, and every read re-hashes. The frame format is in the
[`graftwood-store` README](../../crates/graftwood-store/README.md). It replaced
one file per object as the default because a flush per file, shard directory, and
`objects/` made a durable import four times slower than git; as a segment batch
it is nine times faster.

**`FsObjectStore`** keeps one file per object under a data directory, and is the
layout of a directory whose `FORMAT` says `graftwood-store 1`:

```text
<dir>/objects/ab/cdef…    the object, named by its id: two hex characters of
                          directory, sixty-two of file
<dir>/objects/tmp/        in-flight writes
```

An object file is a two-byte header followed by the payload:

```text
u8  format   0 = raw payload; every other value is reserved
u8  kind     'b' blob · 't' tree
…   payload  exactly the bytes the id was computed over
```

The header carries the kind so a read can verify the file: the id is
`BLAKE3(kind ‖ 0x20 ‖ len ‖ 0x00 ‖ payload)`, which needs the kind. A reader
that meets an unknown format byte fails with `Malformed` rather than guess.
Because the format byte is not part of any id, compression can arrive later
without changing one.

`put_all` writes in three passes: every missing object to a file in `tmp/`, which
is closed again at once, so a batch of any size holds one descriptor and not one
per object; then, for each, `fsync` the file and `rename` it into place; and
finally `fsync` each directory it touched. The second and third passes run on up
to 16 threads at once, because a full flush costs about the same however many
are waiting on the drive. A file at its final name is therefore always
complete, and a crash leaves at most files in `tmp/`, which opening the store
removes. Every `get` re-hashes what it read; BLAKE3 costs far less than the
disk read.

**`SqliteMetadataStore`** keeps the log and the refs in one SQLite database,
`<dir>/metadata.sqlite3`:

```sql
CREATE TABLE log  (lsn INTEGER PRIMARY KEY,
                   id BLOB NOT NULL UNIQUE,
                   root_tree BLOB NOT NULL,
                   changeset BLOB NOT NULL);   -- the canonical encoding
CREATE TABLE refs (name TEXT PRIMARY KEY,
                   target BLOB NOT NULL,
                   version INTEGER NOT NULL);
-- PRAGMA user_version = 1
```

The `changeset` column holds the **canonical encoding** from the data model,
byte for byte, so a record can be verified against its id when it is read, and
no durable format depends on a serializer's field order. The database runs in
WAL mode with `synchronous = FULL`, so a commit that returned is on disk, and
with an exclusive locking mode, which is what keeps a second process out (see
[Opening](#opening-a-data-directory)). Each `append` and `swap_ref` is one
transaction.

**The data directory** also holds `FORMAT`, a text file naming the layout
(`graftwood-store 2` for segments; `graftwood-store 1`, one file per object, is
still read). Opening a directory that has an unknown `FORMAT`, or is
not empty and has none, fails: the server never adopts a directory it did not
create.

### The order of a write

A repository acknowledges a write only after every durable step it needs. The
steps and their order are the point of this spec:

| Operation | Steps, in order | A crash between steps leaves |
| --- | --- | --- |
| `PutBlobs` | `put_all` | blobs that are stored or not; each was acknowledged only after it was durable |
| `CreateChangeset` | validate · `put_all` the new trees · `append` the record · update memory | after the trees: unreferenced trees. After the append: a changeset the caller never heard about |
| `UpdateRef` | check in memory · `swap_ref` · update memory | nothing, or the ref moved |
| `Land` | per attempt, under the write lock: `put_all` the rebased changeset's trees · `append_and_swap`, which appends the record and moves the ref in one commit | after the trees: unreferenced trees. Never a record without its ref, because they commit together |

Two rules follow:

1. **Objects before the log.** A changeset's trees are durable before its
   record is, so a record in the log never names a snapshot the store lacks.
2. **The log before refs.** A ref only moves to a changeset already in the
   log, so a ref never names a changeset the log lacks.

The durable step runs **before** memory is updated, so a failed step leaves
memory as it was. A `Land` appends the rebased changeset and moves the ref in a
single metadata commit (`MetadataStore::append_and_swap`), so a crash cannot
leave the changeset in the log with the ref unmoved, and a landing costs one
metadata commit and not two. A store that cannot span its log and its refs in one
transaction keeps the default, which appends and then swaps; it is correct, and
a failure between the two leaves a valid changeset no ref names, the case the
phase 3 spec allows. A crash between an acknowledged
response and the client reading it is indistinguishable, to the client, from a
crash before the write; retrying `CreateChangeset` is safe but can create a
second changeset when the clock differs, the open question the data model
already records.

### Group commit

A durable write costs a flush, and with one write at a time under the write lock,
eight writers pay eight flushes. The server therefore queues its writes
(`PutBlobs`, `CreateChangeset`, `UpdateRef`, `Rebase`, `Revert`, `Land`) in a
*combiner*: each writer enqueues its write and waits to become the leader; the
leader takes everything queued, runs it under the write lock as one
`Repository::group`, and answers every writer once the group has flushed. Writers
that arrive during a flush are the next group, so the group follows the load and
a lone writer is a group of one.

The stores take part through three port methods, `begin_group`, `end_group`,
and `abort_group` (defaults: nothing, every write durable on its own). Inside a group the segment
store stages new objects in memory, readable at once, and writes the whole group
as one frame with one sync at the end, so a crash still tears at most the last
frame; the SQLite store
wraps the group's writes in one transaction, each a savepoint, so a write that
fails undoes only itself. The flush order is unchanged: the objects' first, then
the metadata's, and the metadata is never committed if the objects' flush failed.

Rules:

1. **Nothing is acknowledged before its group is durable.** A write's result
   goes to its writer only after `end_group` returned `Ok`. If it failed, every
   writer in the group gets the error, including those whose write succeeded
   inside the group.
2. **Readers cannot see a group early.** The leader holds the write lock through
   the flush.
3. **A failed flush leaves memory ahead of the disk.** The repository stops
   accepting writes (as for any storage failure), but reads keep answering from
   memory that holds writes that were never made durable and never
   acknowledged. A restart rebuilds memory from disk and drops them. This is the
   one place the write order's "durable before memory" is not kept, and it is
   bounded by the failure that already requires a restart.
4. **A `Land` runs whole inside the group**, planning and appending under the
   write lock after every landing ahead of it, so it sees the tip they left and
   cannot lose a race to them, however many writers there are. A conflict between
   the changes is still a conflict.
5. **A write that panics abandons its group.** `Repository::group` catches the
   panic, calls `abort_group` on the metadata store and then the object store
   (the SQLite store rolls its transaction back; the segment store forgets what
   it staged), rebuilds memory from the stores, and lets the panic continue.
   None of the group was acknowledged, so undoing all of it is correct, and the
   repository stays writable. Memory must be rebuilt because the writes that
   returned before the panic had already taken effect there. If the stores
   cannot undo the group, the repository stops accepting writes, as below.

### Failing safe

If a durable step fails (a full disk, an I/O error, a database error), the
operation returns `Storage`. Whether a partial write reached disk may be
unknown, so the repository then **stops accepting writes**: every later write
fails with `Storage`, naming the earlier failure, while reads keep working.
Restarting the server re-opens the directory and re-establishes what is on
disk. This is deliberately blunt: a repository that guessed wrong about its
own durable state could acknowledge a write it did not keep.

### Opening a data directory

Opening replays the log and checks it before the server listens:

1. The data directory is created or validated (`FORMAT`), the database is
   opened, and the object store is opened: that removes the temporary files of a
   `FORMAT` 1 directory, or cuts a torn tail off the last segment. If another process has it open, the
   open fails with `Storage` and the server exits with a message naming the
   directory.
2. Each log record is checked in order. Its LSN is exactly one more than the
   last. Its changeset hashes to its id. Every parent was seen earlier. Its
   root tree exists in the object store.
3. Generation numbers and skip lists are derived for each record, as on every
   append.
4. Every ref's target is a changeset in the log.

Any failure is `CorruptStore`, naming the record or ref, and the server does not
start. There is no automatic repair: because of the ordering above, a crash
cannot produce any of these states, so meeting one means the disk was damaged
or the directory edited, and a person should decide what to do.

Opening is O(log length) in time and memory, plus the cost of reading the log.

### Errors

Two engine errors are new, and neither is a wire error of its own:

- **`Storage { operation, message }`**: the store failed to read or write.
  The server answers `500` with code `StorageError`. Clients treat an unknown
  code like any other server error.
- **`CorruptStore { reason }`**: opening found an inconsistency. It is a
  startup error, not a response; the server prints it and exits non-zero.

A `get` of damaged bytes is the existing `CorruptObject`.

### API changes in the engine

- `Repository::put_blob` returns `Result<ObjectId>`: a durable store can fail.
- `Repository::put_blobs_verified` takes a batch, for the server's upload route,
  and pays for durability once.
- `Repository::objects()`, which returned the in-memory store itself, is
  removed. Callers use `Repository::object` and `Repository::contains_object`.
- `Repository::open` builds a repository over any pair of stores and returns
  `Result`; `new()` and `with_clock()` stay infallible and in-memory.

These are breaking for in-process users of `graftwood-core`, and ship as a
pre-1.0 minor release. The HTTP API and the protocol are unchanged.

### Server

`graftwood-server --data-dir PATH` (or `GRAFTWOOD_DATA_DIR`) opens the
directory before binding the listener, so a store that cannot open is a
startup failure, never a half-serving process. Without the flag, the server is
in memory and says so in its startup line. Nothing needs to run at shutdown:
every acknowledged write is already durable.

## Invariants

1. **Acknowledged means durable.** A response that reports success reflects
   data that a restart, including `kill -9`, will find.
2. **No dangling references.** Every log record's root tree and every tree
   beneath it is in the object store; every ref names a changeset in the log;
   the log's LSNs are 1 to *n* with no gap.
3. **Crash residue is harmless and bounded.** It is unreferenced objects, at
   a changeset created and never landed, and files in `objects/tmp/`. An
   interrupted `Land` leaves nothing of itself, or all of itself. None changes any query answer.
4. **Reopening is transparent.** The same ids, generations, skip lists, and
   query answers as before the restart.
5. **Reads are verified.** No object is returned whose bytes do not hash to its
   id.
6. **Memory holds no object payloads.** A read goes to the store.
7. **One writer.** A second process cannot open a directory that is open.

## Acceptance criteria

Against the filesystem and SQLite stores, and over the HTTP API:

1. **Port conformance.** One shared suite runs against every `ObjectStore` and
   every `MetadataStore`, in memory and on disk: idempotent puts, `NotFound`,
   verified reads, an `append` out of order rejected, compare-and-swap that
   conflicts with the current target, ref versions that increase.
2. **Reopen equivalence.** On seeded random histories, a persistent repository
   dropped and reopened gives the same ids and the same answers to
   `IsAncestor`, `MergeBase`, `Log` (by range and by path), `Diff`, `Stat`, and
   `ListTree` as its in-memory twin.
3. **Crash at every step.** A fault-injecting wrapper fails the *n*th durable
   operation of a workload of uploads, changesets, ref moves, and lands, for
   every *n*; the handles are dropped without a clean close, and the store is
   reopened. Every operation acknowledged before the failure is present;
   invariant 2 holds; the interrupted operation is wholly present or wholly
   absent.
4. **Torn and damaged files.** A truncated or altered object file is
   `CorruptObject`, never returned; leftover `tmp/` files are removed on open;
   an unknown format byte is `Malformed`. In a segment, only a bad frame that no
   whole frame follows is cut off as a torn tail; a damaged frame with whole
   frames after it fails the open as `Malformed`, and nothing acknowledged is
   ever truncated.
5. **Corruption is caught at open.** A missing root tree object, a gap in the
   LSNs, a changeset that does not hash to its id, a parent that is not in the
   log, and a ref to an unknown changeset each fail the open with a
   `CorruptStore` or `CorruptObject` that names the problem.
6. **One writer.** A second open of an open directory fails; it succeeds after
   the first is dropped.
7. **Failing safe.** After an injected storage failure, writes fail with
   `Storage` and reads still answer.
8. **A directory is not adopted.** An unknown `FORMAT`, and a non-empty
   directory without one, are refused.
9. **Restart over HTTP.** A server started with `--data-dir`, driven through
   import, commit, land, and revert, and then restarted on the same directory,
   serves the same refs, history, and files, and a fresh clone is identical.
10. **Kill.** The server process is killed with `SIGKILL` at varying points of a
    load; after each restart, invariant 2 holds and every acknowledged write is
    present. Because the points vary, this test runs only when asked for, and is
    named `live_*`.
11. **Formats are pinned.** A golden test fixes the object file's header bytes,
    the SQLite schema and `user_version`, and the `FORMAT` text, so an accidental
    change fails the build.

## Open questions

- **A log that outgrows memory.** Holding every changeset's changes in memory
  is fine for one node and a repository of millions of changesets. Past that
  the log should be paged from the store, and the derived indexes persisted so
  opening stops being O(log). Measured: a data directory of 10,000 changesets
  reopens in 31 to 46 ms, so the limit is far off; the size at which it matters
  is still unmeasured.
- **Compression.** Whether to compress objects, and with what (zstd is the
  working assumption). The format byte makes it a later, compatible change.
- **The price of durability.** A durable import of 10,000 files is about four
  times slower than git's (which does not flush the objects it writes by
  default), where the same import in memory is 16 times faster. Most of it is
  one flush per object file, which a drive that acknowledges a flush quickly
  makes small and macOS's full flush makes large. Packing a batch's objects into
  fewer, larger files would cut it, at the cost of the one-file-per-object
  layout and the format byte's room for change; it is a change to weigh against
  these numbers, not a promise.
- **Windows.** Directory `fsync` has no equivalent, so phase 4 promises the full
  durability guarantee on Unix and best effort elsewhere.
- **Object garbage.** Unreferenced objects accumulate. A sweep would have to
  race `PutBlobs` followed by `CreateChangeset`, so it is deferred until it can
  be designed with the network tiers.
- **Online backup.** Copying the directory of a stopped server is supported;
  a consistent copy of a running one is not specified.
