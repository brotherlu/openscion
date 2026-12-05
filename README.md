![Graftwood](https://raw.githubusercontent.com/graftwood/graftwood/refs/heads/main/docs/og.jpeg)

# Graftwood

**Revision control for AI workflows.** · [graftwood.dev](https://graftwood.dev)

Graftwood is an open-source, server-centric source control system for very
large monorepos where most clients are AI agents and CI jobs rather than people
on laptops. It follows the design Anthropic described for its internal system,
Scion, in
[*Redesigning source control*](https://www.anthropic.com/engineering/redesigning-source-control).

## Benchmarks

`gw` against git on synthetic repositories of 4 KiB files, measured with
`graftwood-bench` (`cargo run -p graftwood-benchmarks --release`):

![Graftwood vs git on synthetic repositories: median times to import a repository, clone everything, commit one changed file, and clone one directory, on 1,000 and 10,000 files](docs/images/gw-benchmarks.svg)

There are two Graftwood bars. **gw (memory)** keeps the repository in memory.
**gw (durable)** keeps it in a data directory and flushes every write to disk
before it answers, as a deployment would, and is the one to compare with git for
what a server really costs. Cloning stays well ahead of git when durable (one
directory 3 to 4 times faster, the whole tree 1.2 to 2.5 times), because reading
is not where durability costs. **Importing is about four times slower than git**
when durable on the machine measured, because git's default does not flush the
objects it writes and `gw` does, and a flush is slow on macOS; in memory it is
16 times faster, which is that same work with the disk taken out. The
one-directory clone shows the design at work: `gw` fetches only the trees on the
path to the directory and the files beneath it, so its cost tracks the slice you
ask for rather than the size of the repository. Setup, methodology, the caveats
that matter, and raw numbers are in [`benchmarks/README.md`](benchmarks/README.md).

## Why

Git assumes every client is offline and keeps a full copy of history. An
agent-heavy monorepo breaks that assumption. Thousands of short-lived, always-online
jobs each want a small slice of a huge tree, and each one pays for the whole
repository anyway. Anthropic reports going from about 2,500 to over 30,000
merged changes a day in four months. At that point the main-branch history was
almost 100 GB, CI ran about 25 million checkouts a day, and they needed several
hundred git mirrors to keep up.

Graftwood takes the opposite approach:

- **The server does the work.** History, blame, commits, rebases, and merges
  run server-side. A client keeps a bounded cache and lays out files.
- **Changesets, not snapshots.** A changeset lists only the files that changed
  relative to its first parent. Creating one costs the size of the change, not
  the size of the repository.
- **Content addressing everywhere.** Blobs, trees, and changesets are named by
  their BLAKE3 hash. Any cache at any tier can serve them without coordination,
  and any client can verify them.
- **Few refs, moved by compare-and-swap.** Creating a changeset never touches a
  ref. Landing is a server-side rebase plus a single-record swap, retried on
  contention, with no global merge lock.
- **Source control as an API.** Log, diff, blame, ancestry, rebase, revert, and
  land are RPCs, so CI and bisect pipelines need no checkout.
- **Fetch only what you name.** Clients request specific trees and blobs
  instead of negotiating packfiles, so sparse checkouts need no special support.

Graftwood is purpose-built for one workload: large monorepos where most of the
traffic comes from agents and CI jobs. Server-side operations, fetching only
what is named, and lock-free landing are what keep thousands of concurrent
clients fast at that scale.

## Architecture

```text
 gw (client) ──► graftwood-daemon ──► graftwood-cache ──► graftwood-server
 working copy     one per node         regional,           log, refs,
 fs watcher       node-wide objects    immutable objects   derived data
                                                              │
                                              metadata store ─┴─ object store
```

All tiers answer the same object RPCs, so a client talks to whichever one is
nearest. Mutable state (the log, refs, and derived indexes) lives only on the
server. Storage sits behind two ports, `ObjectStore` and `MetadataStore`. The
reference implementations are in-memory and local (filesystem, SQLite), so a
single node works without any cloud services.

## Documentation

| Document | What it covers |
| --- | --- |
| [Architecture](docs/specs/graftwood-architecture.md) | goals, principles, components, tiers, delivery phases |
| [Data model](docs/specs/graftwood-data-model.md) | object ids, paths, blobs, trees, changesets, the log, refs, derived data |
| [API](docs/specs/graftwood-api.md) | operations, fetch protocol, rebase and landing, access control, errors |
| [Background: Scion](docs/research/scion.md) | notes on the system Graftwood is modelled on |
| [Background: git, GitHub, GitLab](docs/research/README.md) | how git stores and moves data, and how the two largest forges host it |
| [Roadmap](ROADMAP.md) | what exists, what is next, what is out of scope |
| [`AGENTS.md`](AGENTS.md) | repository guidelines for humans and coding agents |

## Layout

```text
crates/
├── graftwood-proto/   # the protocol: payload types and the protocol version
├── graftwood-core/    # the engine: data model, stores, derived data, rebase
├── graftwood-store/   # durable stores for the engine's ports (filesystem, SQLite)
├── graftwood-server/  # graftwood-server: the HTTP API over the engine
├── graftwood-daemon/  # graftwood-daemon: the per-machine tier in front of the server
└── graftwood/         # gw, the command-line client (crates.io: graftwood)
benchmarks/            # graftwood-bench: Graftwood vs git on synthetic repos
apps/web/              # the web GUI (Next.js + shadcn/ui)
docs/
├── research/          # source material: Scion, git, GitHub, GitLab
├── specs/             # what to build and why
├── plans/             # test-first implementation plans
└── adr/               # architecture decision records
```

`graftwood-proto` holds every type that crosses a process boundary. It has no
transport, runtime, or behavior, so any tool can depend on it to speak the API.
`graftwood-core` depends on it and re-exports it, so both crates name the same
types. The server, the CLI, and the GUI all speak that one API.

## Quick start

```sh
cargo run -p graftwood-server                 # serves http://127.0.0.1:7878, in memory
cargo run -p graftwood -- import ./tree       # gw: record a tree as `main`
cargo run -p graftwood -- commit -m "edit" --dir ./tree   # lands on `main`, rebasing if it lost a race
cargo run -p graftwood -- clone ./copy        # or `--path dir` for one directory
cargo run -p graftwood -- log --path src      # first-parent history of one path
cargo run -p graftwood -- diff <id> main      # file-level changes between snapshots
cargo run -p graftwood -- land <id>           # move `main` to include a changeset
cargo run -p graftwood -- revert <id>         # undo a changeset on `main`
cd apps/web && pnpm install && pnpm dev       # GUI on http://localhost:3000
cargo run -p graftwood-benchmarks --release   # time the scenarios against git
```

By default the server keeps the repository in memory, so a restart starts from
an empty one. Give it a data directory and it keeps everything on disk,
flushing every write before it answers, and survives a restart or a `kill -9`:

```sh
cargo run -p graftwood-server -- --data-dir ./graftwood-data   # or GRAFTWOOD_DATA_DIR
```

See [`crates/graftwood-server`](crates/graftwood-server/README.md) and
[`crates/graftwood-store`](crates/graftwood-store/README.md), and the
[benchmarks](benchmarks/README.md) for what durability costs.

Install the client from crates.io with `cargo install graftwood`, which
provides the `gw` binary.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --all-targets --all-features
cargo test --all-features
```

CI runs those four checks. It also requires 90% line coverage in every source
file, builds rustdoc with `-D warnings`, builds with the MSRV, runs a
`cargo-deny` supply-chain check, and asserts that `graftwood-proto` stays free
of transports and runtimes. To run the extra checks locally:

```sh
cargo doc --no-deps --all-features   # CI builds this with RUSTDOCFLAGS="-D warnings"
cargo deny check all
cargo install cargo-llvm-cov         # once
.github/scripts/check-file-coverage.sh 90 coverage.json
```

## Releasing

Run the **Release** workflow from the Actions tab and pick a `patch`, `minor`,
or `major` bump. The workflow re-validates the workspace, bumps the shared
`[workspace.package]` version, tags it, publishes `graftwood-proto`,
`graftwood-core`, and `graftwood` to crates.io (using the
`CARGO_REGISTRY_TOKEN` secret), and creates a GitHub release. Do not edit the
version in the root `Cargo.toml` by hand.

## Contributing

See [`CONTRIBUTING.md`](CONTRIBUTING.md). Behavior changes start in
[`docs/specs/`](docs/specs/README.md); each accepted spec gets a test-first
plan in [`docs/plans/`](docs/plans/README.md) before any code is written.

## License

GPL-3.0-only. See [`LICENSE`](LICENSE).
