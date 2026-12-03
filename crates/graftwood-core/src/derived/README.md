# Derived data

Values the engine computes for each changeset and never stores in it: a
changeset's generation number and first-parent skip list today, and its path
history in a later task of
[`docs/plans/graftwood-derived-data.md`](../../../../docs/plans/graftwood-derived-data.md).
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

The root tree is a derived kind in the spec but predates this module. It stays
in the log entry rather than being migrated.

## Operational constraints

- **Memory only.** Values live next to the in-memory log and are lost with it.
  Persisting them, and rebuilding them on start, is phase 4's job.
- **Cost.** An eager kind runs on every append, so it must cost at most
  O(changes × path depth + log n), never the length of history.
  `Generation` costs O(parents); `SkipList` reads one older list per entry,
  O(log n), and tests pin that count at 10 and at 10,000 changesets.
- **Memory.** A skip list holds up to 64 ids per changeset. That is fine in
  memory; persistence will need to reconsider it.
