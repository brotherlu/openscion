//! A scratch directory for the store tests, removed when it goes out of
//! scope.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A fresh, empty directory under the system temporary directory, unique to
/// one test, and deleted on drop.
#[derive(Debug)]
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "graftwood-store-{}-{name}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

use graftwood_core::{EntryKind, ObjectId, Repository};

/// Asserts that nothing the repository's log names is missing from its object
/// store: for every changeset, its root tree, every tree beneath it, and every
/// blob they list.
pub(crate) fn assert_no_dangling(repo: &Repository, ids: &[ObjectId]) {
    fn walk(repo: &Repository, tree: ObjectId, context: &str) {
        for entry in repo
            .tree(tree)
            .unwrap_or_else(|e| panic!("{context}: tree {tree}: {e}"))
        {
            if entry.kind == EntryKind::Tree {
                walk(repo, entry.id, context);
            } else {
                assert!(
                    repo.contains_object(entry.id).unwrap(),
                    "{context}: blob {} of {:?} is missing",
                    entry.id,
                    entry.name
                );
            }
        }
    }
    for id in ids {
        let record = repo.changeset(*id).unwrap();
        walk(repo, record.info.root_tree, &format!("changeset {id}"));
    }
}
