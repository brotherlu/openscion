//! Where the node daemon's socket lives by default.
//!
//! The daemon and `gw` must agree on one location without being told, so both
//! compute it here: `$XDG_RUNTIME_DIR/graftwood/daemon.sock` when that
//! variable names a directory, and `/tmp/graftwood-<uid>/daemon.sock`
//! otherwise. `docs/specs/graftwood-client-daemon.md` has the full search
//! order, of which this is the last two steps.

use std::path::PathBuf;
use std::process::Command;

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

/// The user's numeric id, from `id -u`: the standard library cannot read it,
/// and the workspace forbids `unsafe`.
fn current_uid() -> Option<String> {
    let output = Command::new("id").arg("-u").output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let uid = text.trim();
    (output.status.success() && !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()))
        .then(|| uid.to_owned())
}

#[cfg(test)]
mod test;
