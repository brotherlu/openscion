//! Durable stores for Graftwood.
//!
//! The engine reads and writes through two ports, [`ObjectStore`] and
//! [`MetadataStore`], and ships memory implementations of both. This crate
//! holds the implementations that survive a restart, so the engine itself
//! stays a plain library with no native code
//! (`docs/specs/graftwood-persistence.md`).
//!
//! Today it holds:
//!
//! - [`FsObjectStore`] — one file per object, written so that a file at its
//!   final name is always complete, and re-hashed on every read.
//! - [`SqliteMetadataStore`] — the changeset log and the refs in one SQLite
//!   database, in WAL mode with full synchronous commits and an exclusive
//!   lock, so a commit that returned is on disk and a second process cannot
//!   open the same database.
//!
//! # What is deliberately not here
//!
//! No source control logic: the engine decides what to store and in what
//! order, and these stores only keep what they are given. No garbage
//! collection or compression: an unreferenced object stays, and the object
//! file format reserves room for compression without choosing it.
//!
//! [`ObjectStore`]: graftwood_core::ObjectStore
//! [`MetadataStore`]: graftwood_core::MetadataStore

mod fs_objects;
mod sqlite_metadata;
#[cfg(test)]
mod test_support;

pub use fs_objects::FsObjectStore;
pub use sqlite_metadata::SqliteMetadataStore;
