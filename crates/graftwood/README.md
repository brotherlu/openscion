# graftwood

`gw`, the Graftwood command-line client. In the full design it lays out a
sparse working copy, watches it for edits, uploads blobs, and wraps the server's
history and landing APIs (see
[`docs/specs/graftwood-architecture.md`](../../docs/specs/graftwood-architecture.md)).
Today it implements import, commit, and clone against a `graftwood-server`.

```sh
gw version
gw server-info                                   # default http://127.0.0.1:7878
gw --server http://host:7878 import ./tree       # first changeset, creates `main`
gw commit -m "edit the readme" --dir ./tree      # record changes, move `main` by CAS
gw clone ./copy                                  # the whole snapshot
gw clone ./slice --path services/api             # one directory of it
```

| Command | What it does |
| --- | --- |
| `gw version` | prints the client and protocol versions |
| `gw server-info` | asks the server for its version and checks that the protocol binds |
| `gw import [DIR]` | records a directory as the repository's first changeset and creates the ref |
| `gw commit -m MSG [--dir DIR]` | records every change since the base changeset and moves the ref by compare-and-swap |
| `gw clone DEST [--path P]` | fetches a snapshot, or only the directory `P`, into a new working copy |

`--server` (or `GRAFTWOOD_SERVER`) picks the server; `--ref` picks the ref
(default `main`); `--author` (or `GRAFTWOOD_AUTHOR`) sets the author. A working
copy keeps its state in `.gw/state.json`, and `commit` talks to the server
the working copy came from. If someone else moved the ref first, `commit`
fails with `RefConflict`: there is no rebase yet.

The client speaks plain HTTP only for now. TLS will be added once a deployment
needs it.
