# Benchmarks

`graftwood-bench` times the operations developers and CI jobs actually wait for
on a deterministic synthetic repository, against git and against Graftwood,
and prints a Markdown table of median wall-clock times.

```sh
cargo run -p graftwood-benchmarks --release
cargo run -p graftwood-benchmarks --release -- --directories 50 --files-per-directory 200 --runs 5
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--directories` | 10 | top-level directories in the fixture |
| `--files-per-directory` | 100 | files in each directory |
| `--file-bytes` | 4096 | size of every file |
| `--seed` | 1 | fixture seed; the same seed produces byte-identical files |
| `--runs` | 5 | runs per scenario; the report shows the median |
| `--workdir` | `target/graftwood-bench` | scratch directory, emptied before every run |

## Scenarios

| Scenario | git | Graftwood (memory and durable) |
| --- | --- | --- |
| `import` | `init` + `add -A` + `commit` | `gw import`: hash, upload blobs, create the root changeset, create `main` |
| `commit-one-file` | `commit -a` after changing one file | `gw commit` after changing one file (it lands the changeset on the ref) |
| `full-clone` | `clone --no-local` | `gw clone`: trees level by level, then blobs in batches |
| `sparse-clone` | partial clone (`--filter=blob:none --sparse`) + `sparse-checkout set dir0000` | `gw clone --path dir0000` |
| `concurrent-commits` | not run: git has no server to land concurrent commits on | eight writers, each with a sparse working copy of its own directory and one file edited, run `gw commit` at the same moment against one ref; the time is until the last one has landed |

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
| import | 462 ms | 23.9 ms | 51.8 ms | 4,101 ms | 232 ms | 428 ms |
| commit-one-file | 18.7 ms | 1.7 ms | 19.5 ms | 29.5 ms | 10.7 ms | 39.1 ms |
| full-clone | 298 ms | 32.5 ms | 41.9 ms | 2,505 ms | 380 ms | 441 ms |
| sparse-clone | 113 ms | 5.0 ms | 6.0 ms | 392 ms | 42.6 ms | 56.7 ms |

**Read the durable column first.** `graftwood` keeps everything in memory.
`graftwood-durable` runs the same scenarios against a server with a data
directory, so every object, changeset, and ref is written and flushed to disk
before the server answers, which is what a deployment would do. Its import was
**four times slower than git** (1.8 s against 0.44 s for 1,000 files; 17 s
against 3.9 s for 10,000) while each object was a file with its own flushes. The
segment object store writes a batch as one frame and flushes once, and the same
imports now take **47 ms and 437 ms, about nine times faster than git**, within
a factor of two of the in-memory column. The durable clones moved too, first because
the server's reads no longer open a file per object, and then because `gw` writes
the checkout's files on eight threads (see below).

**Git's `commit-one-file` figure is the least stable one here.** It read 72 ms,
75 ms, 33.5 ms, and then 17.3 ms for the same 1,000-file fixture on the same machine
within a few hours, and the 10,000-file figure has read 24.9 to 28.7 ms. That is the
racily-clean index described below, not a change to anything Graftwood does.
Compare the durable column against the memory column, which is steady, and treat
the ratio to git on that row as approximate until the harness reports a spread.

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

**The 10,000-file figure for eight durable commits is not stable either.** It read
77.5, 89.3, 171, 173, and 207 ms across runs of the same code over a few hours, and
the 1,000-file figure 84 to 65 ms. The only thing that changed between them was the
machine's state, so read it as "roughly 80 to 200 ms, against 325 before group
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
