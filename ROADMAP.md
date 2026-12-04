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

Two things phase 4 measured are worth doing before or alongside it:

- **The cost of durability.** A durable import is about four times slower than
  git on the machine measured, and a durable commit takes about 35 ms, because
  every write is flushed. Fewer and larger files, and a single-transaction
  `Land` (one commit for the append and the ref swap), are the levers; both are
  open questions in the persistence spec.
- **The log in memory.** Reopening 10,000 changesets takes about 40 ms, so
  holding the whole log in memory is fine at this size; paging it from the store
  is the change for a repository of millions.

## Later

Git ingestion, network tiers, line-level blame and merge, virtual checkouts,
read access control.

## Out Of Scope

- Replacing git for ordinary repositories.
- Offline-first operation and branch-heavy workflows.
- Code review, code search, and CI themselves. Graftwood provides the APIs
  they need.
