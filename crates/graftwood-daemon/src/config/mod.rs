//! Daemon configuration, read from the command line and the environment.
//!
//! Every option has a flag and a `GRAFTWOOD_*` environment variable, so the
//! same binary runs unchanged from a shell, a container, or a service manager.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// The server the daemon forwards to when none is configured: the one `gw`
/// talks to by default.
pub const DEFAULT_UPSTREAM: &str = graftwood::DEFAULT_SERVER;

/// How many requests may be in flight to the server at once when none is
/// configured.
pub const DEFAULT_UPSTREAM_CONCURRENCY: usize = 16;

/// How many more may wait behind them when none is configured.
pub const DEFAULT_UPSTREAM_QUEUE: usize = 64;

/// How many bytes the node object store may hold when none is configured: ten
/// gibibytes.
pub const DEFAULT_MAX_BYTES: u64 = 10 << 30;

/// How many paths one working copy's change journal keeps when none is
/// configured.
pub const DEFAULT_JOURNAL_BOUND: usize = 100_000;

/// How long, in milliseconds, a `Changes` waits for the watcher to confirm it
/// is caught up when none is configured.
pub const DEFAULT_FENCE_TIMEOUT_MS: u64 = 1000;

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

    /// Where the node object store keeps its files. Defaults to `store` beside
    /// the socket, in the directory only this user can enter. The store is a
    /// cache: deleting it costs refetching, never correctness.
    #[arg(long, env = "GRAFTWOOD_STORE")]
    pub store: Option<PathBuf>,

    /// A snapshot to load into the node object store before listening, if the
    /// store is empty; a store that holds anything ignores it. Make one with
    /// `graftwood-daemon snapshot`.
    #[arg(long, env = "GRAFTWOOD_BOOT_FROM")]
    pub boot_from: Option<PathBuf>,

    /// About how many bytes the node object store may hold. The store is two
    /// generations, each rotated out once it passes half of this, so it holds
    /// at most this much plus a batch or two.
    #[arg(
        long,
        env = "GRAFTWOOD_MAX_BYTES",
        default_value_t = DEFAULT_MAX_BYTES,
        value_parser = at_least_one_byte
    )]
    pub max_bytes: u64,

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

    /// The most paths one working copy's change journal keeps. Past it the
    /// journal forgets its oldest half, and a client that needed the forgotten
    /// part scans.
    #[arg(
        long,
        env = "GRAFTWOOD_JOURNAL_BOUND",
        default_value_t = DEFAULT_JOURNAL_BOUND,
        value_parser = at_least_one
    )]
    pub journal_bound: usize,

    /// How long, in milliseconds, a request for changes waits for the watcher
    /// to confirm it has seen every earlier event before telling the client to
    /// scan.
    #[arg(
        long,
        env = "GRAFTWOOD_FENCE_TIMEOUT_MS",
        default_value_t = DEFAULT_FENCE_TIMEOUT_MS
    )]
    pub fence_timeout_ms: u64,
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

/// Parses a byte count that must be at least one.
fn at_least_one_byte(text: &str) -> Result<u64, String> {
    match text.parse::<u64>() {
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
            store: None,
            boot_from: None,
            max_bytes: DEFAULT_MAX_BYTES,
            upstream_concurrency: DEFAULT_UPSTREAM_CONCURRENCY,
            upstream_queue: DEFAULT_UPSTREAM_QUEUE,
            journal_bound: DEFAULT_JOURNAL_BOUND,
            fence_timeout_ms: DEFAULT_FENCE_TIMEOUT_MS,
        }
    }

    /// The same configuration, keeping the node object store in `store`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/s", "http://u").with_store("/var/cache/graftwood");
    /// assert_eq!(config.store.as_deref(), Some(std::path::Path::new("/var/cache/graftwood")));
    /// ```
    #[must_use]
    pub fn with_store(mut self, store: impl Into<PathBuf>) -> Self {
        self.store = Some(store.into());
        self
    }

    /// The same configuration, booting an empty store from the snapshot at
    /// `path`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/s", "http://u").with_boot_from("/srv/objects.snapshot");
    /// assert!(config.boot_from.is_some());
    /// ```
    #[must_use]
    pub fn with_boot_from(mut self, path: impl Into<PathBuf>) -> Self {
        self.boot_from = Some(path.into());
        self
    }

    /// The same configuration with the node object store bounded to
    /// `max_bytes`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/s", "http://u").with_max_bytes(1 << 20);
    /// assert_eq!(config.max_bytes, 1 << 20);
    /// ```
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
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

    /// The same configuration with another journal bound and fence timeout.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_daemon::DaemonConfig;
    /// let config = DaemonConfig::new("/s", "http://u").with_watching(50, 250);
    /// assert_eq!((config.journal_bound, config.fence_timeout_ms), (50, 250));
    /// ```
    #[must_use]
    pub fn with_watching(mut self, journal_bound: usize, fence_timeout_ms: u64) -> Self {
        self.journal_bound = journal_bound;
        self.fence_timeout_ms = fence_timeout_ms;
        self
    }
}

/// The `graftwood-daemon` command line: serve, or one of the subcommands.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "graftwood-daemon",
    version,
    about = "The Graftwood node daemon: one per machine, in front of the server"
)]
#[non_exhaustive]
pub struct Cli {
    /// How to serve, when no subcommand is given.
    #[command(flatten)]
    pub config: DaemonConfig,

    /// What to do instead of serving.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// What `graftwood-daemon` can do other than serve.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum Command {
    /// Write the node object store's current generation to a snapshot file,
    /// whether or not a daemon is running on it.
    Snapshot {
        /// The store's directory, the daemon's `--store`.
        #[arg(long, env = "GRAFTWOOD_STORE")]
        store: PathBuf,
        /// Where to write the snapshot.
        #[arg(long)]
        out: PathBuf,
    },
}

#[cfg(test)]
mod test;
