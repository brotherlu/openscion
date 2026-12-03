//! Queries over history and snapshots, answered on the server without a
//! checkout (`docs/specs/graftwood-api.md`).
//!
//! Each query is written against [`History`], the read-only view of the log
//! and its derived data that it needs, rather than against `Repository`
//! itself. `Repository` implements it and exposes the queries as methods;
//! tests implement it too, to count reads or to build histories a repository
//! would refuse.
//!
//! Queries today: [`is_ancestor`] and [`merge_base`].

mod ancestry;

use graftwood_proto::ObjectId;

use crate::Result;
pub(crate) use ancestry::{is_ancestor, merge_base};

/// The read-only view of the log and its derived data that queries walk.
///
/// Every method returns [`crate::Error::NotFound`] for an id that is not a
/// changeset.
pub(crate) trait History {
    /// The changeset's parents, first parent first.
    fn parents(&self, changeset: ObjectId) -> Result<&[ObjectId]>;
    /// The changeset's generation number.
    fn generation(&self, changeset: ObjectId) -> Result<u64>;
    /// The changeset's position in the log.
    fn lsn(&self, changeset: ObjectId) -> Result<u64>;
    /// Whether `ancestor` is on `descendant`'s first-parent line.
    fn is_first_parent_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool>;
}

#[cfg(test)]
mod test;
