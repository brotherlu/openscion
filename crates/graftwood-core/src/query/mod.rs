//! Queries over history and snapshots, answered on the server without a
//! checkout (`docs/specs/graftwood-api.md`).
//!
//! Each query is written against the read-only view it needs rather than
//! against `Repository` itself: [`History`] for the log and its derived data,
//! [`Snapshots`] for root trees and the objects beneath them. `Repository` implements it and exposes the queries as methods;
//! tests implement it too, to count reads or to build histories a repository
//! would refuse.
//!
//! Queries today: [`is_ancestor`], [`merge_base`], [`stat`], [`list_tree`],
//! [`read_file`], [`diff`], and [`log`] by range or, with [`log_path`], by
//! path. [`page_size`] applies the paging limits, and
//! `order.rs` defines the path order listings and diffs walk in.

mod ancestry;
mod diff;
mod log;
mod order;
mod paging;
mod snapshot;

use std::sync::Arc;

use graftwood_proto::{Change, ObjectId, TreeEntry};

use crate::Result;
pub(crate) use ancestry::{is_ancestor, merge_base};
pub(crate) use diff::diff;
pub(crate) use log::{log, log_path};
pub(crate) use paging::{
    DIFF_DEFAULT, DIFF_MAX, LIST_TREE_DEFAULT, LIST_TREE_MAX, LOG_DEFAULT, LOG_MAX, page_size,
};
pub(crate) use snapshot::{list_tree, read_file, stat};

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
    /// The changeset's changes relative to its first parent, sorted by path.
    fn changes(&self, changeset: ObjectId) -> Result<&[Change]>;
}

/// The read-only view of changesets' snapshots that path-addressed reads
/// walk.
pub(crate) trait Snapshots {
    /// The changeset's root tree id, or [`crate::Error::NotFound`] for an id
    /// that is not a changeset.
    fn root_tree(&self, changeset: ObjectId) -> Result<ObjectId>;
    /// A tree's entries, sorted by name.
    fn tree(&self, id: ObjectId) -> Result<Vec<TreeEntry>>;
    /// A blob's bytes.
    fn blob(&self, id: ObjectId) -> Result<Arc<[u8]>>;
}

#[cfg(test)]
mod test;
