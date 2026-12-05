# 2. Use `notify` for file watching

- **Status:** Accepted
- **Date:** 2026-12-05

## Context

The node daemon watches working copies so that `gw status` and `gw commit` can
stat only what changed
([`graftwood-client-daemon.md`](../specs/graftwood-client-daemon.md)). Linux
offers inotify and macOS FSEvents; they differ in what they report, how they
fail, and what they cost. The change journal needs three things from whatever
watches: events for every path under a root, a loud signal when events were
lost (a queue overflow, or the platform saying "rescan this subtree"), and a
distinct error when the platform's watch limit is reached. The journal is only
as honest as those signals, because a lost event it does not know about is a
wrong answer.

## Decision

Use the [`notify`](https://crates.io/crates/notify) crate, version 9, behind a
small `Backend` trait of our own in the daemon.

- `notify` covers inotify and FSEvents with one API, reports overflow and
  rescan requests as a flag on an event (`Event::need_rescan`), and reports a
  reached watch limit as its own error kind (`ErrorKind::MaxFilesWatch`).
- The trait keeps `notify` out of the journal and the registry, so tests drive
  them with a backend that delays, drops, or overflows on command, and a
  different watcher could replace it without touching them.
- Only the recursive watch is used. Events are turned into paths relative to
  the root; everything about what a path means (file or directory, still there
  or gone) is decided when the journal is read, not when the event arrives.

The two things the evaluation turned up:

- **Licenses.** `notify` is CC0-1.0, a public-domain dedication, and brings
  `xxhash-rust` under BSL-1.0, the Boost license. Both are permissive and
  compatible with the project's GPL-3.0-only. They are added to the allow list
  in `deny.toml`, with comments, and they come into the build only through the
  daemon, which is not published.
- **Minimum Rust version.** `notify` 9 needs 1.88; the workspace's is 1.89.

The alternative was to talk to inotify and FSEvents directly. That avoids the
dependency and its two licenses, and costs two platform backends of our own,
with their edge cases (recursive watches on inotify, event coalescing and
latency on FSEvents), for a feature whose value is in the journal above them.
If `notify` ever cannot report something the journal needs, the trait is where a
direct backend goes.

## Consequences

- The daemon gains `notify` and, through it, a handful of small crates
  (`notify-types`, `walkdir`, `xxhash-rust`, and on macOS the `objc2` bindings).
- `deny.toml` allows CC0-1.0 and BSL-1.0.
- Watching behavior that depends on the platform (event latency, whether a
  rename of a directory reports its contents, how overflow shows up) is covered
  by live tests that run on Linux and macOS in CI, not only by the fake backend.
- A tree with more directories than the platform lets one user watch cannot be
  watched. The journal answers `watch_limit`, and `gw` scans, as it does with no
  daemon.
