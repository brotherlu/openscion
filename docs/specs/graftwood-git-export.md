# Graftwood git export

- **Status:** Draft
- **Owner:** Maintainers
- **Parent spec:**
  [`graftwood-architecture.md`](graftwood-architecture.md#delivery-phases)
- **Data model:** [`graftwood-data-model.md`](graftwood-data-model.md)
- **Builds on:** [`graftwood-git-ingestion.md`](graftwood-git-ingestion.md),
  whose `git.*` metadata keys this spec reads
- **Phase:** 7 of the delivery phases

This spec covers writing Graftwood history out as git commits. It adds `gw git
export`, which turns a ref's history into a git branch in a repository the
caller names, and it records the changeset-to-commit mapping in that
repository. The server, the protocol, and the data model do not change.

## Problem

Adopting a new source control system means giving up the tools around the old
one: code hosts and their review UI, CI that clones from git, editors and
scripts that expect a `.git` directory, and the freedom to leave. A team that
cannot get its history *out* of Graftwood will not put it in. Export makes
adoption reversible and lets Graftwood run beside git: work lands in
Graftwood, a branch in git follows it, and everything that only speaks git keeps
working.

## Goals

- **Export a ref's history as a git branch**, one commit per changeset, with the
  same trees, in log order.
- **Be deterministic.** Exporting the same changeset with the same parent
  commits produces the same git commit id, in any repository, on any day.
- **Round-trip.** A repository imported with [`gw git
  import`](graftwood-git-ingestion.md) and exported back reproduces the original
  commit ids for every imported commit it still has the inputs for, and creates
  nothing new in the repository it came from.
- **Be incremental and idempotent.** A second export adds only the changesets
  that are new, and one with nothing new changes nothing.
- **Never rewrite git history.** Export only fast-forwards its branch.
- **Keep the mapping with the repository it describes.** The changeset-to-commit
  map is stored in the git repository, not on the server.
- **Cost the change, not the tree.** Each commit's cost is proportional to its
  changes.

## Non-goals

- **Pushing.** Export writes a local git repository. `git push` is the user's.
- **Taking writes from git.** Commits made in git come back through import, onto
  an import ref, and are landed by the existing operations. See
  [Open questions](#open-questions) for the loop this creates.
- **Exporting server data that git has no place for**: derived data, refs other
  than the one asked for, and changeset ids as git ids.
- **Submodules, LFS, and history rewriting** (filter-branch, signing the
  exported commits).
- **A git server.** Serving the git protocol from Graftwood is not planned.

## Proposed behavior

```sh
gw git export <git-repo> [--ref NAME] [--branch NAME] [--paths PREFIX]
              [--email-domain DOMAIN] [--strict] [--verify] [--dry-run]
              [--server URL]
```

`<git-repo>` is an existing git directory, bare or not, or a new one created by
`--init`. `--ref` (default the working copy's ref) is the Graftwood ref to
export and `--branch` (default `graftwood/<ref>`) the git branch that follows
it. `--paths` exports only that subtree, as a repository whose root is the
prefix. The command never touches a working tree, the index, or `HEAD`, only
objects, the branch, and the notes ref below.

### What one changeset becomes

For each changeset reachable from the ref, in log order, `gw` creates one git
commit.

| Changeset | Git commit |
| --- | --- |
| snapshot (the root tree) | the commit's tree, built from the first parent's tree plus the changeset's `changes` |
| `file`, `executable`, `symlink` | modes `100644`, `100755`, `120000` |
| `parents[0]` | the first parent commit |
| `parents[1..]` | further parents, each mapped to its commit (merge changesets) |
| `message` | the commit message, byte for byte, with nothing added |
| `author` | the author and committer ident, below |
| `created_at` | the commit time, in whole seconds, timezone `+0000` |
| `metadata` | the commit's note, below, not the message |

A commit's tree is built by applying the changeset's changes to the first
parent's git tree, rewriting only the trees on the changed paths, so the cost of
a commit is proportional to its changes and the depth of its paths. Blobs are
fetched in batches with `GetObjects` and written once.

Empty directories do not exist in either system, and an empty root tree is an
empty git tree.

### Identities and dates

- **Imported changesets** carry `git.author` and `git.committer`. Export writes
  those ident lines as they were, including their original time and timezone.
- **Native changesets** have a free-form `author`. If it is of the form `Name
  <email>` it is used as is. Otherwise the name is the author string and the
  email is the string lowercased, with every run of characters other than
  letters and digits replaced by `-`, at `--email-domain` (default
  `graftwood.invalid`). The committer is the author, and the time is
  `created_at`.

The result is a pure function of the changeset, so the same input gives the same
commit id.

### Reusing the original commit

An imported changeset names the commit it came from in `git.commit`. Export
reuses that commit instead of building a new one when **both** hold:

1. the repository has the commit, and
2. the changeset has no `rebased-from` key.

The second condition matters. Landing rebases a changeset onto a new parent and
copies its metadata, so a rebased changeset still says `git.commit` while its
content differs from that commit's. A rebased changeset is built like a native
one, from its own parent and changes, but keeps its `git.author` and
`git.committer` idents.

When a commit is built for an imported merge changeset, the parents listed in
`git.merged-parents` are added after the first parent if, and only if, the
repository holds every one of them. Exporting back into the repository the
history was imported from therefore recovers each merge as it was; into a fresh
repository, merges become single-parent commits whose trees are still right.

Together these give the round trip: an unrebased imported commit exports to
itself, and a linear, unsigned history exported into an empty repository gets
the original ids, because trees, parents, idents, and messages are all
recovered. Signatures cannot survive: nothing signed the new commit.

### The mapping

The map is a git **notes** ref, `refs/notes/graftwood`, with one note per
exported commit, written once per run as a single notes commit.

```text
changeset <64-hex id>
lsn <n>
<metadata key>: <value>       (one line per metadata entry, in key order)
```

- The first line is the map: commit to changeset. Export reads the whole notes
  ref at the start to learn which changesets are already exported, and writes
  the new notes only after the branch update succeeds.
- The remaining lines carry what git has no field for (`rebased-from`,
  `reverts`, review links), so `git log --notes=graftwood` shows it.
- Because commit ids are deterministic, a lost or stale notes ref costs
  recomputation, not correctness: export recomputes the ids and finds the same
  commits already present.

### Where it writes

Export writes the branch named by `--branch` and the notes ref, and nothing
else. The branch moves only forward:

- The first export creates the branch.
- A later export finds the branch's tip in the notes, takes that changeset as
  the point to continue from, and exports the changesets after it.
- If the tip commit is not in the notes (someone committed to the branch in
  git), or its changeset is not an ancestor of the ref's current tip (the ref
  was moved non-fast-forward), export fails with `Diverged` naming the commit
  and the changeset, and writes nothing. A different `--branch` is always
  available.
- The branch update is a compare-and-swap against the value read at the start,
  so two exports into one repository leave one correct history.

### What is not exported

| Not exported | Why |
| --- | --- |
| a path with a `.git` component, in any letter case, or `.gitmodules` as a symlink | git refuses such trees, and a repository containing them is a known attack on tools that check out its contents |
| paths git cannot name on this platform | nothing to write |
| files above git's limits | the same |

Each is counted in the summary, recorded in the commit's note as `export.skipped`,
and, with `--strict`, fails the run before anything is written. `--verify` builds
every tree from the snapshot instead of from the parent's tree, and compares:
slow, and a check that the incremental path is right. `--dry-run` reads, plans,
and reports, and writes nothing.

## Invariants and constraints

- **Trees equal snapshots.** The tree of every exported commit equals its
  changeset's snapshot, less the paths in the table above.
- **Determinism.** The commit id is a function of the changeset, the mapped
  parent commits, and which recorded merged parents the repository holds.
- **Fast-forward only.** Export never rewrites or deletes a git commit or moves
  a branch backward.
- **The server is read-only to export.** Export calls only read operations.
- **No cycle with the original.** An unrebased imported changeset exports to its
  own `git.commit`.
- **Only two things written.** The branch and `refs/notes/graftwood`.
- **Safe to interrupt.** Objects written before a failure are unreferenced until
  the branch moves; the branch and notes move last.

## Acceptance criteria

- Import a fixture repository, export it into the same repository: no new commit
  is created and the branch equals the original.
- Export that history into an empty repository: for a linear, unsigned history
  every commit id equals the original's; with merges, trees equal and the
  single-parent form is documented.
- Export a native history with an author that is `Name <email>` and one that is
  not: idents and commit ids are as specified, and a second run on another day
  gives the same ids.
- A second export adds only new changesets; with nothing new it writes nothing,
  not even a notes commit.
- A rebased imported changeset exports a new commit with its own tree, not the
  original commit, and its note carries `rebased-from`.
- A branch with a foreign commit, and a ref moved backward, fail with
  `Diverged` and change nothing.
- A path with a `.git` component is reported and skipped; `--strict` fails first.
- `git fsck` passes on the exported repository, and `git log --first-parent`
  matches the Graftwood `Log` for the ref.
- `--verify` agrees with the incremental export on a randomized history of edits,
  renames, deletions, file/directory swaps, and merges.
- Exporting 10,000 changesets costs time proportional to their changes:
  a `graftwood-bench` scenario compares with `git fast-import`, results in
  `benchmarks/README.md`.

## Open questions

- **The loop through import.** After export, a team pushes the branch, others
  commit on it, and `gw git import` brings those commits back. The commits
  Graftwood exported would be imported again as new changesets, duplicating its
  own history. The likely rule: import consults `refs/notes/graftwood`, and a
  commit with a note maps to the changeset it names instead of creating one.
  That needs the map available at import time, and a decision for what happens
  when that changeset is not on the import ref's first-parent chain. Settle
  with phase 6's spec before either is accepted.
- **Writing git objects.** Options: `gix`, `git2`, or `git` as a subprocess
  (`fast-import` writes a stream of trees and commits and reports the ids).
  `fast-import` is the least code and needs `git` installed; `gix` needs
  nothing external. Decided together with ingestion's reader, in one ADR.
- **Notes size.** One note per commit is fine at the sizes tested; a notes tree
  of millions of entries makes reading all of it at the start slow. A narrower
  read (only the notes for the commits near the tip) is the lever.
- **Large histories.** Whether the first export of a very long history should
  stream through `fast-import` in one pass, and what resuming a failed first run
  looks like.
- **Exporting a path prefix.** `--paths` makes a repository whose history is only
  the commits that touched the prefix. Whether those commits keep their ids
  across runs when the prefix changes is a decision for the plan.
