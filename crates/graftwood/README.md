# graftwood

`gw`, the Graftwood command-line client. In the full design it lays out a
sparse working copy, watches it for edits, uploads blobs, and wraps the server's
history and landing APIs (see
[`docs/specs/graftwood-architecture.md`](../../docs/specs/graftwood-architecture.md)).
Today it implements import, commit, clone, log, diff, rebase, land, and revert
against a `graftwood-server`.

```sh
gw version
gw server-info                                   # default http://127.0.0.1:7878
gw --server http://host:7878 import ./tree       # first changeset, creates `main`
gw commit -m "edit the readme" --dir ./tree      # record changes and land them on `main`
gw status --dir ./tree                           # what a commit would record: A, M, D lines
gw update --dir ./tree                           # take in the ref's new changes, keeping local edits
gw clone ./copy                                  # the whole snapshot
gw clone ./slice --path services/api             # one directory of it
gw log                                           # `main`'s first-parent history
gw log --path services/api --until v1            # only what changed services/api
gw diff v1 main --path services/api              # what changed between snapshots
gw rebase 3f2a… main                             # replay a changeset onto `main`'s tip
gw land 3f2a…                                    # move `main` to include it, rebasing on lost races
gw revert 3f2a… -m "back out the cache change"   # undo it on `main` and land the undo
gw git import ../project                         # a git branch's history, onto `git/main`
```

| Command | What it does |
| --- | --- |
| `gw version` | prints the client and protocol versions |
| `gw server-info` | asks the server for its version and checks that the protocol binds |
| `gw import [DIR]` | records a directory as the repository's first changeset and creates the ref |
| `gw commit -m MSG [--dir DIR]` | records every change since the base changeset and lands it on the ref, rebasing it if another writer got there first and taking in what they changed |
| `gw status [--dir DIR] [--verbose]` | prints one `A` (untracked), `M` (changed), or `D` (gone) line per change a commit would record; reads the disk, the state, and the daemon if there is one, never the server; `--verbose` adds a last line, starting `# `, saying whether it scanned the whole tree or used the daemon's journal, and why |
| `gw update [--dir DIR]` | brings the working copy to its ref's tip, keeping local edits; fails with every colliding path, writing nothing, when a changed path also has a local change |
| `gw clone DEST [--path P]` | fetches a snapshot, or only the directory `P`, into a new working copy |
| `gw log [FROM] [--until U] [--path P]` | prints first-parent history, newest first, as `<id> <subject>` lines; with `P`, only the changesets that changed it |
| `gw diff FROM TO [--path P]…` | prints the changes between two snapshots as `U <path>` (added or modified) or `D <path>` (deleted) lines |
| `gw rebase ID ONTO` | replays `ID` onto `ONTO` and prints the id of the result, which is an existing changeset when there was nothing to create |
| `gw land ID [--ref R]` | moves `R` to include `ID`, rebasing it after every lost race; prints `landed <id> on R at version N`, or `R already holds <id>` when nothing moved |
| `gw git import REPO [--branch B] [--ref R] [--paths P] [--author-map F] [--dry-run] [--strict]` | imports a git branch's first-parent history as one changeset per commit onto `git/<branch>`, or `R`; run again, it imports only what is new; prints what it did and everything it left out |
| `gw revert ID [--ref R] [-m MSG]` | undoes `ID` on top of `R`'s tip and lands the result; the default message is `Revert "<subject>"`; prints `reverted ID as <id> on R`, or `R already undoes ID` when there is nothing to undo |

`--server` (or `GRAFTWOOD_SERVER`) picks the server; `--ref` picks the ref
(default `main`); `--author` (or `GRAFTWOOD_AUTHOR`) sets the author. `log`,
`diff`, `rebase`, `land`, and `revert` name a changeset by id or by ref (`FROM` defaults to `main`); a
64-character hex string is always read as an id. They follow the server's
pages to the end, printing as each page arrives. A working
copy keeps its state in `.gw/state.json`, and `commit` talks to the server
the working copy came from. If someone else moved the ref first, the server
rebases the commit onto the new tip and lands it, and `commit` then writes
exactly what the other writers changed into the working copy (within its sparse
path) and records the landed changeset as the new base; it prints
`committed N changes as <id>, landed as <id> with K changes from others`. If
the rebase conflicts, `commit` fails with the conflicting paths and the id of
the changeset it created, and leaves the ref, the working copy, and its state
untouched; the changeset stays in the log, unreferenced. A rebase, land, or
revert that conflicts fails with the conflicting paths and changes nothing.

A clone or update writes only inside the working copy, whatever the
repository holds. It refuses a path that passes through a symlinked
directory, and the top-level `.gw` in any case, failing with
`refusing to write <path>: <reason>`. It also writes symlinks only after every
other file. On a case-insensitive filesystem (macOS, Windows) a tree's symlink
`A` and file `a/x` name the same place. Writing symlinks last leaves `a/` a
directory, so creating `A` fails instead of leading `a/x` outside.

## Importing from git

`gw git import` reads a git repository with the `git` binary (2.30 or later, on
the `PATH`) and never writes to it. It follows the branch's first parent, so a
merge commit becomes one changeset holding what it changed against its first
parent, with the other parents' ids in `git.merged-parents`; the side branch's
own commits are not imported. Each changeset records where it came from in its
metadata: `git.commit`, the raw `git.author` and `git.committer` lines, and
`git.encoding` when the commit had one. Commit times are the server's, because
the server assigns `created_at`; the git times survive in those lines.

Run again, it continues after the commit the ref's tip records and imports only
what is new; with nothing new it changes nothing. It refuses, writing nothing,
when the ref's tip was not imported (`NotAnImportRef`: someone landed a native
change on it) or when the recorded commit is no longer on the branch's
first-parent line (`Diverged`: the branch was rewritten). A repository holds one
root changeset, so a git import needs an empty repository.

Whatever git holds and Graftwood cannot is counted and listed, never dropped
silently: submodules, paths that are not valid UTF-8 or break the path rules,
commit text that is not UTF-8, and files too large for one request. They are
also written into the changeset's `git.skipped`. `--strict` makes any of them a
failure before anything is written, and `--dry-run` reads everything and writes
nothing. `--paths P` imports only changes at or under `P`, in their original
locations, and `--author-map FILE` maps identities, one `old = new` per line,
where `old` is `Name <email>` or an email alone.

The ref moves after every 500 commits, so an import that is killed continues
from the last batch; the changesets of the batch it was in are left in the log,
unreferenced.

## The node daemon

If a [`graftwood-daemon`](../graftwood-daemon/README.md) is running on the
machine, `gw` sends its requests through it. It looks for the daemon's socket at
`--daemon PATH`, then `GRAFTWOOD_DAEMON`, then
`$XDG_RUNTIME_DIR/graftwood/daemon.sock`, then
`/tmp/graftwood-<uid>/daemon.sock`, and asks whatever it finds which server it
forwards to.

| What `gw` finds | What it does |
| --- | --- |
| no socket, or the connection is refused | talks to the server directly, exactly as before |
| something that is not a daemon, or a daemon for another server | talks to the server directly |
| a daemon for `--server` | sends every request through it |
| the daemon answers `Unavailable` | asks it again, up to eight times over about five seconds, and then fails with `Unavailable`; it never goes around the daemon |

`--no-daemon`, or `GRAFTWOOD_DAEMON=off`, skips the search. Server addresses are
compared by scheme, host, and port, so `localhost` and `127.0.0.1` are different
servers. The daemon is optional: with none running, nothing about `gw` changes.

### Looking only where things changed

With a daemon, `status`, `commit`, and `update` ask it which paths have had file
events since the last time, and look only at those, instead of stat-ing every
tracked file. `.gw/state` keeps a *token*, a point in the daemon's journal for
that working copy, taken before the command read or wrote any file. A command
that leaves the state matching the disk stores a fresh one: `clone`, `import`,
and `commit` always do; `update` and `status` do when they found no local
changes. A dirty working copy keeps the token it had, which still names every
edit made since. The answer is always what a full scan would give: when the
daemon cannot vouch for its list (it restarted, the watcher lost events, the
platform's watch limit was reached, the journal forgot the part needed, or it
did not confirm in time) it says so and `gw` scans, and `gw status --verbose`
says why. After a daemon restart the first command scans in full, and a clean
one stores a token, so the next uses the journal again; a dirty working copy
scans in full until its next `commit`.
On macOS the daemon's freshness check waits about 11 ms for FSEvents, which a walk
of a small tree beats, so a working copy of fewer than 8,000 tracked files is
scanned instead (`gw status --verbose` says so). `--journal-min-files N`, or
`GRAFTWOOD_JOURNAL_MIN_FILES`, changes the floor, and `0` always uses the journal;
on Linux the default is `0`. The daemon still tracks the working copy below the
floor, so it is used as soon as the tree grows past it.
The socket connection needs a Unix platform.

The client speaks plain HTTP only for now. TLS will be added once a deployment
needs it.
