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
//! - [`DataDir`] — the directory a durable server keeps everything in: a
//!   `FORMAT` marker, the object store, and the metadata database, opened in
//!   the order that keeps a second process from disturbing the first. It
//!   opens a `Repository` over them.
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

mod data_dir;
mod fs_objects;
mod kinds;
mod segment_objects;
mod sqlite_metadata;
#[cfg(test)]
mod test_support;

pub use data_dir::{DataDir, open_repository};
pub use fs_objects::FsObjectStore;
pub use segment_objects::{Durability, Exported, Imported, SegmentObjectStore, export_directory};
pub use sqlite_metadata::SqliteMetadataStore;
