//! The Graftwood protocol: every payload type that crosses a process boundary.
//!
//! Graftwood is a server-centric source control system: the server owns history
//! and computes commits, rebases, and queries, while clients fetch exactly the
//! objects they need. Every component — the engine, the node daemon, the
//! regional cache, the server, and the `gw` client — speaks the same API. This
//! crate is that API's vocabulary, so a tool that only makes calls depends on
//! it alone. See `docs/specs/graftwood-api.md` for the operations it carries.
//!
//! # What is here
//!
//! - [`object`] — [`ObjectId`], the content-derived name of every object.
//! - [`path`] — [`RepoPath`], a validated path relative to the repository root.
//! - [`tree`] — [`TreeEntry`] and [`EntryKind`], what one directory holds.
//! - [`changeset`] — [`CreateChangeset`], [`Changeset`], and their summaries.
//! - [`refs`] — [`RefValue`] and the compare-and-swap [`UpdateRef`].
//! - [`history`] — [`LogRequest`], [`ChangesetSummary`], and the ancestry requests.
//! - [`diff`] — [`DiffRequest`] and the [`DiffPage`] it returns.
//! - [`snapshot`] — [`StatRequest`], [`ListTreeRequest`], and their answers.
//! - [`rebase`] — [`RebaseRequest`], [`RevertRequest`], [`LandRequest`], and
//!   their answers.
//! - [`transfer`] — the JSON halves of batched object upload and fetch.
//! - [`failure`] — [`ErrorBody`], what every failed request carries.
//! - [`server`] — [`ServerInfo`], what a server reports about itself.
//! - [`daemon`] — [`DaemonInfo`] and the change-journal payloads only a node
//!   daemon serves.
//! - [`version`] — [`PROTOCOL_VERSION`] and the [`is_compatible`] bind rule.
//!
//! # What is deliberately not here
//!
//! **No behavior.** Hashing, validation, and every operation live in
//! `crates/graftwood-core`, which depends on this crate and re-exports it. A payload
//! type describes what a request carries, not what the server does with it.
//!
//! **No transport.** This crate holds no connection, client, or codec, and
//! depends on no async runtime, HTTP client, or native library. CI asserts it.
//! Whatever transport carries these payloads — a local socket to the daemon or
//! a network hop between tiers — it carries the same types.
//!
//! # This crate sits underneath the engine, not beside it
//!
//! `graftwood-core` **depends on this crate and re-exports all of it**, so
//! `graftwood_core::ObjectId` and `graftwood_proto::object::ObjectId` are
//! the *same type*, not structural twins. A parallel set of payload types for
//! clients would mean a conversion at every call site that nothing checks.
//!
//! # Example
//!
//! ```
//! use graftwood_proto::{CreateChangeset, PROTOCOL_VERSION, RefValue, is_compatible};
//!
//! let body: CreateChangeset = serde_json::from_value(serde_json::json!({
//!     "parents": [], "changes": [], "author": "agent", "message": "init"
//! }))?;
//! assert_eq!(body.author, "agent");
//! assert!(is_compatible(PROTOCOL_VERSION));
//!
//! let main: RefValue = serde_json::from_value(serde_json::json!({
//!     "name": "main", "target": "ab".repeat(32), "version": 1
//! }))?;
//! assert_eq!(main.version, 1);
//! # Ok::<(), serde_json::Error>(())
//! ```

pub mod changeset;
pub mod daemon;
pub mod diff;
pub mod failure;
pub mod history;
pub mod object;
pub mod path;
pub mod rebase;
pub mod refs;
pub mod server;
pub mod snapshot;
pub mod transfer;
pub mod tree;
pub mod version;

pub use changeset::{Change, Changeset, ChangesetInfo, ChangesetRecord, CreateChangeset};
pub use daemon::{
    ChangesRequest, ChangesResponse, DaemonInfo, Rescan, Token, WatchRequest, WatchResponse,
};
pub use diff::{DiffPage, DiffRequest};
pub use failure::ErrorBody;
pub use history::{
    ChangesetSummary, IsAncestorRequest, IsAncestorResponse, LogPage, LogRequest, MergeBaseRequest,
    MergeBaseResponse,
};
pub use object::{ObjectId, ObjectKind, ParseIdError};
pub use path::{PathError, RepoPath};
pub use rebase::{LandRequest, LandResponse, RebaseRequest, RebaseResponse, RevertRequest};
pub use refs::{RefValue, UpdateRef};
pub use server::ServerInfo;
pub use snapshot::{
    ListTreeRequest, ListedEntry, ReadFileRequest, StatEntry, StatRequest, TreePage,
};
pub use transfer::{FetchObjects, StoredObjects};
pub use tree::{EntryKind, TreeEntry};
pub use version::{PROTOCOL_VERSION, is_compatible};
