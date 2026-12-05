# graftwood-daemon

The Graftwood node daemon: one per machine and user, in front of the server. It
serves the server's HTTP routes on a Unix socket and passes every request on to
its one upstream, within a fixed bound. See
[`docs/specs/graftwood-client-daemon.md`](../../docs/specs/graftwood-client-daemon.md)
for the whole design and
[`docs/plans/graftwood-client-daemon.md`](../../docs/plans/graftwood-client-daemon.md)
for the order it is built in.

The daemon proxies the server, keeps the objects its clients have needed, and watches
working copies, keeping a change journal for each; `gw` uses all of it when it finds
one (see the client README). The node
object store and snapshot boot are the steps after this, and are not here yet.

```sh
cargo run -p graftwood-daemon -- --upstream http://127.0.0.1:7878
graftwood-daemon --socket /run/user/1000/graftwood/daemon.sock --upstream http://server:7878
GRAFTWOOD_DAEMON=/path/to/daemon.sock GRAFTWOOD_SERVER=http://server:7878 graftwood-daemon
```

| Flag | Environment | Default |
| --- | --- | --- |
| `--socket PATH` | `GRAFTWOOD_DAEMON` | `$XDG_RUNTIME_DIR/graftwood/daemon.sock`, else `/tmp/graftwood-<uid>/daemon.sock` |
| `--upstream URL` | `GRAFTWOOD_SERVER` | `http://127.0.0.1:7878` |
| `--upstream-concurrency N` | `GRAFTWOOD_UPSTREAM_CONCURRENCY` | 16 |
| `--store DIR` | `GRAFTWOOD_STORE` | `store` beside the socket |
| `--max-bytes N` | `GRAFTWOOD_MAX_BYTES` | 10 GiB |
| `--boot-from FILE` | `GRAFTWOOD_BOOT_FROM` | none |
| `--upstream-queue N` | `GRAFTWOOD_UPSTREAM_QUEUE` | 64 |
| `--journal-bound N` | `GRAFTWOOD_JOURNAL_BOUND` | 100,000 paths per working copy |
| `--fence-timeout-ms N` | `GRAFTWOOD_FENCE_TIMEOUT_MS` | 1000 |

## What it does

| Method | Path | Answered by |
| --- | --- | --- |
| `GET` | `/healthz` | the daemon: `ok` while it serves, whether or not the server is up |
| `GET` | `/v1/daemon` | the daemon: `{ upstream, instance }`; `instance` is new every run |
| `POST` | `/v1/daemon/watch` | the daemon: starts watching a working copy, returns a token |
| `POST` | `/v1/daemon/changes` | the daemon: what changed since a token, or `rescan` |
| `POST` | `/v1/objects` | the daemon's object store, filling from the upstream what it lacks |
| `POST` | `/v1/blobs` | the upstream, then the store keeps a copy |
| `GET`, `POST` | everything else | the upstream, relayed with its status, content type, and body unchanged, errors included |

Any other method is `405` and never reaches the upstream.

## The bound

At most `--upstream-concurrency` requests are upstream at once, and at most
`--upstream-queue` more wait for a slot. A request that finds both full, or an
upstream that cannot be reached, is answered `503` with an `Unavailable` error
body and `retry-after: 1`. A client retries the daemon with backoff and never
goes around it to the server: a saturated daemon must not become every client on
the machine reaching the server at once (strict tiering, in the architecture
spec).

## The node object store

Objects are immutable and named by their content, so a copy can be served to anyone
without asking the server. `POST /v1/objects` answers what the store holds and asks
the server for the rest in **one** request, so a working copy whose files the machine
already has costs the server nothing, and a request the store can answer whole never
reaches it.

- **One fetch per object.** If two requests want an object the store lacks, the first
  fetches it and the second waits for that answer. Eight clones of one snapshot at
  once cost the server one fetch of each object. (Tested against a counting server.)
- **Every object is checked.** The server's frames carry no kind, so an object is
  hashed as a blob and as a tree and kept only if one of those is the id it was
  asked for by. Bytes that are neither are refused with `502` and `CorruptObject`,
  stored nowhere, and fail every request waiting for them.
- **Errors pass through.** A server error for a fetch, such as an unknown object, is
  the answer to every request that needed it, unchanged.
- **Uploads go to the server first.** `POST /v1/blobs` is relayed unchanged, and the
  blobs are stored here only if the server answered `200`. The store never holds
  an object it was not given by the server or handed to it.
- **It is a cache.** The store is made of [`SegmentObjectStore`]s opened without
  flushing (`Durability::Cache`), so losing it, or the end of it after a crash, costs a
  refetch; every read is checked against the id. Deleting the directory is safe.
  One limit: an object found *damaged* in the store is fetched again for the request
  but not replaced, because the segment store never overwrites an id it holds.

### Keeping it bounded

`--max-bytes` bounds the store without any per-object bookkeeping. It is two
*generations*, each a segment store in a directory of its own (`store/gen-<n>`):

- Reads try the **current** generation, then the **previous** one. An object found
  in previous is copied into current, so what is in use keeps moving forward.
- Writes go to current. When current has grown past **half** the bound, previous is
  deleted, current becomes previous, and a new current starts.

An object nobody asked for during a whole generation leaves with it; one that is
asked for stays. The store holds at most the bound plus a batch or two, since each
generation stops growing at half of it. A generation's directory is removed when the
last reader of it lets go, so a rotation never pulls a file from under a read. When
the daemon starts it keeps the two highest-numbered generations and deletes any
older ones a crash left behind. A rotation also drops a *damaged* copy of an object,
which is how one is eventually replaced.

[`SegmentObjectStore`]: ../graftwood-store/README.md

## Starting warm, from a snapshot

A new machine's first jobs would fetch everything from the server. A snapshot is a
file of the objects an earlier daemon had been using, so a new one can start with
them:

```sh
graftwood-daemon snapshot --store /var/cache/graftwood/store --out objects.snapshot
graftwood-daemon --upstream http://server:7878 --boot-from objects.snapshot
```

- **What is in it.** The store's *current* generation, one object to a frame in the
  segment store's format, so a damaged frame costs one object. (Taken just after a
  rotation it holds little, since the new generation starts empty.) It is read from
  the files without opening the store, so it can be taken whether or not a daemon is
  running on it; a half-written last frame of a live store is skipped, not counted.
  It is written to `FILE.partial` and renamed, so a half-written snapshot is never at
  `FILE`.
- **Booting.** A daemon whose store is **empty** loads the file before it listens,
  and prints `booted from FILE: N objects, M skipped` after its first line. A store
  that already holds anything ignores `--boot-from`, and does not open the file. A
  file that cannot be opened stops the daemon, because that is the operator's
  mistake; damaged *contents* never do.
- **Every object is checked.** Each is checked against its id as it is loaded. One
  that fails, or whose frame fails its hash, is skipped and counted, and a snapshot
  that ends in something unreadable loads what came before it and says so.
- **A cache filler, nothing more.** An object loaded from a snapshot is served like
  any other, and never stands in for the server on a write: `POST /v1/blobs` still
  reaches it. Where the file comes from is the operator's business.
- **Size.** A snapshot bigger than half of `--max-bytes` makes the first generation
  larger than that until the next write rotates it.

## Watching working copies

`Watch` registers a working copy (an absolute path to a directory) and returns a
token. `Changes` takes a token and answers the paths that had events since: the
files, and the directories (anything that is a directory now or is gone, to be
walked whole). The list is complete: a path missing from it has had no event. When
the daemon cannot promise that, it answers `rescan` with a reason, and the client
scans the whole tree instead:

| Reason | When |
| --- | --- |
| `other_instance` | the token is from another daemon process, such as before a restart |
| `unregistered` | the working copy was not watched, or was registered after the token |
| `overflow` | the watcher lost events |
| `platform_rescan` | the platform asked for a rescan, the root was removed, or a changed name cannot be a repository path |
| `watch_limit` | the platform's limit on watches was reached (inotify: `fs.inotify.max_user_watches`) |
| `journal_bound` | the journal forgot the part the token needs |
| `unconfirmed` | the watcher did not confirm in time that it was caught up |

A watcher delivers events after the fact, so before answering, `Changes` writes a
small file under the working copy's `.gw/` and waits for the watcher to report it.
Events arrive in order, so every earlier edit has been recorded by then. That
costs one file event of latency per question, and a watcher that does not answer
within `--fence-timeout-ms` is `unconfirmed`, never a silent miss. The platform
watcher is `notify` (inotify on Linux, FSEvents on macOS; see
[ADR 2](../../docs/adr/0002-use-notify-for-file-watching.md)). The journal keeps
its latest event per path, so a path that changes often is one entry, and a late
duplicate event can name a path again; that costs a stat, not an answer.

## The socket is private

The socket is created mode `0600`. Its directory is created mode `0700` when it
is missing. A directory that group or others can enter is refused, so
`--socket /tmp/x.sock` is an error. So is one that belongs to another user or
that is a symlink, since anyone can create `/tmp/graftwood-<uid>` first. The
check runs before the daemon writes anything, including its store, and it is
the same check `gw` makes before it trusts a socket. A socket file left by a daemon that died is
replaced; one with a live daemon behind it is not, and a second daemon exits
saying so. The file is removed on a clean exit (Ctrl-C or SIGTERM).

A Unix socket path is limited to about a hundred bytes (104 on macOS, 108 on
Linux). On macOS, where `TMPDIR` is long, a deeply nested path fails to bind
with `path must be shorter than SUN_LEN`.

## Limits

- One daemon serves one user. A socket group for a machine-wide daemon is an
  open question in the spec.
- A request or answer is held whole in memory, as it is on the server (1 GiB
  at most for a request).
- Unix only.
