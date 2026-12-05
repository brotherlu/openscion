//! What changed in a working copy since its state was written.
//!
//! One function answers the question for both `gw status`, which prints the
//! answer, and `gw commit`, which records it, so the two can never disagree.
//! It scans the tree, trusts the stat data of a file that matches the state,
//! and re-reads and hashes every other one.

use std::collections::HashSet;
use std::path::Path;

use graftwood_core::{EntryKind, ObjectId};

use super::{FileState, State, blob_id, read_content, scan, unchanged};
use crate::Result;

/// A file whose content or kind differs from the state, or that the state
/// does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// The path relative to the working-copy root.
    pub(crate) path: String,
    /// File, executable, or symlink, as it is on disk now.
    pub(crate) kind: EntryKind,
    /// The blob holding its contents now.
    pub(crate) blob: ObjectId,
    /// Its contents, read to hash them. A commit uploads them.
    pub(crate) bytes: Vec<u8>,
    /// Whether the state did not track it before.
    pub(crate) added: bool,
}

/// Everything that differs between a working copy and its state.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Changes {
    /// Added and modified files, sorted by path.
    pub(crate) found: Vec<Found>,
    /// Tracked files that are no longer on disk, sorted by path.
    pub(crate) deleted: Vec<String>,
}

impl Changes {
    /// Whether the working copy matches its state.
    pub(crate) fn is_empty(&self) -> bool {
        self.found.is_empty() && self.deleted.is_empty()
    }
}

/// Finds what changed under `root` since `state` was written, and brings
/// `state` in line with the disk: a changed file gets its new stat data and
/// blob, a deleted one is dropped, and a file that was only touched, with the
/// same content, gets its new stat data. Saving `state` is the caller's choice.
///
/// # Errors
///
/// Returns [`crate::Error::Io`] when the tree cannot be scanned or a changed
/// file cannot be read.
pub(crate) fn changes(root: &Path, state: &mut State) -> Result<Changes> {
    let scanned = scan(root)?;
    let mut found = Vec::new();
    let mut present = HashSet::with_capacity(scanned.len());
    for file in &scanned {
        present.insert(file.path.as_str());
        let known = state.files.get(&file.path);
        if known.is_some_and(|known| unchanged(file, known, state.written_at)) {
            continue;
        }
        let bytes = read_content(root, file)?;
        let blob = blob_id(&bytes);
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
        found.push(Found {
            path: file.path.clone(),
            kind: file.kind,
            blob,
            bytes,
            added: known.is_none(),
        });
        state.files.insert(file.path.clone(), fresh);
    }
    let deleted: Vec<String> = state
        .files
        .keys()
        .filter(|path| !present.contains(path.as_str()))
        .cloned()
        .collect();
    for path in &deleted {
        state.files.remove(path);
    }
    Ok(Changes { found, deleted })
}
