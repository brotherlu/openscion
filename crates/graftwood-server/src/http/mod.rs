//! The HTTP surface: routes, the listener, and graceful shutdown.
//!
//! [`router`] is a plain [`axum::Router`] over a shared repository, so it can
//! be served by [`Server`] or embedded elsewhere. [`Server`] separates binding from serving so a caller —
//! a test, or the binary printing its address — learns the bound address
//! before the first request arrives, even when it asked for port 0.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use axum::routing::get;
use axum::{Json, Router};
use graftwood_core::{PROTOCOL_VERSION, Repository, ServerInfo};
use tokio::net::TcpListener;

use crate::{Error, Result, ServerConfig, SharedRepository, api};

/// Builds the server's HTTP routes over `repository`.
///
/// # Examples
///
/// ```
/// use std::sync::{Arc, RwLock};
/// use graftwood_core::Repository;
///
/// let app = graftwood_server::router(Arc::new(RwLock::new(Repository::new())));
/// # let _ = app;
/// ```
pub fn router(repository: SharedRepository) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/version", get(version))
        .merge(api::routes())
        .with_state(api::App::new(repository))
}

async fn healthz() -> &'static str {
    "ok"
}

async fn version() -> Json<ServerInfo> {
    Json(ServerInfo::new(env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION))
}

/// A bound, not-yet-serving server with its own repository: in memory, or
/// over the configured data directory.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    local_addr: SocketAddr,
    repository: SharedRepository,
}

impl Server {
    /// Opens the repository, then binds the configured listen address. The
    /// repository comes first so that a data directory that cannot be opened
    /// stops the server before it listens, never leaving a server up that
    /// cannot keep what it is given.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DataDir`] when the data directory cannot be opened,
    /// and [`Error::Bind`] when the address cannot be bound.
    pub async fn bind(config: &ServerConfig) -> Result<Self> {
        let repository = match &config.data_dir {
            Some(path) => {
                graftwood_store::open_repository(path).map_err(|source| Error::DataDir {
                    path: path.clone(),
                    source,
                })?
            }
            None => Repository::new(),
        };
        let bind_error = |source| Error::Bind {
            addr: config.listen,
            source,
        };
        let listener = TcpListener::bind(config.listen).await.map_err(bind_error)?;
        let local_addr = listener.local_addr().map_err(bind_error)?;
        Ok(Self {
            listener,
            local_addr,
            repository: Arc::new(RwLock::new(repository)),
        })
    }

    /// The address the server is bound to, with any port 0 resolved.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Serves [`router`] until `shutdown` resolves, then finishes in-flight
    /// requests and returns.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Serve`] when the listener fails.
    pub async fn serve(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        axum::serve(self.listener, router(self.repository))
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(Error::Serve)
    }
}

/// Resolves on Ctrl-C, or on SIGTERM on Unix.
///
/// If a signal handler cannot be installed, that signal is ignored rather than
/// shutting the server down immediately.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod test;
