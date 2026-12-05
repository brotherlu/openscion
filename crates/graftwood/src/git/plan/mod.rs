//! Turning one git commit into the changeset that stands for it.
//!
//! [`plan`] takes a parsed commit and the file changes between its first
//! parent's tree and its own, and produces the author, message, `git.*`
//! provenance metadata, and `Change`s of a [`CreateChangeset`]. The caller
//! supplies each blob's Graftwood id through a callback, which is how the
//! importer learns which blobs it must read: only those of changes that
//! survive `--paths` and the skips.
//!
//! The provenance keys are the contract with export (phase 7):
//!
//! | Key | Value |
//! | --- | --- |
//! | `git.commit` | the commit's id, in hex |
//! | `git.author`, `git.committer` | the raw ident lines |
//! | `git.encoding` | the `encoding` header, when there is one |
//! | `git.merged-parents` | a merge's second and later parents, comma-separated |
//! | `git.skipped` | a count and list of what was left out, when anything was |

mod types;

use std::collections::BTreeMap;

use graftwood_core::{Change, MAX_CHANGES, ObjectId};

pub(crate) use types::{Options, Planned};

use crate::git::commit::GitCommit;
use crate::git::tree::{Diff, Entry, Reason, Skip};
use crate::{Error, Result};

/// The metadata key that holds a changeset's git commit id. Resuming an import
/// and exporting both look for it.
pub(crate) const COMMIT_KEY: &str = "git.commit";

/// How many skipped entries `git.skipped` lists before saying how many more.
const LISTED: usize = 10;

/// Plans commit `id`, whose changes against its first parent are `diff`.
/// `blob` returns a git blob's Graftwood id, or `None` for a blob the server
/// cannot take; it is called once for each file the changeset will carry.
///
/// # Errors
///
/// Returns [`Error::TooManyChanges`] when more files change than one
/// changeset holds, and whatever `blob` returns.
pub(crate) fn plan(
    id: &str,
    commit: &GitCommit,
    diff: Diff,
    options: &Options,
    blob: &mut dyn FnMut(&str) -> Result<Option<ObjectId>>,
) -> Result<Planned> {
    let wanted = |path: &str| within(options.prefix.as_deref(), path);
    let mut skips: Vec<Skip> = diff
        .skips
        .into_iter()
        .filter(|skip| wanted(&skip.path))
        .collect();
    let mut changes = Vec::new();
    for entry in diff
        .entries
        .into_iter()
        .filter(|e| wanted(e.path().as_str()))
    {
        match entry {
            Entry::Delete { path } => changes.push(Change::Delete { path }),
            Entry::Upsert {
                path,
                kind,
                blob: git,
            } => match blob(&git)? {
                Some(blob) => changes.push(Change::Upsert { path, kind, blob }),
                None => skips.push(Skip {
                    path: path.as_str().to_owned(),
                    reason: Reason::TooLarge,
                }),
            },
        }
    }
    if changes.len() > MAX_CHANGES {
        return Err(Error::TooManyChanges {
            commit: id.to_owned(),
            count: changes.len(),
            limit: MAX_CHANGES,
        });
    }
    if commit.lossy {
        skips.push(Skip {
            path: "commit message or identity".to_owned(),
            reason: Reason::NotUtf8,
        });
    }
    Ok(Planned {
        changes,
        author: options.authors.author(&commit.author),
        message: commit.message.clone(),
        metadata: metadata(id, commit, &skips),
        skips,
    })
}

/// Whether `path` is at or under `prefix`, or there is no prefix.
fn within(prefix: Option<&str>, path: &str) -> bool {
    let Some(prefix) = prefix.map(|prefix| prefix.trim_end_matches('/')) else {
        return true;
    };
    prefix.is_empty()
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The `git.*` keys of a commit.
fn metadata(id: &str, commit: &GitCommit, skips: &[Skip]) -> BTreeMap<String, String> {
    let mut keys = BTreeMap::new();
    keys.insert(COMMIT_KEY.to_owned(), id.to_owned());
    keys.insert("git.author".to_owned(), commit.author.raw.clone());
    keys.insert("git.committer".to_owned(), commit.committer.raw.clone());
    if let Some(encoding) = &commit.encoding {
        keys.insert("git.encoding".to_owned(), encoding.clone());
    }
    if commit.parents.len() > 1 {
        keys.insert(
            "git.merged-parents".to_owned(),
            commit.parents[1..].join(","),
        );
    }
    if !skips.is_empty() {
        keys.insert("git.skipped".to_owned(), describe(skips));
    }
    keys
}

/// `3 skipped: submodule a; invalid path b; ...`, listing the first few.
fn describe(skips: &[Skip]) -> String {
    let listed: Vec<String> = skips
        .iter()
        .take(LISTED)
        .map(|skip| format!("{}: {}", skip.reason.name(), skip.path))
        .collect();
    let more = if skips.len() > LISTED {
        format!("; and {} more", skips.len() - LISTED)
    } else {
        String::new()
    };
    format!("{} skipped: {}{more}", skips.len(), listed.join("; "))
}

#[cfg(test)]
mod test;
