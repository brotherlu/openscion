//! `Log`, range form: the first-parent line from `from` back to, but
//! excluding, `until`, newest first and a page at a time
//! (`docs/specs/graftwood-api.md#history-and-ancestry`).
//!
//! Before walking, `until` is checked against `from`'s first-parent line
//! through the skip list, in O(log n). An `until` that is not on the line
//! fails with `NotOnFirstParentLine` instead of walking to the root, so a
//! page always costs its own length.

use graftwood_proto::ObjectId;

use super::{History, LOG_DEFAULT, LOG_MAX, page_size};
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
    let size = page_size(limit, LOG_DEFAULT, LOG_MAX)?;
    history.generation(from)?;
    if let Some(until) = until
        && !history.is_first_parent_ancestor(until, from)?
    {
        return Err(Error::NotOnFirstParentLine { until });
    }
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
