//! The read-only commands: `log` and `diff`, and naming a changeset by id or
//! by ref.
//!
//! Each command follows the server's pages to the end and hands every item
//! to a callback as it arrives, so the CLI prints a long history without
//! holding it. A callback error stops the walk.

use graftwood_core::{Change, ChangesetSummary, DiffRequest, LogRequest, ObjectId};

use crate::{Result, ServerClient};

/// The changeset `name` names: `name` itself when it parses as an id,
/// otherwise the target of the ref called `name`.
pub(crate) fn resolve(client: &ServerClient, name: &str) -> Result<ObjectId> {
    match name.parse() {
        Ok(id) => Ok(id),
        Err(_) => Ok(client.get_ref(name)?.target),
    }
}

/// Walks `request`'s first-parent history, newest first, calling `each` on
/// every changeset; returns how many there were.
///
/// With a path, a page can be empty while older changes remain, so the walk
/// ends only when a page has no `next`.
pub(crate) fn log(
    client: &ServerClient,
    mut request: LogRequest,
    mut each: impl FnMut(&ChangesetSummary) -> Result<()>,
) -> Result<usize> {
    let mut count = 0;
    loop {
        let page = client.log(&request)?;
        for summary in &page.changesets {
            each(summary)?;
        }
        count += page.changesets.len();
        match page.next {
            Some(next) => request.from = next,
            None => return Ok(count),
        }
    }
}

/// Walks the changes `request` describes, in path order, calling `each` on
/// every change; returns how many there were.
pub(crate) fn diff(
    client: &ServerClient,
    mut request: DiffRequest,
    mut each: impl FnMut(&Change) -> Result<()>,
) -> Result<usize> {
    let mut count = 0;
    loop {
        let page = client.diff(&request)?;
        for change in &page.changes {
            each(change)?;
        }
        count += page.changes.len();
        match page.next {
            Some(next) => request.after = Some(next),
            None => return Ok(count),
        }
    }
}
