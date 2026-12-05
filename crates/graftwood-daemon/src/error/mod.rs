//! Crate-wide error and result types for the daemon.

use std::path::PathBuf;

/// Errors returned by the daemon.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// No `--socket` was given and no default location can be worked out.
    #[error("no socket path: pass --socket, or set XDG_RUNTIME_DIR")]
    NoDefaultSocket,
    /// The socket's directory could not be created or inspected.
    #[error("cannot use the socket directory {}: {source}", path.display())]
    Directory {
        /// The directory.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The socket's directory can be entered by other users, so its socket
    /// would not be private.
    #[error(
        "the socket directory {} is accessible to other users; use a directory only you can enter (mode 0700)",
        path.display()
    )]
    InsecureDirectory {
        /// The directory.
        path: PathBuf,
    },
    /// The socket's directory is a symlink, belongs to another user, or is
    /// otherwise not one only this user controls, so a client could not trust
    /// a socket in it.
    #[error(
        "the socket directory {} cannot be trusted: {reason}; use a directory you own that only you can enter (mode 0700)",
        path.display()
    )]
    UntrustedDirectory {
        /// The directory.
        path: PathBuf,
        /// Why it cannot be trusted.
        reason: graftwood::Untrusted,
    },
    /// Another daemon is already listening on the socket.
    #[error("a daemon is already listening on {}", path.display())]
    AlreadyRunning {
        /// The socket.
        path: PathBuf,
    },
    /// The socket could not be bound, usually because the path is taken by
    /// something that is not a socket.
    #[error("cannot listen on {}: {source}", path.display())]
    Bind {
        /// The socket.
        path: PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The node object store could not be opened: its directory cannot be
    /// created or read, or a segment in it is damaged.
    #[error("cannot open the object store {}: {source}", path.display())]
    Store {
        /// The store's directory.
        path: PathBuf,
        /// Why it could not be opened.
        #[source]
        source: graftwood_core::Error,
    },
    /// A snapshot could not be written, or the one to boot from could not be
    /// read. Damaged objects inside a snapshot are not this error.
    #[error("snapshot {}: {source}", path.display())]
    Snapshot {
        /// The snapshot file.
        path: PathBuf,
        /// Why.
        #[source]
        source: graftwood_core::Error,
    },
    /// The listener failed while serving.
    #[error("daemon stopped: {0}")]
    Serve(#[source] std::io::Error),
}

/// The daemon's standard result type.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod test;
