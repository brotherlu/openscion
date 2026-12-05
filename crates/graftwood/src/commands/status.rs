//! `gw status`: list what a commit would record, without the server.
//!
//! Status asks the daemon, when there is one, which paths to look at, and
//! stores a fresh token when the working copy is clean, which refreshes it the
//! way git refreshes its index. That is the only thing it ever writes.

use std::path::Path;

use super::{Basis, observe, remember};
use crate::{Link, Result, workcopy};

/// What a commit would record for one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// An untracked file.
    Added,
    /// A tracked file whose kind or content changed.
    Modified,
    /// A tracked file that is gone.
    Deleted,
}

impl Mark {
    /// The letter `gw status` prints.
    pub(crate) fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Modified => 'M',
            Self::Deleted => 'D',
        }
    }
}

/// What `gw status` found.
#[derive(Debug)]
pub(crate) struct Status {
    /// What a commit would record, sorted by path.
    pub(crate) marks: Vec<(Mark, String)>,
    /// How it was found.
    pub(crate) basis: Basis,
}

/// The changes under the working copy at `root`, sorted by path. It reads the
/// disk, the state, and the daemon if there is one, and never the server.
///
/// # Errors
///
/// Returns [`crate::Error::NotAWorkingCopy`] when `root` is not a working copy
/// and [`crate::Error::Io`] when the tree cannot be read.
pub(crate) fn status(link: &Link, root: &Path) -> Result<Status> {
    let mut state = workcopy::load(root)?;
    let client = link.client(&state.server);
    let observed = observe(&client, root, &mut state)?;
    let clean = observed.changes.is_empty();
    let advanced = !matches!(observed.basis, Basis::Journal { paths: 0, dirs: 0 });
    let found = observed.changes;
    let mut marks: Vec<(Mark, String)> = found
        .found
        .into_iter()
        .map(|file| {
            let mark = if file.added {
                Mark::Added
            } else {
                Mark::Modified
            };
            (mark, file.path)
        })
        .chain(found.deleted.into_iter().map(|path| (Mark::Deleted, path)))
        .collect();
    marks.sort_by(|a, b| a.1.cmp(&b.1));
    // A clean tree matches the state, so the token taken before looking may be
    // stored. A dirty one does not, and keeps the token it had, which still
    // names every edit made since it.
    if clean && advanced && observed.started.is_some() {
        remember(&mut state, observed.started);
        workcopy::save(root, &mut state)?;
    }
    Ok(Status {
        marks,
        basis: observed.basis,
    })
}
