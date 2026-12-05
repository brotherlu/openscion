# 3. Read git through the git binary

- **Status:** Accepted
- **Date:** 2026-12-05

## Context

Git ingestion ([`graftwood-git-ingestion.md`](../specs/graftwood-git-ingestion.md))
reads a repository's first-parent history: the chain of commits, each commit's
headers and message, and the trees and blobs behind it. There are three ways to
do that from Rust:

- **`gix`** is pure Rust and reads packfiles itself, at the price of a large
  dependency tree, its own MSRV, and a fast-moving API.
- **`git2`** binds libgit2, a C library, which adds a native build and a second
  implementation of git's formats that can disagree with the real one on
  repositories it does not know (SHA-256, newer pack features, alternates).
- **The `git` binary**, driven as a subprocess, is the reference implementation
  of every format it reads, and importing from git already assumes it is
  installed.

## Decision

Run `git`. Two long-lived children do the reading: `git rev-list --first-parent
--reverse` for the chain, and `git cat-file --batch` for every object. The
importer parses commit and tree objects itself and diffs trees itself.

A spike on a fixture repository ruled out `git diff-tree --stdin` for the diffs:
it prints nothing for a commit with no changes, so on a pipe that stays open the
records of one commit cannot be told from the next, and `-m --first-parent`
still prints a merge's diff against every parent. Reading trees and diffing them
in the importer needs no framing and makes the first-parent rule explicit.

The importer requires git 2.30 or later (for `--end-of-options` and
`rev-parse --show-object-format`) and names the version when it is older. It
sets `GIT_OPTIONAL_LOCKS=0` and never runs a command that writes.

## Consequences

- No new Rust dependency, and no new license, MSRV, or native-build question.
- SHA-1 and SHA-256 repositories, packfiles, alternates, and shallow clones read
  exactly as git reads them.
- `git` must be on the `PATH`; its absence is a `GitFailed` error that says so.
- The parsers for commits and trees are ours and must be tested against real
  repositories, which the fixture helper in `src/git/fixture/` does with the
  real `git`.
- Reading throughput is bounded by pipe round trips; the benchmark in the plan's
  last task measures it.
