//! Conformance suites for the storage ports, behind the `testing` feature.
//!
//! A store is correct when it passes [`object_store_conformance`] or
//! [`metadata_store_conformance`]. The suites check the behavior the engine
//! relies on, so every implementation, in this crate or another, is held to
//! the same rules: idempotent puts, verified reads, log sequence numbers that
//! must be consecutive, and compare-and-swap refs that report the current
//! target when they lose. Each takes a closure that builds a fresh, empty
//! store.
//!
//! Failures panic with a message naming the rule, as test assertions do.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod metadata;
mod objects;

pub use metadata::metadata_store_conformance;
pub use objects::object_store_conformance;

use std::fmt::Debug;

use crate::{Error, Result};

/// The error `result` holds, or a panic that names the rule it should have
/// broken.
fn expect_err<T: Debug>(result: Result<T>, rule: &str) -> Error {
    match result {
        Ok(value) => panic!("{rule}: the call succeeded with {value:?}"),
        Err(error) => error,
    }
}
