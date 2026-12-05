//! Watching working copies and answering what changed in them.
//!
//! The daemon watches each registered working copy with a [`Backend`] and
//! keeps a [`Journal`] of the paths events touched. [`Registry`] ties them
//! together and answers the `Watch` and `Changes` operations. The rules, and
//! why a missing path can be trusted, are in
//! `docs/specs/graftwood-client-daemon.md#the-change-journal`.

mod backend;
mod journal;
mod registry;

pub(crate) use backend::Backend;
#[cfg(test)]
pub(crate) use backend::chaos::{Chaos, Mischief};
pub(crate) use backend::native::Notify;
pub(crate) use registry::{Registry, WatchError};
