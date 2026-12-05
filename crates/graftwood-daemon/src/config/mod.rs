//! Daemon configuration, read from the command line and the environment.
//!
//! Every option has a flag and a `GRAFTWOOD_*` environment variable, so the
//! same binary runs unchanged from a shell, a container, or a service manager.

use std::path::PathBuf;

use clap::Parser;

/// The server the daemon forwards to when none is configured: the one `gw`
/// talks to by default.
pub const DEFAULT_UPSTREAM: &str = graftwood::DEFAULT_SERVER;

/// How many requests may be in flight to the server at once when none is
/// configured.
pub const DEFAULT_UPSTREAM_CONCURRENCY: usize = 16;

/// How many more may wait behind them when none is configured.
pub const DEFAULT_UPSTREAM_QUEUE: usize = 64;

/// How the daemon is configured.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "graftwood-daemon",
    version,
    about = "The Graftwood node daemon: one per machine, in front of the server"
)]
#[non_exhaustive]
pub struct DaemonConfig {
    /// The Unix socket to listen on. Defaults to
    /// `$XDG_RUNTIME_DIR/graftwood/daemon.sock`, or
    /// `/tmp/graftwood-<uid>/daemon.sock`. Its directory must be one only
    /// this user can enter.
    #[arg(long, env = "GRAFTWOOD_DAEMON")]
    pub socket: Option<PathBuf>,

    /// The server to forward to.
    #[arg(long, env = "GRAFTWOOD_SERVER", default_value = DEFAULT_UPSTREAM)]
    pub upstream: String,

    /// The most requests in flight to the server at once.
    #[arg(
        long,
        env = "GRAFTWOOD_UPSTREAM_CONCURRENCY",
        default_value_t = DEFAULT_UPSTREAM_CONCURRENCY,
        value_parser = at_least_one
    )]
    pub upstream_concurrency: usize,

    /// The most requests that may wait for a slot. A request that finds the
    /// queue full is answered `Unavailable`.
    #[arg(
        long,
        env = "GRAFTWOOD_UPSTREAM_QUEUE",
        default_value_t = DEFAULT_UPSTREAM_QUEUE
    )]
    pub upstream_queue: usize,
}

/// Parses a count that must be at least one: zero requests in flight would
/// mean a daemon that never forwards anything.
fn at_least_one(text: &str) -> Result<usize, String> {
    match text.parse::<usize>() {
        Ok(0) => Err("must be at least 1".to_owned()),
        Ok(count) => Ok(count),
        Err(error) => Err(error.to_string()),
    }
}

impl DaemonConfig {
    /// Builds a configuration that listens on `socket` and forwards to
    /// `upstream`, with the default bounds.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/run/user/1000/graftwood/daemon.sock", "http://server:7878");
    /// assert_eq!(config.upstream_concurrency, 16);
    /// ```
    #[must_use]
    pub fn new(socket: impl Into<PathBuf>, upstream: impl Into<String>) -> Self {
        Self {
            socket: Some(socket.into()),
            upstream: upstream.into(),
            upstream_concurrency: DEFAULT_UPSTREAM_CONCURRENCY,
            upstream_queue: DEFAULT_UPSTREAM_QUEUE,
        }
    }

    /// The same configuration with other bounds.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/s", "http://u").with_bounds(2, 0);
    /// assert_eq!((config.upstream_concurrency, config.upstream_queue), (2, 0));
    /// ```
    #[must_use]
    pub fn with_bounds(mut self, concurrency: usize, queue: usize) -> Self {
        self.upstream_concurrency = concurrency;
        self.upstream_queue = queue;
        self
    }
}

#[cfg(test)]
mod test;
