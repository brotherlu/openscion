//! `gw commit`: record what changed since the base changeset.

use std::collections::HashSet;
use std::path::Path;

use graftwood_core::{Change, CreateChangeset, LandRequest, ObjectId, RepoPath};

use super::update::apply_changes;
use super::upload;
use super::{observe, remember};
use crate::workcopy;
use crate::{Error, Link, Result};

/// What a commit did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Committed {
    /// The changeset the commit created.
    pub(crate) changeset: ObjectId,
    /// The changeset the ref now holds: `changeset` itself, or its rebased
    /// copy when another writer moved the ref first.
    pub(crate) landed: ObjectId,
    /// How many changes the commit recorded.
    pub(crate) changes: usize,
    /// How many changes by other writers the working copy took in.
    pub(crate) updated: usize,
}

/// Commits every change in the working copy at `root` and lands it on the
/// ref, through the daemon `link` finds when there is one for its server, rebasing it if another writer moved the ref first. When it was
/// rebased, the working copy takes in what the other writers changed.
///
/// # Errors
///
/// Returns [`Error::NothingToCommit`] when nothing changed, and
/// [`Error::CommitConflict`] when landing conflicts, in which case the ref,
/// the working copy, and its state are untouched.
pub(crate) fn commit(link: &Link, root: &Path, author: &str, message: &str) -> Result<Committed> {
    let mut state = workcopy::load(root)?;
    let client = link.client(&state.server);
    let observed = observe(&client, root, &mut state)?;
    let found = observed.changes;
    if found.is_empty() {
        return Err(Error::NothingToCommit);
    }

    let mut changes = Vec::new();
    let mut blobs = Vec::new();
    let mut seen = HashSet::new();
    for file in found.found {
        changes.push(Change::Upsert {
            path: RepoPath::new(file.path.as_str())?,
            kind: file.kind,
            blob: file.blob,
        });
        if seen.insert(file.blob) {
            blobs.push((file.blob, file.bytes));
        }
    }
    for path in found.deleted {
        changes.push(Change::Delete {
            path: RepoPath::new(path.as_str())?,
        });
    }
    upload(&client, &blobs)?;
    let count = changes.len();
    let request = CreateChangeset::new(vec![state.base], changes, author, message);
    let info = client.create_changeset(&request)?;
    let landed = match client.land(&LandRequest::new(info.id, state.ref_name.as_str())) {
        Ok(landed) => landed,
        Err(Error::MergeConflict { paths, .. }) => {
            return Err(Error::CommitConflict {
                changeset: info.id,
                paths,
            });
        }
        Err(error) => return Err(error),
    };
    let mut updated = 0;
    if landed.landed != info.id {
        updated = apply_changes(&client, root, &mut state, info.id, landed.landed)?;
    }
    state.base = landed.landed;
    // A commit leaves the working copy matching its state, so the token taken
    // before it began reading may be stored.
    remember(&mut state, observed.started);
    workcopy::save(root, &mut state)?;
    Ok(Committed {
        changeset: info.id,
        landed: landed.landed,
        changes: count,
        updated,
    })
}
