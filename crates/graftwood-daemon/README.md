# graftwood-daemon

The Graftwood node daemon: one per machine and user, in front of the server. It
serves the server's HTTP routes on a Unix socket and passes every request on to
its one upstream, within a fixed bound. See
[`docs/specs/graftwood-client-daemon.md`](../../docs/specs/graftwood-client-daemon.md)
for the whole design and
[`docs/plans/graftwood-client-daemon.md`](../../docs/plans/graftwood-client-daemon.md)
for the order it is built in.

This is the proxy, and `gw` already uses it when it finds one (see the client
README). The node object store, the
filesystem watcher and its change journal, and snapshot boot are the steps after
it, and none of them is here yet.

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

## What it does

| Method | Path | Answered by |
| --- | --- | --- |
| `GET` | `/healthz` | the daemon: `ok` while it serves, whether or not the server is up |
| `GET` | `/v1/daemon` | the daemon: `{ upstream, instance }`; `instance` is new every run |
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
