//! Bringing a working copy up to a later snapshot after its commit landed
//! rebased: apply exactly what other writers changed.

use std::path::Path;

use graftwood_core::{Change, DiffRequest, EntryKind, ObjectId, ObjectKind, RepoPath};

use super::clone::{unique, verified};
use super::{FETCH_BATCH, diff};
use crate::workcopy::{self, FileState, State};
use crate::{Result, ServerClient};

/// Applies `Diff(from, to)` to the working copy at `root`, within its sparse
/// path, and records the new files in `state`. `from` is the changeset the
/// working copy holds, so the changes are exactly the other writers'.
/// Returns how many changes it applied.
///
/// Deletions come first: a file replaced by a directory, or a directory by
/// a file, needs the old shape gone before the new one is written, and the
/// diff lists the file `a` before the files beneath `a/`.
pub(super) fn apply_changes(
    client: &ServerClient,
    root: &Path,
    state: &mut State,
    from: ObjectId,
    to: ObjectId,
) -> Result<usize> {
    let mut request = DiffRequest::new(from, to);
    if let Some(sparse) = &state.sparse {
        request.paths = vec![RepoPath::new(sparse.as_str())?];
    }
    let mut changes = Vec::new();
    diff(client, request, |change| {
        changes.push(change.clone());
        Ok(())
    })?;

    let mut wanted: Vec<(&str, EntryKind, ObjectId)> = Vec::new();
    for change in &changes {
        match change {
            Change::Delete { path } => {
                workcopy::remove_file(root, path.as_str())?;
                state.files.remove(path.as_str());
            }
            Change::Upsert { path, kind, blob } => wanted.push((path.as_str(), *kind, *blob)),
        }
    }
    for batch in wanted.chunks(FETCH_BATCH) {
        let ids = unique(batch.iter().map(|(_, _, blob)| *blob));
        let bytes = client.fetch_objects(ids.clone())?;
        let blobs = verified(&bytes, ObjectKind::Blob, &ids)?;
        let checkout: Vec<_> = batch
            .iter()
            .map(|&(path, kind, blob)| workcopy::Checkout {
                path,
                kind,
                // `verified` returned every requested id, so the lookup holds.
                bytes: blobs.get(&blob).copied().unwrap_or_default(),
                replace: true,
            })
            .collect();
        let written = workcopy::write_files(root, &checkout)?;
        for (&(path, kind, blob), (size, mtime)) in batch.iter().zip(written) {
            state.files.insert(
                path.to_owned(),
                FileState {
                    kind,
                    blob,
                    size,
                    mtime,
                },
            );
        }
    }
    Ok(changes.len())
}
