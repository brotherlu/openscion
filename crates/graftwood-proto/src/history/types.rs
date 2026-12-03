//! The history and ancestry payload types.

use serde::{Deserialize, Serialize};

use crate::{ObjectId, RepoPath};

/// A changeset in brief: enough to render a history without fetching each
/// changeset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ChangesetSummary {
    /// The changeset's id.
    pub id: ObjectId,
    /// Its position in the log.
    pub lsn: u64,
    /// `1 + max(parent generations)`; the root is 1.
    pub generation: u64,
    /// Who wrote it.
    pub author: String,
    /// The description.
    pub message: String,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_at: u64,
}

impl ChangesetSummary {
    /// Builds a summary.
    #[must_use]
    pub fn new(
        id: ObjectId,
        lsn: u64,
        generation: u64,
        author: impl Into<String>,
        message: impl Into<String>,
        created_at: u64,
    ) -> Self {
        Self {
            id,
            lsn,
            generation,
            author: author.into(),
            message: message.into(),
            created_at,
        }
    }
}

/// A request for a page of the first-parent history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LogRequest {
    /// The newest changeset to include; the walk starts here.
    pub from: ObjectId,
    /// Where to stop, exclusive. It must be on `from`'s first-parent line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<ObjectId>,
    /// Return only the changesets that changed this path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<RepoPath>,
    /// The page size; the server applies its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl LogRequest {
    /// A request for the history from `from` back to the root.
    #[must_use]
    pub fn new(from: ObjectId) -> Self {
        Self {
            from,
            until: None,
            path: None,
            limit: None,
        }
    }
}

/// One page of history, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LogPage {
    /// The changesets on this page.
    pub changesets: Vec<ChangesetSummary>,
    /// The changeset to pass as `from` to continue; absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<ObjectId>,
}

impl LogPage {
    /// Builds a page.
    #[must_use]
    pub fn new(changesets: Vec<ChangesetSummary>, next: Option<ObjectId>) -> Self {
        Self { changesets, next }
    }
}

/// A question: is `ancestor` reachable from `descendant` through any parents?
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IsAncestorRequest {
    /// The changeset that may be an ancestor.
    pub ancestor: ObjectId,
    /// The changeset to search back from.
    pub descendant: ObjectId,
}

impl IsAncestorRequest {
    /// Builds the question.
    #[must_use]
    pub fn new(ancestor: ObjectId, descendant: ObjectId) -> Self {
        Self {
            ancestor,
            descendant,
        }
    }
}

/// The answer to an [`IsAncestorRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct IsAncestorResponse {
    /// Whether the ancestor is reachable. A changeset is its own ancestor.
    pub is_ancestor: bool,
}

impl IsAncestorResponse {
    /// Builds the answer.
    #[must_use]
    pub fn new(is_ancestor: bool) -> Self {
        Self { is_ancestor }
    }
}

/// A request for the best common ancestor of two changesets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MergeBaseRequest {
    /// One changeset.
    pub a: ObjectId,
    /// The other changeset.
    pub b: ObjectId,
}

impl MergeBaseRequest {
    /// Builds the request.
    #[must_use]
    pub fn new(a: ObjectId, b: ObjectId) -> Self {
        Self { a, b }
    }
}

/// The answer to a [`MergeBaseRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct MergeBaseResponse {
    /// The common ancestor with the highest generation, ties broken by the
    /// lowest log position.
    pub merge_base: ObjectId,
}

impl MergeBaseResponse {
    /// Builds the answer.
    #[must_use]
    pub fn new(merge_base: ObjectId) -> Self {
        Self { merge_base }
    }
}
