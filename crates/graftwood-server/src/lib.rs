//! The Graftwood server: the authoritative tier of the system.
//!
//! In the architecture (`docs/specs/graftwood-architecture.md`) the server owns
//! the changeset log, the refs, and the derived-data indexes, and is the only
//! component that creates changesets or moves refs. It serves the object,
//! changeset, and ref operations, the history, snapshot, and diff queries, and
//! rebase, revert, and land, over a [`graftwood_core::Repository`]. It is in
//! memory unless [`ServerConfig::data_dir`] is set, in which case it lives in a
//! data directory (`graftwood-store`) and survives a restart or a crash; a
//! directory that cannot be opened is a startup error, reported before the
//! server listens.
//!
//! # Endpoints
//!
//! | Method | Path | Response |
//! | --- | --- | --- |
//! | `GET` | `/healthz` | `200 ok` while the process is serving |
//! | `GET` | `/v1/version` | [`ServerInfo`] as JSON |
//! | `POST` | `/v1/blobs` | upload a batch of blob frames |
//! | `POST` | `/v1/objects` | fetch a batch of trees and blobs as frames |
//! | `POST` | `/v1/changesets` | create a changeset |
//! | `GET` | `/v1/changesets/{id}` | read a changeset |
//! | `GET`, `POST` | `/v1/refs/{name}` | read a ref, or move it by compare-and-swap |
//! | `GET` | `/v1/log` | first-parent history, by range or by path |
//! | `GET` | `/v1/ancestry/is-ancestor` | whether one changeset is another's ancestor |
//! | `GET` | `/v1/ancestry/merge-base` | the best common ancestor of two changesets |
//! | `POST` | `/v1/diff` | the changes between two snapshots |
//! | `GET` | `/v1/changesets/{id}/stat/{*path}` | what lives at a path |
//! | `GET` | `/v1/changesets/{id}/tree[/{*path}]` | a directory listing, paged |
//! | `GET` | `/v1/changesets/{id}/files/{*path}` | a file's bytes |
//! | `POST` | `/v1/rebase` | replay a changeset onto another |
//! | `POST` | `/v1/revert` | undo a changeset on top of another |
//! | `POST` | `/v1/land` | move a ref to include a changeset, rebasing after lost races |
//!
//! The `api` module documents each body and status code.
//!
//! # Entry points
//!
//! - [`ServerConfig`] — the command-line and environment configuration.
//! - [`Server::bind`] then [`Server::serve`] — listen and serve until a
//!   shutdown future resolves.
//! - [`router`] — the HTTP routes, for embedding or testing.
//!
//! # Example
//!
//! ```no_run
//! use graftwood_server::{Server, ServerConfig};
//!
//! # async fn run() -> graftwood_server::Result<()> {
//! let config = ServerConfig::default();
//! let server = Server::bind(&config).await?;
//! println!("listening on {}", server.local_addr());
//! server.serve(std::future::pending()).await
//! # }
//! ```
//!
//! # What is deliberately not here
//!
//! No source control logic. Hashing, validation, the log, and refs live in the
//! `graftwood-core` engine; this crate translates HTTP to engine calls and back.

mod api;
mod combiner;
mod config;
mod error;
mod http;

pub use api::{ApiError, MAX_BODY_BYTES, SharedRepository};
pub use config::{DEFAULT_LISTEN, ServerConfig};
pub use error::{Error, Result};
pub use graftwood_core::ServerInfo;
pub use http::{Server, router, shutdown_signal};
