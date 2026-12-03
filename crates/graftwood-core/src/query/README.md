# Queries

The history and snapshot questions Graftwood answers on the server, without a
checkout: `IsAncestor`, `MergeBase`, the snapshot reads `Stat`, `ListTree`,
and `ReadFile`, `Diff`, and `Log` by range and by path, from tasks of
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

**Path order** (`order.rs`) is the byte order of full paths, which listings
and diffs both come out in. A tree sorts its entries by name alone, so a
directory `foo` sorts before a sibling `foo.rs` while every path beneath it
sorts after. A walk that visits each directory as though it were named `foo/`
comes out in byte order, and in that order every path beneath a directory is
contiguous, so an `after` cursor skips every subtree wholly before it without
reading it.

**Listings** use that walk, and a recursive one lists files only, so
directories never break the order. A page reads only the trees it lists plus
one more to learn whether a next page exists.

**Diff** walks both root trees together in path order, merging each pair of
directories by entry. A subtree whose id is equal on both sides is skipped
unread, so one change in a large tree reads only the trees on its path. A
directory on one side only is read down to its files, each a `Delete` or an
`Upsert`. A file and a directory with the same name sort apart (`foo` against
`foo/`), so a file replaced by a directory comes out as a `Delete` of the file
and an `Upsert` per file beneath, already in path order. Path prefixes match
by whole components, and the walk never enters a directory that cannot hold
a match. The changes are exactly what a changeset on top of `from` needs to
reproduce `to`.

**Paging.** `paging.rs` holds each operation's default and maximum page size
and rejects a `limit` of zero or above the maximum with `LimitExceeded`.

**Log** (range form) walks `from`'s first-parent line newest first, stopping
before `until`. It first checks `until` against the line through the skip
list, in O(log n), and fails with `NotOnFirstParentLine` when it is not on
it, so the walk never runs on to the root looking for it. A page reads one
parent per changeset it returns; `next` is the first changeset not returned,
passed back as `from`.

**Log with a path** returns only the changesets whose changes touch the path
or anything beneath it, by whole components. Each step asks path history (see
`derived/README.md`) for the newest change at or before the cursor: a memo
lookup when the stretch was walked before, otherwise a walk that costs the
distance to that change. A page ends as soon as it is full, and its `next` is
the parent of its last changeset, so the page after may be empty: learning
whether an older change exists could mean walking to the root.

## Public surface

`Repository::is_ancestor`, `Repository::merge_base`, `Repository::stat`,
`Repository::read_file`, `Repository::list_tree`, `Repository::diff`,
`Repository::log`, and `Repository::log_path`. The two `Log` forms take plain
arguments rather than a `LogRequest`; the server picks one by whether the
request names a path. `merge_base` returns
`Option`: `None` is the protocol's "no common ancestor", which cannot occur in
one repository because every changeset descends from its one root.

## Operational constraints

- **Cost.** `is_ancestor` reads at most the changesets between the two
  generations that are reachable from the descendant; `merge_base` reads only
  what lies above the merge base on either side. Neither depends on history
  below the answer.
- **Snapshot reads** cost one tree per path component; a listing page costs
  the trees it lists plus the path down to its cursor.
- **Log** costs O(log n) for the `until` check plus one changeset per entry
  returned. With a path, a page costs the distance back to its last change the
  first time, and a memo lookup per entry after that.
- **Diff** costs the trees that differ between the two snapshots, plus the
  whole of any directory that exists on one side only.
- **Criss-cross merges.** `merge_base` returns one best common ancestor.
  Callers that need all of them, such as a future three-way merge, need a
  different operation.
