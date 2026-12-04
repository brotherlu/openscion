# Rebase

Replaying one changeset's changes onto another, from tasks of
[`docs/plans/graftwood-rebase-landing.md`](../../../../docs/plans/graftwood-rebase-landing.md).
The behavior is specified in
[`docs/specs/graftwood-rebase-landing.md`](../../../../docs/specs/graftwood-rebase-landing.md).
This module holds the planner and, on top of it, `Rebase`; `Revert` and `Land`
build on the same planner in later tasks.

## Design

**Plan, then apply.** `Repository::plan_rebase(changeset, onto)` only reads. It
answers with a `RebasePlan`: `Create(request)`, a `CreateChangeset` to append,
or `Unchanged(id)`, the changeset that already holds the result. A changeset is
immutable, so a plan made against a fixed `onto` stays valid however much is
appended before it is applied. That is what lets a server plan under the read
lock and take the write lock only to append.

**The rules** compare what the changeset's base `b` and the target `o` hold at
each changed path `p`, in path order:

1. equal: the change is **kept**;
2. `o` already holds what the change would leave there: **dropped**;
3. otherwise: **conflict**.

"Holds" is one of three things: nothing, a file (kind and blob), or a directory
(its tree id). Comparing directory ids is how a change that replaces a
directory with a file conflicts with anything `o` changed beneath it, without
reading the directory.

A kept `Upsert` must also fit `o`. If `o` holds a file where the path needs a
directory (`a/b` when `a` is a file), the upsert conflicts, unless a kept
`Delete` of that file travels with it, which is how one changeset turns a file
into a directory. Every conflicting path is reported, in path order, as
`Error::MergeConflict`, and nothing is created.

**The result** is one request: the kept changes on top of `o`, with the
changeset's author and message, its other parents after `o` (so a rebased merge
keeps its ancestry), and its metadata plus `rebased-from`. When `o` is already
the changeset's first parent, the answer is the changeset itself; when nothing
is kept, it is `o`.

**Cost.** `lookup` walks one path through one root tree, reading one tree per
component, once for `b` and once for `o`. Planning reads O(changes × depth)
trees and one changeset, and never the history between `b` and `o`; a test
counts the same reads at 10 and at 10,000 changesets apart.

**Rebase** is plan, then apply: `Repository::rebase` appends the planned request,
or appends nothing and names the changeset that already holds the result. A
conflict appends nothing. The answer's `created` says whether the log grew:
under a fixed clock a repeated rebase builds a changeset the log already
holds, which it deduplicates, so the second call reports `created: false`.

## Public surface

`Repository::plan_rebase`, `Repository::rebase`, `RebasePlan`, and
`Error::MergeConflict`. The
planner itself is written against the crate-private `Source` trait (a
`History` and `Snapshots` view plus the stored changeset), so tests can count
reads.

## Testing

Unit tests cover each rule, file-versus-directory clashes both ways, every
conflict at once, the cases that create nothing, merges, and a root changeset.
A seeded randomized check replays every changeset onto every other in 300
random histories, which nest paths so changes turn files into directories, and
compares each answer with a brute-force model over whole-snapshot maps: the
same conflicting paths, or the same kept changes, parents, metadata, and
resulting snapshot. A failure prints the seed.
