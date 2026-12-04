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
| import | 439 ms | 25.8 ms | 1,803 ms | 3,884 ms | 239 ms | 16,986 ms |
| commit-one-file | 39.3 ms | 3.1 ms | 44.1 ms | 24.9 ms | 25.7 ms | 71.3 ms |
| full-clone | 292 ms | 64.0 ms | 115 ms | 2,611 ms | 676 ms | 2,270 ms |
| sparse-clone | 107 ms | 7.4 ms | 24.3 ms | 150 ms | 15.8 ms | 46.7 ms |

**Read the durable column first.** `graftwood` keeps everything in memory.
`graftwood-durable` runs the same scenarios against a server with a data
directory, so every object, changeset, and ref is written and flushed to disk
before the server answers, which is what a deployment would do. On the
durable import, `gw` is about **four times slower than git** here (1.8 s
against 0.44 s for 1,000 files; 17 s against 3.9 s for 10,000), and the
in-memory column's 16 to 17 times faster is what that same work costs with the
disk taken out. The clones stay ahead of git (one directory by 3 to 4 times, the
whole tree by about 1.2 to 2.5 times) because reading is not where
durability costs.

### Concurrent commits

`concurrent-commits` is the case the system exists for: many writers landing on
one ref at once. Eight writers, each in a working copy of its own directory,
commit together, and the scenario times how long until all eight have landed. A
test checks that every writer's change is on the ref afterwards, so the time is
never of failed work. Git is not measured: it has no server to land on, and
pushing from several clones is a retry loop each client writes for itself.

Measured before any of the work in the performance TODO, on 1,000 files:

| | memory | durable |
| --- | ---: | ---: |
| eight concurrent commits | 2.0 ms | 357.9 ms |
| one commit alone (`commit-one-file`) | 2.8 ms | 42.0 ms |

Eight durable commits take as long as eight commits one after another (about
45 ms each, 22 a second), so concurrent writers gain nothing: every durable
write holds the repository's write lock through its flushes. That is the number
the group-commit work in the performance TODO has to move.

### Reopening and sustained commits

Two more numbers for the durable server, from a one-off script rather than the
harness (it is not part of the repository): a data directory holding **10,000
changesets** (a 2.4 MiB database, one new file per changeset in a tree of a
hundred directories) reopens, replaying and checking the whole log and
deriving every changeset's generation and skip list, in **31 to 46 ms**. And
building it, 10,000 changesets committed one after another with every write
flushed, took 345 seconds: about **35 ms per durable changeset**, or roughly
29 a second from one writer on this machine. Reopening is cheap at this size;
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
  it does not, and git is as fast as in-memory `gw`, whose JSON state file
  costs more than git's binary index once there are 10,000 entries. The
  durable commit adds the cost of flushing the changeset and the ref.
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
