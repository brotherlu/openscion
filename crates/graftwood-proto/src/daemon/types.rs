//! The daemon payload types.

use serde::{Deserialize, Serialize};

use crate::RepoPath;

/// What a daemon reports about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DaemonInfo {
    /// The server the daemon forwards to, as the URL it was started with.
    pub upstream: String,
    /// A random name for this daemon process. It changes on every restart, so
    /// a [`Token`] from before a restart is never taken for one after it.
    pub instance: String,
}

impl DaemonInfo {
    /// Builds a description for a daemon in front of `upstream`.
    #[must_use]
    pub fn new(upstream: impl Into<String>, instance: impl Into<String>) -> Self {
        Self {
            upstream: upstream.into(),
            instance: instance.into(),
        }
    }
}

/// A point in one working copy's change journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Token {
    /// The daemon process that issued it.
    pub instance: String,
    /// The working copy's root, as the daemon knows it.
    pub root: String,
    /// The journal's sequence number at that point.
    pub sequence: u64,
}

impl Token {
    /// Builds a token.
    #[must_use]
    pub fn new(instance: impl Into<String>, root: impl Into<String>, sequence: u64) -> Self {
        Self {
            instance: instance.into(),
            root: root.into(),
            sequence,
        }
    }
}

/// A request to watch a working copy. Asking again for a root already watched
/// changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WatchRequest {
    /// The canonical path of the working copy's root.
    pub root: String,
}

impl WatchRequest {
    /// Builds a request to watch `root`.
    #[must_use]
    pub fn new(root: impl Into<String>) -> Self {
        Self { root: root.into() }
    }
}

/// The answer to a [`WatchRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct WatchResponse {
    /// The journal's current point. Everything that happens to the working
    /// copy after this is visible to a later [`ChangesRequest`].
    pub token: Token,
}

impl WatchResponse {
    /// Builds an answer carrying `token`.
    #[must_use]
    pub fn new(token: Token) -> Self {
        Self { token }
    }
}

/// A request for what changed in a working copy since a [`Token`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChangesRequest {
    /// The canonical path of the working copy's root.
    pub root: String,
    /// The point to report from.
    pub since: Token,
}

impl ChangesRequest {
    /// Builds a request for the changes under `root` since `since`.
    #[must_use]
    pub fn new(root: impl Into<String>, since: Token) -> Self {
        Self {
            root: root.into(),
            since,
        }
    }
}

/// Why a daemon cannot vouch for everything since a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Rescan {
    /// The token came from another daemon process, such as before a restart.
    OtherInstance,
    /// The working copy was registered after the token's point, or not at all.
    Unregistered,
    /// The watcher's event queue overflowed and events were lost.
    Overflow,
    /// The platform said to rescan the root, or a changed path cannot be named
    /// as a [`RepoPath`] relative to it.
    PlatformRescan,
    /// The tree has more directories than the platform lets one user watch.
    WatchLimit,
    /// The journal grew past its bound and dropped the part the token needs.
    JournalBound,
    /// The watcher did not confirm in time that it had seen every earlier
    /// event.
    Unconfirmed,
}

/// The answer to a [`ChangesRequest`]: the paths to look at, or a request to
/// scan everything. Either way it carries the token to store.
///
/// On the wire it is `{ paths, dirs, token }` or `{ rescan, token }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum ChangesResponse {
    /// Every path that may have changed, and nothing else can have.
    Changed {
        /// Paths with an event of their own that are not directories now. The
        /// client stats each.
        paths: Vec<RepoPath>,
        /// Paths that are directories now, or are gone, and had an event: a
        /// directory renamed into place or removed, or one the watcher saw
        /// only as a whole. The client examines each path and everything at
        /// or under it, on disk and in its state.
        dirs: Vec<RepoPath>,
        /// The journal's point after these changes.
        token: Token,
    },
    /// The daemon cannot vouch for the interval.
    Rescan {
        /// Why.
        rescan: Rescan,
        /// The journal's current point, which a scan that follows may store.
        token: Token,
    },
}

impl ChangesResponse {
    /// Builds an answer that lists what changed.
    #[must_use]
    pub fn changed(paths: Vec<RepoPath>, dirs: Vec<RepoPath>, token: Token) -> Self {
        Self::Changed { paths, dirs, token }
    }

    /// Builds an answer that asks for a full scan.
    #[must_use]
    pub fn rescan(reason: Rescan, token: Token) -> Self {
        Self::Rescan {
            rescan: reason,
            token,
        }
    }

    /// The token to store, whichever the answer is.
    #[must_use]
    pub fn token(&self) -> &Token {
        match self {
            Self::Changed { token, .. } | Self::Rescan { token, .. } => token,
        }
    }
}
