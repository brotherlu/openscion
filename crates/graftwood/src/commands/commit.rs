//! `gw commit`: record what changed since the base changeset.

use std::collections::HashSet;
use std::path::Path;

use graftwood_core::{Change, CreateChangeset, LandRequest, ObjectId, RepoPath};

use super::update::apply_changes;
use super::upload;
use crate::workcopy::{self, FileState};
use crate::{Error, Result, ServerClient};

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
/// ref, rebasing it if another writer moved the ref first. When it was
/// rebased, the working copy takes in what the other writers changed.
///
/// # Errors
///
/// Returns [`Error::NothingToCommit`] when nothing changed, and
/// [`Error::CommitConflict`] when landing conflicts, in which case the ref,
/// the working copy, and its state are untouched.
pub(crate) fn commit(root: &Path, author: &str, message: &str) -> Result<Committed> {
    let mut state = workcopy::load(root)?;
    let client = ServerClient::new(&state.server);
    let scanned = workcopy::scan(root)?;

    let mut changes = Vec::new();
    let mut blobs = Vec::new();
    let mut seen = HashSet::new();
    let mut present = HashSet::with_capacity(scanned.len());
    for file in &scanned {
        present.insert(file.path.as_str());
        let known = state.files.get(&file.path);
        if known.is_some_and(|known| workcopy::unchanged(file, known, state.written_at)) {
            continue;
        }
        let bytes = workcopy::read_content(root, file)?;
        let blob = workcopy::blob_id(&bytes);
        let fresh = FileState {
            kind: file.kind,
            blob,
            size: file.size,
            mtime: file.mtime,
        };
        // Touched but identical: refresh the stat data, record no change.
        if known.is_some_and(|known| known.kind == file.kind && known.blob == blob) {
            state.files.insert(file.path.clone(), fresh);
            continue;
        }
        changes.push(Change::Upsert {
            path: RepoPath::new(file.path.as_str())?,
            kind: file.kind,
            blob,
        });
        state.files.insert(file.path.clone(), fresh);
        if seen.insert(blob) {
            blobs.push((blob, bytes));
        }
    }
    let deleted: Vec<String> = state
        .files
        .keys()
        .filter(|path| !present.contains(path.as_str()))
        .cloned()
        .collect();
    for path in deleted {
        changes.push(Change::Delete {
            path: RepoPath::new(path.as_str())?,
        });
        state.files.remove(&path);
    }
    if changes.is_empty() {
        return Err(Error::NothingToCommit);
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
    workcopy::save(root, &mut state)?;
    Ok(Committed {
        changeset: info.id,
        landed: landed.landed,
        changes: count,
        updated,
    })
}
