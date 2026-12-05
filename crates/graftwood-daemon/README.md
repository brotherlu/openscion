# graftwood-daemon

The Graftwood node daemon: one per machine and user, in front of the server. It
serves the server's HTTP routes on a Unix socket and passes every request on to
its one upstream, within a fixed bound. See
[`docs/specs/graftwood-client-daemon.md`](../../docs/specs/graftwood-client-daemon.md)
for the whole design and
[`docs/plans/graftwood-client-daemon.md`](../../docs/plans/graftwood-client-daemon.md)
for the order it is built in.

The daemon proxies the server and watches working copies, keeping a change journal
for each; `gw` uses both when it finds one (see the client README). The node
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
is missing, and a directory that group or others can enter is refused, so
`--socket /tmp/x.sock` is an error. A socket file left by a daemon that died is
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
