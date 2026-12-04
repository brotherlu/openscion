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

/// How one attempt to move a ref ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attempt {
    /// The ref moved to `landed`, and now has this version.
    Won {
        /// The changeset the ref now points at.
        landed: ObjectId,
        /// The ref's version after the move.
        ref_version: u64,
    },
    /// Another writer moved the ref first; this is where it points now.
    Lost {
        /// The ref's target at the moment the attempt checked it.
        current: ObjectId,
    },
}
