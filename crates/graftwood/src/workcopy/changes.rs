//! What changed in a working copy since its state was written.
//!
//! One function answers the question for both `gw status`, which prints the
//! answer, and `gw commit`, which records it, so the two can never disagree.
//! There are two ways to look. [`changes`] scans the whole tree. With a list
//! of the paths a watcher saw events for, [`changes_guided`] looks only there
//! and takes every other tracked file to be unchanged. Both judge each file
//! they look at the same way: a file whose stat data matches the state is not
//! re-read, and every other one is read and hashed.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use graftwood_core::{EntryKind, ObjectId, RepoPath};

use super::{
    Examined, FileState, Scanned, State, blob_id, examine, read_content, scan, scan_under,
    unchanged,
};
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
    /// How many files were stat'ed to find out: all of them for a scan, only
    /// those under the named paths for a guided look.
    pub(crate) examined: usize,
}

impl Changes {
    /// Whether the working copy matches its state.
    pub(crate) fn is_empty(&self) -> bool {
        self.found.is_empty() && self.deleted.is_empty()
    }
}

/// Finds what changed under `root` since `state` was written, by scanning the
/// whole tree, and brings `state` in line with the disk: a changed file gets
/// its new stat data and blob, a deleted one is dropped, and a file that was
/// only touched, with the same content, gets its new stat data. Saving
/// `state` is the caller's choice.
///
/// # Errors
///
/// Returns [`crate::Error::Io`] when the tree cannot be scanned or a changed
/// file cannot be read.
pub(crate) fn changes(root: &Path, state: &mut State) -> Result<Changes> {
    let scanned = scan(root)?;
    let examined = scanned.len();
    let present: BTreeSet<&str> = scanned.iter().map(|file| file.path.as_str()).collect();
    let deleted: Vec<String> = state
        .files
        .keys()
        .filter(|path| !present.contains(path.as_str()))
        .cloned()
        .collect();
    judge(root, state, &scanned, deleted, examined)
}

/// Like [`changes`], but looks only where a watcher saw events: at each of
/// `paths`, and at everything at or under each of `dirs`, on disk and in the
/// state. Every other tracked file is taken to be unchanged, which is only
/// true if the list is complete, so callers pass one only when the daemon has
/// vouched for it.
///
/// # Errors
///
/// As for [`changes`].
pub(crate) fn changes_guided(
    root: &Path,
    state: &mut State,
    paths: &[RepoPath],
    dirs: &[RepoPath],
) -> Result<Changes> {
    // Everything to look at, by path, and what is there now.
    let mut named: BTreeSet<&str> = paths.iter().map(RepoPath::as_str).collect();
    named.extend(dirs.iter().map(RepoPath::as_str));
    let mut here: HashMap<String, Scanned> = HashMap::new();
    for path in &named {
        match examine(root, path)? {
            Examined::File(file) => {
                here.insert(file.path.clone(), file);
            }
            Examined::Directory => {
                for file in scan_under(root, path)? {
                    here.insert(file.path.clone(), file);
                }
            }
            Examined::Missing => {}
        }
    }
    // A tracked file at or under a named path may have gone, or may be under a
    // path that is now a file.
    let mut candidates: BTreeSet<&str> = BTreeSet::new();
    for path in &named {
        if state.files.contains_key(*path) {
            candidates.insert(path);
        }
        let below = format!("{path}/");
        let after = format!("{path}0");
        candidates.extend(
            state
                .files
                .range(below..after)
                .map(|(tracked, _)| tracked.as_str()),
        );
    }
    let deleted: Vec<String> = candidates
        .into_iter()
        .filter(|path| !here.contains_key(*path))
        .map(str::to_owned)
        .collect();
    let mut scanned: Vec<Scanned> = here.into_values().collect();
    scanned.sort_by(|a, b| a.path.cmp(&b.path));
    let examined = scanned.len();
    judge(root, state, &scanned, deleted, examined)
}

/// Compares the files found on disk with the state, reading the ones that may
/// differ, and applies the outcome to `state`.
fn judge(
    root: &Path,
    state: &mut State,
    scanned: &[Scanned],
    mut deleted: Vec<String>,
    examined: usize,
) -> Result<Changes> {
    let mut found = Vec::new();
    for file in scanned {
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
    deleted.sort();
    for path in &deleted {
        state.files.remove(path);
    }
    Ok(Changes {
        found,
        deleted,
        examined,
    })
}
