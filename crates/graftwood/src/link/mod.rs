//! Finding the node daemon, and deciding whether to use it.
//!
//! A [`Link`] says where `gw` looks for a daemon: a socket path, or nowhere.
//! [`Link::client`] turns a server address into a [`ServerClient`] by asking
//! whatever is on the socket which server it forwards to:
//!
//! | What it finds | What it does |
//! | --- | --- |
//! | no socket, or the connection is refused | talks to the server directly |
//! | something that is not a daemon | talks to the server directly |
//! | a daemon whose upstream is not this server | talks to the server directly |
//! | a daemon whose upstream is this server | sends every request through it |
//!
//! Going direct is for a machine with no daemon for this server. A daemon that
//! is there but busy answers `Unavailable`, and the client it hands back asks
//! it again with backoff and never goes around it.
//!
//! The search order is the spec's (`docs/specs/graftwood-client-daemon.md`):
//! `--daemon PATH`, then `GRAFTWOOD_DAEMON`, then the default socket path;
//! `--no-daemon`, or `off` in place of a path, skips the search.

mod unix;

use std::path::{Path, PathBuf};

use crate::client::Backoff;
use crate::{ServerClient, check_socket_directory, default_socket_path};

/// An agent that reaches its server through the socket at `path`.
pub(crate) fn unix_agent(path: PathBuf) -> ureq::Agent {
    unix::agent(path)
}

/// Where to look for a daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    socket: Option<PathBuf>,
    backoff: Backoff,
    journal_floor: usize,
}

/// The fewest tracked files for which asking the daemon's journal is worth it,
/// when nothing says otherwise.
///
/// Before it answers, the daemon waits for the platform's watcher to report a
/// sentinel file. On macOS, `FSEvents` takes about 11 ms to do that, and walking a
/// tree costs about 1 ms per thousand files, so below roughly 8,000 files
/// (measured with the real binaries) the walk is faster (`benchmarks/README.md`). inotify on Linux is quick enough
/// that the journal wins at every size measured, so there the floor is zero.
#[must_use]
pub(crate) const fn default_journal_floor() -> usize {
    if cfg!(target_os = "macos") { 8_000 } else { 0 }
}

impl Link {
    /// A link that never uses a daemon.
    #[must_use]
    pub fn direct() -> Self {
        Self {
            socket: None,
            backoff: Backoff::DEFAULT,
            journal_floor: default_journal_floor(),
        }
    }

    /// A link that looks for a daemon on `socket`.
    #[must_use]
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: Some(socket.into()),
            backoff: Backoff::DEFAULT,
            journal_floor: default_journal_floor(),
        }
    }

    /// The same link, with working copies of fewer than `files` tracked files
    /// scanned instead of looked up in the daemon's journal. `None` keeps the
    /// platform default; `Some(0)` always uses the journal.
    #[must_use]
    pub fn with_journal_floor(mut self, files: Option<usize>) -> Self {
        if let Some(files) = files {
            self.journal_floor = files;
        }
        self
    }

    /// The same link, retrying a busy daemon `attempts` times in all, waiting
    /// `first_delay` before the second and doubling it after that.
    #[cfg(test)]
    pub(crate) fn with_backoff(mut self, attempts: u32, first_delay: std::time::Duration) -> Self {
        self.backoff = Backoff {
            attempts,
            first_delay,
        };
        self
    }

    /// The link `gw` uses: `daemon` is `--daemon` or `GRAFTWOOD_DAEMON`, if
    /// either was given, and `disabled` is `--no-daemon`. A `daemon` of `off`
    /// or an empty string means no daemon, and none given means the default
    /// socket path.
    ///
    /// A socket is used only when its directory passes
    /// [`check_socket_directory`]: one that does not, or does not exist, means
    /// no daemon. Anyone can create `/tmp/graftwood-<uid>`, and a daemon there
    /// would see and answer everything `gw` does.
    #[must_use]
    pub fn find(daemon: Option<&str>, disabled: bool) -> Self {
        if disabled {
            return Self::direct();
        }
        match daemon {
            Some("off") => Self::direct(),
            Some(path) if !path.is_empty() => Self::trusted(PathBuf::from(path)),
            _ => default_socket_path().map_or_else(Self::direct, Self::trusted),
        }
    }

    /// A link to the socket at `path` if its directory may hold one, and no
    /// daemon otherwise.
    fn trusted(path: PathBuf) -> Self {
        let dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if check_socket_directory(dir).is_ok() {
            Self::at(path)
        } else {
            Self::direct()
        }
    }

    /// A client for the server at `server`: through the daemon on this link's
    /// socket when there is one forwarding to that server, directly otherwise.
    #[must_use]
    pub fn client(&self, server: &str) -> ServerClient {
        let Some(socket) = &self.socket else {
            return ServerClient::new(server);
        };
        let through = ServerClient::through(server, socket, self.backoff, self.journal_floor);
        match through.daemon_info() {
            Ok(info) if same_server(&info.upstream, server) => through,
            _ => ServerClient::new(server),
        }
    }
}

/// Whether two server URLs name the same server: the same scheme, host, and
/// port, ignoring case, a default port, and trailing slashes.
fn same_server(a: &str, b: &str) -> bool {
    matches!((normalize(a), normalize(b)), (Some(a), Some(b)) if a == b)
}

/// `scheme://host:port` in lower case, with the scheme's default port filled
/// in, or `None` for something that is not an http or https URL.
fn normalize(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(']') || host.starts_with('[') => {
            (host, port.parse::<u16>().ok()?)
        }
        _ => (authority, default),
    };
    (!host.is_empty()).then(|| format!("{scheme}://{}:{port}", host.to_ascii_lowercase()))
}

#[cfg(test)]
mod test;
