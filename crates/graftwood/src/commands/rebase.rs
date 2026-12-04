//! `gw rebase`, `gw land`, and `gw revert`: the commands that absorb lost
//! races on the server.
//!
//! Each is a thin wrapper over one or two calls; the server does the work.
//! Changesets are named by id or by ref, as `log` and `diff` do.

use graftwood_core::{LandRequest, LandResponse, ObjectId, RebaseRequest, RevertRequest};

use super::resolve;
use crate::{Result, ServerClient};

/// Replays `changeset` onto `onto`, returning the changeset that now holds
/// it: the rebased copy, or an existing changeset when nothing was created.
pub(crate) fn rebase(client: &ServerClient, changeset: &str, onto: &str) -> Result<ObjectId> {
    let request = RebaseRequest::new(resolve(client, changeset)?, resolve(client, onto)?);
    Ok(client.rebase(&request)?.id)
}

/// Lands `changeset` on `ref_name`.
pub(crate) fn land(client: &ServerClient, changeset: &str, ref_name: &str) -> Result<LandResponse> {
    let request = LandRequest::new(resolve(client, changeset)?, ref_name);
    client.land(&request)
}

/// Undoes `changeset` on top of the tip of `ref_name` and lands the result.
/// With no `message`, it is `Revert "<subject>"`, the subject being the
/// first line of the reverted changeset's message.
///
/// Returns `None` when the ref's snapshot already has the changeset undone,
/// so there was nothing to land.
pub(crate) fn revert(
    client: &ServerClient,
    changeset: &str,
    ref_name: &str,
    author: &str,
    message: Option<&str>,
) -> Result<Option<(ObjectId, LandResponse)>> {
    let id = resolve(client, changeset)?;
    let tip = client.get_ref(ref_name)?.target;
    let message = if let Some(message) = message {
        message.to_owned()
    } else {
        let record = client.changeset(id)?;
        let subject = record.changeset.message.lines().next().unwrap_or_default();
        format!("Revert \"{subject}\"")
    };
    let reverted = client.revert(&RevertRequest::new(id, tip, author, message))?;
    if !reverted.created {
        return Ok(None);
    }
    let landed = client.land(&LandRequest::new(reverted.id, ref_name))?;
    Ok(Some((id, landed)))
}
