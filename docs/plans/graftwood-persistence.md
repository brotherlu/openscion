# Plan: Persistent stores

- **Status:** In progress (phase 4)
- **Specifications:**
  [`../specs/graftwood-persistence.md`](../specs/graftwood-persistence.md),
  [`../specs/graftwood-architecture.md`](../specs/graftwood-architecture.md#storage-ports),
  [`../specs/graftwood-data-model.md`](../specs/graftwood-data-model.md#the-log)
- **Builds on:** [`graftwood-rebase-landing.md`](graftwood-rebase-landing.md)

## Goal

Make the server survive a restart and a crash. A filesystem `ObjectStore` and
a SQLite `MetadataStore` sit behind the two ports; the repository writes to them
in an order that keeps every invariant true at every instant; opening a data
directory replays and checks the log; and `graftwood-server --data-dir PATH`
turns it all on. Nothing about the API, the protocol, or `gw` changes.

## Non-goals

These are taken from the spec:

- garbage collection, compression, and a demand-loaded log;
- persisted derived data (it is recomputed on open);
- more than one writer, replication, and sharding;
- backup tooling and encryption;
- any protocol change.

## Decisions to confirm in review

The spec settles these, and each one shapes code. If review changes one, the
task named after it changes with it.

1. **Ports are trait objects inside a non-generic `Repository`** (tasks 1, 2).
   A type parameter on `Repository` would spread through `Land`, the server
   state, and every test. The dynamic call costs nothing next to a disk read.
2. **The durable stores live in a new crate, `graftwood-store`** (tasks 3, 4),
   not in `graftwood-core`, so the engine stays a dependency-light library with
   no native code. The crate is `publish = false` until a second consumer
   exists; the phase 5 node daemon will want `FsObjectStore`, and publishing
   is then a release decision, not a redesign.
3. **The whole log stays in memory, written through** (task 2). It is the
   simplest design that satisfies every invariant, and the one the open
   questions revisit when a measurement says so.
4. **SQLite through `rusqlite` with the bundled library** (task 4). The
   architecture spec names SQLite for the single-node reference store. The
   alternative, our own write-ahead log file and refs file, would make us the
   owners of a crash-safe format; SQLite has already paid for that. The cost is
   a C compiler at build time and one new dependency tree, so the task begins by
   checking its minimum Rust version and licenses against the MSRV and
   `deny.toml`.
5. **`put_all` is a durable batch** (tasks 1, 3). One `fsync` per object is
   correct and slow; a batch writes all the files, then syncs them together.
   It also removes the case where an acknowledged blob is lost until a later
   `CreateChangeset`.
6. **A storage failure stops writes** (task 2). The alternative, guessing which
   of memory and disk is right after an unknown outcome, risks acknowledging a
   write the store did not keep.
7. **One writer comes from SQLite's exclusive locking mode** (task 4), not a
   lock file or a new dependency. The task begins with a test that proves a
   second open fails; if the assumption is wrong, the fallback is a lock file
   and this decision is reopened in review. (The MSRV is now 1.89, so
   `File::try_lock` would also be available. SQLite's lock guards the one file
   that matters, and needs no second file to keep in step with it.)
8. **The MSRV rises from 1.88 to 1.89** (its own change, before task 4). The
   fix for a vulnerability in the SQLite that `rusqlite` bundles
   (RUSTSEC-2026-0459, SQLite before 3.54.0) is in `rusqlite` 0.41 and later,
   which require 1.89, and the supply-chain check fails on the older ones. The
   alternative is to keep 1.88, stay on `rusqlite` 0.40, and ignore the
   advisory in `deny.toml` with a comment, on the grounds that it needs a
   crafted database and WAL file in a directory only the server writes.
9. **`put_blob` becomes fallible and `objects()` goes away** (task 2). Both are
   breaking for in-process users and ship as a pre-1.0 minor release.
10. **`StorageError` is a new wire error code with no protocol bump** (task 6).
   A client that does not know a code treats it as any other server error.

## Design

**Where the code goes.**

- `graftwood-core/src/store/` gains the two traits and their plain types
  (`NewObject`, `LogRecord`), and the memory implementations move behind them.
- `graftwood-core/src/testing/`, behind a `testing` Cargo feature that is off by
  default and documented in `Cargo.toml`, holds what the other crate's tests
  need: the conformance suites for both ports, and wrappers that fail the *n*th
  durable operation. They are public API only under the feature.
- `graftwood-store/` is new: `src/{fs_objects,sqlite_metadata,data_dir}/`, each
  with the usual `mod.rs` / `types.rs` / `test.rs`, and a `README.md` for the
  layout and the crash story.
- `graftwood-server` takes `--data-dir`; nothing else in it changes.

**The write path.** Root-tree derivation today writes each new tree into the
store as it goes. It becomes pure: it reads through the store, keeps the trees
it makes in memory, and returns them as a batch. `create_changeset` then runs
the spec's order: validate, `put_all` the batch, `append` the record, update
memory. A test that counts the trees a one-file change writes (phase 1) still
passes, because the batch is the same trees.

**Failing safe.** `Repository` carries a `failed: Option<String>`. A durable
step that returns an error sets it, and every write method checks it first.
Reads never do.

**`FsObjectStore::put_all`.** For each object, skip it if its final path
exists; write the rest to `objects/tmp/` with a random name; `fsync` each; then
`rename` each into place; then `fsync` each shard directory once. A test hook,
compiled only under `cfg(test)`, can fail at a named step (after the write,
after the `fsync`, after the rename) so torn writes are tested at every seam.

**`SqliteMetadataStore`.** One connection behind a `Mutex`: writes already hold
the repository's write lock, and reads of the log happen once, at open, so the
mutex is uncontended and only makes the type `Sync`. `append` checks the LSN
against the table's maximum inside its transaction. `swap_ref` is a single
transaction: select the current row, compare with `expected`, then insert or
update with `version + 1`.

**Opening.** `Repository::open(objects, metadata, clock)` calls `replay`, checks
each record as the spec lists, derives generations and skip lists in the same
pass, and checks every ref. It is the only place that builds a repository over
durable stores, and `new()` and `with_clock()` call it with memory ones.

**Crash testing without crashing.** The wrappers fail the *n*th durable
operation with an I/O error, and the test then drops the repository, its
stores, and the connection without any clean shutdown, and reopens the
directory. That models a crash at every seam the process can observe. It does
not model the disk lying about `fsync`, which no test in this repository can.
The one test that kills a real process is gated, because its timing varies.

## Tasks, in order

Every task is test-first: the failing test, then the minimal code that passes
it. File paths are under `crates/`.

1. **Specs, ports, and conformance.** Spec accepted. In
   `graftwood-core/src/store/`: `ObjectStore`, `MetadataStore`, `NewObject`,
   `LogRecord`, and the `Error::Storage` and `Error::CorruptStore` variants,
   each with the test that produces it and its code. `MemoryObjectStore`
   implements `ObjectStore` (its mutating methods move behind interior
   mutability so `put_all(&self)` works) and `MemoryMetadataStore` is added.
   The `testing` feature adds `object_store_conformance` and
   `metadata_store_conformance`. Tests: both suites pass for both memory
   stores; an `append` with the wrong LSN is rejected; a swap with a stale
   `expected` is `RefConflict` with the current target.
2. **`Repository` over the ports.** `Repository` holds the two stores as trait
   objects. Add `decode_changeset` (the inverse of `encode_changeset`, with a
   round trip on random changesets and a golden test that pins the bytes).
   Root-tree derivation returns its new trees as a batch. Add the write order,
   the fail-stop flag, `Repository::open` with its checks, `put_blobs_verified`,
   and `put_blob` returning `Result`; remove `objects()`. The churn from
   `put_blob` and `objects()` is its own commit, a mechanical change with no
   behavior in it. Tests: the whole existing suite passes unchanged over the
   memory stores; reopening a repository from its own `MemoryMetadataStore`
   gives identical answers (a seeded random history); each corruption in
   acceptance 5 fails the open with its message; the fault-injecting wrappers
   show writes failing and reads working after a storage error (acceptance 7).
3. **`FsObjectStore`.** The new crate and `fs_objects/`: layout, the two-byte
   header, `put_all` in two passes, `tmp/` cleanup on open, verified `get`.
   Tests: the conformance suite; a truncated and an altered file are
   `CorruptObject`; an unknown format byte is `Malformed`; a failure injected
   after the write, after the `fsync`, and after the rename each leaves no
   file at a final name that is incomplete; leftover `tmp/` files are removed on
   open; a golden test pins the header bytes and the path layout.
4. **`SqliteMetadataStore`.** First, confirm `rusqlite`'s minimum Rust version
   against the MSRV and its licenses and advisories against `deny.toml`, and
   add the dependency with the comment the repository requires. (The check
   found that the releases that build on 1.88 bundle a SQLite with an advisory,
   which is why the MSRV is now 1.89, as decision 8 says.) Then the schema, `user_version`,
   the WAL and `synchronous = FULL` settings, exclusive locking, `append`,
   `swap_ref`, and `replay`. Tests: the conformance suite; a second open of the
   same file fails while the first is open and succeeds after it is dropped
   (acceptance 6, and the proof decision 7 needs); a golden test pins the
   schema, `user_version`, and PRAGMA values; a changeset column that does not
   hash to its id is caught by `Repository::open`.
5. **The data directory and crash recovery.** `data_dir/`: create or validate
   `FORMAT`, build both stores (the metadata store first, so its lock is taken
   before the object store cleans up after crashes), and open a repository over
   them. The engine cannot offer `Repository::open_dir`, since it does not
   depend on this crate, so it is `DataDir::repository` and `open_repository`. Tests:
   an unknown `FORMAT` and a non-empty directory without one are refused
   (acceptance 8); a seeded random history reopens with identical answers to its
   in-memory twin (acceptance 2); the crash-at-every-step test (acceptance 3)
   over a workload of uploads, changesets, ref moves, and lands, with the
   invariants checked after every reopen; `tmp/` residue and an orphan
   changeset from an interrupted `Land` are harmless and a second `Land` of the
   same changeset succeeds.
6. **Server.** `--data-dir` and `GRAFTWOOD_DATA_DIR`; open before binding; a
   startup failure prints the cause and exits non-zero; the startup line says
   whether the server is durable; `Storage` answers `500 StorageError`. The
   server's upload route uses `put_blobs_verified`. Tests, over a real socket:
   restart on the same directory serves the same state after import, commit,
   land, and revert (acceptance 9); a second server on a held directory fails
   to start; a store that cannot open prevents the listener; the error status
   and body; and the `live_*` kill test (acceptance 10), run with
   `GRAFTWOOD_LIVE_TESTS=1 cargo test -p graftwood-server --test durable live_`,
   which CI runs in its own step, and documented.
7. **Benchmarks.** `graftwood-bench` gets `--data-dir`, which runs the
   Graftwood backend durably. Re-measure all four scenarios against git, and
   update the benchmark README's table, chart, and caveats: "no disk on the
   Graftwood side" is no longer true, and the numbers will show what durability
   costs. Report the reopen time for a 10,000-changeset directory in the PR.
8. **Docs.** `graftwood-store/README.md`; the engine's crate and module docs;
   the server README; `ROADMAP.md`; the delivery phases in the architecture
   spec; the spec's status; and this plan's checklist, in the same commit.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --all-targets --all-features
cargo test --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo deny check all
cargo llvm-cov --all-features --json --output-path coverage.json
.github/scripts/check-file-coverage.sh 90 coverage.json
GRAFTWOOD_LIVE_TESTS=1 cargo test -p graftwood-server --test durable live_
```

Manual end to end, including the crash:

```sh
cargo run -p graftwood-server -- --data-dir /tmp/gw-data &
cargo run -p graftwood -- import path/to/tree
cargo run -p graftwood -- commit -m "edit" --dir path/to/tree
kill -9 %1
cargo run -p graftwood-server -- --data-dir /tmp/gw-data &
cargo run -p graftwood -- log                    # the history is all there
cargo run -p graftwood -- clone /tmp/gw-copy     # and so are the files
```

## Risks and open questions

- **`fsync` cost.** Durability is paid per flush, and the first measurement
  (task 7) showed how much: a durable import of 1,000 files took 7.3 seconds on
  macOS, where the standard library's `sync_all` is `F_FULLFSYNC` and costs
  about 5 ms a file. The batch design alone was not enough, because a batch of
  *n* objects was still *n* flushes one after another. Syncing a batch's files
  on 16 threads at once, which a separate change made, cuts that several-fold.
  A commit still does at least two flush rounds (the trees, then the log) and a
  land three; the spec's single-transaction `Land` is the next lever if it
  matters.
- **Memory for the log.** The log is in memory and so is its derived data. The
  open question in the spec names the point where that must change; task 7's
  reopen measurement is the first data about it.
- **The exclusive-locking assumption.** Decision 7 rests on SQLite behaving as
  documented under WAL with an exclusive locking mode. The first test in task 4
  checks it before anything depends on it.
- **A native dependency.** `rusqlite` compiles SQLite from C. That adds a
  compiler requirement to builds and complicates cross-compiling the server. It
  is confined to `graftwood-store`, which the engine and the client do not
  depend on.
- **macOS `fsync`.** On macOS, plain `fsync` does not force the drive to flush
  its cache; `F_FULLFSYNC` does. The store uses what the standard library
  offers, and the README says exactly what that does and does not promise.
- **The crash tests model the process, not the disk.** They prove the ordering
  is right at every seam. They cannot prove the disk honors `fsync`.
- **Opening time.** Replay is O(log length). It is measured, not bounded, in
  this phase.

## Checklist

- [x] Spec accepted; ports, conformance suites, `Storage` and `CorruptStore`
- [x] `Repository` over the ports: write order, fail-stop, `open`, `decode_changeset`
- [x] `FsObjectStore`, with torn-write tests at every step
- [x] `SqliteMetadataStore`, with the exclusive-open test
- [x] Data directory, reopen equivalence, and crash at every step
- [x] Server `--data-dir`, restart over HTTP, and the `live_` kill test
- [ ] Benchmarks re-measured with persistence
- [ ] Docs, roadmap, and phase notes updated
