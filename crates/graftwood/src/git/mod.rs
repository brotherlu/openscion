//! Importing a git repository's history as changesets.
//!
//! Git is read through the `git` binary, as `docs/adr/0003-read-git-through-the-git-binary.md`
//! records: the [`reader`] runs `git rev-list` and `git cat-file --batch`, and
//! everything else here turns the bytes it returns into values, so it can be
//! tested without a repository.

mod authors;
mod commit;
mod plan;
mod reader;
mod resume;
mod tree;

#[cfg(test)]
pub(crate) mod fixture;

mod ingest;

pub(crate) use authors::AuthorMap;
pub(crate) use ingest::{Settings, Summary, import};
pub(crate) use plan::Options;
pub(crate) use reader::{Fetched, Kind, Reader};
#[cfg(test)]
pub(crate) use tree::{Reason, Skip};
