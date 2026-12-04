//! The rebase, revert, and land payload types.

use serde::{Deserialize, Serialize};

use crate::ObjectId;

/// A request to replay a changeset's changes onto another changeset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RebaseRequest {
    /// The changeset whose changes to replay.
    pub changeset: ObjectId,
    /// The changeset to replay them onto; it becomes the first parent.
    pub onto: ObjectId,
}

impl RebaseRequest {
    /// Builds the request.
    #[must_use]
    pub fn new(changeset: ObjectId, onto: ObjectId) -> Self {
        Self { changeset, onto }
    }
}

/// A request to undo a changeset on top of another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RevertRequest {
    /// The changeset to undo.
    pub changeset: ObjectId,
    /// The changeset to apply the undo onto; it becomes the first parent.
    pub onto: ObjectId,
    /// Who the revert is attributed to.
    pub author: String,
    /// The revert's message.
    pub message: String,
}

impl RevertRequest {
    /// Builds the request.
    #[must_use]
    pub fn new(
        changeset: ObjectId,
        onto: ObjectId,
        author: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            changeset,
            onto,
            author: author.into(),
            message: message.into(),
        }
    }
}

/// The answer to a [`RebaseRequest`] or a [`RevertRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RebaseResponse {
    /// The resulting changeset: the one created, or, when nothing was created,
    /// the changeset that already holds the result.
    pub id: ObjectId,
    /// Whether a changeset was created. `false` when there was nothing left to
    /// apply, or when the changeset already sat on its target.
    pub created: bool,
}

impl RebaseResponse {
    /// Builds the answer.
    #[must_use]
    pub fn new(id: ObjectId, created: bool) -> Self {
        Self { id, created }
    }
}

/// A request to move a ref so that it includes a changeset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LandRequest {
    /// The changeset to land.
    pub changeset: ObjectId,
    /// The ref to move; `ref` on the wire.
    #[serde(rename = "ref")]
    pub ref_name: String,
    /// How many compare-and-swap attempts to make before giving up; the
    /// server applies its default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

impl LandRequest {
    /// A request to land `changeset` on `ref_name` with the default attempt
    /// budget.
    #[must_use]
    pub fn new(changeset: ObjectId, ref_name: impl Into<String>) -> Self {
        Self {
            changeset,
            ref_name: ref_name.into(),
            max_attempts: None,
        }
    }
}

/// The answer to a [`LandRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct LandResponse {
    /// The changeset the ref now includes: the one landed, its rebased copy,
    /// or, when the content was already there, the ref's tip.
    pub landed: ObjectId,
    /// The ref's version after the call.
    pub ref_version: u64,
    /// Whether the ref moved. `false` when the changeset or its content was
    /// already on the ref.
    pub moved: bool,
    /// How many attempts the call made, counting the one that succeeded.
    pub attempts: u32,
}

impl LandResponse {
    /// Builds the answer.
    #[must_use]
    pub fn new(landed: ObjectId, ref_version: u64, moved: bool, attempts: u32) -> Self {
        Self {
            landed,
            ref_version,
            moved,
            attempts,
        }
    }
}
