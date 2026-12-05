//! Binding the daemon's Unix socket so that only its user can reach it.
//!
//! A daemon serves the same objects and repository operations as the server,
//! so anyone who can connect can read and write as the daemon's user. The
//! socket is therefore created mode `0600`, in a directory that group and
//! others cannot enter: a directory that does not exist is made `0700`, and
//! one that does exist with wider permissions is refused. A socket file left
//! behind by a daemon that died is replaced; one that something is still
//! listening on is not.

use std::fs;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;

use tokio::net::UnixListener;

use crate::{Error, Result};

/// The permission bits that let group or others into a directory or onto a
/// socket.
const OTHERS: u32 = 0o077;

/// Listens on `path`, creating or checking its directory first.
///
/// # Errors
///
/// Returns [`Error::Directory`] when the directory cannot be created or read,
/// [`Error::InsecureDirectory`] when others can enter it,
/// [`Error::AlreadyRunning`] when a live daemon holds the socket, and
/// [`Error::Bind`] when the socket cannot be bound or made private.
pub(crate) fn listen(path: &Path) -> Result<UnixListener> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    prepare_directory(directory)?;
    clear_stale(path)?;
    let bind_error = |source| Error::Bind {
        path: path.to_path_buf(),
        source,
    };
    let listener = UnixListener::bind(path).map_err(bind_error)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(bind_error)?;
    Ok(listener)
}

/// Makes the directory if it is missing, as `0700`, and refuses one that
/// others can enter.
fn prepare_directory(directory: &Path) -> Result<()> {
    let error = |source| Error::Directory {
        path: directory.to_path_buf(),
        source,
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(error)?;
    let mode = fs::metadata(directory).map_err(error)?.mode();
    if mode & OTHERS != 0 {
        return Err(Error::InsecureDirectory {
            path: directory.to_path_buf(),
        });
    }
    Ok(())
}

/// Removes a socket file nothing is listening on, and refuses one that
/// something is. Anything that is not a socket is left for the bind to
/// refuse.
fn clear_stale(path: &Path) -> Result<()> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !meta.file_type().is_socket() {
        return Ok(());
    }
    if UnixStream::connect(path).is_ok() {
        return Err(Error::AlreadyRunning {
            path: path.to_path_buf(),
        });
    }
    fs::remove_file(path).map_err(|source| Error::Bind {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod test;
