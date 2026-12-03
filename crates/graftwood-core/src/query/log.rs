//! `Log`: the first-parent line from `from` back to, but excluding, `until`,
//! newest first and a page at a time, either whole ([`log`]) or only the
//! changesets that changed a path ([`log_path`])
//! (`docs/specs/graftwood-api.md#history-and-ancestry`).
//!
//! Before walking, `until` is checked against `from`'s first-parent line
//! through the skip list, in O(log n). An `until` that is not on the line
//! fails with `NotOnFirstParentLine` instead of walking to the root.
//!
//! With a path, each step finds the newest change to the path at or before
//! the cursor through path history ([`PathHistory`]): a memo lookup when the
//! stretch has been walked before, otherwise a walk that costs the distance to
//! that change. A page ends as soon as it is full, so it never pays to learn
//! whether an older change exists; its `next` may lead to an empty page.

use graftwood_proto::{Change, ObjectId, RepoPath};

use super::{History, LOG_DEFAULT, LOG_MAX, page_size};
use crate::derived::{Latest, PathHistory};
use crate::{Error, Result};

/// One page of the first-parent line from `from` back to `until`,
/// exclusive: the ids on the page, newest first, and the id to pass as
/// `from` for the next page when the line goes on.
///
/// # Errors
///
/// Returns [`Error::LimitExceeded`] for a page size of zero or above
/// [`LOG_MAX`], [`Error::NotFound`] when `from` or `until` is unknown, and
/// [`Error::NotOnFirstParentLine`] when `until` is not on `from`'s
/// first-parent line.
pub(crate) fn log(
    history: &impl History,
    from: ObjectId,
    until: Option<ObjectId>,
    limit: Option<u32>,
) -> Result<(Vec<ObjectId>, Option<ObjectId>)> {
    let size = checked(history, from, until, limit)?;
    // Collect one more than the page: the extra one, if the line has it, is
    // `next`. Its own parent is never read.
    let mut ids = Vec::new();
    let mut current = Some(from);
    while ids.len() <= size {
        let Some(id) = current.filter(|&id| Some(id) != until) else {
            break;
        };
        ids.push(id);
        if ids.len() <= size {
            current = history.parents(id)?.first().copied();
        }
    }
    let next = (ids.len() > size).then(|| ids.remove(size));
    Ok((ids, next))
}

/// One page of the changesets that changed `path`, or anything beneath it by
/// whole components, on the first-parent line from `from` back to `until`,
/// exclusive: the ids on the page, newest first, and, when the page is full
/// and the line goes on, the id to pass as `from` for the next page.
///
/// # Errors
///
/// As [`log`].
pub(crate) fn log_path(
    history: &impl History,
    memo: &PathHistory,
    from: ObjectId,
    until: Option<ObjectId>,
    path: &RepoPath,
    limit: Option<u32>,
) -> Result<(Vec<ObjectId>, Option<ObjectId>)> {
    let size = checked(history, from, until, limit)?;
    let mut ids = Vec::new();
    let mut cursor = Some(from);
    while ids.len() < size {
        let Some(start) = cursor else {
            break;
        };
        let Some(found) = latest(history, memo, start, until, path)? else {
            break;
        };
        ids.push(found);
        cursor = history
            .parents(found)?
            .first()
            .copied()
            .filter(|&parent| Some(parent) != until);
    }
    let next = if ids.len() == size { cursor } else { None };
    Ok((ids, next))
}

/// Checks a request's `from`, `until`, and `limit`, returning the page size.
fn checked(
    history: &impl History,
    from: ObjectId,
    until: Option<ObjectId>,
    limit: Option<u32>,
) -> Result<usize> {
    let size = page_size(limit, LOG_DEFAULT, LOG_MAX)?;
    history.generation(from)?;
    if let Some(until) = until
        && !history.is_first_parent_ancestor(until, from)?
    {
        return Err(Error::NotOnFirstParentLine { until });
    }
    Ok(size)
}

/// The newest changeset at or before `start`, and newer than `until`, that
/// changed `path`.
///
/// Walks the first-parent line from `start` until a remembered value or a
/// changeset that changed the path, and remembers the answer for every
/// changeset it passed. A walk cut short by `until` has no answer for what
/// lies below, so it remembers nothing.
fn latest(
    history: &impl History,
    memo: &PathHistory,
    start: ObjectId,
    until: Option<ObjectId>,
    path: &RepoPath,
) -> Result<Option<ObjectId>> {
    let mut passed = Vec::new();
    let mut current = Some(start);
    let answer = loop {
        let Some(id) = current else {
            break Latest::Never;
        };
        if Some(id) == until {
            return Ok(None);
        }
        if let Some(known) = memo.get(id, path) {
            break known;
        }
        passed.push(id);
        if changed(history.changes(id)?, path) {
            break Latest::At(id);
        }
        current = history.parents(id)?.first().copied();
    };
    memo.record(&passed, path, answer);
    let Latest::At(found) = answer else {
        return Ok(None);
    };
    // A remembered answer may lie at or below `until`; it is newer exactly
    // when its generation is higher, since both are on one first-parent line.
    match until {
        Some(until) if history.generation(found)? <= history.generation(until)? => Ok(None),
        _ => Ok(Some(found)),
    }
}

/// Whether sorted `changes` touch `path` or anything beneath it.
fn changed(changes: &[Change], path: &RepoPath) -> bool {
    let path = path.as_str();
    let at = changes.partition_point(|change| change.path().as_str() < path);
    if changes
        .get(at)
        .is_some_and(|change| change.path().as_str() == path)
    {
        return true;
    }
    // Paths beneath `path` sort together, from `path/` on.
    let inner = format!("{path}/");
    let below = changes.partition_point(|change| change.path().as_str() < inner.as_str());
    changes
        .get(below)
        .is_some_and(|change| change.path().as_str().starts_with(&inner))
}
