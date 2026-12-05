//! The Graftwood engine: a server-centric, content-addressed source control
//! system for monorepos whose clients are mostly always-online agents and jobs.
//!
//! The design is specified in `docs/specs/`: the architecture, the data model
//! (objects, changesets, the log, refs, derived data), and the API. This crate
//! is the engine those specs describe, as a plain library usable in-process
//! with no transport. Today it holds:
//!
//! - [`object_id`] — BLAKE3 ids over canonical encodings.
//! - [`encode_tree`], [`decode_tree`], [`encode_changeset`],
//!   [`decode_changeset`] — the canonical
//!   encodings, and [`FrameWriter`] / [`decode_frames`] for batched transfer.
//! - [`ObjectStore`] and [`MetadataStore`] — the storage ports: blobs and
//!   trees by id, and the changeset log with its compare-and-swap refs. The
//!   in-memory implementations are [`MemoryObjectStore`] and
//!   [`MemoryMetadataStore`]; the `testing` feature adds conformance suites
//!   any implementation must pass.
//! - [`Repository`] — over those ports (in memory by default, or through
//!   [`Repository::open`] over durable stores): validation, root-tree
//!   derivation by path copying,
//!   generation numbers and first-parent skip lists, ancestry and merge
//!   bases, first-parent history by range or by path, path-addressed snapshot
//!   reads and diffs, the append-only log, and compare-and-swap refs.
//!   It also replays changesets: [`Repository::plan_rebase`] and
//!   [`Repository::rebase`] with file-level conflicts, [`Repository::revert`],
//!   and [`land`], which moves a ref to include a changeset and rebases it
//!   after every lost race.
//! - [`Clock`] — the time port, with [`SystemClock`] and [`FixedClock`].
//!
//! # What is deliberately not here
//!
//! Durable storage is in `graftwood-store`, which implements the two ports
//! with a filesystem object store and a SQLite metadata store, so this crate
//! carries no native code. There is no transport: `graftwood-server` puts this
//! engine behind HTTP.
//!
//! # Layout
//!
//! This is the engine half of a two-crate pair:
//!
//! - [`graftwood_proto`] — the protocol. Payload types and the protocol
//!   version, with no transport and no behavior. A client that only makes calls
//!   depends on that crate alone.
//! - `graftwood-core` — this crate. The behavior and the crate-wide error type.
//!
//! Every public item is re-exported from here — including all of
//! [`graftwood_proto`] — so `graftwood_core::ObjectId` is the *same type* as
//! `graftwood_proto::ObjectId`.
//!
//! # Example
//!
//! ```
//! use graftwood_core::{Change, CreateChangeset, EntryKind, Repository, RepoPath, UpdateRef};
//!
//! let mut repo = Repository::new();
//! let blob = repo.put_blob(b"hello\n")?;
//! let path = RepoPath::new("docs/hello.txt")?;
//! let first = repo.create_changeset(CreateChangeset::new(
//!     vec![],
//!     vec![Change::Upsert { path: path.clone(), kind: EntryKind::File, blob }],
//!     "agent",
//!     "add hello",
//! ))?;
//! let second = repo.create_changeset(CreateChangeset::new(
//!     vec![first.id],
//!     vec![Change::Delete { path }],
//!     "agent",
//!     "remove hello",
//! ))?;
//! repo.update_ref("main", UpdateRef::new(None, second.id))?;
//! assert!(repo.tree(second.root_tree)?.is_empty());
//! # Ok::<(), graftwood_core::Error>(())
//! ```

mod clock;
mod derived;
mod encoding;
mod error;
mod hash;
mod query;
mod rebase;
mod repo;
mod store;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use clock::{Clock, FixedClock, SystemClock};
pub use encoding::{
    FrameWriter, decode_changeset, decode_frames, decode_tree, encode_changeset, encode_tree,
};
pub use error::{Error, Result};
pub use hash::object_id;
pub use rebase::{RebasePlan, land};
pub use repo::{MAX_CHANGES, MAX_FETCH_BYTES, MAX_FETCH_OBJECTS, MAX_TEXT, Repository};
pub use store::{
    LogRecord, MemoryMetadataStore, MemoryObjectStore, MetadataStore, NewObject, ObjectStore,
    Replayed, check_batch,
};

// The protocol, re-exported by module rather than by item so every path
// through this crate resolves to the same definitions the protocol crate
// publishes. A client may depend on `graftwood-proto` directly and get exactly
// these types; nothing here redefines them.
pub use graftwood_proto;
pub use graftwood_proto::{
    Change, ChangesRequest, ChangesResponse, Changeset, ChangesetInfo, ChangesetRecord,
    ChangesetSummary, CreateChangeset, DaemonInfo, DiffPage, DiffRequest, EntryKind, ErrorBody,
    FetchObjects, IsAncestorRequest, IsAncestorResponse, LandRequest, LandResponse,
    ListTreeRequest, ListedEntry, LogPage, LogRequest, MergeBaseRequest, MergeBaseResponse,
    ObjectId, ObjectKind, PROTOCOL_VERSION, ParseIdError, PathError, ReadFileRequest,
    RebaseRequest, RebaseResponse, RefValue, RepoPath, Rescan, RevertRequest, ServerInfo,
    StatEntry, StatRequest, StoredObjects, Token, TreeEntry, TreePage, UpdateRef, WatchRequest,
    WatchResponse, daemon, is_compatible, server, version,
};
