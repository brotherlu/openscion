//! Rebase, revert, and landing: replaying one changeset's changes onto
//! another, undoing them, and moving a ref to include them
//! (`docs/specs/graftwood-rebase-landing.md`).
//!
//! [`plan_rebase`] decides, change by change, whether a changeset's changes
//! survive on a new target, and answers with a [`RebasePlan`]: a request to
//! append, or the changeset that already holds the result. It only reads, so
//! it runs under a shared lock, and because changesets are immutable a plan
//! stays valid however much is appended before it is applied.
//!
//! The planner is written against [`Source`], the read-only view it needs,
//! so tests can count reads. `Repository` implements it and exposes the plan
//! as a method. [`plan_revert`] builds the inverse of a changeset and plans it
//! the same way, and [`land`] is the retry loop over a shared repository
//! (`land.rs`): it plans under the read lock and takes the write lock only to
//! append and swap.

mod land;
mod plan;
mod revert;
mod types;

use graftwood_proto::{Changeset, ObjectId};

use crate::Result;
use crate::query::{History, Snapshots};
pub use land::land;
pub(crate) use plan::plan_rebase;
pub(crate) use revert::plan_revert;
pub(crate) use types::Attempt;
pub use types::RebasePlan;

/// The read-only view of changesets and snapshots that planning reads.
pub(crate) trait Source: History + Snapshots {
    /// The changeset as stored: parents, changes, author, message, and
    /// metadata. [`crate::Error::NotFound`] for an id that is not a
    /// changeset.
    fn stored(&self, changeset: ObjectId) -> Result<&Changeset>;
}

#[cfg(test)]
mod test;
