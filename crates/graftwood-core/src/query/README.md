# Queries

The history and snapshot questions Graftwood answers on the server, without a
checkout: `IsAncestor`, `MergeBase`, and the snapshot reads `Stat`,
`ListTree`, and `ReadFile` today, then `Diff` and `Log` in later tasks of
[`docs/plans/graftwood-derived-data.md`](../../../../docs/plans/graftwood-derived-data.md).
The behavior is specified in
[`docs/specs/graftwood-api.md`](../../../../docs/specs/graftwood-api.md#history-and-ancestry).

## Design

Every query is a function over a crate-private trait for the read-only view
it needs: **`History`** for the log and its derived data (a changeset's
parents, generation, log position, and the first-parent lift), and
**`Snapshots`** for root trees, trees, and blobs. `Repository` implements both
and exposes each query as a public method. Writing queries against the
trait keeps them independent of how the log is stored, which phase 4 will
change, and lets tests implement it to count reads or to build histories a
repository would reject.

**Ancestry** walks parents newest first: a max-heap ordered by generation, then
by lowest log position. A changeset's generation is greater than every
parent's, so when the walk reaches a changeset it has already visited every
descendant of it that it will ever visit.

- `is_ancestor(a, d)` returns early on `a == d` and when `d`'s generation is
  not above `a`'s, tries the O(log n) first-parent lift, and otherwise searches
  all parents from `d`, never reading anything older than `a`'s generation.
- `merge_base(a, b)` paints changesets as reachable from `a`, `b`, or both,
  and returns the first one painted both ways. The heap order makes that the
  common ancestor with the highest generation, ties broken by the lowest log
  position, as the API spec requires. Its paint is final when it is popped, so
  the walk stops there and never expands anything below the merge base.

**Snapshot reads** resolve a path through the root tree one component at a
time, reading one tree per component. A path that is absent, passes through a
file, or names the wrong kind of entry is `NoSuchPath`, which the wire calls
`NotFound`.

**Listings** come out in path order: the byte order of full paths. A tree
sorts its entries by name alone, so a directory `foo` sorts before a sibling
`foo.rs` while every path beneath it sorts after. A recursive listing visits
each directory as though it were named `foo/`, which makes the depth-first
walk come out in byte order, and lists files only, so directories never break
that order. Because of the order, the `after` cursor skips every subtree
wholly before it without reading it, and a page reads only the trees it lists
plus one more to learn whether a next page exists.

**Paging.** `paging.rs` holds each operation's default and maximum page size
and rejects a `limit` of zero or above the maximum with `LimitExceeded`.

## Public surface

`Repository::is_ancestor`, `Repository::merge_base`, `Repository::stat`,
`Repository::read_file`, and `Repository::list_tree`. `merge_base` returns
`Option`: `None` is the protocol's "no common ancestor", which cannot occur in
one repository because every changeset descends from its one root.

## Operational constraints

- **Cost.** `is_ancestor` reads at most the changesets between the two
  generations that are reachable from the descendant; `merge_base` reads only
  what lies above the merge base on either side. Neither depends on history
  below the answer.
- **Snapshot reads** cost one tree per path component; a listing page costs
  the trees it lists plus the path down to its cursor.
- **Criss-cross merges.** `merge_base` returns one best common ancestor.
  Callers that need all of them, such as a future three-way merge, need a
  different operation.
