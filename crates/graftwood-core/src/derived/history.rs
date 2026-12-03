//! Path history: for a changeset and a path, the newest changeset at or
//! before it on the first-parent line that changed the path
//! (`docs/specs/graftwood-data-model.md#derived-data`).
//!
//! This kind is lazy. Nothing is computed on append; a value is found the
//! first time a query asks, by walking the first-parent line from the
//! changeset until a changeset whose changes touch the path, and every
//! changeset that walk passed shares the answer. [`PathHistory`] memoizes
//! those answers, so asking again, from anywhere on the stretch already
//! walked, costs one lookup.
//!
//! A value is a pure function of the log, so a lost race between two readers
//! filling the same entry only repeats work. The memo sits behind a `Mutex`
//! so every query stays `&self`, which lets the server serve them under its
//! read lock.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use graftwood_proto::{ObjectId, RepoPath};

/// A path-history value: the newest change to a path at or before some
/// changeset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Latest {
    /// This changeset changed the path.
    At(ObjectId),
    /// No changeset on the line back to the root changed the path.
    Never,
}

type Memo = HashMap<(ObjectId, RepoPath), Latest>;

/// Remembered path-history values, by changeset and path.
#[derive(Debug, Default)]
pub(crate) struct PathHistory {
    latest: Mutex<Memo>,
}

impl PathHistory {
    /// An empty memo.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The remembered value for `changeset` and `path`, if there is one.
    pub(crate) fn get(&self, changeset: ObjectId, path: &RepoPath) -> Option<Latest> {
        self.lock().get(&(changeset, path.clone())).copied()
    }

    /// Remembers that the newest change to `path` at or before each of
    /// `changesets` is `latest`.
    pub(crate) fn record(&self, changesets: &[ObjectId], path: &RepoPath, latest: Latest) {
        let mut memo = self.lock();
        for &changeset in changesets {
            memo.insert((changeset, path.clone()), latest);
        }
    }

    // The memo only ever holds values that are true of the log, so one left
    // behind by a panicking writer is still correct.
    fn lock(&self) -> MutexGuard<'_, Memo> {
        self.latest.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
