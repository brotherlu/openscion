//! The rebase planning types.

use graftwood_proto::{CreateChangeset, ObjectId};

/// What replaying a changeset onto a target comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RebasePlan {
    /// Append this request to create the rebased changeset.
    Create(CreateChangeset),
    /// Nothing to create: this changeset already holds the result. It is the
    /// target when the target already has every change, and the changeset
    /// itself when it already sits on the target.
    Unchanged(ObjectId),
}
