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
mod tree;

#[cfg(test)]
mod fixture;

#[cfg_attr(
    not(test),
    expect(unused_imports, reason = "used by the importer's later tasks")
)]
pub(crate) use reader::{Kind, Reader};
