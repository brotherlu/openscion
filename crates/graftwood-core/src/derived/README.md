# Derived data

Values the engine computes for each changeset and never stores in it: a
changeset's generation number today, and its first-parent skip list and path
history in later tasks of
[`docs/plans/graftwood-derived-data.md`](../../../../docs/plans/graftwood-derived-data.md).
The behavior is specified in
[`docs/specs/graftwood-data-model.md`](../../../../docs/specs/graftwood-data-model.md#derived-data).

## Design

```text
derive(kind, changeset) = f_kind( changeset, [derive(kind, p) for p in parents] )
```

- **`DerivedKind`** is the contract a kind implements: a stable `NAME`, a
  `VERSION`, the `Value` type, and a pure `derive` function from the changeset
  and its parents' values (in parent order) to the new value.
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
change freely. `Repository::generation` is the one accessor so far, because a
generation is part of the `ChangesetSummary` the protocol carries.

## Kinds

| Kind | Version | Parents | Mode | Value |
| --- | --- | --- | --- | --- |
| `Generation` | 1 | all | eager | `1 + max(parent generations)`; root is 1 |

The root tree is a derived kind in the spec but predates this module. It stays
in the log entry rather than being migrated.

## Operational constraints

- **Memory only.** Values live next to the in-memory log and are lost with it.
  Persisting them, and rebuilding them on start, is phase 4's job.
- **Cost.** An eager kind runs on every append, so it must cost
  O(changes × path depth) or less, never the length of history. `Generation`
  costs O(parents).
- **Which parents.** Every kind today reads all of its parents' values. Kinds
  that need only the first parent, starting with the skip list, will add that
  declaration to `DerivedKind` when they arrive.
