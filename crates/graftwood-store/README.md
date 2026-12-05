# graftwood-store

Durable implementations of the engine's storage ports (the filesystem object
store, and the SQLite metadata store below), from
[`docs/specs/graftwood-persistence.md`](../../docs/specs/graftwood-persistence.md).
`graftwood-core` defines `ObjectStore` and `MetadataStore` and keeps both in
memory; this crate keeps them on disk, so that `graftwood-core` stays free of
native code and a client that only talks to the engine never builds any of it.

## `SegmentObjectStore`

The object store a new data directory gets. A batch is appended to the end of
the active segment as one frame and synced once, so it costs one flush however
many objects it holds, where one file per object costs three serial flushes each
(the file, its shard directory, and `objects/`). Measured on 1,000 files, a
durable import fell from 1.9 s to 50 ms.

```text
<root>/segments/seg-00000000.log, seg-00000001.log, …
```

A segment is a sequence of frames, all integers little-endian:

```text
"GWB1"  u32 count  u64 body_len  body  [32] BLAKE3(body)
body = count × ( u8 kind · [32] id · u32 len · payload )
```

`kind` is `'b'` blob or `'t'` tree, for the reason given under `FsObjectStore`.
The index from id to `(segment, offset, len, kind)` lives in memory and is
rebuilt when the store opens: it reads each frame header and each record header
and skips the payloads, so opening costs the number of objects, not their size.
A segment is rolled over at 256 MiB, and the new file's directory entry is
synced.

**As a cache.** `SegmentObjectStore::open_with(root, Durability::Cache)` opens the
same store without ever flushing: no `sync_all` on a frame, on a new segment's
directory, or on the truncation of a torn tail. It is for a store that only holds
copies of what lives elsewhere, such as the node daemon's. A crash may then lose
the end of what was written, and the next open cuts that off like any torn tail;
what remains is still checked on every read, so a lost or damaged object costs a
refetch, never a wrong answer. `Durability::Durable`, the default, is everything
described here.

**Snapshots.** `export_directory(root, out)` writes every object under a store's
directory as a snapshot, one object to a frame, each once, and
`SegmentObjectStore::import` loads one. The export reads the segment files without
opening the store, so it never creates, cuts, or locks anything and can run on a
store that is being written, stopping before a half-written last frame. Both check
every frame's hash and every object's id, skip and count what fails, and treat a
snapshot that ends in garbage as ending there. `bytes()` is the store's size on disk
and `kind_of(id)` what kind an object is.

**Crashes.** A frame is one `write` and one `sync_all`, and it is hashed as a
whole, so a crash can leave only a cut-short or unverifiable frame at the end of
the *last* segment. Opening verifies that segment's frames, truncates a torn
tail, and keeps everything before it; a batch that was never acknowledged is
simply gone. A torn tail is a bad frame that **no whole frame follows**. A bad
frame with a whole, verifying frame anywhere after it is damage, since a crash
tears only the last write, and truncating it would delete acknowledged
batches: like a damaged frame in an earlier segment, or records that do not fit
their frame, it fails the open with `Malformed` and the file is left untouched.
(A bad frame's length cannot be trusted, so opening searches the rest of the
segment for the frame magic and verifies a frame at each match.) A failed append cuts its partial frame back off, so
the next batch never follows a torn one.

**Reads** take the payload with one positioned read and re-hash it against the
id asked for, so damage is `CorruptObject` and never served. Writers take one
lock, so the check for objects already stored and the append are one step, and
two writers never store the same object twice. A write that stores nothing new
costs no flush.

## `FsObjectStore`

The first object store, kept so a directory made before segments still opens. One
file per object under `<root>/objects/`:

```text
<root>/objects/ab/cdef…    the object, named by its id: two hex characters of
                           directory, sixty-two of file
<root>/objects/tmp/        in-flight writes; emptied when the store opens
```

An object file is a two-byte header and the payload:

```text
u8  format   0 = raw payload; every other value is reserved
u8  kind     'b' blob · 't' tree
…   payload  exactly the bytes the id was computed over
```

The kind is in the file because an id is `BLAKE3(kind ‖ 0x20 ‖ len ‖ 0x00 ‖
payload)`: a read needs it to check the file against its name. The format byte
is not part of any id, so compression can be added later without changing one;
a reader that meets a format it does not know fails with `Malformed`.

### How a batch reaches the disk

`put_all` is durable when it returns, and it is a batch because the cost of
durability is per flush. For the objects not already present it:

1. writes each to a file in `objects/tmp/` and closes it again, so a batch of
   any size holds one descriptor at a time and not one per object;
2. `fsync`s each file, then `rename`s it into place;
3. `fsync`s each directory it added an entry to, once.

Steps 2 and 3 run on up to 16 threads at once. A flush to the drive takes about
as long however many are waiting, so syncing a batch's files together lets the
drive merge them: on one laptop SSD, with a full flush on every file, 16 at a
time was about four times faster than one at a time, and more threads gained
nothing.

A file at its final name has therefore always been written and synced in full:
`rename` is atomic, and it happens only after that file's `fsync`. A crash
leaves, at worst, files in `tmp/`, which opening the store removes, and objects
that were renamed before it. Both are harmless: content is addressed by hash, so
a complete object is correct whoever wrote it, and an unreferenced one is just
unused.

Every `get` re-hashes what it read and returns `CorruptObject` if the bytes do
not match the id, so damage on the disk is reported and never served. BLAKE3
costs far less than the read it follows.

### Groups

Both stores take part in group commit (see the persistence spec). Between
`begin_group` and `end_group` the segment store stages each batch's new objects
in memory, where reads already see them, and `end_group` writes them all as
**one frame** with one sync. A group is therefore one write and one sync like a
single batch, so a crash can still tear only the last frame, and the torn-tail
rule above stays exact: appending several frames before one sync would let a
crash keep a later frame and lose an earlier one, which opening could not tell
from damage. A group that never ends writes nothing. A group's frame may be
larger than a segment; it starts a new segment if it does not fit. The SQLite
store opens one transaction at `begin_group` and every write nests in it as a
savepoint, so a write that loses a swap or does not follow the log undoes only
itself, and `end_group` is the commit. A group that is dropped without
committing, as by a crash, leaves nothing of itself. `abort_group`, which the
repository calls when the work inside a group panics, undoes the group without
a restart: the SQLite store rolls its transaction back, and the segment store
forgets what it staged, which never reached the file. `FsObjectStore` keeps the
default and stays durable per call.

### What this does and does not promise

It promises what `File::sync_all` promises. On Linux that is that the data and
the directory entry reached the device, if the device honors a flush. **On
macOS the standard library's `sync_all` issues `F_FULLFSYNC`**, which forces the
drive to flush its own cache, so the promise is the strong one; the price is
that a flush takes several milliseconds (about 5 ms per file on one laptop
SSD), and a durable write of many files is correspondingly slower there than on
a Linux machine whose drive acknowledges a flush sooner. The benchmark README
has the numbers. On platforms where a directory cannot be opened for syncing
(Windows), the directory step is skipped, so the guarantee there is that the
file's contents are durable, and that its name may not be until the next flush.

## `SqliteMetadataStore`

The changeset log and the refs in one SQLite database file:

```sql
CREATE TABLE log  (lsn INTEGER PRIMARY KEY, id BLOB NOT NULL UNIQUE,
                   root_tree BLOB NOT NULL, changeset BLOB NOT NULL) STRICT;
CREATE TABLE refs (name TEXT PRIMARY KEY, target BLOB NOT NULL,
                   version INTEGER NOT NULL) STRICT;
-- PRAGMA user_version = 1
```

The `changeset` column is the changeset's **canonical encoding**, byte for byte,
so a row can be checked against its id when it is read back, and no durable
format depends on a serializer's field order. `append_and_swap`, which a
landing uses, is one transaction that appends the record and moves the ref, so a
failure of either undoes both. `append` is one transaction that
refuses a sequence number that does not follow the last; `swap_ref` is one
transaction that reads the ref, compares it with what the caller expected, and
writes the new target with a version one higher.

The settings are part of the contract, and a test pins each:

- **WAL mode and `synchronous = FULL`**, so a commit that returned is on disk;
  and **`fullfsync` and `checkpoint_fullfsync`**, which matter on macOS. There
  `synchronous = FULL` alone makes SQLite use a plain `fsync`, which does not make
  the drive flush its own cache: a commit measured 0.2 ms, against 6 ms with a full
  flush, the same as the object files get. Without these two the metadata would
  have been the weaker of the two stores while the docs said otherwise.
- **Exclusive locking mode**, which holds the lock on the file from the first
  access until the store is dropped. That is what keeps a second process off
  the same database: opening it fails at once, naming the lock, rather than
  waiting or interleaving writes. It is the only single-writer guard; there is
  no lock file to keep in step with it.
- **A schema version** in `user_version`. A database with tables but no
  version is refused as not ours, and one with a version this build does not
  read is refused rather than guessed at.

Damaged rows are reported when the log is replayed: an id or root tree that is
not 32 bytes, a changeset that does not decode, a negative sequence number, and
a ref with a bad target or version are each `CorruptStore` naming the row. A
changeset that decodes but does not hash to its id is caught one step later,
when the engine opens the repository over the store.

SQLite is compiled from source (`rusqlite`'s `bundled` feature), so a build
needs a C compiler, and the SQLite version and its locking behavior do not
depend on the system.

## The data directory

`DataDir` ties the two stores into one directory a server keeps everything in:

```text
<dir>/FORMAT              graftwood-store 2
<dir>/segments/…          the object store
<dir>/metadata.sqlite3    the log and the refs
```

`DataDir::open` creates the directory when it is missing or empty, and
otherwise checks `FORMAT`. `graftwood-store 1` is the earlier layout, with
`objects/` and one file per object: this build still opens it with
`FsObjectStore` and never writes it, and nothing converts one layout to the
other (export through the API and import into a new directory). A directory that is not empty and has no `FORMAT`, or
has one this build does not read, is refused and left exactly as it was: the
server never adopts a directory it did not create. `FORMAT` is written to a
temporary name and renamed, so it is whole or absent, and a leftover temporary
marker from a crash during setup is cleared.

**The lock comes first.** The metadata database is opened before the object
store. Opening the object store removes the temporary files of writes in flight,
and a second process that did that before learning it was not allowed in would
delete the running server's files. A test holds a "write in flight" and shows a
refused open leaves it alone.

`DataDir::repository` opens a `Repository` over the stores, which replays the
log and checks it (see `graftwood-core`'s `Repository::open`).

## What a crash can leave

The engine writes in a fixed order (objects, then the log record, then the ref;
durable before memory), and these stores make each step atomic, so a crash at
any point leaves one of three harmless things:

- **unreferenced objects**, if it came after the trees were stored and before the
  record naming them was appended;
- **one changeset nobody was told about**, if it came after the record was
  appended and before the answer was sent. A `Land` appends its changeset and
  moves the ref in one transaction, so it leaves nothing of itself or all of
  itself;
- **files in `objects/tmp/`**, which opening the store removes.

Nothing a crash leaves changes any answer. The tests prove it by failing each
durable operation of a workload, before the operation takes effect and after it
does but before it answers, dropping every handle with no clean shutdown, and
reopening the directory.

## Tests


The shared conformance suites from `graftwood-core`'s `testing` feature run
against both stores. For the object store, the rest pins the file format byte for byte, checks that a
failure injected after each step of a write (the write, the `fsync`, the
rename, the directory sync) leaves no incomplete file at a final name, that
damaged and truncated files are reported, and that two threads writing
overlapping batches at once lose nothing. For the metadata store, the rest
checks the exclusive lock, that the log and refs survive a reopen, the schema
and every setting byte for byte, a database that is not ours, each kind of
damaged row, a repository reopened over the file that answers like an
in-memory one, and two threads racing to create one ref. For the data
directory, the rest checks the layout, what it refuses, the exclusive hold, a
repository that answers the same after a restart, and the crash test above.
