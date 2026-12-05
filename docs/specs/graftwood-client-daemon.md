# Graftwood client and daemon

- **Status:** Implemented
- **Owner:** Maintainers
- **Parent spec:**
  [`graftwood-architecture.md`](graftwood-architecture.md#components)
- **API:** [`graftwood-api.md`](graftwood-api.md)
- **Phase:** 5 of the [delivery
  phases](graftwood-architecture.md#delivery-phases)

This spec covers the two pieces of Graftwood that run where the work is done:
`gw`, the client, and `graftwood-daemon`, one per machine. It adds `gw status`
and `gw update`, a filesystem watcher that makes `status` and `commit` cost what
changed rather than the size of the tree, a node-local object store that every
working copy on the machine shares, and booting that store from a snapshot. The
server, the data model, and the meaning of every existing operation stay as they
are.

## Problem

Three costs still follow the size of the repository or the number of clients
instead of the size of the work.

1. **Finding what changed walks the whole tree.** `gw commit` stats every file
   in the working copy and compares it with `.gw/state`, as git does. Phase 4's
   performance work made the walk parallel, and it is still the largest part of
   a commit: the durable one-file commit in a 10,000-file tree is 12.3 ms
   against git's 11.1 on a Linux workstation, the one benchmark row where git is
   ahead. At the sizes the architecture targets (a working copy of millions of
   files) the walk takes seconds. There is also no `gw status`; the only way to
   see what changed is to commit it. And there is no `gw update`: a working copy
   moves forward only when a commit of its own lands rebased and takes in the
   rest.
2. **Every working copy fetches every object from the server.** `gw clone`, and
   the update a rebased commit applies, ask the server for each tree and blob,
   and nothing is kept between working copies. Eight CI jobs on one machine
   checking out the same changeset fetch the same objects eight times. Scion's
   answer, and the architecture's, is one daemon per node holding the objects
   for every job on it.
3. **A fresh node starts cold.** Even with a node-local store, the first job on
   a new machine fetches everything. Scion boots the daemon from a periodically
   refreshed snapshot of recently used objects.

## Goals

- **`gw status`** lists what a commit would record, without talking to the
  server.
- **`gw update`** brings a working copy to its ref's tip, keeping local edits
  that do not collide with what changed.
- **`status` and `commit` cost what changed** when a watcher is running: the
  paths stat'ed and hashed are the paths the watcher saw change, not every
  tracked file.
- **The watcher can make things faster, never wrong.** Whatever the watcher
  misses, drops, or forgets, `status` and `commit` report exactly what a full
  scan would. When the watcher cannot vouch for a working copy, `gw` scans.
- **One object store per machine.** Every working copy on the machine reads
  objects through the daemon, which keeps them and fetches each missing object
  from the server once, however many clients ask at the same time.
- **The daemon is optional.** With no daemon, `gw` behaves exactly as it does
  today. Nothing a user does needs to know whether one is running.
- **The daemon is a tier.** It answers the same object operations as the server,
  forwards every repository operation unchanged, bounds what it sends upstream,
  and sheds load with `Unavailable` ([uniform RPCs and strict
  tiering](graftwood-architecture.md#uniform-rpcs-and-strict-tiering)).
- **A new daemon can start warm** from a snapshot file.

## Non-goals

- **Virtual (FUSE) checkouts.** Files are still written to disk by `gw`. Phase
  9.
- **The regional cache and inter-machine transport.** The daemon talks to the
  server over today's HTTP API. Phase 8.
- **Sharing a daemon between Unix users.** One daemon serves one user; its
  socket is private to them. See [Open questions](#open-questions).
- **Distributing snapshots.** The daemon reads and writes a snapshot file;
  copying it to new machines (object storage, a CDN, a base image) is the
  operator's job.
- **Hard-linking or reflinking checkout files from the store.** A checkout's
  files stay ordinary files written by `gw`.
- **Making `.gw/state` incremental.** Loading and saving it stays proportional
  to the number of tracked files (about 1 ms at 10,000 files). It is the next
  lever once the walk is gone, and not part of this phase.
- **Changing what the server does.** No server operation changes meaning.

## Proposed behavior

### Components and processes

```text
  gw status / commit / clone / update ...
        │  HTTP over a Unix socket, the server's routes
        ▼
  graftwood-daemon (one per machine and user)
   ├─ object store: segment store, bounded, a cache
   ├─ watchers: one per registered working copy, with a change journal
   └─ upstream: one server, bounded concurrency
        │  HTTP, the same routes
        ▼
  graftwood-server
```

`graftwood-daemon` is a new crate and binary, `crates/graftwood-daemon`,
`publish = false` like the server. It serves the server's HTTP routes, the same
paths and payloads, on a Unix socket, plus the daemon routes below.

The watcher runs **in the daemon, not in `gw`**. The architecture's diagram put
it on the client, but `gw` is a command that exits; a watcher has to outlive it.
The daemon is already the one long-running process on the machine, and one
daemon watching every working copy is one thing to run, where a watcher per
working copy would be one per checkout on a machine with hundreds of them. The
working copy still owns what the watcher's answers mean: `gw` decides what
changed; the daemon only says where to look.

### Finding the daemon

`gw` looks for the daemon's socket at, in order: `--daemon PATH`, the
`GRAFTWOOD_DAEMON` environment variable,
`$XDG_RUNTIME_DIR/graftwood/daemon.sock`, and `/tmp/graftwood-$UID/daemon.sock`.
`--no-daemon` (or `GRAFTWOOD_DAEMON=off`) skips it.

A socket is trusted only if its directory is a real directory, not a symlink,
that belongs to the user and that nobody else can enter. Nobody else can then
create, replace, or remove what is in it. `/tmp` is shared, and anyone may
create `/tmp/graftwood-$UID` before the user's daemon does. A daemon there
would see every request and choose every tree `gw` writes. A socket in a
directory that fails the check is treated as no daemon, and `gw` does not
connect to it. The daemon refuses such a directory before it writes anything.

| What `gw` finds | What it does |
| --- | --- |
| no socket, or the connection is refused | talks to the server directly, exactly as today |
| a daemon whose upstream is not this working copy's server | talks to the server directly |
| a daemon whose upstream matches | sends every request through the daemon |
| the daemon answers `Unavailable` | retries the daemon with backoff; it does **not** go around it |

The last row is strict tiering: a saturated daemon must not turn into every
client on the machine hitting the server at once. Going direct is for a machine
with no daemon, not a way around a busy one. The upstream comparison normalizes
the URL (scheme, host, port, no trailing `/`). The daemon's upstream comes from
`DaemonInfo`, asked once per `gw` command.

### `gw status`

```sh
gw status [--dir PATH] [--verbose]
```

Prints one line per change a commit would record, sorted by path: `A path` for
an untracked file, `M path` for a tracked file whose kind or content changed,
`D path` for a tracked file that is gone. Nothing for a clean working copy. Exit 0
either way. It does not contact the server. It writes `.gw/state` only to store
a token, as below.

`status` and `commit` share one function that, given the state, answers "what
changed"; `status` prints it, `commit` records it. Today that function is the
full scan. With a journal it is the journal-guided scan below. Both must give
the same answer, and a test holds them to it.

### `gw update`

```sh
gw update [--dir PATH]
```

Moves the working copy from its base to its ref's current tip: `ResolveRef`,
then the same `Diff` and fetch that a rebased commit applies today, within the
sparse path. Local edits survive. If a path the diff changes also has a local
change, it fails with `UpdateConflict { paths }`, listing every such path,
before writing anything. Prints how many changes it applied, or
`Already up to date` when the base is the tip.

### The change journal

A daemon keeps, for each registered working copy, a **journal**: the set of
paths under the root that have had a filesystem event since a point in time,
each with the sequence number of its latest event. A **token** names a point in
the journal: `(daemon instance id, root, sequence)`. The instance id is random
per daemon process, so a token from before a restart is never mistaken for one
after it.

Daemon routes (payloads in `graftwood-proto`, a new `daemon` family). The server
does not serve them; a client that asks the server gets `NotFound`.

| Operation | Route | Request | Response |
| --- | --- | --- | --- |
| `DaemonInfo` | `GET /v1/daemon` | — | `{ upstream, instance }` |
| `Watch` | `POST /v1/daemon/watch` | `root` | `{ token }`: registers the root (idempotent) and returns the current token |
| `Changes` | `POST /v1/daemon/changes` | `root`, `since: token` | `{ paths: [path], dirs: [path], token }` or `{ rescan: reason, token }` |

`Changes` answers `rescan` whenever it cannot vouch for the whole interval since
`since`: the token is from another instance, the root was registered after it,
the event queue overflowed, the platform reported "rescan this subtree" for the
root, the watch limit was hit, the journal exceeded its bound (100,000 paths
by default), or the freshness check below timed out. The reasons are named
`other_instance`, `unregistered`, `overflow`, `platform_rescan`, `watch_limit`,
`journal_bound`, and `unconfirmed`. A `dirs` entry
covers the path and everything at or under it: the daemon lists a path there when
it is a directory now or is gone, because what a deleted path was (a file, or a
directory with files in it) cannot be known after the fact, and a directory that
was renamed into place or created while the watch was starting may hold files
whose events were never seen. `gw` examines each such path and every file under
it, on disk and in its state. A `paths` entry is a path that is not a directory
now; `gw` stats it.

**Freshness.** A watcher delivers events after the fact, so a `Changes` that
answered from the journal alone could miss an edit made a moment earlier whose
event is still in flight, and the correctness argument below would be false.
Before answering, `Changes` writes a uniquely named sentinel file under
`<root>/.gw/` and waits until the watcher reports it. Events arrive in order, so
every event for an edit made before the sentinel has been delivered by then. If
the sentinel does not appear within a timeout (1 second by default), the answer
is `rescan`. The sentinel is removed afterwards, and the journal otherwise
ignores everything under `.gw/`. The daemon resolves a root's symlinks
when it registers it, because the platform reports real paths, and `gw` sends
the canonical path anyway. An event on the root directory itself says nothing
about its files, and is ignored unless it is the root's removal or move away,
which drops the watch.

**Bounding the journal.** When the journal passes its bound, the daemon drops
the oldest entries and records the highest sequence it dropped, the *floor*. A
`Changes` whose `since` is below the floor answers `rescan`; one at or above it
is still complete.

**How `gw` uses it.** `.gw/state` gains an optional `token`. A command that
wants to know what changed (`status`, `commit`, `update`):

1. Asks `Changes { root, since: state.token }`. No daemon, no token, or
   `rescan`: do the full scan, as today.
2. Otherwise stat exactly the journal's `paths`, walk its `dirs`, and treat
   every other tracked file as unchanged. Each path found is then judged by the
   existing rules: stat data against `FileState`, the racily-clean rule against
   `written_at`, and a re-hash when either is in doubt. A path the journal names
   that did not change costs one stat and records nothing.
3. A command that saves the state (`clone`, `import`, `commit`, `update`) stores
   a token taken **before** it began reading or writing the working copy
   (`Watch` returns one). Events during the command land after that token and
   are seen next time. Taking it after would lose them.

A token may only be stored when the working copy matches the state: every path
the journal does not name must be unchanged since the token. `clone`, `import`,
and `commit` always leave it so. `update` and `status` leave it so only when
they found no local changes, and only then store a token (`status` saving the
state is then a refresh, like git's index refresh). If a token were stored over
a dirty working copy, a file edited before it and not yet committed would drop
out of the next answer. So after a daemon restart, a dirty working copy scans in
full until the next `commit`. Storing a token with the list of paths still
dirty, and checking those as well as the journal's, would lift that, and is left
for when it matters.

`gw`'s own writes (a clone, an update, the files a rebased commit takes in) are
filesystem events like any other, so the next command sees those paths, stats
them, finds them matching the state, and moves on. Nothing has to suppress them.

**The correctness argument.** A path missing from the journal is assumed
unchanged; everything else is checked exactly as a full scan checks it. So the
journal can only cause a wrong answer by omitting a path that changed, and every
way the daemon knows it might have done that (restart, overflow, platform
rescan, limits) answers `rescan`. The equivalence test drives random edits,
renames, deletions, and directory moves, and compares the journal-guided answer
with a full scan after each step.

**Registration.** `clone`, `import`, `commit`, `update`, and `status` call
`Watch` when a daemon is present (`clone` once its directory exists and before
it writes a file), so a working copy is watched from its first command. Registrations are not persisted; after a daemon restart, the first
command gets `rescan`, scans once, and re-registers. The daemon drops a root's
watch and journal when the root is deleted or moved away.

**Platforms.** Linux (inotify) and macOS (FSEvents), through one watcher
library. inotify needs a watch per directory, so a tree with more directories
than `fs.inotify.max_user_watches` allows gets `rescan` every time;
`gw status --verbose` says so, with the reason.

### The node-local object store

The daemon keeps objects in a `SegmentObjectStore` from `graftwood-store`.

- **`GetObjects` (`POST /v1/objects`).** Answer what the store holds; ask the
  upstream for the rest in one request; verify every received object against its
  id; store and return them. Concurrent requests for the same missing object
  share one upstream fetch, so eight clones at once cost the server one.
- **`PutBlobs` (`POST /v1/blobs`).** Forwarded upstream first; stored locally
  only after the upstream acknowledges it. The daemon never holds an object it
  has not received from, or delivered to, the upstream.
- **Every other route** is forwarded unchanged and its response passed back
  unchanged, errors included. Refs, the log, and derived data are never cached.
- **Upstream bound.** At most `--upstream-concurrency` (default 16) requests in
  flight, and a bounded queue behind them. A request that cannot be queued gets
  `Unavailable`.

**The store is a cache.** Losing it costs refetching, never correctness, because
every object is checked against its id when it is read. It does not need the
server's flush discipline; whether it syncs at all is the plan's call.

**Bounded by generations.** `--max-bytes` bounds the store. The daemon holds two
segment stores, *current* and *previous*. Reads try current, then previous; a
hit in previous is copied into current. When current passes half the bound,
previous is deleted, current becomes previous, and a new current starts. Objects
in use stay in current; objects nobody asked for in a whole generation leave
with previous. There is no per-object bookkeeping and no garbage collection
pass, which is what immutable, content-addressed objects allow.

### Snapshot boot

```sh
# The current generation's objects, whether or not a daemon is running:
graftwood-daemon snapshot --store DIR --out FILE
graftwood-daemon --upstream URL --store DIR --boot-from FILE
```

A snapshot is the current generation's objects: the recently used ones. It is
written in the segment store's frame format, so it carries its own hashes. With
`--boot-from`, a daemon whose store is empty imports the file before it accepts
connections, verifying every object against its id and skipping any that fail
(reported, not fatal). A daemon whose store is not empty ignores the flag. A
snapshot is always a cache filler: an object imported from it is served to
`GetObjects` like any other, and it never makes `PutBlobs` skip the upstream.

### Protocol version and errors

The `daemon` family's three operations are new operations: a minor protocol
version bump. No existing payload changes. `UpdateConflict` is a `gw` error, not
a protocol one: the server never sees an update.

## Invariants and constraints

- **Equivalence.** For any working copy and any sequence of edits, `gw status`
  and the changes `gw commit` records are the same with or without a daemon.
- **No daemon, no difference.** With no daemon, every command's behavior and
  output are what they are before this phase.
- **Objects are verified at every hop.** The daemon checks every object from the
  upstream and from a snapshot; `gw` keeps checking what it receives.
- **The store never stands in for the upstream on a write.** An object enters
  the store when the upstream returned it, after the upstream acknowledged
  storing it, or from a snapshot; `PutBlobs` always reaches the upstream.
- **Mutable data is never cached.** Repository operations are forwarded on every
  request.
- **Strict tiering.** A client with a daemon talks only to the daemon; the
  daemon only to its one upstream, within its concurrency bound.
- **The socket is private.** It is created mode `0600` in a directory only its
  user can enter, owns, and reaches without a symlink. `gw` checks the same
  before it trusts a socket.

## Acceptance criteria

- `gw status` prints `A`, `M`, and `D` lines that match the changes `gw commit`
  then records, in tests over files, executables, symlinks, deletions, and a
  racily-clean edit.
- The journal-equivalence test passes over randomized edit sequences, including
  directory renames and an injected overflow, on Linux and macOS in CI.
- With a token, a status after editing one file in a 10,000-file working copy
  stats only the paths the journal names (asserted by a test that counts them).
- A `Changes` made right after an edit includes the edited path even when the
  watcher is slow, or answers `rescan` when it cannot confirm in time (a test
  that delays event delivery).
- Restarting the daemon makes the next command scan in full with the right
  answer, and once a command has stored a fresh token, the ones after it use the
  journal again.
- `gw update` takes in another writer's changes, keeps a non-colliding local
  edit, and fails with `UpdateConflict` listing every colliding path without
  writing anything.
- With no socket, every existing `gw` test passes unchanged.
- Eight concurrent clones through one daemon of the same changeset fetch each
  object from the server once, and every clone matches the fixture byte for
  byte.
- A daemon at its `--upstream-concurrency` bound answers `Unavailable`, and `gw`
  retries the daemon, never the server.
- A store past `--max-bytes / 2` rotates, and an object read during the current
  generation survives the rotation.
- A daemon booted from a snapshot serves a clone of a snapshotted changeset
  without fetching any of its objects upstream; a snapshot with a corrupted
  frame boots with that object skipped and reported.
- `graftwood-bench` gains `status` and daemon-backed `commit-one-file`
  scenarios, and `--check` budgets that the watched one-file commit at 10,000
  files costs at most half the unwatched one in the same run. Results are in
  `benchmarks/README.md`. (The budget is checked on the Linux runner. On macOS it
  is not met: the platform watcher's delivery latency, about 11 ms, is more than a
  walk of 10,000 files costs there. The measurement is in the benchmark README.)

## Open questions

- **Watcher in the daemon or per working copy.** This spec puts it in the daemon
  (see [Components](#components-and-processes)); the review kept it there. The
  alternative is a small watcher process per working copy that `gw` starts and
  that dies with it after an idle timeout: no daemon needed for a fast `status`,
  at the price of a process per checkout. Revisit only if running a daemon turns
  out to be the obstacle to using the watcher.
- **The watcher library.** The `notify` crate covers inotify and FSEvents behind
  one API and reports overflow and rescan events, which `Changes` needs. The
  alternative is talking to inotify and FSEvents directly. A dependency decision
  for the plan, recorded in an ADR.
- **HTTP over a Unix socket from `gw`.** `gw`'s client is blocking `ureq`.
  Whether it reaches a Unix socket through `ureq`'s transport extension or
  through a small HTTP/1.1 connection of our own is for the plan; either way the
  routes and payloads are the server's.
- **Sharing a daemon between users.** CI machines often run every job as one
  user, and developer machines have one user, so phase 5 assumes one daemon per
  user. A machine-wide daemon needs a socket group and a rule for which working
  copies a caller may register.
- **`.gw/state` cost.** Once the walk is gone, loading and saving the whole
  state is the largest remaining per-file cost of a commit. An append-only
  state, or one read lazily, is the lever. When does it matter enough to do?
