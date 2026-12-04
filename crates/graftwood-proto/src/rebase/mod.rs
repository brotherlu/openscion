//! Rebase, revert, and land payloads: the writes that absorb lost races.
//!
//! These carry the requests and answers of the operations in
//! `docs/specs/graftwood-rebase-landing.md`. A [`RebaseRequest`] replays a
//! changeset onto another and a [`RevertRequest`] undoes one; both answer
//! with a [`RebaseResponse`], which says whether a changeset was created. A
//! [`LandRequest`] moves a ref to include a changeset, rebasing after every
//! lost race, and answers with a [`LandResponse`]. A conflict is not a
//! payload: it fails the call with an [`ErrorBody`](crate::ErrorBody) whose
//! `paths` lists every conflicting path.

mod types;

pub use types::{LandRequest, LandResponse, RebaseRequest, RebaseResponse, RevertRequest};

#[cfg(test)]
mod test;
