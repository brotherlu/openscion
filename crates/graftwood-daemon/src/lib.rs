//! The Graftwood node daemon: one per machine, in front of the server.
//!
//! In the architecture (`docs/specs/graftwood-architecture.md`) the daemon is
//! the tier between the clients on a machine and the server. It serves the
//! server's HTTP routes on a Unix socket, so `gw` and every other client on
//! the machine can talk to it exactly as they would to the server, and it
//! forwards every request to its one upstream within a fixed bound. It also
//! watches the working copies clients register and keeps a change journal for
//! each, so `gw status` and `gw commit` can look at what changed instead of the
//! whole tree. It keeps the objects its clients have needed in a node-local store,
//! so each is fetched from the server once however many working copies on the
//! machine ask, within a bound (two generations, the older dropped when the newer
//! fills). A new daemon can start warm from a snapshot of another's store
//! (`--boot-from`, and the `snapshot` subcommand).
//!
//! # Routes
//!
//! | Method | Path | Answered by |
//! | --- | --- | --- |
//! | `GET` | `/healthz` | the daemon: `200 ok` while it is serving |
//! | `GET` | `/v1/daemon` | the daemon: [`DaemonInfo`](graftwood_core::DaemonInfo), its upstream and instance |
//! | `POST` | `/v1/daemon/watch` | the daemon: starts watching a working copy and returns a token |
//! | `POST` | `/v1/daemon/changes` | the daemon: the paths that changed since a token, or a request to scan |
//! | `POST` | `/v1/objects` | the daemon's object store, which fetches from the upstream what it lacks |
//! | `POST` | `/v1/blobs` | the upstream, then the daemon keeps a copy of what it accepted |
//! | `GET`, `POST` | every other path | the upstream, relayed unchanged |
//!
//! A request the daemon cannot pass on, because it is at its limit or the
//! upstream is unreachable, is answered `503` with an `Unavailable` error
//! body. The client's answer is to retry the daemon with backoff, not to go
//! around it: a saturated daemon must not become every client on the machine
//! reaching the server at once.
//!
//! # Entry points
//!
//! - [`DaemonConfig`] — the command-line and environment configuration.
//! - [`Daemon::bind`] then [`Daemon::serve`] — listen and serve until a
//!   shutdown future resolves.
//!
//! # What is deliberately not here
//!
//! No source control logic and no storage: requests are passed on, not
//! interpreted. This crate is Unix-only, because the socket is.

#[cfg(not(unix))]
compile_error!("graftwood-daemon listens on a Unix domain socket and needs a Unix platform");

mod bound;
mod config;
mod daemon;
#[cfg(test)]
mod equivalence;
mod error;
mod generations;
mod objects;
mod proxy;
mod snapshot;
mod socket;
mod watch;

pub use config::{
    Cli, Command, DEFAULT_FENCE_TIMEOUT_MS, DEFAULT_JOURNAL_BOUND, DEFAULT_MAX_BYTES,
    DEFAULT_UPSTREAM, DEFAULT_UPSTREAM_CONCURRENCY, DEFAULT_UPSTREAM_QUEUE, DaemonConfig,
};
pub use daemon::{Daemon, shutdown_signal};
pub use error::{Error, Result};
pub use graftwood_store::{Exported, Imported};
pub use snapshot::write_snapshot;
