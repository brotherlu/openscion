//! The snapshot read payload types.

use serde::{Deserialize, Serialize};

use crate::{EntryKind, ObjectId, RepoPath};

/// A request for what lives at a path in a changeset's snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatRequest {
    /// The changeset whose snapshot is read.
    pub changeset: ObjectId,
    /// The path to look up.
    pub path: RepoPath,
}

impl StatRequest {
    /// Builds the request.
    #[must_use]
    pub fn new(changeset: ObjectId, path: RepoPath) -> Self {
        Self { changeset, path }
    }
}

/// What a path holds: its kind and the object that stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StatEntry {
    /// File, executable, symlink, or tree.
    pub kind: EntryKind,
    /// The blob or tree the path points at.
    pub id: ObjectId,
}

impl StatEntry {
    /// Builds the answer.
    #[must_use]
    pub fn new(kind: EntryKind, id: ObjectId) -> Self {
        Self { kind, id }
    }
}

/// A request for a file's bytes; the answer is the raw blob, not JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ReadFileRequest {
    /// The changeset whose snapshot is read.
    pub changeset: ObjectId,
    /// The file's path.
    pub path: RepoPath,
}

impl ReadFileRequest {
    /// Builds the request.
    #[must_use]
    pub fn new(changeset: ObjectId, path: RepoPath) -> Self {
        Self { changeset, path }
    }
}

/// A request to list a directory in a changeset's snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListTreeRequest {
    /// The changeset whose snapshot is listed.
    pub changeset: ObjectId,
    /// The directory to list; the repository root when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<RepoPath>,
    /// List everything beneath the directory, not just its children.
    #[serde(default)]
    pub recursive: bool,
    /// The page size; the server applies its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Resume after this path, the `next` of the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<RepoPath>,
}

impl ListTreeRequest {
    /// A request for the root's children.
    #[must_use]
    pub fn new(changeset: ObjectId) -> Self {
        Self {
            changeset,
            path: None,
            recursive: false,
            limit: None,
            after: None,
        }
    }
}

/// One listed entry, with its full path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListedEntry {
    /// The entry's path from the repository root.
    pub path: RepoPath,
    /// File, executable, symlink, or tree.
    pub kind: EntryKind,
    /// The blob or tree the entry points at.
    pub id: ObjectId,
}

impl ListedEntry {
    /// Builds an entry.
    #[must_use]
    pub fn new(path: RepoPath, kind: EntryKind, id: ObjectId) -> Self {
        Self { path, kind, id }
    }
}

/// One page of a listing, in path order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TreePage {
    /// The entries on this page.
    pub entries: Vec<ListedEntry>,
    /// The path to pass as `after` to continue; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<RepoPath>,
}

impl TreePage {
    /// Builds a page.
    #[must_use]
    pub fn new(entries: Vec<ListedEntry>, next: Option<RepoPath>) -> Self {
        Self { entries, next }
    }
}
