//! The `Diff` payloads: the file-level changes between two snapshots.
//!
//! A [`DiffRequest`] names two changesets and optionally restricts the answer
//! to path prefixes; the server answers with a [`DiffPage`] of the same
//! [`Change`](crate::Change)s a changeset is made of
//! (`docs/specs/graftwood-api.md#history-and-ancestry`).

mod types;

pub use types::{DiffPage, DiffRequest};

#[cfg(test)]
mod test;
