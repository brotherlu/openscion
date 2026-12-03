//! Snapshot read payloads: `Stat`, `ListTree`, and `ReadFile`.
//!
//! These resolve a path against a changeset's root tree on the server
//! (`docs/specs/graftwood-api.md#reading-snapshots`), so a tool can read a few
//! files without fetching trees. `ReadFile` answers with the blob's raw bytes
//! rather than a JSON payload, so only its request is defined here.

mod types;

pub use types::{ListTreeRequest, ListedEntry, ReadFileRequest, StatEntry, StatRequest, TreePage};

#[cfg(test)]
mod test;
