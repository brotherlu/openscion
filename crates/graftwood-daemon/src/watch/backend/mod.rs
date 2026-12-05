//! What watches the filesystem for the journal.
//!
//! A [`Backend`] is told to watch a root and calls a [`Sink`] with every event
//! under it, in the order the platform delivered them, on a thread of its own.
//! It reports lost events as [`Raw::Lost`] and a reached platform limit as a
//! [`Failure::Limit`] when asked to watch. Nothing here knows about journals or
//! tokens, so a test can stand in a backend that delays, drops, or overflows.

#[cfg(test)]
pub(crate) mod chaos;
pub(crate) mod native;
#[cfg(test)]
pub(crate) mod scripted;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use graftwood_core::Rescan;

/// One thing a backend reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Raw {
    /// Something happened to `path`: it was created, written, renamed,
    /// removed, or had its metadata changed. `removed` says it is gone from
    /// there, which is how the journal notices its root disappear.
    Changed {
        /// The absolute path.
        path: PathBuf,
        /// Whether the event removed or renamed away the path.
        removed: bool,
    },
    /// Events were lost, or the platform asks for a rescan.
    Lost(Rescan),
}

/// Where a backend delivers events.
pub(crate) type Sink = Arc<dyn Fn(Raw) + Send + Sync>;

/// Why a root could not be watched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The platform's limit on watches was reached.
    Limit,
    /// Anything else, with the platform's message.
    Failed(String),
}

/// Keeps a watch alive: dropping it stops the watch.
pub(crate) struct Handle {
    _watch: std::sync::Mutex<Box<dyn Send>>,
}

impl Handle {
    /// Wraps whatever stops the watch when dropped.
    pub(crate) fn new(watch: impl Send + 'static) -> Self {
        // A mutex only so that a platform watcher that is `Send` but not
        // `Sync` can sit in a structure shared between threads.
        Self {
            _watch: std::sync::Mutex::new(Box::new(watch)),
        }
    }
}

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handle").finish_non_exhaustive()
    }
}

/// Something that watches directory trees.
pub(crate) trait Backend: std::fmt::Debug + Send + Sync + 'static {
    /// Starts watching `root` and everything under it, delivering to `sink`.
    ///
    /// # Errors
    ///
    /// Returns [`Failure::Limit`] when the platform cannot watch any more, and
    /// [`Failure::Failed`] for any other reason.
    fn watch(&self, root: &Path, sink: Sink) -> Result<Handle, Failure>;
}

#[cfg(test)]
mod test;
