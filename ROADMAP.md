# Roadmap

The full sequence, with what each phase delivers, is in
[`docs/specs/graftwood-architecture.md`](docs/specs/graftwood-architecture.md#delivery-phases).
This page tracks where things stand.

## Done

- Workspace, lints, CI (format, clippy, build, test, per-file coverage,
  rustdoc, MSRV, supply chain), and a tag-and-release workflow.
- Draft specs: architecture, data model, and API.
- **Core data model** ([plan](docs/plans/graftwood-data-model.md)): object ids, paths, trees,
  changesets, the in-memory log and compare-and-swap refs, root-tree
  derivation by path copying; the server's object, changeset, and ref routes;
  `gw import`, `commit`, and `clone` (including one-directory clones); and an
  Graftwood backend in `graftwood-bench`.
- **Derived data and queries** ([plan](docs/plans/graftwood-derived-data.md)):
  generation numbers, first-parent skip lists, and lazy path history;
  `IsAncestor`, `MergeBase`, `Stat`, `ListTree`, `ReadFile`, `Diff`, and `Log`
  by range and by path, in memory; their server routes; and `gw log` and
  `gw diff`.
- **Server-side rebase and landing** ([spec](docs/specs/graftwood-rebase-landing.md),
  [plan](docs/plans/graftwood-rebase-landing.md)): `Rebase` and `Revert` with
  file-level conflicts reported all at once, `Land` with its retry loop over the
  ref swap, in memory; their server routes and the `MergeConflict` error; `gw
  rebase`, `land`, and `revert`; and `gw commit`, which lands and takes in what
  other writers changed instead of failing on a lost race.

- **Persistent stores** ([spec](docs/specs/graftwood-persistence.md),
  [plan](docs/plans/graftwood-persistence.md)): a filesystem `ObjectStore` and a
  SQLite `MetadataStore` behind the engine's two storage ports, in the new
  `graftwood-store` crate; a write order (objects, then the log, then refs,
  durable before memory) that a failure at any durable step cannot break,
  tested by failing every one; `graftwood-server --data-dir`, which survives a
  restart and a `SIGKILL`; and a benchmark column that shows what durability
  costs.

## Next

1. **The client and the node daemon** (phase 5). `gw` with sparse checkout,
   `gw update` and status through a filesystem watcher, and the daemon's
   node-local object store (which can reuse `FsObjectStore`). See the
   [delivery phases](docs/specs/graftwood-architecture.md#delivery-phases).

Performance comes first, though, or alongside it: see the TODO below. The
other thing phase 4 measured is that reopening 10,000 changesets takes about
40 ms, so holding the whole log in memory is fine at this size; paging it from
the store is the change for a repository of millions.

## Performance TODO

Phase 4 made the repository durable and measured what that costs
([`benchmarks/README.md`](benchmarks/README.md)). **The numbers are not good
enough yet, and this is the work to do about it,** roughly in order of payoff.
Each item has the measurement behind it and the levers to try. Every figure is
from one Apple Silicon laptop, where a full flush costs about 5 ms; measure on a
Linux machine too, before and after, because the shape of the problem may be
different where a flush is cheap.

1. **Durable import was about 4× slower than git: done.** One file per object
   with its own flushes took 1.8 s against git's 0.44 s for 1,000 files. The
   segment object store (a new data directory's default; a `FORMAT` 1 directory
   still opens as before) writes a batch as one hashed frame and flushes once:
   the import is now 47 ms for 1,000 files and 437 ms for 10,000, about nine
   times faster than git's, and a durable clone no longer opens a file per
   object. A directory made before segments is not converted.
2. **A durable commit takes about 21 ms (35 before the work), and the write lock
   still serializes them.** Done so far: the benchmark with concurrent writers;
   a landing is one metadata commit; SQLite now really flushes on macOS (a
   durability fix, and it cost 10 ms a commit); the segment store. Still to do:
   group commit. Original measurements follow.
   10,000 sequential changesets took 345 s, about 29 a second from one writer,
   and because every write holds the repository's write lock through its
   flushes, many concurrent writers cannot do better, which is the case this
   system exists for. A commit is three flush rounds (the trees, the log record,
   the ref); a land is the same through two SQLite commits. Levers: a
   single-transaction `Land` (the append and the ref swap in one commit, an open
   question in the persistence spec); the trees and the record in one flush
   round; **group commit**, so the writers waiting at the lock share one flush
   instead of each paying for its own; tuning SQLite's WAL settings. First add a
   benchmark with concurrent landers, which phase 3's plan deferred until the
   harness had a concurrent driver; today nothing measures the case that
   matters.
3. **Reads go to disk and hash everything.** A durable full clone of 10,000
   files takes 2.3 s against 0.68 s in memory. The server reads each object file
   and hashes it, and the client hashes it again. Levers: read files in parallel;
   skip one of the two hashes where the other already covers it; a small cache
   for trees, which every request reads; larger `GetObjects` batches.
4. **`gw commit` of one file in a 10,000-file tree takes as long as git's
   `commit -a`** (25.7 ms in memory against 24.9 ms). The working copy's state
   file is JSON and is rewritten whole, so a commit costs the size of the tree,
   not the size of the change, which is the property the design is for. Levers:
   an incremental or binary state file; a stat cache keyed by directory.
5. **Make the measurements trustworthy.** The first and last runs of a scenario
   differ by 2× on a laptop. Commit the chart generator (it was never in the
   repository), add Linux numbers, report a spread and not only a median, and
   find a regression check on *relative* cost that is stable enough to run in CI.

Each of these should start from a failing benchmark or test that shows the
number, and end with the number in `benchmarks/README.md` changed.

## Later

Git ingestion, network tiers, line-level blame and merge, virtual checkouts,
read access control.

## Out Of Scope

- Replacing git for ordinary repositories.
- Offline-first operation and branch-heavy workflows.
- Code review, code search, and CI themselves. Graftwood provides the APIs
  they need.
