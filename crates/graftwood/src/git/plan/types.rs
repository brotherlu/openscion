//! What planning a commit takes and gives.

use std::collections::BTreeMap;

use graftwood_core::{Change, CreateChangeset, ObjectId};

use crate::git::authors::AuthorMap;
use crate::git::tree::Skip;

/// How commits are turned into changesets.
#[derive(Debug, Default, Clone)]
pub(crate) struct Options {
    /// How git identities become authors.
    pub(crate) authors: AuthorMap,
    /// When set, only changes at or under this directory are imported.
    pub(crate) prefix: Option<String>,
}

/// One commit, ready to become a changeset.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Planned {
    /// The file changes against the first parent.
    pub(crate) changes: Vec<Change>,
    /// The changeset's author.
    pub(crate) author: String,
    /// The changeset's message, the commit's byte for byte.
    pub(crate) message: String,
    /// The `git.*` provenance keys.
    pub(crate) metadata: BTreeMap<String, String>,
    /// Everything left out, for the summary.
    pub(crate) skips: Vec<Skip>,
}

impl Planned {
    /// Whether the commit changed any file this import carries.
    pub(crate) fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// The request that creates the changeset on top of `parents`, or `None`
    /// when the commit changed no file this import carries: a changeset with
    /// one parent and no changes is invalid, so there is nothing to create.
    pub(crate) fn request(self, parents: Vec<ObjectId>) -> Option<CreateChangeset> {
        if self.changes.is_empty() {
            return None;
        }
        let mut request = CreateChangeset::new(parents, self.changes, self.author, self.message);
        request.metadata = self.metadata;
        Some(request)
    }
}
