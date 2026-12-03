//! `Diff`: the file-level changes that turn one changeset's snapshot into
//! another's (`docs/specs/graftwood-api.md#history-and-ancestry`).
//!
//! The walk descends both root trees together in path order (see
//! `order.rs`), merging each pair of directories by entry. A subtree whose id
//! is equal on both sides is skipped without being read, so one change in a
//! large tree reads only the trees on its path. A directory present on one
//! side only is read to its files, which become `Upsert`s or `Delete`s. A
//! file and a directory with the same name sort apart (`foo` against `foo/`),
//! so a file replaced by a directory comes out as a `Delete` of the file and
//! an `Upsert` for each file beneath the directory, already in path order.

use std::cmp::Ordering;
use std::iter::Peekable;

use graftwood_proto::{Change, DiffPage, DiffRequest, EntryKind, ObjectId, RepoPath, TreeEntry};

use super::order::{Visit, path_order, visit};
use super::{DIFF_DEFAULT, DIFF_MAX, Snapshots, page_size};
use crate::Result;

/// One page of the changes that turn `request.from`'s snapshot into
/// `request.to`'s, in path order, restricted to `request.paths`.
///
/// # Errors
///
/// Returns [`crate::Error::LimitExceeded`] for a page size of zero or above
/// [`DIFF_MAX`], and [`crate::Error::NotFound`] when either changeset is
/// unknown.
pub(crate) fn diff(snapshots: &impl Snapshots, request: &DiffRequest) -> Result<DiffPage> {
    let size = page_size(request.limit, DIFF_DEFAULT, DIFF_MAX)?;
    let from = snapshots.root_tree(request.from)?;
    let to = snapshots.root_tree(request.to)?;
    let mut walk = Walk {
        snapshots,
        prefixes: request.paths.iter().map(RepoPath::as_str).collect(),
        changes: Vec::new(),
        // One more than the page, to learn whether a next page exists.
        wanted: size + 1,
    };
    walk.compare(
        Some(from),
        Some(to),
        "",
        request.after.as_ref().map(RepoPath::as_str),
    )?;
    let mut changes = walk.changes;
    let next = if changes.len() > size {
        changes.truncate(size);
        changes.last().map(|change| change.path().clone())
    } else {
        None
    };
    Ok(DiffPage::new(changes, next))
}

/// A diff in progress.
struct Walk<'a, S> {
    snapshots: &'a S,
    prefixes: Vec<&'a str>,
    changes: Vec<Change>,
    wanted: usize,
}

impl<S: Snapshots> Walk<'_, S> {
    /// Compares two directories, either of which may be absent, whose
    /// entries' paths start with `prefix`, after the cursor `after`.
    fn compare(
        &mut self,
        from: Option<ObjectId>,
        to: Option<ObjectId>,
        prefix: &str,
        after: Option<&str>,
    ) -> Result<()> {
        if from == to {
            return Ok(());
        }
        let mut old = self.sorted(from)?.into_iter().peekable();
        let mut new = self.sorted(to)?.into_iter().peekable();
        while self.changes.len() < self.wanted {
            let Some(pair) = next_pair(&mut old, &mut new) else {
                break;
            };
            let path = format!("{prefix}{}", pair.entry().name);
            if pair.entry().kind == EntryKind::Tree {
                let inner = format!("{path}/");
                if self.may_contain(&inner)
                    && let Visit::Enter(inner_after) = visit(after, &inner)
                {
                    let (before, now) = pair.ids();
                    self.compare(before, now, &inner, inner_after)?;
                }
            } else if self.matches(&path) && after.is_none_or(|cursor| path.as_str() > cursor) {
                self.file(RepoPath::new(path)?, pair);
            }
        }
        Ok(())
    }

    /// Records the change, if any, at a file path.
    fn file(&mut self, path: RepoPath, pair: Pair) {
        let change = match pair {
            Pair::Removed(_) => Change::Delete { path },
            Pair::Both(before, now) if (before.kind, before.id) == (now.kind, now.id) => return,
            Pair::Added(now) | Pair::Both(_, now) => Change::Upsert {
                path,
                kind: now.kind,
                blob: now.id,
            },
        };
        self.changes.push(change);
    }

    /// A directory's entries in path order; none for an absent directory.
    fn sorted(&self, tree: Option<ObjectId>) -> Result<Vec<TreeEntry>> {
        let Some(tree) = tree else {
            return Ok(Vec::new());
        };
        let mut entries = self.snapshots.tree(tree)?;
        entries.sort_by(|a, b| path_order(a).cmp(path_order(b)));
        Ok(entries)
    }

    /// Whether a file at `path` is under a requested prefix.
    fn matches(&self, path: &str) -> bool {
        self.prefixes.is_empty()
            || self
                .prefixes
                .iter()
                .any(|prefix| path == *prefix || is_beneath(path, prefix))
    }

    /// Whether the directory whose paths start with `inner` (ending in `/`)
    /// could hold a file under a requested prefix: it lies beneath a prefix,
    /// or a prefix lies within it.
    fn may_contain(&self, inner: &str) -> bool {
        let directory = &inner[..inner.len() - 1];
        self.prefixes.is_empty()
            || self.prefixes.iter().any(|prefix| {
                is_beneath(directory, prefix)
                    || *prefix == directory
                    || is_beneath(prefix, directory)
            })
    }
}

/// Whether `path` lies strictly beneath the directory `prefix`, by whole
/// components.
fn is_beneath(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// One name in a merged pair of directories. Entries pair up only when their
/// path-order keys match, so both sides of a pair are files or both are
/// directories.
enum Pair {
    /// Only in `from`.
    Removed(TreeEntry),
    /// Only in `to`.
    Added(TreeEntry),
    /// In both, `from` first.
    Both(TreeEntry, TreeEntry),
}

impl Pair {
    /// An entry to take the name and file-or-directory from.
    fn entry(&self) -> &TreeEntry {
        match self {
            Self::Removed(entry) | Self::Added(entry) | Self::Both(entry, _) => entry,
        }
    }

    /// The ids on the `from` and `to` sides.
    fn ids(self) -> (Option<ObjectId>, Option<ObjectId>) {
        match self {
            Self::Removed(before) => (Some(before.id), None),
            Self::Added(now) => (None, Some(now.id)),
            Self::Both(before, now) => (Some(before.id), Some(now.id)),
        }
    }
}

/// The next name from either side in path order, with its entries.
fn next_pair<I: Iterator<Item = TreeEntry>>(
    old: &mut Peekable<I>,
    new: &mut Peekable<I>,
) -> Option<Pair> {
    let order = match (old.peek(), new.peek()) {
        (Some(before), Some(now)) => path_order(before).cmp(path_order(now)),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => return None,
    };
    match order {
        Ordering::Less => old.next().map(Pair::Removed),
        Ordering::Greater => new.next().map(Pair::Added),
        Ordering::Equal => old
            .next()
            .zip(new.next())
            .map(|(before, now)| Pair::Both(before, now)),
    }
}
