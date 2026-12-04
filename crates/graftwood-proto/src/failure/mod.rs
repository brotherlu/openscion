//! The body every failed request carries.
//!
//! A server answers a failed call with an HTTP status and an [`ErrorBody`]
//! whose `code` names the error variant from
//! `docs/specs/graftwood-api.md#errors`, so a client can branch on the code
//! without parsing the message. A `MergeConflict` also lists the conflicting
//! paths in `paths`; every other error leaves it empty, and the JSON omits it,
//! so a body from before the field existed decodes unchanged.

mod types;

pub use types::ErrorBody;

#[cfg(test)]
mod test;
