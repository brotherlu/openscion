//! Where the node daemon's socket lives by default.
//!
//! The daemon and `gw` must agree on one location without being told, so both
//! compute it here: `$XDG_RUNTIME_DIR/graftwood/daemon.sock` when that
//! variable names a directory, and `/tmp/graftwood-<uid>/daemon.sock`
//! otherwise. `docs/specs/graftwood-client-daemon.md` has the full search
//! order, of which this is the last two steps.
//!
//! Whoever answers on the socket sees every request and every object, and
//! chooses every tree `gw` writes, so a socket is only trusted where nobody
//! else could have put it: [`check_socket_directory`] says whether its
//! directory is one. `/tmp` is shared by every user, and anyone may create
//! `/tmp/graftwood-<uid>` before the user's own daemon does.

use std::fmt;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The file name of the daemon's socket.
const SOCKET: &str = "daemon.sock";

/// The default socket path, or `None` when it cannot be worked out: no
/// `XDG_RUNTIME_DIR`, and the user's id cannot be read.
///
/// # Examples
///
/// ```
/// # use graftwood::default_socket_path;
/// if let Some(path) = default_socket_path() {
///     assert!(path.ends_with("daemon.sock"));
/// }
/// ```
#[must_use]
pub fn default_socket_path() -> Option<PathBuf> {
    let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
    socket_path(runtime.as_deref(), current_uid)
}

/// The path for the given runtime directory, asking `uid` for the user's id
/// only when it is needed.
fn socket_path(runtime: Option<&str>, uid: impl FnOnce() -> Option<String>) -> Option<PathBuf> {
    if let Some(dir) = runtime.filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir).join("graftwood").join(SOCKET));
    }
    let uid = uid()?;
    Some(PathBuf::from(format!("/tmp/graftwood-{uid}")).join(SOCKET))
}

/// Why a directory may not hold the daemon's socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Untrusted {
    /// It does not exist, or cannot be inspected.
    Missing,
    /// It is a symlink, which could be pointed somewhere else.
    Symlink,
    /// It is not a directory.
    NotADirectory,
    /// It belongs to another user, who could put any socket in it.
    OtherOwner,
    /// Users other than its owner can enter it.
    OpenToOthers,
    /// The current user's id cannot be worked out, so its owner cannot be
    /// checked.
    UnknownUser,
}

impl fmt::Display for Untrusted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "it does not exist or cannot be read",
            Self::Symlink => "it is a symlink",
            Self::NotADirectory => "it is not a directory",
            Self::OtherOwner => "it belongs to another user",
            Self::OpenToOthers => "other users can enter it",
            Self::UnknownUser => "the current user id cannot be worked out",
        })
    }
}

/// Checks that `dir` may hold the daemon's socket: a real directory, not a
/// symlink, that belongs to the current user and that nobody else can enter.
/// Nobody else can then create, replace, or remove what is in it, so a socket
/// found there was put there by the user.
///
/// # Errors
///
/// Returns the first [`Untrusted`] reason that applies.
///
/// # Examples
///
/// ```
/// # use graftwood::{Untrusted, check_socket_directory};
/// let missing = std::env::temp_dir().join("graftwood-doc-no-such-directory");
/// assert_eq!(check_socket_directory(&missing), Err(Untrusted::Missing));
/// ```
pub fn check_socket_directory(dir: &Path) -> Result<(), Untrusted> {
    check_directory(dir, user_id())
}

/// [`check_socket_directory`] for the user `uid`.
fn check_directory(dir: &Path, uid: Option<u32>) -> Result<(), Untrusted> {
    let meta = fs::symlink_metadata(dir).map_err(|_| Untrusted::Missing)?;
    if meta.file_type().is_symlink() {
        return Err(Untrusted::Symlink);
    }
    if !meta.is_dir() {
        return Err(Untrusted::NotADirectory);
    }
    if meta.uid() != uid.ok_or(Untrusted::UnknownUser)? {
        return Err(Untrusted::OtherOwner);
    }
    if meta.mode() & 0o077 != 0 {
        return Err(Untrusted::OpenToOthers);
    }
    Ok(())
}

/// The process's effective user id. On Linux `/proc/self` belongs to it,
/// which costs no process; elsewhere it comes from `id -u`.
fn user_id() -> Option<u32> {
    if let Ok(meta) = fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    current_uid()?.parse().ok()
}

/// The user's numeric id, from `id -u`: the standard library cannot read it,
/// and the workspace forbids `unsafe`. Asked once per process: finding the
/// default socket and checking its directory both need it.
fn current_uid() -> Option<String> {
    static UID: OnceLock<Option<String>> = OnceLock::new();
    UID.get_or_init(ask_id).clone()
}

fn ask_id() -> Option<String> {
    let output = Command::new("id").arg("-u").output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let uid = text.trim();
    (output.status.success() && !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
        .then(|| uid.to_owned())
}

#[cfg(test)]
mod test;
