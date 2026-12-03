//! Server configuration, read from the command line and the environment.
//!
//! Every option has a flag and a `GRAFTWOOD_*` environment variable, so the
//! same binary runs unchanged from a shell, a container, or a service manager.

use std::net::SocketAddr;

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
        Self { listen }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new(SocketAddr::from(([127, 0, 0, 1], 7878)))
    }
}

#[cfg(test)]
mod test;
