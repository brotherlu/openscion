//! Snapshots of the node object store, so a new daemon can start warm.
//!
//! A cold daemon fetches every object its first clients need from the server.
//! A snapshot is a file of the objects an earlier daemon had been using, in the
//! segment store's frame format, so it carries its own hashes; `--boot-from`
//! loads one into an empty store before the daemon accepts a connection.
//! Getting the file to the machine (an object store, a CDN, a base image) is the
//! operator's job.
//!
//! **What is in it.** The store's *current* generation: the objects used lately.
//! (A snapshot taken just after a rotation holds little, since the new
//! generation starts empty.) It is read from the files without opening the
//! store, so it can be taken whether or not a daemon is running on it.
//!
//! **A snapshot is a cache filler and nothing more.** Every object in it is
//! checked against its id as it is loaded, and one that fails is skipped and
//! counted, not fatal. An object loaded from a snapshot is served like any other
//! and never stands in for the server on a write: `POST /v1/blobs` still reaches
//! it. A daemon whose store is not empty ignores `--boot-from`.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use graftwood_core::Error as EngineError;
use graftwood_store::{Exported, Imported};

use crate::generations::{Generations, export_current};
use crate::{Error, Result};

/// Writes a snapshot of the node store under `store` to `out`, through a
/// temporary file renamed into place, so a snapshot that is half written is
/// never at `out`.
///
/// # Errors
///
/// Returns [`Error::Snapshot`] when the store has nothing to read or the file
/// cannot be written.
pub fn write_snapshot(store: &Path, out: &Path) -> Result<Exported> {
    let snapshot_error = |source: EngineError| Error::Snapshot {
        path: out.to_path_buf(),
        source,
    };
    let io_error = |error: std::io::Error| {
        snapshot_error(EngineError::Storage {
            operation: "snapshot",
            message: error.to_string(),
        })
    };
    let partial: PathBuf = {
        let mut name = out.as_os_str().to_owned();
        name.push(".partial");
        name.into()
    };
    let file = File::create(&partial).map_err(io_error)?;
    let mut writer = BufWriter::new(file);
    let exported = export_current(store, &mut writer).map_err(|source| {
        let _ = fs::remove_file(&partial);
        snapshot_error(source)
    })?;
    writer.flush().map_err(io_error)?;
    fs::rename(&partial, out).map_err(io_error)?;
    Ok(exported)
}

/// Loads the snapshot at `path` into `store` if the store is empty.
///
/// Returns what was loaded, or `None` when the store already held something,
/// in which case the file is not even opened.
///
/// # Errors
///
/// Returns [`Error::Snapshot`] when the file cannot be opened or read. A
/// snapshot with damaged objects is not an error; the result counts them.
pub(crate) fn boot(store: &Generations, path: &Path) -> Result<Option<Imported>> {
    if !store.is_empty() {
        return Ok(None);
    }
    let mut file = File::open(path).map_err(|error| Error::Snapshot {
        path: path.to_path_buf(),
        source: EngineError::Storage {
            operation: "boot",
            message: error.to_string(),
        },
    })?;
    store
        .import(&mut file)
        .map(Some)
        .map_err(|source| Error::Snapshot {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(test)]
mod test;
