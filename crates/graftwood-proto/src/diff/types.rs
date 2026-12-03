//! The diff payload types.

use serde::{Deserialize, Serialize};

use crate::{Change, ObjectId, RepoPath};

/// A request for the changes that turn one snapshot into another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DiffRequest {
    /// The changeset whose snapshot is the starting point.
    pub from: ObjectId,
    /// The changeset whose snapshot is the result.
    pub to: ObjectId,
    /// Restrict the answer to these path prefixes; empty means everything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<RepoPath>,
    /// The page size; the server applies its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Resume after this path, the `next` of the previous page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<RepoPath>,
}

impl DiffRequest {
    /// A request for every change between two snapshots.
    #[must_use]
    pub fn new(from: ObjectId, to: ObjectId) -> Self {
        Self {
            from,
            to,
            paths: Vec::new(),
            limit: None,
            after: None,
        }
    }
}

/// One page of changes, in path order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DiffPage {
    /// The changes on this page.
    pub changes: Vec<Change>,
    /// The path to pass as `after` to continue; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<RepoPath>,
}

impl DiffPage {
    /// Builds a page.
    #[must_use]
    pub fn new(changes: Vec<Change>, next: Option<RepoPath>) -> Self {
        Self { changes, next }
    }
}
