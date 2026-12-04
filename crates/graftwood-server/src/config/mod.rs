//! Server configuration, read from the command line and the environment.
//!
//! Every option has a flag and a `GRAFTWOOD_*` environment variable, so the
//! same binary runs unchanged from a shell, a container, or a service manager.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;

/// The address the server listens on when none is configured.
///
/// Loopback only: exposing a server beyond the machine is a deliberate choice
/// made with `--listen`, never a default.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:7878";

/// How the server is configured.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "graftwood-server",
    version,
    about = "Serve the Graftwood API over HTTP"
)]
#[non_exhaustive]
pub struct ServerConfig {
    /// Address to listen on. Port 0 picks a free port.
    #[arg(long, env = "GRAFTWOOD_LISTEN", default_value = DEFAULT_LISTEN)]
    pub listen: SocketAddr,

    /// Directory to keep the repository in. The server creates it if it is
    /// missing or empty, and refuses a directory it did not create. Without
    /// it the repository is in memory, and a restart starts empty.
    #[arg(long, env = "GRAFTWOOD_DATA_DIR")]
    pub data_dir: Option<PathBuf>,
}

impl ServerConfig {
    /// Builds a configuration that listens on `listen`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_server::ServerConfig;
    /// let config = ServerConfig::new("127.0.0.1:0".parse().unwrap());
    /// assert_eq!(config.listen.port(), 0);
    /// ```
    #[must_use]
    pub fn new(listen: SocketAddr) -> Self {
        Self {
            listen,
            data_dir: None,
        }
    }

    /// The same configuration, keeping the repository in `data_dir`.
    ///
    /// # Examples
    ///
    /// ```
    /// # use graftwood_server::ServerConfig;
    /// let config = ServerConfig::default().with_data_dir("/var/lib/graftwood");
    /// assert_eq!(config.data_dir.as_deref(), Some(std::path::Path::new("/var/lib/graftwood")));
    /// ```
    #[must_use]
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(data_dir.into());
        self
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new(SocketAddr::from(([127, 0, 0, 1], 7878)))
    }
}

#[cfg(test)]
mod test;
