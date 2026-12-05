# Plan: Client and daemon

- **Status:** Done (phase 5)
- **Specification:**
  [`../specs/graftwood-client-daemon.md`](../specs/graftwood-client-daemon.md)
- **Builds on:** [`graftwood-persistence.md`](graftwood-persistence.md)

## Goal

Add `gw status` and `gw update`; a `graftwood-daemon` that serves the server's
routes on a Unix socket, keeps a bounded node-local object store, watches
working copies, and boots from a snapshot; and make `gw` use all of it when a
daemon is present and behave exactly as today when none is.

## Non-goals

As in the spec: FUSE checkouts, the regional cache, sharing a daemon between
users, distributing snapshots, linking checkout files to the store, an
incremental `.gw/state`, and any change to what the server does.

## Decisions to confirm in review

1. **The watcher lives in the daemon** (tasks 6, 7). The spec keeps it there;
   `gw` exits, and one daemon watches every checkout on the machine.
2. **The `notify` crate watches files** (task 6), behind a small `Watcher`
   trait of our own so tests can drive a fake that delays, drops, and
   overflows. Task 6 begins by checking `notify`'s licenses, MSRV, and its
   overflow and rescan reporting against `deny.toml`, and records the choice in
   an ADR. If it cannot report overflow, the fallback is raw inotify and
   FSEvents behind the same trait.
3. **`Changes` is fenced by a sentinel file** (task 6), the freshness rule added
   to the spec in review. Without it the journal can miss an edit whose event
   is in flight.
4. **The client reaches a Unix socket through `ureq`'s connector hook** (task 5),
   proven by a spike test first. The fallback is a small HTTP/1.1 client of our
   own over `UnixStream`, behind the same `ServerClient` methods.
5. **The daemon depends on the `graftwood` library crate** (task 4) and reaches
   its upstream with `ServerClient`, plus one new method, `forward`, that
   relays a request and its response without decoding them. The daemon buffers a
   whole body, as the server does; streaming is the API spec's open question.
6. **The node store never syncs** (task 8). It is a cache: reads are checked
   against ids, and a torn tail is truncated at open. A `Durability` option on
   `SegmentObjectStore`, defaulting to today's behavior, turns the syncs off.
7. **Generations are directories** (task 9): `store/gen-<n>`, current and
   previous. Rotation deletes the oldest directory; nothing is collected
   object by object.
8. **`.gw/state` gains a token with a format bump** (task 7): `GWS2` adds the
   token, `GWS1` and the legacy JSON stay readable, and the next save writes
   `GWS2`.
9. **The protocol goes to 1.3** (task 1), additive: three operations, no
   changed payload.

## Design

**Where the code goes.**

- `graftwood-proto/src/daemon/`: `DaemonInfo`, `WatchRequest`, `Token`,
  `ChangesRequest`, `ChangesResponse`, `Rescan` reasons.
- `graftwood/src/commands/status.rs` and `update.rs` (the existing file holds
  the helper a rebased commit uses; the command is added beside it);
  `workcopy/changes.rs` holds the one "what changed" function, full scan and
  journal-guided, behind one signature.
- `graftwood/src/client/` gains `Transport` (TCP or Unix socket) and daemon
  discovery.
- `crates/graftwood-daemon/`: `socket/` (listener, mode `0600`), `proxy/`
  (forwarding and the upstream bound), `objects/` (node store, single flight,
  generations), `watch/` (`Watcher`, `Journal`, the sentinel fence), `snapshot/`.
- `graftwood-store`: `Durability`, `SegmentObjectStore::export` and `import`
  for snapshots.

**What stays put.** The server, `Repository`, every existing payload, and every
existing `gw` test.

**Test seams.** The journal-equivalence test needs control of events, so the
`Watcher` trait has a fake that can delay, drop, coalesce into `dirs`, and
overflow. The real `notify` backend gets its own, smaller, live tests.

## Tasks, in order

Each task is test-first and its own pull request, stacked. File paths are under
`crates/`.

1. **Protocol: the `daemon` family.** `graftwood-proto/src/daemon/` with the
   payloads and `PROTOCOL_VERSION` 1.3. Tests: each payload's serde form is
   pinned; a 1.2 client binds to a 1.3 server and the reverse is refused as
   today; `graftwood-core` re-exports the types. Docs: `graftwood-api.md` gets
   the three operations.
2. **`gw status`, over the full scan.** Extract `workcopy::changes(root, state)
   -> Changes` from `commit`, with the full scan inside; `commit` and the new
   `status` both call it. Print `A`/`M`/`D` sorted. Tests: status lists what
   commit then records, over new, edited, executable-bit, symlink, deleted,
   kind-changed, and racily-clean files; clean prints nothing; exit 0; no
   server contact (the test points at a dead address). Every existing commit
   test passes unchanged.
3. **`gw update`.** Command around the existing `apply_changes`: `ResolveRef`,
   then diff and fetch within the sparse path. Before writing, intersect the
   diff's paths with `changes(...)`; any overlap is
   `Error::UpdateConflict { paths }`, all of them, with nothing written.
   Tests: takes in another writer's change; keeps a non-colliding edit; a
   collision lists every path and leaves the tree byte-identical; `Already up to
   date`; a sparse working copy updates only its subtree.
4. **The daemon crate and the proxy.** `graftwood-daemon` binary:
   `--socket`, `--upstream`, `--upstream-concurrency`. Listener on a Unix socket
   created mode `0600` in a directory made `0700`. Every route forwarded through
   `ServerClient::forward_get` and `forward_post` on blocking threads, behind a semaphore and a bounded
   queue that answers `Unavailable` when full. `GET /v1/daemon` answers
   `DaemonInfo`. Tests: a request through the daemon equals the same request to
   the server, errors included; a saturated daemon answers `Unavailable`; the
   socket's mode is `0600`; SIGTERM exits cleanly (as `server/tests/binary.rs`
   does); an address already in use fails with a message.
5. **`gw` finds and uses the daemon.** `Transport`, the spike, the discovery
   order in the spec, `--daemon`, `--no-daemon`, the upstream comparison, and
   backoff on `Unavailable` that never falls back to the server. Tests: each row
   of the spec's table; the whole existing suite with `GRAFTWOOD_DAEMON=off`
   and, in one extra run, through a daemon; a clone through a daemon matches
   the fixture.
6. **The journal and the watcher.** `watch/`: `Watcher` trait, the fake, the
   `notify` backend, `Journal` (latest sequence per path, floor, bound), the
   sentinel fence, `Watch` and `Changes` routes, instance id, roots dropped when
   deleted. Tests: events become paths and `dirs`; overflow, a platform rescan,
   the watch limit, a foreign instance, and a root registered later each answer
   `rescan` with their reason; the bound raises the floor and an older `since`
   rescans; a delayed fake still yields the edited path or `rescan`, never a
   miss; `.gw/` events are ignored; a live test per platform edits a file and
   sees its path.
7. **`gw` uses the journal.** State format `GWS2` with the token; read `GWS1`
   and the legacy JSON; `changes` takes the journal path when it has a token and
   a daemon; registration in `clone`, `import`, `commit`, `update`, `status`,
   with the token taken before the command reads or writes; a token is stored
   only over a clean working copy. Tests: the equivalence test, with the fake
   watcher, over randomized edits, renames, deletions, directory moves, and an
   injected overflow, comparing with the full scan after every step; a test that
   counts stats and asserts one edit in a 10,000-file tree stats only the named
   paths; a restart scans once, then uses the journal again; a dirty tree never
   stores a token; the no-daemon suite is unchanged.
8. **The node object store.** `Durability` on `SegmentObjectStore` (tests: the
   conformance suite in both modes; no sync calls in cache mode; a torn tail is
   still truncated). In the daemon, `GetObjects` answers from the store, asks
   the upstream for the rest in one request, verifies every object, stores,
   and returns it; a single-flight table merges concurrent misses; `PutBlobs`
   goes upstream first and is stored locally after the acknowledgement. Tests:
   eight concurrent clones of one changeset cost the fake upstream one fetch
   per object and each matches the fixture; a forged upstream object is refused;
   a `PutBlobs` that fails upstream stores nothing; `missing` passes through.
9. **Generations.** Current and previous stores under `store/`, promotion on a
   hit in previous, rotation when current passes `--max-bytes / 2`. Tests: a
   read during the current generation survives a rotation; an untouched object
   is gone after two; the bound holds under a stream of writes; a daemon
   restarted over existing generations reopens both.
10. **Snapshots.** `SegmentObjectStore::export` and `import`;
    `graftwood-daemon snapshot` and `--boot-from`. Tests: a snapshot round trips;
    a corrupted frame is skipped and reported, and the rest load; a non-empty
    store ignores `--boot-from`; a daemon booted from a snapshot serves a clone
    of its changeset with no upstream fetches; a snapshot taken while the daemon
    runs is readable.
11. **Benchmarks and docs.** `status` and daemon-backed `commit-one-file`
    scenarios; a `--check` budget that the watched 10,000-file commit costs at
    most half the unwatched one; results in `benchmarks/README.md`; the
    daemon's own README; `ROADMAP.md`, the spec's status, `docs/specs/README.md`,
    and this plan's checklist updated.

## Verification

- Focused, per task: `cargo test -p <crate> <filter>`.
- Always: the four contract commands in `CLAUDE.md`, the MSRV build, and
  `.github/scripts/check-file-coverage.sh 90`.
- Task 7 and 11 run on Linux and macOS in CI; the watcher live tests are the
  reason.
- The benchmark budget is checked on the Linux job, quiet machine, as in
  phase 4.

## Risks and open questions

- **Event delivery.** The sentinel fence assumes a watcher's events arrive in
  order. inotify and FSEvents both give that per stream; the live tests check
  it, and a timeout degrades to `rescan`, never to a wrong answer.
- **Watch limits.** A tree with more directories than inotify allows rescans
  every time; `status --verbose` says why. Not fixable here.
- **FSEvents latency.** The fence pays it on every `Changes`. Measured in task
  11: about 11 ms on macOS, every request after the first, against a walk of about
  1 ms per thousand files, so a watched `status` is level with a walk at 10,000
  files and slower below. The two ways to remove the floor are a threshold below
  which `gw` skips the journal, and a flush of the FSEvents stream instead of
  waiting for the sentinel (which `notify` does not expose). Neither was in this
  phase; `benchmarks/README.md` has the numbers.
- **`ureq` and Unix sockets.** The connector hook may not fit; the fallback is
  in decision 4 and costs one task's worth of code.
- **Forwarding buffers.** Large `GetObjects` responses are held whole, as on the
  server. Fine at today's sizes; streaming is the API spec's open question.
- **Cache-mode durability.** Not syncing relies on verified reads and the
  torn-tail truncation. Task 8's tests cover both, and the cost of being wrong
  is a refetch.
- **A dirty tree rescans after a restart.** Accepted in the spec; the stored
  dirty-path list lifts it later.

## Checklist

- [x] Spec accepted
- [x] Protocol: the `daemon` family, 1.3
- [x] `gw status` over the full scan
- [x] `gw update` and `UpdateConflict`
- [x] Daemon crate: socket, proxy, bound
- [x] `gw` finds and uses the daemon
- [x] Journal, watcher, sentinel fence
- [x] `gw` uses the journal; equivalence test
- [x] Node object store with single flight
- [x] Generations
- [x] Snapshots
- [x] Benchmarks, docs, roadmap
