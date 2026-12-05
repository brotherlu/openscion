//! Looking at a working copy, with the daemon's help when it has any.
//!
//! [`observe`] answers "what changed?" for `status`, `commit`, and `update`.
//! If a daemon is in the path and the state holds a token it vouches for, only
//! the paths its journal names are examined; otherwise, and always when it says
//! to, the whole tree is scanned. The answer is the same either way, which is
//! the point: the journal can make a command faster and never wrong.
//!
//! The same call registers the working copy with the daemon and returns a
//! token taken *before* anything was read. A command that leaves the state
//! matching the disk stores that token ([`remember`]); events during the
//! command come after it, and are seen by the next one. Taking the token after
//! would lose them.

use std::fmt;
use std::path::Path;

use graftwood_core::{ChangesResponse, Token};

use crate::workcopy::{self, Changes, State};
use crate::{Result, ServerClient};

/// How an answer was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Basis {
    /// The whole tree was scanned, for this reason.
    Scan(String),
    /// Only what the daemon's journal named was examined.
    Journal {
        /// How many paths it named.
        paths: usize,
        /// How many directories it named.
        dirs: usize,
    },
}

impl fmt::Display for Basis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scan(reason) => write!(f, "scanned the whole tree: {reason}"),
            Self::Journal { paths, dirs } => write!(
                f,
                "used the daemon's journal: {paths} paths and {dirs} directories named"
            ),
        }
    }
}

/// What looking at a working copy found.
#[derive(Debug)]
pub(crate) struct Observed {
    /// What differs from the state.
    pub(crate) changes: Changes,
    /// How it was found.
    pub(crate) basis: Basis,
    /// A point in the daemon's journal taken before anything was read, when a
    /// daemon is watching the working copy.
    pub(crate) started: Option<Token>,
}

/// Finds what changed under `root` since `state`, and brings `state` in line
/// with the disk, as [`workcopy::changes`] does.
///
/// # Errors
///
/// Returns [`crate::Error::Io`] when the tree cannot be read. A daemon that
/// fails or cannot vouch for its list is not an error: the tree is scanned.
pub(crate) fn observe(client: &ServerClient, root: &Path, state: &mut State) -> Result<Observed> {
    if !client.is_through_daemon() {
        return scanned(root, state, None, "no daemon");
    }
    let canonical = workcopy::canonical(root)?;
    let started = match client.watch(&canonical) {
        Ok(token) => token,
        Err(error) => {
            let reason = format!("the daemon could not watch it ({error})");
            return scanned(root, state, None, &reason);
        }
    };
    let Some(since) = state.token.clone() else {
        return scanned(root, state, Some(started), "no token stored yet");
    };
    // The daemon's answer costs a fixed wait on some platforms, which a walk of
    // a small tree beats. The token is still taken and stored, so the working
    // copy uses the journal as soon as it grows past the floor.
    let floor = client.journal_floor();
    if state.files.len() < floor {
        let reason = format!(
            "fewer than {floor} tracked files, where a scan is faster than asking the journal"
        );
        return scanned(root, state, Some(started), &reason);
    }
    match client.changes(&canonical, &since) {
        Ok(ChangesResponse::Changed { paths, dirs, .. }) => {
            let changes = workcopy::changes_guided(root, state, &paths, &dirs)?;
            Ok(Observed {
                changes,
                basis: Basis::Journal {
                    paths: paths.len(),
                    dirs: dirs.len(),
                },
                started: Some(started),
            })
        }
        // The daemon asks for a scan, and says why. An answer this client does
        // not know is treated the same way, with nothing to say about it.
        Ok(other) => {
            let reason = format!("the daemon asked for it ({})", why(&other));
            scanned(root, state, Some(started), &reason)
        }
        Err(error) => {
            let reason = format!("the daemon could not say what changed ({error})");
            scanned(root, state, Some(started), &reason)
        }
    }
}

/// Scans the whole tree.
fn scanned(
    root: &Path,
    state: &mut State,
    started: Option<Token>,
    reason: &str,
) -> Result<Observed> {
    Ok(Observed {
        changes: workcopy::changes(root, state)?,
        basis: Basis::Scan(reason.to_owned()),
        started,
    })
}

/// Stores `started` as the state's token, if there is one. Call it only when
/// the state matches the disk: every path the journal does not name after
/// `started` must be unchanged from the state.
pub(crate) fn remember(state: &mut State, started: Option<Token>) {
    if let Some(token) = started {
        state.token = Some(token);
    }
}

/// The reason a daemon's answer gives for asking for a scan: its wire name, or
/// nothing for an answer that gives none.
fn why(answer: &ChangesResponse) -> String {
    serde_json::to_value(answer)
        .ok()
        .and_then(|value| value.get("rescan")?.as_str().map(str::to_owned))
        .unwrap_or_default()
}

#[cfg(test)]
mod test;
