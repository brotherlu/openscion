//! `gw`, the Graftwood command-line client.
//!
//! In the full design (`docs/specs/graftwood-architecture.md`) `gw` lays out
//! a sparse working copy, watches it for edits, uploads blobs, and wraps the
//! server's history and landing APIs. Today it implements:
//!
//! | Command | What it does |
//! | --- | --- |
//! | `gw version` | prints the client and protocol versions |
//! | `gw server-info` | asks the server for its version and checks the protocol binds |
//! | `gw import [DIR]` | records a directory as the first changeset and creates `main` |
//! | `gw commit -m MSG` | records what changed and lands it on `main`, rebasing after a lost race |
//! | `gw clone DEST [--path DIR]` | fetches a snapshot, or one directory of it |
//! | `gw log [FROM] [--until U] [--path P]` | prints first-parent history, newest first |
//! | `gw diff FROM TO [--path P]…` | prints the changes between two snapshots |
//! | `gw rebase ID ONTO` | replays a changeset onto another and prints the result's id |
//! | `gw land ID [--ref R]` | moves a ref to include a changeset, rebasing after lost races |
//! | `gw revert ID [--ref R] [-m MSG]` | undoes a changeset on a ref's tip and lands the undo |
//! | `gw git import REPO` | imports a git branch's first-parent history, one changeset per commit, and keeps up with new commits |
//!
//! A working copy keeps its state in `.gw/state`: the server, the ref,
//! the base changeset, and each file's blob id and stat data, so a commit
//! re-reads only files whose size or modification time changed.
//!
//! Every command that talks to a server takes `--server <url>` or the
//! `GRAFTWOOD_SERVER` environment variable, defaulting to
//! [`DEFAULT_SERVER`].
//!
//! # Example
//!
//! ```
//! use clap::Parser;
//! use graftwood::{Cli, run};
//!
//! let cli = Cli::parse_from(["gw", "version"]);
//! let mut out = Vec::new();
//! run(&cli, &mut out)?;
//! assert!(String::from_utf8(out).unwrap().starts_with("gw "));
//! # Ok::<(), graftwood::Error>(())
//! ```

mod cli;
mod client;
mod commands;
mod error;
mod git;
mod link;
mod socket;
#[cfg(test)]
mod test_support;
mod workcopy;

pub use cli::{Cli, Command, DEFAULT_AUTHOR, DEFAULT_REF, DEFAULT_SERVER, run};
pub use client::{Forwarded, ServerClient};
pub use error::{Error, Result};
pub use link::Link;
pub use socket::{Untrusted, check_socket_directory, default_socket_path};
