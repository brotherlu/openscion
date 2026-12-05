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

- **The client and the node daemon** ([spec](docs/specs/graftwood-client-daemon.md),
  [plan](docs/plans/graftwood-client-daemon.md)): `gw status` and `gw update`;
  `graftwood-daemon`, one per machine, on a private Unix socket, in front of the
  server with a bound on what it sends upstream; a filesystem watcher and change
  journal in it, so `status` and `commit` look only at the paths that changed, with
  an answer proved equal to a full scan's; a node-local object store, bounded as two
  generations, that fetches each object from the server once however many working
  copies ask; and booting a new daemon from a snapshot. **One finding:** on macOS
  the journal's freshness check costs about 11 ms (FSEvents' delivery latency), so a
  watched `status` only beats a walk above roughly 11,000 files there, while on
  Linux it wins at every size (10,000 files: 2.0 ms against an 11.4 ms walk); the
  numbers are in
  [`benchmarks/README.md`](benchmarks/README.md#the-change-journal), and `gw` now
  scans working copies of fewer than 8,000 files on macOS (`--journal-min-files`).

- **Git ingestion** ([spec](docs/specs/graftwood-git-ingestion.md),
  [plan](docs/plans/graftwood-git-ingestion.md)): `gw git import` reads a git
  branch's first-parent history through the `git` binary and creates one changeset
  per commit, with `git.*` provenance metadata, resuming after the last commit it
  imported, and counting everything git holds that Graftwood cannot (submodules,
  invalid paths, oversized files) instead of dropping it. **Two findings:** a
  repository holds one root changeset, so an import needs an empty repository; and
  an import is slower than git's export (about 0.5 ms a commit in memory, and
  durable 1 to 2 ms a commit on Linux but 11 to 12 ms on a laptop where a flush is
  slow, because each changeset names the one before it and is flushed), with the
  lever, a server operation that creates a run of changesets as one group,
  described in [`benchmarks/README.md`](benchmarks/README.md#importing-git-history).

## Next

1. **Git export** (phase 7, [spec](docs/specs/graftwood-git-export.md) drafted).
   Export writes Graftwood history back out as git commits, through a persistent
   changeset-to-commit map, so a team can adopt Graftwood while its git hosts,
   clones, and tools keep working, and can leave again. It reads the `git.*` keys
   ingestion now writes; the open design questions (the loop through import,
   client-supplied dates, how to write git) are in the spec.

The performance TODO below, which came first, is done. The other thing phase 4
measured is that reopening 10,000 changesets takes about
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
   times faster than git's on the macOS laptop (about four times on Linux, where
   git's import is quicker too), and a durable clone no longer opens a file per
   object. A directory made before segments is not converted.
2. **A durable commit took about 35 ms, and the write lock serialized them: done.**
   A commit is now about 21 ms alone, and eight concurrent commits take 84 ms
   where they took 358 (77 to 207 ms against 325 on 10,000 files; the figure moves a lot). What changed: the
   concurrent benchmark; a landing is one metadata commit; SQLite really flushes
   on macOS (a durability fix that cost 10 ms a commit); the segment store; and
   group commit, where writers share a flush through a combiner, and a landing
   runs whole inside the group so it cannot lose a race (32 concurrent landers
   all succeed first try). What group commit does not do: make a lone writer
   faster, or share flushes between writers that arrive apart. A failed flush
   leaves memory ahead of the disk until the restart it already requires
   (`graftwood-persistence.md#group-commit`). The 10,000-commit sequential run
   has not been repeated.
3. **Reads go to disk and hash everything: measured, and it was not the problem.**
   An instrumented durable clone of 10,000 files spent about 635 of its 727 ms
   writing the checkout's files one at a time on the client; the server's reply,
   with its reads and hashes, took 2 to 60 ms. So the hashing, tree-cache and
   parallel-read levers were not built, and `gw` now writes a checkout on eight
   threads (`clone` and `update`): the full clone is 429 ms (was 727; git 2.5 s)
   and the one-directory clone 59 ms (was 85). The remaining clone time is
   mostly the filesystem creating 10,000 files. If a server-side read ever shows
   up in a profile, a tree cache is still the lever.
4. **`gw commit` in a 10,000-file tree took as long as git's `commit -a`: faster,
   and still O(files).** An instrumented commit spent 18 of 26 ms scanning the tree
   and about 6 loading and saving a 3 MB JSON state file. The scan now lists
   directories in parallel, and the state is binary (`.gw/state`; the old JSON is
   read and migrated): the in-memory commit is 10.7 ms against git's 29.5, and
   the durable one 39 ms (was 52). The commit still stats every file, as git
   does, so its cost follows the tree, not the change. Fixing that needs a
   filesystem watcher, which belongs to phase 5's daemon.
5. **Make the measurements trustworthy: done.** The
   chart generator is in the repository (`graftwood-bench --chart`, from the
   `--json` files of a run); every cell can show its fastest and slowest run
   (`--spread`), which found git's commit varying 4.6× within one run and the
   durable commit's slowest run at 4× its fastest; a check on *relative* cost
   (`--check`: durable against git, eight commits against one, each at its fastest
   run, with loose limits documented beside the measured values) runs in CI on
   Linux, where the tables are on the run's summary. The first Linux run passed
   every budget with wide margin, and its numbers are in `benchmarks/README.md`.

Each of these should start from a failing benchmark or test that shows the
number, and end with the number in `benchmarks/README.md` changed.

## Later

Network tiers, line-level blame and merge, virtual checkouts,
read access control.

## Out Of Scope

- Replacing git for ordinary repositories.
- Offline-first operation and branch-heavy workflows.
- Code review, code search, and CI themselves. Graftwood provides the APIs
  they need.
