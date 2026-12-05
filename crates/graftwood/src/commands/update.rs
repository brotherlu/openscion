//! Bringing a working copy up to a later snapshot after its commit landed
//! rebased: apply exactly what other writers changed.

use std::path::Path;

use graftwood_core::{Change, DiffRequest, EntryKind, ObjectId, ObjectKind, RepoPath};

use super::clone::{unique, verified};
use super::{FETCH_BATCH, diff};
use super::{observe, remember};
use crate::workcopy::{self, FileState, State};
use crate::{Error, Link, Result, ServerClient};

/// The changes `Diff(from, to)` lists, within the working copy's sparse path.
fn plan(client: &ServerClient, state: &State, from: ObjectId, to: ObjectId) -> Result<Vec<Change>> {
    let mut request = DiffRequest::new(from, to);
    if let Some(sparse) = &state.sparse {
        request.paths = vec![RepoPath::new(sparse.as_str())?];
    }
    let mut changes = Vec::new();
    diff(client, request, |change| {
        changes.push(change.clone());
        Ok(())
    })?;
    Ok(changes)
}

/// Applies `Diff(from, to)` to the working copy at `root`, within its sparse
/// path, and records the new files in `state`. `from` is the changeset the
/// working copy holds, so the changes are exactly the other writers'.
/// Returns how many changes it applied.
pub(super) fn apply_changes(
    client: &ServerClient,
    root: &Path,
    state: &mut State,
    from: ObjectId,
    to: ObjectId,
) -> Result<usize> {
    let changes = plan(client, state, from, to)?;
    write_changes(client, root, state, &changes)
}

/// Writes `changes` into the working copy and records them in `state`.
///
/// Deletions come first: a file replaced by a directory, or a directory by
/// a file, needs the old shape gone before the new one is written, and the
/// diff lists the file `a` before the files beneath `a/`.
fn write_changes(
    client: &ServerClient,
    root: &Path,
    state: &mut State,
    changes: &[Change],
) -> Result<usize> {
    let mut wanted: Vec<(&str, EntryKind, ObjectId)> = Vec::new();
    for change in changes {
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

/// What `gw update` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Updated {
    /// The changeset the working copy now holds.
    pub(crate) base: ObjectId,
    /// How many changes it applied; zero when it was already current.
    pub(crate) changes: usize,
}

/// Whether two paths collide: the same file, or one a directory the other is
/// under.
fn collides(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

/// Moves the working copy at `root` from its base to its ref's tip, keeping
/// local edits that the ref's changes do not touch.
///
/// # Errors
///
/// Returns [`Error::UpdateConflict`], before writing anything, when a path
/// the ref changed also has a local change, and the server's errors when the
/// ref or the changes cannot be read.
pub(crate) fn update(link: &Link, root: &Path) -> Result<Updated> {
    let mut state = workcopy::load(root)?;
    let client = link.client(&state.server);
    let tip = client.get_ref(&state.ref_name)?.target;
    if tip == state.base {
        return Ok(Updated {
            base: tip,
            changes: 0,
        });
    }
    let incoming = plan(&client, &state, state.base, tip)?;

    // `changes` brings the state it is given in line with the disk, which
    // would make a local edit look like the base. Ask it about a copy.
    let mut probe = state.clone();
    let observed = observe(&client, root, &mut probe)?;
    let local = observed.changes;
    let local_paths: Vec<&str> = local
        .found
        .iter()
        .map(|file| file.path.as_str())
        .chain(local.deleted.iter().map(String::as_str))
        .collect();
    let clean = local_paths.is_empty();
    let mut colliding: Vec<RepoPath> = incoming
        .iter()
        .map(Change::path)
        .filter(|path| {
            local_paths
                .iter()
                .any(|local| collides(path.as_str(), local))
        })
        .cloned()
        .collect();
    if !colliding.is_empty() {
        colliding.sort();
        colliding.dedup();
        return Err(Error::UpdateConflict { paths: colliding });
    }

    let count = write_changes(&client, root, &mut state, &incoming)?;
    state.base = tip;
    // No local change collided, but there may still be some. A token is stored
    // only over a clean working copy; a dirty one keeps the token it had.
    if clean {
        remember(&mut state, observed.started);
    }
    workcopy::save(root, &mut state)?;
    Ok(Updated {
        base: tip,
        changes: count,
    })
}
