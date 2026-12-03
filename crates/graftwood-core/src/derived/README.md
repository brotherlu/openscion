# Derived data

Values the engine computes for each changeset and never stores in it: a
changeset's generation number and first-parent skip list, computed on append,
and path history, computed when a query first asks
([`docs/plans/graftwood-derived-data.md`](../../../../docs/plans/graftwood-derived-data.md)).
The behavior is specified in
[`docs/specs/graftwood-data-model.md`](../../../../docs/specs/graftwood-data-model.md#derived-data).

## Design

```text
derive(kind, changeset) = f_kind( changeset, [derive(kind, p) for p in parents] )
```

- **`DerivedKind`** is the contract a kind implements: a stable `NAME`, a
  `VERSION`, which `PARENTS` it needs (`First` or `All`), the `Value` type, and
  a pure `derive` function from the changeset and those parents' values (in
  parent order) to the new value.
- **`Values`** is read access to a kind's stored values. `derive` receives one,
  so a kind can read its own values on older ancestors: the skip list builds
  entry `k` from the entry `k-1` ancestor's list. Tests wrap it to count
  reads.
- **`DerivedStore<K>`** holds one kind's values under a `DerivedKey` of
  `(kind, version, changeset id)`. `derive` computes a value from the stored
  parent values without storing it; `insert` stores it. Splitting the two lets
  `Repository::create_changeset` compute every fallible value first and change
  nothing until the append succeeds.
- **Eager kinds** are derived in `create_changeset`, after validation and
  before the changeset is pushed to the log, so a reader that can see a
  changeset can always read its values.

Because `derive` is pure, a store can be rebuilt by replaying the log in order:
the log is topological, so every parent's value exists before its children
need it. Bumping a kind's `VERSION` changes every key, so values of the old and
new definition never mix, and no changeset changes.

## Public surface

Nothing in this module is public. Clients see only the queries derived values
answer (`docs/specs/graftwood-api.md`), so the kinds and their storage can
change freely. Two accessors are public on `Repository`:

- `generation(id)`, because a generation is part of the `ChangesetSummary` the
  protocol carries.
- `is_first_parent_ancestor(ancestor, descendant)`, the O(log n) first-parent
  lift built on generations and skip lists. It is the fast path for
  `IsAncestor`, `Log` ranges, and `Log`'s `until` check.

## Kinds

| Kind | Version | Parents | Mode | Value |
| --- | --- | --- | --- | --- |
| `Generation` | 1 | all | eager | `1 + max(parent generations)`; root is 1 |
| `SkipList` | 1 | first | eager | first-parent ancestors at distances 1, 2, 4, …; at most 64 ids |
| Path history | — | first | lazy | per path: the newest changeset at or before this one that changed it |

The root tree is a derived kind in the spec but predates this module. It stays
in the log entry rather than being migrated.

**Path history** is not a `DerivedKind`: it is lazy and valued per changeset
*and path*, so it does not fit a store keyed by changeset alone.
`PathHistory` (`history.rs`) is a memo from `(changeset, path)` to `Latest`:
either the newest changeset at or before this one on the first-parent line
whose changes touch the path, or `Never`. `query/log.rs` fills it: a walk from
a changeset stops at the first remembered value or the first changeset that
touches the path, and remembers the answer for every changeset it passed, so
asking again from anywhere on that stretch costs one lookup. A walk cut short
by `Log`'s `until` learns nothing about what lies below and remembers nothing.

The memo sits behind a `Mutex`, so queries stay `&self` and the server serves
them under its read lock. Two readers racing to fill one entry compute the
same value, so a lost race only repeats work. The lock ignores poisoning: the
memo only ever holds values that are true of the log.

A value per path, rather than one map per changeset of every changed path to
its previous change, keeps a query's cost to the path it asks about: filling a
per-changeset map walks back as far as the least recently changed of all its
paths.

## Operational constraints

- **Memory only.** Values live next to the in-memory log and are lost with it.
- **Path history grows with use.** The memo holds one entry per changeset a
  walk passed, per path asked about, and is never trimmed. That is bounded by
  the work queries have done; persistence (phase 4) will need an eviction or
  storage policy.
- **Rarely changed paths.** The first query for a path untouched for a
  million changesets walks a million steps to prove it; the memo makes every
  later query free.
  Persisting them, and rebuilding them on start, is phase 4's job.
- **Cost.** An eager kind runs on every append, so it must cost at most
  O(changes × path depth + log n), never the length of history.
  `Generation` costs O(parents); `SkipList` reads one older list per entry,
  O(log n), and tests pin that count at 10 and at 10,000 changesets.
- **Memory.** A skip list holds up to 64 ids per changeset. That is fine in
  memory; persistence will need to reconsider it.
