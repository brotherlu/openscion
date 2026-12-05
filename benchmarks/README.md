# Benchmarks

`graftwood-bench` times the operations developers and CI jobs actually wait for
on a deterministic synthetic repository, against git and against Graftwood,
and prints a Markdown table of median wall-clock times.

```sh
cargo run -p graftwood-benchmarks --release
cargo run -p graftwood-benchmarks --release -- --directories 50 --files-per-directory 200 --runs 5
# What the committed numbers and chart come from:
cargo run -p graftwood-benchmarks --release -- --runs 7 --spread --check --json 1k.json
cargo run -p graftwood-benchmarks --release -- --files-per-directory 1000 --runs 5 --spread --check --json 10k.json
cargo run -p graftwood-benchmarks --release -- --chart 1k.json 10k.json > docs/images/gw-benchmarks.svg
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--directories` | 10 | top-level directories in the fixture |
| `--files-per-directory` | 100 | files in each directory |
| `--file-bytes` | 4096 | size of every file |
| `--seed` | 1 | fixture seed; the same seed produces byte-identical files |
| `--runs` | 5 | runs per scenario; the report shows the median |
| `--workdir` | `target/graftwood-bench` | scratch directory, emptied before every run |
| `--spread` | off | also print each cell's fastest and slowest run |
| `--json FILE` | | write every run of every measurement to `FILE` |
| `--check` | off | exit non-zero if a budget on relative cost is exceeded (below) |
| `--chart FILE…` | | draw the chart from `--json` files, print the SVG, measure nothing |

## Scenarios

| Scenario | git | Graftwood (memory and durable) |
| --- | --- | --- |
| `import` | `init` + `add -A` + `commit` | `gw import`: hash, upload blobs, create the root changeset, create `main` |
| `commit-one-file` | `commit -a` after changing one file | `gw commit` after changing one file (it lands the changeset on the ref) |
| `full-clone` | `clone --no-local` | `gw clone`: trees level by level, then blobs in batches |
| `sparse-clone` | partial clone (`--filter=blob:none --sparse`) + `sparse-checkout set dir0000` | `gw clone --path dir0000` |
| `concurrent-commits` | not run: git has no server to land concurrent commits on | eight writers, each with a sparse working copy of its own directory and one file edited, run `gw commit` at the same moment against one ref; the time is until the last one has landed |
| `status` | `status --porcelain` after changing one file | `gw status --no-daemon` after changing one file: a walk of the tree |
| `status-watched` | not run | `gw status` through a node daemon that watches the working copy, after changing one file: the daemon's journal names the file, and nothing else is looked at |
| `commit-one-file-watched` | not run | `gw commit` through the same daemon, after changing one file |
| `git-import` | `fast-export main`, reading the history out and discarding it | `gw git import` of the same history into an empty server; the fixture's file count is the number of commits (see [Importing git history](#importing-git-history)) |

Setup a scenario does not measure — writing the fixture, the import a commit or
clone starts from, starting the server — runs before the clock starts. Both
backends' clones are checked byte for byte against the fixture in
`tests/scenarios.rs`.

## Results

Apple Silicon laptop, release build, 4 KiB files, `--runs 7` (1,000 files) and
`--runs 5` (10,000 files), measured 2026-12-04:

![Graftwood vs git on synthetic repositories](../docs/images/gw-benchmarks.svg)

| Scenario | git, 1k files | Graftwood, 1k | Graftwood durable, 1k | git, 10k files | Graftwood, 10k | Graftwood durable, 10k |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| import | 453 ms | 23.2 ms | 46.9 ms | 3,994 ms | 240 ms | 440 ms |
| commit-one-file | 72.8 ms | 1.6 ms | 19.4 ms | 28.6 ms | 11.6 ms | 37.4 ms |
| full-clone | 284 ms | 34.9 ms | 43.1 ms | 2,482 ms | 385 ms | 434 ms |
| sparse-clone | 106 ms | 4.8 ms | 5.5 ms | 395 ms | 41.6 ms | 48.9 ms |

How much to trust each cell is in [the spreads](#spreads), and the numbers are
checked against budgets in [Trusting the numbers](#trusting-the-numbers).

**Read the durable column first.** `graftwood` keeps everything in memory.
`graftwood-durable` runs the same scenarios against a server with a data
directory, so every object, changeset, and ref is written and flushed to disk
before the server answers, which is what a deployment would do. Its import was
**four times slower than git** (1.8 s against 0.44 s for 1,000 files; 17 s
against 3.9 s for 10,000) while each object was a file with its own flushes. The
segment object store writes a batch as one frame and flushes once, and the same
imports now take **47 ms and 437 ms, about nine times faster than git on this
laptop**, within a factor of two of the in-memory column. On Linux git's import
is several times faster too, and the lead is about four times (see
[Linux](#linux) and [Linux workstation](#linux-workstation)). The durable clones moved too, first because
the server's reads no longer open a file per object, and then because `gw` writes
the checkout's files on eight threads (see below).

**Git's `commit-one-file` on 1,000 files is the least stable cell**, and the spreads
below say how much: 16.5 to 76.3 ms in one run of seven. It read 72, 75, 33.5 and
17.3 ms on other days. That is the racily-clean index described below, not
anything Graftwood does, so the ratio to git on that row is not a number to quote
to two digits.

### Concurrent commits

`concurrent-commits` is the case the system exists for: many writers landing on
one ref at once. Eight writers, each in a working copy of its own directory,
commit together, and the scenario times how long until all eight have landed. A
test checks that every writer's change is on the ref afterwards, so the time is
never of failed work. Git is not measured: it has no server to land on, and
pushing from several clones is a retry loop each client writes for itself.

Durable, on 1,000 files, at each stage of the performance work:

| | eight concurrent commits | one commit alone |
| --- | ---: | ---: |
| before any of it | 357.9 ms | 42.0 ms |
| SQLite really flushes on macOS, and a landing is one commit | 456.2 ms | 52.7 ms |
| segment object store | 208.6 ms | 20.9 ms |
| group commit (writers share a flush) | **84.4 ms** | 20.1 ms |

The middle row is slower on purpose: the metadata store had been using a plain
`fsync` on macOS, which does not make the drive flush, and the docs promised it
did. Making it honest cost about 10 ms a commit, and the segment store more than
won it back by cutting the serial flushes of a commit's trees from several to
one. With group commit, eight writers that arrive together share a flush: the
combiner runs everything queued as one write group, so 84.4 ms is about four
single commits' time for eight, down from eight. On 10,000 files the same
scenario went from 324.5 ms to between 77.5 and 207 ms (see the note on its
stability below). It is not eight for the price of one
because the writers do not arrive together: each `gw commit` uploads, creates a
changeset, and lands, and a writer that misses a group waits for the next. A
single commit alone is unchanged (a group of one). Landing was also changed so
that a landing runs whole inside the group and never loses a race: before, with
more writers than a landing's ten attempts, some would have failed with a
`RefConflict`; a test now lands 32 at once and every one succeeds on its first
attempt.

**The figure for eight durable commits is not stable either.** On 10,000 files it
read 77.5, 89.3, 171, 173, and 207 ms across runs of the same code over a few
hours, and one run's own seven runs on 1,000 files spanned 45 to 184 ms (the
spreads below). Read it as "roughly 60 to 200 ms, against 325 before group
commit", not as a number to two digits.

### Where a clone's time goes

A durable clone of 10,000 files took 727 ms, and an instrumented run (not kept in
the repository) split it as: walking the trees 6 to 8 ms; the server's reply to
the fetch, including its reads and hashes, 2 to 60 ms; hashing the blobs on the
client a few ms; and **about 635 ms writing the files** with `fs::write`, one
after another, plus a stat for each. The reads the performance TODO named (hashing
on both sides, a tree cache, parallel reads) are therefore not where the time is,
and were not built. Writing the checkout on eight threads took the clone to about
430 to 460 ms, and the sparse clone from 85 to 57 ms; `gw update` writes the
same way. Creating files is the filesystem's work and now proceeds side by
side, across the checkout's directories.

### Where a commit's time goes

`gw commit` of one file in a 10,000-file tree took 26 ms in memory against git's
25 to 30, which is the O(files) cost the design is meant to avoid. An
instrumented run (not kept in the repository) split it:

| Phase | before | after |
| --- | ---: | ---: |
| load the state file | 4.5 ms | 0.6 ms |
| scan the tree (stat every file) | 18 ms | 4 ms |
| find what changed | 0.8 ms | 0.8 ms |
| upload, create the changeset, land | 1 ms | 1 ms |
| save the state file | 1.2 ms | 0.3 ms |

Two changes. The scan now lists each level's directories on up to eight threads
and takes each entry's stat from the directory entry, which does not resolve the
whole path again. The state file is binary (`.gw/state`, format in
`crates/graftwood/src/workcopy/format.rs`) and no longer 3 MB of JSON whose
64-character ids were parsed back into bytes; a working copy whose state is the
earlier `state.json` is read as before and migrated on its next save. The
in-memory commit went from 26 ms to **10.7 ms** (git: 29.5), and the durable one
from 51.6 to 39.1 ms.

What this does **not** do: the commit still stats every file, so its cost still
follows the size of the tree and not the size of the change. Making it follow the
change needs something that knows what changed without looking, a filesystem
watcher or the phase 5 daemon, and is left to that phase. Git pays the same
stat walk.

### Reopening and sustained commits

Two more numbers for the durable server, from a one-off script rather than the
harness (it is not part of the repository): a data directory holding **10,000
changesets** (a 2.4 MiB database, one new file per changeset in a tree of a
hundred directories) reopens, replaying and checking the whole log and
deriving every changeset's generation and skip list, in **31 to 46 ms**. And
building it, 10,000 changesets committed one after another with every write
flushed, took 345 seconds: about **35 ms per durable changeset**, or roughly
29 a second from one writer on this machine. That was before the performance
work: a single commit now takes about 21 ms in the harness, and the
10,000-commit run has not been repeated. Reopening is cheap at this size;
the commit rate is the figure a busy server would feel, and it is bounded by
the flushes, which is what the spec's single-transaction `Land` and a drive
that acknowledges a flush sooner would each lower.

## The change journal

The watched scenarios put a node daemon between `gw` and the server (both in this
process, as everything here is), import through it so the working copy holds a
journal token, change one file, and time the command. They measure what the
journal is for: `status` and `commit` that cost what changed, not the size of the
tree. Apple Silicon laptop, release build, 4 KiB files, `--runs 5`, measured
2026-12-05:

| Scenario | git, 1k files | Graftwood, 1k | durable, 1k | git, 10k | Graftwood, 10k | durable, 10k |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| status | 13.4 ms | 1.1 ms | 1.2 ms | 24.1 ms | 10.1 ms | 9.8 ms |
| status-watched | — | 11.3 ms | 11.0 ms | — | 10.5 ms | 9.6 ms |
| commit-one-file | 67.3 ms | 3.9 ms | 18.9 ms | 24.2 ms | 13.1 ms | 29.7 ms |
| commit-one-file-watched | — | 11.6 ms | 24.9 ms | — | 11.4 ms | 26.6 ms |

**On this laptop the journal does not win, and the reason is one number.** Asking
the daemon what changed costs about 11 ms on macOS however small the question,
and the walk it saves costs about 10 ms at 10,000 files and 1 ms at 1,000. So a
watched `status` is 10 times slower than a walk at 1,000 files and level with it at
10,000. The 11 ms is the **freshness fence**: before it answers, the daemon writes
a sentinel file and waits for the platform's watcher to report it, so that an edit
whose event is still in flight cannot be missed (`docs/specs/graftwood-client-daemon.md`).
On macOS the watcher is FSEvents, whose events reach the process about 11 ms after
the file is touched (the first request of a fresh daemon measured 3.5 ms; every
later one 10.6 to 11.4 ms), and the `notify` crate has no way to ask for them
sooner. inotify on Linux delivers in a fraction of a millisecond, and the CI job
measures it (below).

What the journal does deliver is the count the design promised: a watched status
or commit examines the files the watcher named and no others (one stat, in a tree
of ten thousand, asserted by a test), and its answer equals a full scan's after
every step of random histories. The cost that remains is the fence's latency, and
it is a floor, not something that grows with the tree. So the journal pays where a
walk costs more than the floor: above roughly 11,000 files on this laptop (a walk
is about a millisecond per thousand files here, so 10,000 files is break-even), and
at far fewer on a platform with a faster watcher. `gw` therefore skips the
journal for a working copy of fewer than 8,000 tracked files on macOS
(`--journal-min-files`; the default is 0 elsewhere). Timing the release binaries
by hand, process start included, with one edited file: at 1,000 files a status
takes 11.0 ms through the journal and 4.0 ms scanning; at 12,000 files, 11.2 ms
through the journal and 15.6 ms scanning, so the crossover, about 8,000 files, is
where the floor is set. The scenarios above pass `--journal-min-files 0`, so they
keep measuring the journal itself. Asking FSEvents to flush its stream instead of
waiting for the sentinel would remove the floor itself, and is not done.

### The change journal on Linux

From the `Benchmarks (Linux)` job on the pull request that added these scenarios
(`ubuntu-latest`, a shared runner; 1,000 files, 5 runs, and 10,000 files, 3 runs;
medians, with the fastest – slowest run of each cell, which is what `--check`
compares):

| Scenario | 1k files, Graftwood | 1k, durable | 10k files, Graftwood | 10k, durable |
| --- | ---: | ---: | ---: | ---: |
| status | 1.4 ms | 1.5 ms | 11.5 ms | 11.4 ms |
| status-watched | **0.7 ms** | **0.7 ms** | **2.0 ms** | **2.0 ms** |
| commit-one-file | 1.9 ms | 4.2 ms | 12.3 ms | 13.8 ms |
| commit-one-file-watched | 1.3 ms | 2.6 ms | 2.9 ms | 11.3 ms (4.4 – 11.8) |

There the journal wins, as designed, and at every size: a watched `status` of
10,000 files is 2.0 ms against an 11.4 ms walk (0.17), and a watched in-memory
commit is 2.9 ms against 12.3 (0.24). The sentinel costs well under a millisecond
on inotify, which is why even 1,000 files come out ahead. The durable commit's
median (11.3 ms) is mostly a flush that costs the shared runner more on some runs
than others, which is what the 4.4 – 11.8 ms spread says; its fastest run is 4.4 ms
against an unwatched 12.7 ms (0.35), and the budget, which compares fastest runs,
holds. Both journal budgets passed on this run.

## Importing git history

`git-import` builds a git repository whose history has one commit for each file
of the fixture (commit `k` adds file `k` and rewrites file `k / 2`, so 1,000
files is 1,000 commits and 10,000 files is 10,000), with `git fast-import`
before the clock starts. Git's side is `git fast-export main`, reading the same
history out and discarding it, which is the least work a tool that wants every
commit and every change must do. Graftwood's is `gw git import` of that
repository into an empty server. Apple Silicon laptop, release build, 4 KiB
files, 10 directories, measured 2026-12-05 (3 runs at 1,000 commits, 2 at
10,000):

| | git `fast-export` | Graftwood | per commit | durable | per commit |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 commits | 43.4 ms | 263.6 ms | 0.26 ms | 10,979 ms | 11.0 ms |
| 10,000 commits | 721.7 ms | 5,389 ms | 0.54 ms | 117,615 ms | 11.8 ms |

**An import is not faster than git's export, and the durable one is much
slower.** Neither was expected to be: git's export reads objects from a pack and
writes a stream, and an import has to create a changeset on a server for every
commit. The numbers say where the time goes:

- **In memory, about half a millisecond a commit.** The cost follows the
  size of the directories a commit changes, not the history: it rose from 0.26
  to 0.54 ms as directories went from 100 to 1,000 files, because each commit
  reads, parses, and compares the trees of the directories it touched. The
  first version took 1.17 ms a commit at 10,000: it cloned every entry of a
  directory into a map for each commit and hex-encoded each id one `write!` at a
  time, and fixing those made it 2.2 times faster. A dry run, which does
  everything but write, is about two thirds of the total.
- **Durable, 11 to 12 ms a commit on this laptop, and flat.** Every changeset
  names the one before it, so changesets are created one at a time, and each is
  flushed before the server answers (the objects, then the metadata). That is two
  flushes at about 5 ms each here, and it is what a lone durable commit costs too
  (21 ms in [the table above](#results)). It grows linearly: a 100,000-commit
  history would take about twenty minutes against a durable server on this
  laptop, where a flush is expensive. On Linux (below) a flush is cheap and the
  same import costs about 1 to 2 ms a commit. The way to cut it where flushes
  are slow is a server operation that creates a run of changesets as one group,
  which would be a protocol change and is not in this phase.

### Importing git history on Linux

From the `Benchmarks (Linux)` job on the pull request that added this scenario
(`ubuntu-latest`, a shared runner; 1,000 commits with 5 runs and 10,000 with 3).
Two runs of the job, on two pushes of the same code, differed by up to 1.5 times
(the 10,000-commit import in memory took 7.7 s in one and 11.5 s in the other),
so the second run's medians are below and the first's are in parentheses:

| | git `fast-export` | Graftwood | per commit | durable | per commit |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1,000 commits | 59.8 ms (49.2) | 431 ms (272) | 0.43 ms (0.27) | 1,120 ms (641) | 1.1 ms (0.64) |
| 10,000 commits | 1,381 ms (1,033) | 11,455 ms (7,721) | 1.1 ms (0.77) | 19,381 ms (12,085) | 1.9 ms (1.2) |

The durable import is 2 to 3 times the in-memory one here, not 40, because a
flush on the runner's disk costs a fraction of a millisecond. Git's export is
still 6 to 8 times faster than the in-memory import. The in-memory per-commit
cost is higher at 10,000 than on the laptop, which fits the shared runner being
slower at the work that follows directory size.

Importing is a one-time cost per repository, and an incremental run (after the
first) pays only for the new commits. No budget in `--check` covers this
scenario, because the figure that matters, the cost per commit, has no git
counterpart to be relative to.

## Spreads

The tables above are medians. These are the fastest and slowest of the runs behind
each cell, from the same run as the table (`--spread`):

1,000 files, 7 runs:

| Scenario | git | graftwood | graftwood-durable |
| --- | ---: | ---: | ---: |
| import | 435.6 – 456.7 ms | 21.5 – 23.9 ms | 45.1 – 52.6 ms |
| commit-one-file | 16.5 – 76.3 ms | 1.6 – 1.8 ms | 19.1 – 41.9 ms |
| full-clone | 278.6 – 291.5 ms | 34.4 – 35.9 ms | 42.1 – 43.7 ms |
| sparse-clone | 99.4 – 113.1 ms | 4.7 – 5.2 ms | 5.4 – 5.7 ms |
| concurrent-commits | — | 1.9 – 2.3 ms | 45.4 – 183.7 ms |

10,000 files, 5 runs:

| Scenario | git | graftwood | graftwood-durable |
| --- | ---: | ---: | ---: |
| import | 3986.7 – 4053.3 ms | 231.3 – 271.6 ms | 404.7 – 576.9 ms |
| commit-one-file | 27.6 – 29.8 ms | 11.2 – 12.3 ms | 35.2 – 151.5 ms |
| full-clone | 2433.6 – 2611.6 ms | 373.0 – 404.7 ms | 419.8 – 442.0 ms |
| sparse-clone | 387.9 – 419.1 ms | 40.5 – 43.7 ms | 46.3 – 60.9 ms |
| concurrent-commits | — | 9.2 – 13.3 ms | 69.6 – 249.1 ms |

Three things the spreads show that a median hides. **Git's commit** on the small
fixture varies by 4.6× within one run. **The durable cells with a flush in them**
(`commit-one-file`, `concurrent-commits`) have a long tail: the slowest run of the
durable commit at 10,000 files is 4× its fastest, which is a drive deciding when
to flush, and is why the check below compares fastest runs. **The in-memory cells
and the clones are steady**, within 10%.

## Trusting the numbers

Three tools, because a table of medians from one laptop is easy to misread.

- **Spreads** (`--spread`), above.
- **Budgets on relative cost** (`--check`). Milliseconds from another machine, or
  another day, fail for reasons that are not regressions, so the check compares
  two cells **of the same run**: durable Graftwood against git, or eight concurrent
  commits against one. Each cell is its fastest run, and the limits are loose,
  set far from today's numbers so noise does not trip them and close enough that
  losing an optimization does. They live in `src/check/mod.rs` with a table of
  what each guards (the segment store, the reads, the commit path, group commit,
  the change journal) and their measured values. The two journal budgets, a
  watched commit and a watched status at most half an unwatched one, apply to a
  fixture of 10,000 files or more, and are met on the Linux runner and not on a
  macOS laptop (see [the change journal](#the-change-journal)). They assume a fixture of 1,000 files or more: on
  twenty files fixed costs dominate and the ratios are worse, so the CI smoke
  run does not pass `--check`.
- **A Linux run in CI** (the `Benchmarks (Linux)` job in `ci.yml`): the same
  harness with `--spread --check`, on a runner where a flush costs a fraction of
  what it does here, with the tables on the run's summary and the raw runs kept as
  an artifact. Its numbers are in the Linux section above.

### Linux

From the `Benchmarks (Linux)` job on a GitHub-hosted `ubuntu-latest` runner (a
shared virtual machine, so noisy), 1,000 files, 5 runs, and 10,000 files, 3 runs.
A flush costs far less there, and it shows:

| Scenario | git, 1k | Graftwood, 1k | durable, 1k | git, 10k | Graftwood, 10k | durable, 10k |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| import | 122 ms | 18.1 ms | 23.4 ms | 1,020 ms | 192 ms | 239 ms |
| commit-one-file | 17.6 ms | 1.6 ms | 2.6 ms | 12.3 ms | 10.5 ms | 11.6 ms |
| full-clone | 249 ms | 13.5 ms | 16.6 ms | 2,412 ms | 141 ms | 175 ms |
| sparse-clone | 48.6 ms | 3.0 ms | 3.5 ms | 331 ms | 28.6 ms | 32.1 ms |
| concurrent-commits | — | 2.9 ms | 5.5 ms | — | 8.9 ms | 14.1 ms |

Durable Graftwood is ahead of git in every row, by 4 to 15 times except the
10,000-file commit, where it is level (1.06×: both are a stat walk). Git's import
is 4 to 8 times faster here than on the laptop (git does not flush loose objects
by default, and a Linux filesystem is quick at small files), so the import gap
narrowed from about 9× to about 4 to 5×. Eight durable commits cost 2.1 times one
(5.5 ms against 2.6), against 4 to 8 on the laptop. Every budget passed with wide
margin (durable import at 0.19 of git's against a 0.5 limit), so the limits stay
as they are. The slowest full clone runs (374 and 356 ms against a 139 ms
fastest) show the runner's noise; the check uses fastest runs for that reason.

### Linux workstation

The committed commands above, on a desktop rather than a shared runner: AMD Ryzen
7 5800X (8 cores), WD_BLACK SN850X NVMe, btrfs, Rust 1.100.1, release build, 1,000
files with 7 runs and 10,000 files with 5, measured 2026-12-04. `--check` passed
on both.

| Scenario | git, 1k | Graftwood, 1k | durable, 1k | git, 10k | Graftwood, 10k | durable, 10k |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| import | 98.2 ms | 17.3 ms | 25.8 ms | 822 ms | 169 ms | 217 ms |
| commit-one-file | 20.7 ms | 1.3 ms | 3.9 ms | 11.1 ms | 8.4 ms | 12.3 ms |
| full-clone | 140 ms | 13.2 ms | 18.2 ms | 1,233 ms | 140 ms | 161 ms |
| sparse-clone | 47.8 ms | 3.4 ms | 4.0 ms | 213 ms | 28.1 ms | 33.0 ms |
| concurrent-commits | — | 1.8 ms | 8.1 ms | — | 6.3 ms | 15.6 ms |

Spreads (fastest – slowest):

| Scenario | git, 1k | durable, 1k | git, 10k | durable, 10k |
| --- | ---: | ---: | ---: | ---: |
| import | 90.6 – 102.4 ms | 23.2 – 26.8 ms | 765.2 – 945.0 ms | 215.4 – 226.4 ms |
| commit-one-file | 3.8 – 24.5 ms | 3.7 – 4.3 ms | 10.5 – 34.1 ms | 10.8 – 12.6 ms |
| full-clone | 138.3 – 144.4 ms | 15.8 – 19.5 ms | 1227.0 – 1246.0 ms | 156.8 – 167.9 ms |
| sparse-clone | 46.0 – 48.7 ms | 3.8 – 4.3 ms | 209.7 – 241.2 ms | 30.1 – 34.3 ms |
| concurrent-commits | — | 7.9 – 8.2 ms | — | 14.8 – 17.0 ms |

Against the Apple Silicon laptop, durable Graftwood is about twice as fast at
import, 2.4 to 2.7 times at a full clone, and 3 to 5 times at a commit, and eight
concurrent commits on 1,000 files take 8.1 ms against 84.4. That is the flush:
eight commits cost 2.1 times one here, as on the CI runner, against about 4.3 on
the laptop, and each durable cell's slowest run is within 25% of its fastest,
where the laptop's had 4× tails. Git gains more at import (4.6 times faster than
on the laptop, since it does not flush loose objects), so durable Graftwood's
import lead is 3.8× here against about 9× there. Its clone lead grows, to 7.7× at
both sizes, because the parallel checkout writes scale with the cores and the
drive. The one row where git is still ahead is the 10,000-file commit (12.3 ms
against 11.1): both walk the whole tree, as described in
[Where a commit's time goes](#where-a-commits-time-goes).

The chart is drawn by `--chart` from the `--json` files of a run, so it can be
redrawn, and checked, by anyone. It shows medians; the spreads are the tables.

## Read these numbers with the caveats

This is an early build measured against mature software. The comparison is
not like for like:

- **Git is not durable by default, and `graftwood-durable` is.** Git's default
  (`core.fsync=committed,-loose-object`, from its own documentation) does not
  flush the loose objects `git add` writes, and says so: it "risks losing
  recent work in the event of an unclean system shutdown". Every byte
  `graftwood-durable` acknowledges has been flushed. Setting
  `core.fsync=all` on git would narrow the import gap, and this benchmark does
  not, because it measures git as people run it.
- **A flush costs a lot on macOS.** On macOS the standard library's `fsync` is
  `F_FULLFSYNC`, which makes the drive empty its own cache; it took about 5.4 ms
  per file here when done one at a time, which is where the first version of the
  durable import (7.3 s for 1,000 files, before the store synced a batch's files
  concurrently) spent its time. With 16 flushes in flight it is about 1.2 ms a
  file. A Linux machine whose drive acknowledges a flush in a fraction of a
  millisecond would show a much smaller durable column. These numbers say what
  correct durability costs on this machine, not on every machine.
- **No process starts for `gw`.** The Graftwood backends run the server and
  `gw` in this process, over real loopback HTTP. Git pays a process start for
  every command (about a millisecond; `import` runs three).
- **No packing.** `git clone` builds and indexes a pack with delta compression,
  so it moves fewer bytes; `gw clone` ships raw objects. On a real network,
  where bytes cost more than CPU, the full-clone gap would narrow or flip.
- **Git's racily-clean index.** In `commit-one-file` on the small fixture,
  every file was written in the same second as git's index, so `commit -a`
  re-hashes them all. On the large fixture the import takes long enough that
  it does not, and git was as fast as in-memory `gw`, whose state file was JSON
  and cost more than git's binary index once there were 10,000 entries (see
  "Where a commit's time goes"). The durable commit adds the cost of flushing the
  changeset and the ref.
- **Noise.** The first and last runs of a scenario differ by a factor of two
  on a laptop; compare the shapes, not the second digit. The earlier version of
  this table, measured on 2026-10-14, had git's `commit-one-file` at 66.9 ms on
  1,000 files and 21.8 ms on 10,000; this run read 39.3 and 24.9.

What holds up despite the caveats is the shape. A sparse clone fetches only
the trees on the path to a directory plus that directory's files, with no
negotiation, so its cost follows the slice and not the repository, durable or
not. And durability has a measurable, explainable price that a later change
can lower (a single-transaction `Land`, fewer and larger files); it should be
read next to what it buys.

Run on a quiet machine with `--release`. CI runs a tiny fixture only to check
that all three backends work.
