# Graftwood git ingestion

- **Status:** Implemented
- **Owner:** Maintainers
- **Parent spec:**
  [`graftwood-architecture.md`](graftwood-architecture.md#delivery-phases)
- **Data model:** [`graftwood-data-model.md`](graftwood-data-model.md)
- **Phase:** 6 of the delivery phases. Its counterpart is
  [`graftwood-git-export.md`](graftwood-git-export.md), phase 7.

This spec covers bringing a git repository's history into Graftwood as
changesets, and keeping it current as new git commits arrive. It adds `gw git
import` and defines the `git.*` metadata keys that record where a changeset
came from, which export (phase 7) reads back. The server, the protocol, and the
meaning of every existing operation stay as they are: ingestion is a client of
the API.

## Problem

Nobody starts with an empty repository. A team that wants to try Graftwood, or
move to it, has years of history in git, and `gw import` records only a
directory's current files as one changeset. Without a way to bring the history
in, adoption means losing blame, bisect, and `Log` for everything before the
switch. A team that keeps using git for a while (a trial, a gradual move, a
mirror for tools that only speak git) also needs the import to run again and
pick up where it stopped, not start over.

## Goals

- **Import a git repository's history** along a branch's first parent into a
  Graftwood ref, one changeset per git commit, in the same order.
- **Preserve what is representable**: file contents, the executable bit,
  symlinks, author, committer, dates, and message.
- **Say what is not.** Anything git holds that Graftwood cannot (submodules,
  non-UTF-8 paths, signatures) is reported by count and path, never silently
  dropped.
- **Be incremental and idempotent.** Running the import again imports only the
  commits that are new, and running it with nothing new changes nothing.
- **Record provenance in the changeset.** The git commit id and ident lines live
  in the changeset's `metadata`, so the mapping needs no separate store and
  survives with the changeset wherever it goes.
- **Import quickly.** Cost is proportional to the changes in the history, not to
  its commits times the tree size, and objects are uploaded in batches that skip
  what the server already holds.
- **Change nothing on the server.** No new route, no new payload, no protocol
  bump.

## Non-goals

- **Importing the whole commit graph.** First-parent only; see
  [Merge commits](#merge-commits).
- **Writing to git.** That is [export](graftwood-git-export.md).
- **A bridge in which git and Graftwood both accept writes to one history.**
  Import writes only its own ref, and export only its own branch; reconciling
  them is landing, which already exists.
- **Importing refs, tags, notes, stashes, or the reflog.** A tag is not
  imported; `--ref` names where a branch goes.
- **Reading git's packfile format ourselves.** See
  [Open questions](#open-questions).
- **Submodules.** Their contents live in other repositories.

## Proposed behavior

```sh
gw git import <git-repo> [--branch NAME] [--ref NAME] [--dry-run]
              [--paths PREFIX] [--author-map FILE] [--server URL]
```

`<git-repo>` is a git directory or a working tree. `--branch` (default: the
repository's `HEAD`) names the branch to import and `--ref` (default
`git/<branch>`) the Graftwood ref it feeds. The command talks to the server of
the working copy it is run in, or `--server`, as `commit` does.

### What one commit becomes

For each commit on the branch's first-parent chain, oldest first, `gw` computes
the file changes against the commit's **first parent's** tree and creates one
changeset with them.

| Git | Changeset |
| --- | --- |
| tree entry mode `100644` | `Upsert` kind `file` |
| mode `100755` | `Upsert` kind `executable` |
| mode `120000` | `Upsert` kind `symlink`, the blob holding the target |
| mode `160000` (submodule) | skipped and reported |
| other mode bits | normalized to `100644` or `100755`; git itself only records those |
| a file's removal | `Delete` |
| a file replaced by a directory, or the reverse | `Delete` plus `Upserts`, as the validity rules require |
| commit message | `message`, byte for byte when it is UTF-8 |
| author | `author`: `Name <email>`, mapped through `--author-map` when given |
| commit time | `created_at` is the server's; see [Dates](#dates) |
| commit id, idents, encoding | `metadata`, below |

A commit with no net file changes against its first parent (an empty commit, or
one whose only changes were skipped) creates no changeset: a changeset with one
parent and no changes is invalid. It is recorded as a skip, and the next commit
becomes the child of the previous changeset.

The first commit on the chain, or the first one under `--paths`, becomes a root
only if the ref's log is empty; otherwise the import refuses (see
[Where it writes](#where-it-writes)).

### Provenance metadata

Every imported changeset carries these `metadata` keys, which are part of the
changeset's id. They are the contract between ingestion and export.

| Key | Value |
| --- | --- |
| `git.commit` | the commit's id in the repository's hash (40 or 64 hex) |
| `git.author` | the raw author ident: `Name <email> <seconds> <±hhmm>` |
| `git.committer` | the raw committer ident |
| `git.encoding` | the commit's `encoding` header, only when present |
| `git.merged-parents` | the second and later parents of a merge commit, comma-separated, only when it had them |
| `git.skipped` | a count and a short list of what was skipped in this commit, only when something was |

`git.*` is reserved for these keys. The server stores metadata without
interpreting it, so nothing about the server changes.

### Merge commits

A merge commit becomes **one non-merge changeset** whose changes are the
difference from its first parent, which is what `git log --first-parent` and
`git diff first-parent..merge` show. The side branch's own commits are not
imported, so history stays a straight line and the log order is the first-parent
order. The other parents' ids are kept in `git.merged-parents`, so no
information about the shape of the graph is lost, only the side commits
themselves.

This is the same trade the data model makes: a trunk's history is its main line.
A team that wants side-branch commits as changesets can import that branch under
its own `--ref` too; a mode that imports the full graph with real merge
changesets is an [open question](#open-questions).

### Dates

`created_at` is assigned by the server when the changeset is created, so an
import made today stamps every changeset with today. The git author and
committer times survive in `git.author` and `git.committer`, and `Log` output
for an imported ref shows them. Making the server accept a client-supplied time
for imports, which would give old commits their real dates, is an
[open question](#open-questions); it would be a privileged operation, since a
client could otherwise rewrite the order in which history appears to have
happened.

### Where it writes

Import writes **only** the ref named by `--ref`, and only with a compare-and-swap
from the ref's value when the command started. Consequences:

- The first import creates the ref (expected: absent).
- A later import reads the ref's tip, walks first parents from it to the nearest
  changeset with a `git.commit` key, and continues from the git commit after
  that one. Nothing is stored outside the changesets.
- If the ref's tip is not an imported changeset (somebody landed a native change
  on it), the import refuses with `NotAnImportRef`. Native work belongs on
  another ref, and landing it onto the imported one is the user's decision.
- If the recorded `git.commit` is not an ancestor of the branch's tip (the
  branch was rewritten), the import refuses with `Diverged`, naming both ids,
  and writes nothing. Re-importing into a fresh ref is always available.
- If two imports race, the second loses the swap, retries from the new tip, and
  finds nothing to do.

### Skips, and what is reported

The command prints a summary: commits seen, changesets created, commits that
produced none, and counts by reason for everything skipped.

| Skipped | Why |
| --- | --- |
| submodule entries | no representation |
| paths that are not valid `RepoPath`s (non-UTF-8, a component over 255 bytes) | the data model's path rules |
| a file larger than the server's object limit | cannot be stored |

`--dry-run` does all the reading and the summary and writes nothing. Skips are
also recorded in the changeset's `git.skipped`, so the report survives the run.
`--strict` turns any skip into a failure before the first changeset is written.

### Cost

Reading is incremental: the changes of a commit are the difference between two
trees, computed by walking only the subtrees whose ids differ, so a commit that
touches one file reads a few trees however large the repository is. Blobs are
uploaded in batches: `HasObjects` first, then `PutBlobs` for what is missing, so
a repeated blob (a revert, a copy) is uploaded once. Changesets are created
sequentially, since each names the one before it.

## Invariants and constraints

- **Order.** Changeset order along `--ref` equals first-parent order on the
  branch.
- **Content equality.** For every imported changeset, its snapshot equals the
  git commit's tree, restricted to the representable entries.
- **Idempotence.** Importing the same commits twice produces the same log as
  importing them once.
- **No silent loss.** Every commit and entry that is not represented is counted
  in the summary.
- **One ref.** Import never moves any ref but `--ref`, and never with an
  unconditional update.
- **Provenance is the changeset's.** Nothing needed to resume or to export lives
  outside the log.
- **The git repository is read-only.** Import never writes to it.

## Acceptance criteria

All of these are tests: unit tests in `crates/graftwood/src/git/`, and
`crates/graftwood/tests/git_import.rs`, which runs the `gw` binary against a
real server and a real git repository.

- Importing a fixture repository with renames, deletions, executables, symlinks,
  a file replaced by a directory, and an empty commit gives a log whose every
  snapshot matches `git ls-tree -r` of the corresponding commit.
- A merge commit becomes one changeset with the first-parent diff and
  `git.merged-parents` set.
- Importing again with no new commits creates nothing; after new commits, only
  those are imported.
- A rewritten branch fails with `Diverged` and changes nothing; a ref with a
  native tip fails with `NotAnImportRef`.
- A submodule, a non-UTF-8 path, and an oversized file each appear in the summary
  and in `git.skipped`, and `--strict` fails before writing.
- Two concurrent imports into one ref leave a single, correct history.
- `--dry-run` writes nothing, and the repository on disk is unchanged by every
  mode.
- Importing a 10,000-commit repository's history costs time proportional to its
  total changes: a benchmark scenario in `graftwood-bench` compares against
  `git fast-export | wc`, and results go in `benchmarks/README.md`.

## Implementation notes

Where the implementation ([plan](../plans/graftwood-git-ingestion.md)) settled
something the draft left open, or differs from it:

- **Git is read through the `git` binary** ([ADR 0003](../adr/0003-read-git-through-the-git-binary.md)):
  `rev-list --first-parent` and `cat-file --batch`. Trees are parsed and
  diffed by the importer, because `diff-tree --stdin` prints nothing for an
  unchanged commit, so its records cannot be framed on an open pipe.
- **No `HasObjects`.** The server has no such route and this spec adds none, so
  blobs are deduplicated by git blob id for the run and sent to `PutBlobs`,
  which stores an existing object as a no-op.
- **The ref moves in windows, not once.** A changeset's id includes the
  server-assigned `created_at`, so one created and never recorded cannot be
  created again identically. Every 500 commits the ref moves by
  compare-and-swap from the value the previous window left, so an interrupted
  import resumes from the last window and wastes at most one. A lost swap
  counts the window's changesets as orphaned and starts over from the ref's new
  value.
- **A repository holds one root,** so a git import needs an empty repository: a
  second parentless changeset is rejected by the server. The importer records
  its root in the ref at once so that two imports racing into an empty
  repository resolve, and reports `RepositoryNotEmpty` when the repository
  already has history. Grafting a git history onto native history would need a
  way to create a second root, which is not here.
- **`NotAnImportRef`** is raised when the ref's tip itself has no `git.commit`;
  a native change on top is refused, not walked past.
- **A commit that changes more than 100,000 files** fails with
  `TooManyChanges`, naming the commit, before anything of it is written; it is
  not split across changesets, because export relies on one commit being one
  changeset.
- **`--paths` keeps full paths.** Only changes at or under the prefix are
  imported, in their original locations.
- **Commit text that is not UTF-8** (message, idents, encoding name) is kept
  with replacement characters and reported as a skip, since what was stored
  cannot be reproduced from what was kept. A directory whose name is not a
  valid path is one skip, not one per file.
- **The importer is `graftwood`'s `src/git/`**, a client of the API; the server
  and protocol are unchanged.

## Open questions
- **Client-supplied dates.** Should import be able to set `created_at`? It gives
  correct history dates, and it needs an authenticated, privileged form of
  `CreateChangeset`, which belongs with access control.
- **The full graph.** An `--all-parents` mode would import every commit
  reachable from the branch in topological order, with real merge changesets.
  It makes `IsAncestor` and `MergeBase` match git, and multiplies the import by
  the size of the side history.
- **SHA-256 repositories.** `git.commit` is 64 hex for them. Nothing else
  changes, and export must not compare a SHA-256 id against a SHA-1 repository.
- **Following a branch.** Whether `gw git import` should be able to stay running,
  or a scheduled re-run is the whole story.
- **Author mapping.** `Name <email>` is a convention in this spec, and the data
  model's `author` is free-form. A mapping file lets a team turn emails into the
  identities its agents and people use elsewhere.
