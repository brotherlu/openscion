//! History and ancestry payloads: `Log`, `IsAncestor`, and `MergeBase`.
//!
//! These carry the requests and answers of the history queries in
//! `docs/specs/graftwood-api.md#history-and-ancestry`. A [`LogRequest`] walks
//! the first-parent line and returns a page of [`ChangesetSummary`]s; the
//! ancestry requests ask how two changesets relate through all of their
//! parents.

mod types;

pub use types::{
    ChangesetSummary, IsAncestorRequest, IsAncestorResponse, LogPage, LogRequest, MergeBaseRequest,
    MergeBaseResponse,
};

#[cfg(test)]
mod test;
