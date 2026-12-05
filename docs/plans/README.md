# Implementation plans

Plans turn an accepted specification into a reviewable sequence of small,
verifiable changes. They explain how to build the behavior; the linked
specification remains the source of truth for what the behavior must be.

Use the same kebab-case stem as the specification. A useful plan includes:

- a link to the accepted specification;
- the goal, non-goals, and assumptions relevant to implementation;
- ordered tasks with exact file paths;
- a failing test before each behavior change;
- the minimal implementation needed to pass that test;
- documentation and public-export updates;
- focused and full verification commands;
- a completion checklist updated as tasks land.

Prefer tasks that can be implemented and reviewed independently. Include short
code snippets when they remove ambiguity, but do not paste entire future files
into the plan.


## Plans

- [`graftwood-data-model.md`](graftwood-data-model.md) — the core data model, server
  routes, `gw` import / commit / clone, and the benchmark backend.
- [`graftwood-derived-data.md`](graftwood-derived-data.md) — generation numbers, skip
  lists, path history, and the `Log`, `Diff`, ancestry, and snapshot queries.
- [`graftwood-rebase-landing.md`](graftwood-rebase-landing.md) — `Rebase`, `Revert`,
  `Land` with its retry loop, and `gw commit` landing on contention.
- [`graftwood-persistence.md`](graftwood-persistence.md) — the filesystem object
  store, the SQLite metadata store, durable write ordering, crash recovery, and
  `graftwood-server --data-dir`.
- [`graftwood-client-daemon.md`](graftwood-client-daemon.md) — `gw status` and
  `gw update`, the daemon's proxy, filesystem watcher and journal, node-local
  object store, and snapshot boot.
- [`graftwood-git-ingestion.md`](graftwood-git-ingestion.md) — `gw git import`:
  first-parent import of a git repository through the `git` binary, with
  provenance metadata, resume, and a report of what was skipped.
