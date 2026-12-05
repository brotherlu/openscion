//! The commands: `import`, `commit`, and `clone`, which move a working copy
//! to and from the server, `log` and `diff`, which only read, and `rebase`,
//! `land`, and `revert`, which ask the server to absorb lost races.
//!
//! Each command talks to the server through a [`ServerClient`] — and the
//! working-copy commands to the disk through the working-copy module — and
//! returns a summary the CLI prints.
//!
//! - **import** records a whole directory as the repository's first
//!   changeset and creates the ref.
//! - **commit** records what changed since the base changeset, creates the
//!   changeset, and lands it on the ref. If someone else moved the ref first,
//!   the server rebases the changeset onto the new tip, and the commit then
//!   applies exactly what the other writers changed (`Diff(changeset,
//!   landed)`, within the sparse path) to the working copy and records the
//!   landed changeset as the new base (`update.rs`). If the rebase
//!   conflicts, the commit fails with the paths, and neither the ref, the
//!   working copy, nor its state is touched; the created changeset stays in
//!   the log, unreferenced.
//! - **status** lists what a commit would record, from the disk and the state
//!   alone (`status.rs`); it shares the function that finds the changes with
//!   commit.
//! - **update** moves a working copy to its ref's tip, keeping local edits
//!   the incoming changes do not touch and refusing, before writing, when they
//!   do (`update.rs`).
//! - **clone** reads the ref, fetches the trees breadth first — one request
//!   per level — and then the blobs in batches, verifying every id. With a
//!   path it fetches only the trees on the way to that directory and the
//!   files under it.
//! - **rebase**, **land**, and **revert** name changesets by id or ref and
//!   leave the work to the server (`rebase.rs`).
//! - **log** and **diff** follow the server's pages to the end, handing each
//!   changeset or change to the CLI as it arrives (`query.rs`).
//!
//! [`ServerClient`]: crate::ServerClient

mod clone;
mod commit;
mod git_import;
mod import;
mod observe;
mod query;
mod rebase;
mod status;
mod update;

pub(crate) use clone::clone;
pub(crate) use commit::commit;
pub(crate) use git_import::{GitImport, git_import, report};
pub(crate) use import::import;
pub(crate) use observe::{Basis, observe, remember};
pub(crate) use query::{diff, log, resolve};
pub(crate) use rebase::{land, rebase, revert};
pub(crate) use status::status;
pub(crate) use update::update;

use graftwood_core::{FrameWriter, ObjectId};

use crate::{Result, ServerClient};

/// Upload batches are cut at this many bytes of blob data.
const UPLOAD_BATCH_BYTES: usize = 64 << 20;
/// The bytes a frame adds before its body: the id and a `u64` length.
const FRAME_HEADER: usize = ObjectId::LEN + 8;
/// Fetch requests name at most this many objects.
const FETCH_BATCH: usize = 4096;

/// A point in the daemon's journal for the working copy at `root`, taken now,
/// or `None` when no daemon is in the path or it cannot watch `root`. Callers
/// take it before reading or writing any file.
fn watch_if_through_daemon(
    client: &ServerClient,
    root: &std::path::Path,
) -> Option<graftwood_core::Token> {
    if !client.is_through_daemon() {
        return None;
    }
    let canonical = crate::workcopy::canonical(root).ok()?;
    client.watch(&canonical).ok()
}

/// Uploads blobs in batches of at most [`UPLOAD_BATCH_BYTES`].
pub(crate) fn upload(client: &ServerClient, blobs: &[(ObjectId, Vec<u8>)]) -> Result<usize> {
    upload_in_batches(client, blobs, UPLOAD_BATCH_BYTES)
}

/// Uploads blobs, starting a new request whenever the next blob would push
/// the current one past `batch_bytes`. Returns the number of requests sent.
fn upload_in_batches(
    client: &ServerClient,
    blobs: &[(ObjectId, Vec<u8>)],
    batch_bytes: usize,
) -> Result<usize> {
    let mut requests = 0;
    let mut frames = FrameWriter::new();
    for (id, bytes) in blobs {
        let frame = FRAME_HEADER + bytes.len();
        if !frames.is_empty() && frames.len() + frame > batch_bytes {
            requests += 1;
            client.upload_blobs(&std::mem::take(&mut frames).finish())?;
        }
        frames.push(*id, bytes);
    }
    if !frames.is_empty() {
        requests += 1;
        client.upload_blobs(&frames.finish())?;
    }
    Ok(requests)
}

#[cfg(test)]
mod test;
