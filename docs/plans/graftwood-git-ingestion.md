# Plan: Git ingestion

- **Status:** Done (phase 6)
- **Specification:**
  [`../specs/graftwood-git-ingestion.md`](../specs/graftwood-git-ingestion.md)
- **Builds on:** [`graftwood-client-daemon.md`](graftwood-client-daemon.md)
- **Followed by:** git export (phase 7), which reads the `git.*` keys this
  phase writes.

## Goal

Add `gw git import`: read a git repository's first-parent history with the
`git` binary and create one changeset per commit on a Graftwood ref, resumably,
with the `git.*` provenance keys and a report of everything that could not be
represented. The server and the protocol do not change.

## Non-goals

As in the spec: the full commit graph, refs and tags, writing to git, a
long-running follower, client-supplied dates, and submodule contents. Export is
phase 7.

## Decisions to confirm in review

1. **`git` is run as a subprocess** (task 1, recorded in ADR 0003). Two
   long-lived children do all the reading: `git rev-list --first-parent
   --reverse` and `git cat-file --batch`. Trees are diffed by the importer
   itself. Compared with `gix` and `git2`: no new dependency, no
   MSRV or license question, no C build, and the same packfile, alternates,
   and SHA-256 support git itself has. The cost is that `git` must be on the
   machine, which importing from git already assumes. Task 1 began with a
   spike on a fixture repository, which changed the design: `git diff-tree
   --stdin` prints nothing for a commit with no changes, so on a pipe that
   stays open there is no way to tell where one commit's records end, and
   `-m --first-parent` still lists a merge's diff against every parent. Reading
   trees with `cat-file` and diffing them in the importer (descending only into
   subtrees whose ids differ, as the spec's cost section says) has no framing
   problem, makes the first-parent rule explicit, and leaves the diff a pure
   function.
2. **No `HasObjects`.** The API spec lists it, the server never got it, and
   this spec forbids a new route. The importer deduplicates blobs by git blob
   id for the run and sends batches to `PutBlobs`, which already stores an
   existing object as a no-op. A resumed run uploads only the new commits'
   blobs, so the server is never asked about objects it holds.
3. **Graftwood blob ids are computed by hashing content**, so every blob is
   read once, through `cat-file --batch`, and a `git blob id -> ObjectId` map
   (kept for the run) avoids reading a blob that appears in many commits twice.
4. **The ref moves in checkpoints, not once at the end.** A changeset's id
   includes the server-assigned `created_at`, so re-creating one after an
   interruption gives a different id and leaves the first as an unreferenced
   orphan. Moving the ref every 500 changesets, always by compare-and-swap from
   the value the previous checkpoint wrote, bounds that waste to one
   checkpoint and makes a killed import resumable. A changeset that is created
   and never referenced is harmless, and the summary says how many were
   created.
5. **A commit with more than `MAX_CHANGES` (100,000) changes fails**, with the
   count and the commit id, before anything of it is written. The usual case is
   a first commit of a very large tree. Splitting one commit across several
   changesets would break the one-commit-one-changeset invariant that export
   relies on; a `--split-large` mode is a later decision.
6. **`--paths PREFIX` keeps full paths.** Only changes under the prefix are
   imported, in their original locations, so a sparse import is the same
   snapshot a sparse checkout of the full import would show.
7. **Author is `Name <email>`** as in the spec, mapped through
   `--author-map FILE` (lines of `old = new`, matched on the whole ident
   string, then on the email alone), unmapped idents kept as they are.
8. **New errors:** `NotAnImportRef`, `Diverged { recorded, tip }`,
   `GitFailed { command, stderr }`, `TooManyChanges { commit, count }`, and
   `SkipsRefused` for `--strict`. They are client-side, so no protocol change.
9. **A repository holds one root, so a git import needs an empty one** (found
   in task 7). The server rejects a second changeset with no parents. The
   importer records its root in the ref the moment it creates it, so two imports
   racing into an empty repository resolve (the loser sees the ref appear and
   starts over from it), and a repository that already has history fails with
   `RepositoryNotEmpty` instead of a server error. The spec's "refuses" for a
   non-empty log is now this error; importing into a repository that has
   native history would need a way to graft a root, which is not in this phase.
10. **The importer lives in the `graftwood` crate** under `src/git/`, because
   it only needs the client API and the CLI.

## Design

```text
crates/graftwood/src/git/
├── mod.rs        public surface: import(), GitImport options, Summary
├── commit/       parse a raw commit object: tree, parents, author, committer,
│                 encoding, message; strip gpgsig and mergetag headers
├── tree/         parse tree objects; diff two trees into entries; mode mapping
├── reader/       the two children, a fixture-repo test helper
├── plan/         commit + entries -> CreateChangeset, metadata, skips
├── resume/       find the last imported commit and check it is an ancestor
├── ingest/       the loop: batches, uploads, changesets, checkpoints
└── authors/      the --author-map file
crates/graftwood/src/commands/git_import.rs   the command, the summary
```

**Data flow.** `rev-list` gives the first-parent chain after the resume point.
For each commit, `cat-file` yields its raw bytes (for the headers and message),
and the trees of its first parent and of itself are diffed, reading only the
subtrees whose ids differ (parsed trees are cached by id, since one commit's
tree is the next one's parent tree). Blobs
for the `A` and `M` entries are read through `cat-file`, hashed, and queued;
when the queue passes 64 MiB it is sent as one `PutBlobs` call. The changeset
is created with the parent from the previous iteration, and every 500th ends
with a ref swap.

**Pure first, then I/O.** Parsing (`commit`, `raw`), planning (`plan`), and the
author map take bytes and return values, so tests need no repository. Only
`reader` and `ingest` touch `git` or the server.

**Test seams.** The fixture helper builds repositories with the real `git`
(`init`, `update-index --cacheinfo`, `commit-tree` with fixed idents and dates),
so a test never depends on the developer's git configuration. Integration tests
run the importer against the in-process server used by the other `gw` tests and
compare each snapshot to `git ls-tree -r`.

## Tasks

### 1. ADR 0003 and the git reader spike

- Write `docs/adr/0003-read-git-through-the-git-binary.md`, Status Accepted
  after review, from decision 1.
- Failing tests in `src/git/reader/test.rs`, against a fixture repository with
  a rename, a deletion, an executable, a symlink, a merge, and an empty commit:
  `rev_list_follows_first_parents_oldest_first`,
  `cat_file_returns_a_commits_raw_bytes`,
  `cat_file_returns_trees_and_blobs_by_id`, `a_missing_object_is_reported_not_fatal`,
  `a_missing_branch_is_a_git_failed_error`, `a_directory_that_is_not_a_repository_is_a_git_failed_error`.
- Implement `Reader` (spawn, stdin/stdout framing, drop kills the children) and
  `Error::GitFailed`.
- Verify: `cargo test -p graftwood git::reader`.

### 2. Parse commits

- Tests in `src/git/commit/test.rs` on raw bytes: author and committer idents
  with seconds and offset, a commit with `encoding`, with `gpgsig` and
  `mergetag` headers (ignored, not an error), several parents, a message that
  is not UTF-8 (an `Error` the importer turns into a skip of the whole message
  encoding, see task 5), and a truncated object.
- Implement `GitCommit { tree, parents, author, committer, encoding, message }`.

### 3. Parse and diff trees

- Tests in `src/git/tree/test.rs`, on raw tree bytes (SHA-1 and SHA-256 widths):
  an added, modified, deleted, and type-changed file (file to symlink), modes
  `100755`, `120000`, `160000`, a file replaced by a directory and the reverse,
  paths with spaces and non-UTF-8 bytes, a path component over 255 bytes, an
  identical subtree id never being read, a truncated tree, a malformed mode;
  and every commit of a real history compared with `git diff-tree`.
- Implement `parse`, `diff(old, new, load) -> Diff`, `Entry`, the mode
  mapping (anything else to `100644` or `100755`), and `Skip { path, reason }`
  for submodules and invalid `RepoPath`s.

### 4. Authors

- Tests in `src/git/authors/test.rs`: a whole-ident match beating an email
  match, comments and blank lines, a duplicate key, a line without `=`.
- Implement the map and `Name <email>` formatting.

### 5. Plan one commit

- Tests in `src/git/plan/test.rs` (no repository): a modification, an
  executable becoming a file, a file replaced by a directory and the reverse
  (`Delete` plus `Upsert`s, no path twice), a commit whose only change was
  skipped (no changeset, recorded), a merge (`git.merged-parents`), `encoding`
  and `git.skipped` appearing only when present, `--paths` filtering, a commit
  over `MAX_CHANGES`.
- Implement `plan(commit, entries, blobs, options) -> Planned`.

### 6. Resume

- Tests in `src/git/resume/test.rs` against the in-process server: an absent
  ref starts at the root; a ref whose tip carries `git.commit` resumes after it;
  a tip with no `git.commit` is `NotAnImportRef` (as the spec says, the tip
  itself must be an imported changeset, so a native change on top is refused
  rather than walked past); a recorded commit that is not an ancestor of the
  branch, that the repository does not have, or that is only on a merged side
  branch is `Diverged`.
- Implement `resume(client, reader, ref, branch_tip)`, which also returns the
  pending commits, using `get_ref`, `changeset`, and `git merge-base
  --is-ancestor`.

### 7. The import loop

- Tests in `src/git/ingest/test.rs` (the command's own tests, in task 8, drive
  the same thing through the CLI): every snapshot equals `git ls-tree -r`; a
  second run creates nothing; new commits import only those; a run killed after
  a checkpoint resumes without losing or duplicating a commit; two concurrent
  imports leave one correct history; `--dry-run` writes nothing, neither to the
  server nor to the repository; blobs shared by many commits are uploaded once.
- Implement `ingest`: batching, checkpoints by compare-and-swap, retry from the
  new tip after a lost swap, and `Summary` (commits seen, changesets created,
  commits with none, skips by reason, orphans).

### 8. `gw git import`

- Tests in `src/cli/test.rs` and `tests/git_import.rs`: the flags, `--strict`
  failing before the first write, the summary text, `--branch` and `--ref`
  defaults, exit codes for each new error.
- Implement `Command::Git` with `GitCommand::Import`, `commands/git_import.rs`,
  and the summary printer. Update the `gw` README and `--help`.

### 9. Benchmark and close-out

- Add a `git-import` scenario to `graftwood-bench` (a history of 1,000 commits
  of a few files each, then 10,000) against `git fast-export | wc`, with a
  budget on relative cost in `--check`, and the results in
  `benchmarks/README.md`.
- Set the spec to Implemented, this plan to Done, tick the checklist, update
  `ROADMAP.md`, `docs/specs/README.md`, `docs/plans/README.md`, and the
  architecture spec's phase 6 entry; note the deviations (no `HasObjects`,
  checkpoints) in the spec.

## Verification

Per task: `cargo test -p graftwood git::` and the four contract commands. Before
each pull request: `cargo fmt --all -- --check`, clippy with `-D warnings`,
`cargo build --all-targets --all-features`, `cargo test --all-features`,
rustdoc with `-D warnings`, `.github/scripts/check-file-coverage.sh 90`,
`cargo deny check`, and the 1.89 build.

## Risks

- **The git commands' output across versions.** `rev-list` and `cat-file
  --batch` have been stable for a decade; CI runs the macOS and Linux git builds,
  and the importer checks `git --version` is at least 2.30 and says so.
- **Process throughput** on a history of 100,000 commits. The two children are
  long-lived; task 9 measured it (see the benchmark README), and the cost that
  mattered was in the importer's tree comparison, which was fixed.
- **Memory** for the blob-id map. It holds 32 + 20 bytes per distinct blob; a
  repository of ten million blobs needs about 500 MB. It is dropped at each
  checkpoint boundary only if memory becomes the problem, which task 9 would
  show.
- **A very large blob** is read whole to be hashed. Files over the server's
  1 GiB request limit are skipped and reported, as the spec says.

## Checklist

- [x] 1. ADR 0003 and the git reader
- [x] 2. Commit parsing
- [x] 3. Tree parsing and diffing
- [x] 4. Author map
- [x] 5. Planning one commit
- [x] 6. Resume
- [x] 7. The import loop
- [x] 8. `gw git import`
- [x] 9. Benchmark and close-out
