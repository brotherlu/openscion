//! `Stat`, `ListTree`, and `ReadFile`: path-addressed reads of one
//! changeset's snapshot (`docs/specs/graftwood-api.md#snapshot-reads`).
//!
//! A path resolves through the root tree one component at a time, reading
//! one tree per component and nothing else. A listing reads only the trees it
//! lists, a page at a time.
//!
//! **Path order.** Paths sort by their bytes, but a tree sorts its entries by
//! name alone, so a directory `foo` sorts before a sibling `foo.rs` while
//! every path beneath it sorts after (`.` is below `/`). A recursive listing
//! therefore visits a directory as though it were named `foo/`, which makes
//! the depth-first walk come out in byte order. That order is what lets the
//! `after` cursor skip whole subtrees without reading them.

use std::sync::Arc;

use graftwood_proto::{
    EntryKind, ListTreeRequest, ListedEntry, ObjectId, RepoPath, StatEntry, TreeEntry, TreePage,
};

use super::{LIST_TREE_DEFAULT, LIST_TREE_MAX, Snapshots, page_size};
use crate::{Error, Result};

/// What lives at `path` in `changeset`'s snapshot.
///
/// # Errors
///
/// Returns [`Error::NotFound`] for an unknown changeset and
/// [`Error::NoSuchPath`] when nothing lives at the path.
pub(crate) fn stat(
    snapshots: &impl Snapshots,
    changeset: ObjectId,
    path: &RepoPath,
) -> Result<StatEntry> {
    let (kind, id) = resolve(snapshots, changeset, path)?;
    Ok(StatEntry::new(kind, id))
}

/// The bytes of the file, executable, or symlink at `path`; a symlink's
/// bytes are its target.
///
/// # Errors
///
/// Returns [`Error::NotFound`] for an unknown changeset and
/// [`Error::NoSuchPath`] when no file lives at the path.
pub(crate) fn read_file(
    snapshots: &impl Snapshots,
    changeset: ObjectId,
    path: &RepoPath,
) -> Result<Arc<[u8]>> {
    match resolve(snapshots, changeset, path)? {
        (EntryKind::Tree, _) => Err(no_such_path(changeset, path)),
        (_, id) => snapshots.blob(id),
    }
}

/// One page of a directory's listing, in path order.
///
/// # Errors
///
/// Returns [`Error::LimitExceeded`] for a page size of zero or above
/// [`LIST_TREE_MAX`], [`Error::NotFound`] for an unknown changeset, and
/// [`Error::NoSuchPath`] when no directory lives at the path.
pub(crate) fn list_tree(snapshots: &impl Snapshots, request: &ListTreeRequest) -> Result<TreePage> {
    let size = page_size(request.limit, LIST_TREE_DEFAULT, LIST_TREE_MAX)?;
    let (tree, prefix) = match &request.path {
        None => (snapshots.root_tree(request.changeset)?, String::new()),
        Some(path) => match resolve(snapshots, request.changeset, path)? {
            (EntryKind::Tree, id) => (id, format!("{}/", path.as_str())),
            _ => return Err(no_such_path(request.changeset, path)),
        },
    };
    let mut listing = Listing {
        snapshots,
        recursive: request.recursive,
        entries: Vec::new(),
        // One more than the page, to learn whether a next page exists.
        wanted: size + 1,
    };
    listing.walk(tree, &prefix, request.after.as_ref().map(RepoPath::as_str))?;
    let mut entries = listing.entries;
    let next = if entries.len() > size {
        entries.truncate(size);
        entries.last().map(|entry| entry.path.clone())
    } else {
        None
    };
    Ok(TreePage::new(entries, next))
}

/// Resolves `path` to its entry's kind and id, reading one tree per
/// component.
fn resolve(
    snapshots: &impl Snapshots,
    changeset: ObjectId,
    path: &RepoPath,
) -> Result<(EntryKind, ObjectId)> {
    let mut found = (EntryKind::Tree, snapshots.root_tree(changeset)?);
    for component in path.components() {
        let (EntryKind::Tree, tree) = found else {
            return Err(no_such_path(changeset, path));
        };
        let entries = snapshots.tree(tree)?;
        let index = entries
            .binary_search_by(|entry| entry.name.as_str().cmp(component))
            .map_err(|_| no_such_path(changeset, path))?;
        found = (entries[index].kind, entries[index].id);
    }
    Ok(found)
}

fn no_such_path(changeset: ObjectId, path: &RepoPath) -> Error {
    Error::NoSuchPath {
        changeset,
        path: path.clone(),
    }
}

/// A listing in progress.
struct Listing<'a, S> {
    snapshots: &'a S,
    recursive: bool,
    entries: Vec<ListedEntry>,
    wanted: usize,
}

impl<S: Snapshots> Listing<'_, S> {
    /// Lists `tree`, whose entries' paths start with `prefix`, after the
    /// cursor `after`, until `wanted` entries are collected.
    fn walk(&mut self, tree: ObjectId, prefix: &str, after: Option<&str>) -> Result<()> {
        let mut entries = self.snapshots.tree(tree)?;
        if self.recursive {
            entries.sort_by(|a, b| path_order(a).cmp(path_order(b)));
        }
        for entry in entries {
            if self.entries.len() == self.wanted {
                break;
            }
            let path = format!("{prefix}{}", entry.name);
            if self.recursive && entry.kind == EntryKind::Tree {
                let inner = format!("{path}/");
                // Every path beneath `inner` starts with it, so the cursor is
                // either inside, past all of them, or before all of them.
                let inner_after = match after {
                    Some(cursor) if cursor.starts_with(&inner) => Some(cursor),
                    Some(cursor) if cursor > inner.as_str() => continue,
                    _ => None,
                };
                self.walk(entry.id, &inner, inner_after)?;
            } else if after.is_none_or(|cursor| path.as_str() > cursor) {
                let path = RepoPath::new(path)?;
                self.entries
                    .push(ListedEntry::new(path, entry.kind, entry.id));
            }
        }
        Ok(())
    }
}

/// The bytes an entry sorts by among its siblings in path order: its name,
/// followed by `/` for a directory.
fn path_order(entry: &TreeEntry) -> impl Iterator<Item = u8> + '_ {
    let slash = (entry.kind == EntryKind::Tree).then_some(b'/');
    entry.name.bytes().chain(slash)
}
