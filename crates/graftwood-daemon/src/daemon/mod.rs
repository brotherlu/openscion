//! The daemon: a bound socket, and the routes it serves.

use std::collections::hash_map::RandomState;
use std::future::Future;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use graftwood::ServerClient;
use tokio::net::UnixListener;

use crate::generations::Generations;
use crate::objects::Objects;
use crate::proxy::{Proxy, routes};
use crate::watch::{Backend, Notify, Registry};
use crate::{DaemonConfig, Error, Result, snapshot, socket};
use graftwood_store::Imported;

/// A bound, not-yet-serving daemon.
#[derive(Debug)]
pub struct Daemon {
    listener: UnixListener,
    socket: PathBuf,
    booted: Option<Imported>,
    proxy: Arc<Proxy>,
}

impl Daemon {
    /// Binds the configured socket and prepares to forward to the configured
    /// upstream. The upstream is not contacted until a request needs it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoDefaultSocket`] when no socket path is configured
    /// and none can be worked out, and the socket errors of
    /// [`Error::Directory`], [`Error::InsecureDirectory`],
    /// [`Error::AlreadyRunning`], and [`Error::Bind`].
    pub fn bind(config: &DaemonConfig) -> Result<Self> {
        Self::bind_with(config, Arc::new(Notify::default()))
    }

    /// Like [`Daemon::bind`], watching working copies with `backend`.
    ///
    /// # Errors
    ///
    /// As for [`Daemon::bind`].
    pub(crate) fn bind_with(config: &DaemonConfig, backend: Arc<dyn Backend>) -> Result<Self> {
        let socket = match &config.socket {
            Some(path) => path.clone(),
            None => graftwood::default_socket_path().ok_or(Error::NoDefaultSocket)?,
        };
        let store_dir = config.store.clone().unwrap_or_else(|| {
            socket
                .parent()
                .map_or_else(|| PathBuf::from("store"), |dir| dir.join("store"))
        });
        let store =
            Generations::open(&store_dir, config.max_bytes).map_err(|source| Error::Store {
                path: store_dir.clone(),
                source,
            })?;
        // Before listening: a client must never reach a half-loaded store.
        let booted = match &config.boot_from {
            Some(path) => snapshot::boot(&store, path)?,
            None => None,
        };
        let listener = socket::listen(&socket)?;
        let instance = instance_id();
        let watching = Registry::new(
            backend,
            instance.clone(),
            config.journal_bound,
            Duration::from_millis(config.fence_timeout_ms),
        );
        let proxy = Proxy::new(
            ServerClient::new(&config.upstream),
            instance,
            config.upstream_concurrency,
            config.upstream_queue,
            watching,
            Objects::new(store),
        );
        Ok(Self {
            listener,
            socket,
            booted,
            proxy: Arc::new(proxy),
        })
    }

    /// What booting from a snapshot loaded, if the daemon did: it does when
    /// `--boot-from` was given and the store was empty.
    #[must_use]
    pub fn booted(&self) -> Option<Imported> {
        self.booted
    }

    /// The socket the daemon is listening on.
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Serves until `shutdown` resolves, then finishes in-flight requests,
    /// removes the socket file, and returns.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Serve`] when the listener fails.
    pub async fn serve(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let served = axum::serve(self.listener, routes(self.proxy))
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(Error::Serve);
        // The file would otherwise outlive the daemon; a later start would
        // replace it, but a client would see a socket nobody answers.
        let _ = std::fs::remove_file(&self.socket);
        served
    }
}

/// A name for this process that is different every run: 128 random bits from
/// the standard library's per-process hash seeds, in hex.
fn instance_id() -> String {
    let state = RandomState::new();
    let high = state.build_hasher().finish();
    let low = RandomState::new().build_hasher().finish();
    format!("{high:016x}{low:016x}")
}

/// Resolves on Ctrl-C or SIGTERM.
///
/// If a signal handler cannot be installed, that signal is ignored rather than
/// shutting the daemon down immediately.
pub async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod test;
