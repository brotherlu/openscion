//! Conformance suites for the storage ports, behind the `testing` feature.
//!
//! A store is correct when it passes [`object_store_conformance`] or
//! [`metadata_store_conformance`]. The suites check the behavior the engine
//! relies on, so every implementation, in this crate or another, is held to
//! the same rules: idempotent puts, verified reads, log sequence numbers that
//! must be consecutive, and compare-and-swap refs that report the current
//! target when they lose, plus [`atomic_append_and_swap_conformance`] for the
//! stores that land with one transaction. Each takes a closure that builds a fresh, empty
//! store.
//!
//! The module also holds what crash-recovery tests need: stores that fail the
//! chosen durable operation ([`FaultyObjectStore`], [`FaultyMetadataStore`]),
//! a deterministic history to build ([`build_history`]), and a comparison that
//! shows two repositories answer alike ([`assert_equivalent`]).
//!
//! Failures panic with a message naming the rule, as test assertions do.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod faults;
mod history;
mod metadata;
mod objects;

pub use faults::{FaultMode, Faults, FaultyMetadataStore, FaultyObjectStore};
pub use history::{assert_equivalent, build_history};
pub use metadata::{atomic_append_and_swap_conformance, metadata_store_conformance};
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
