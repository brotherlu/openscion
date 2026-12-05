//! The Graftwood node daemon: one per machine, in front of the server.
//!
//! In the architecture (`docs/specs/graftwood-architecture.md`) the daemon is
//! the tier between the clients on a machine and the server. It serves the
//! server's HTTP routes on a Unix socket, so `gw` and every other client on
//! the machine can talk to it exactly as they would to the server, and it
//! forwards every request to its one upstream within a fixed bound. This
//! phase-5 step is that proxy; the node object store, the filesystem watcher,
//! and snapshot boot arrive in the steps after it
//! (`docs/plans/graftwood-client-daemon.md`).
//!
//! # Routes
//!
//! | Method | Path | Answered by |
//! | --- | --- | --- |
//! | `GET` | `/healthz` | the daemon: `200 ok` while it is serving |
//! | `GET` | `/v1/daemon` | the daemon: [`DaemonInfo`](graftwood_core::DaemonInfo), its upstream and instance |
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
mod error;
mod proxy;
mod socket;

pub use config::{
    DEFAULT_UPSTREAM, DEFAULT_UPSTREAM_CONCURRENCY, DEFAULT_UPSTREAM_QUEUE, DaemonConfig,
};
pub use daemon::{Daemon, shutdown_signal};
pub use error::{Error, Result};
