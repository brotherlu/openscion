//! Reading git trees and finding what changed between two of them.
//!
//! [`parse`] turns a tree object into entries. [`diff`] compares two trees by
//! walking them together and descending only into directories whose ids
//! differ, so a commit that touches one file reads a handful of trees however
//! large the repository is. Both are pure: the trees come from a callback, so
//! tests need no repository.
//!
//! A directory replaced by a file, or a file by a directory, is a `Delete` of
//! everything that was there and an `Upsert` of what replaces it, as the data
//! model's validity rules require.

mod types;

use std::collections::HashMap;
use std::rc::Rc;

use graftwood_core::RepoPath;

pub(crate) use types::{Diff, Entry, Mode, Reason, Skip, TreeEntry};

use crate::{Error, Result};

/// Parses the tree object `id` whose entries hold ids `width` bytes wide.
///
/// # Errors
///
/// Returns [`Error::BadGitObject`] when an entry is truncated or its mode is
/// not octal.
pub(crate) fn parse(id: &str, bytes: &[u8], width: usize) -> Result<Vec<TreeEntry>> {
    let bad = |message: &str| Error::BadGitObject {
        id: id.to_owned(),
        message: message.to_owned(),
    };
    let mut entries = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|&byte| byte == b' ')
            .ok_or_else(|| bad("tree entry has no mode"))?;
        let bits = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|mode| u32::from_str_radix(mode, 8).ok())
            .ok_or_else(|| bad("tree entry mode is not octal"))?;
        rest = &rest[space + 1..];
        let nul = rest
            .iter()
            .position(|&byte| byte == 0)
            .ok_or_else(|| bad("tree entry has no name"))?;
        let name = rest[..nul].to_vec();
        rest = &rest[nul + 1..];
        let raw = rest
            .get(..width)
            .ok_or_else(|| bad("tree entry id is truncated"))?;
        rest = &rest[width..];
        entries.push(TreeEntry {
            mode: Mode::from_bits(bits),
            bits,
            name,
            id: hex(raw),
        });
    }
    Ok(entries)
}

/// Lower-case hex of `bytes`.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    out
}

/// What the importer reads trees through.
pub(crate) type Load<'a> = dyn FnMut(&str) -> Result<Rc<Vec<TreeEntry>>> + 'a;

/// Compares tree `old` (`None` for the empty tree) with tree `new`.
///
/// # Errors
///
/// Returns whatever `load` returns when a tree cannot be read.
pub(crate) fn diff(old: Option<&str>, new: &str, load: &mut Load<'_>) -> Result<Diff> {
    let mut out = Diff::default();
    let old = match old {
        Some(id) => load(id)?,
        None => Rc::new(Vec::new()),
    };
    let new = load(new)?;
    walk(&old, &new, b"", load, &mut out)?;
    out.entries.sort_by(|a, b| a.path().cmp(b.path()));
    Ok(out)
}

/// A listing by entry name.
fn by_name(entries: &[TreeEntry]) -> HashMap<&[u8], &TreeEntry> {
    entries
        .iter()
        .map(|entry| (entry.name.as_slice(), entry))
        .collect()
}

/// Compares two listings of the directory at `prefix`.
fn walk(
    old: &[TreeEntry],
    new: &[TreeEntry],
    prefix: &[u8],
    load: &mut Load<'_>,
    out: &mut Diff,
) -> Result<()> {
    let (old, new) = (by_name(old), by_name(new));
    // Directories are large and a commit changes few names, so find the ones
    // that differ first and only then put them in order.
    let mut changed: Vec<&[u8]> = new
        .iter()
        .filter(|(name, now)| {
            old.get(*name)
                .is_none_or(|was| was.id != now.id || was.bits != now.bits)
        })
        .map(|(name, _)| *name)
        .collect();
    changed.extend(old.keys().filter(|name| !new.contains_key(*name)));
    changed.sort_unstable();
    for name in changed {
        let path = join(prefix, name);
        match (old.get(name), new.get(name)) {
            (Some(was), Some(now)) if was.mode == Mode::Tree && now.mode == Mode::Tree => {
                // A directory nobody could import has nothing to compare.
                if repo_path(&path).is_some() {
                    let (was, now) = (load(&was.id)?, load(&now.id)?);
                    walk(&was, &now, &path, load, out)?;
                }
            }
            (was, now) => {
                // A file that is still a file at this path is replaced by its
                // upsert alone: a path may be changed only once.
                let stays_a_file =
                    now.is_some_and(|now| now.mode.kind().is_some()) && repo_path(&path).is_some();
                if let Some(was) = was.filter(|was| !(stays_a_file && was.mode.kind().is_some())) {
                    remove(was, &path, load, out)?;
                }
                if let Some(now) = now {
                    add(now, &path, load, out)?;
                }
            }
        }
    }
    Ok(())
}

/// Emits a `Delete` for `entry` and everything under it. What was never
/// importable (a submodule, an invalid path) is not there to delete.
fn remove(entry: &TreeEntry, path: &[u8], load: &mut Load<'_>, out: &mut Diff) -> Result<()> {
    let Some(valid) = repo_path(path) else {
        return Ok(());
    };
    match entry.mode {
        Mode::Submodule => {}
        Mode::Tree => {
            for child in load(&entry.id)?.iter() {
                remove(child, &join(path, &child.name), load, out)?;
            }
        }
        Mode::Symlink | Mode::Executable | Mode::File => {
            out.entries.push(Entry::Delete { path: valid });
        }
    }
    Ok(())
}

/// Emits an `Upsert` for `entry` and everything under it, or records why it is
/// left out. A directory with an invalid name is one skip, not one per file.
fn add(entry: &TreeEntry, path: &[u8], load: &mut Load<'_>, out: &mut Diff) -> Result<()> {
    let Some(valid) = repo_path(path) else {
        out.skips.push(Skip {
            path: String::from_utf8_lossy(path).into_owned(),
            reason: Reason::InvalidPath,
        });
        return Ok(());
    };
    match (entry.mode, entry.mode.kind()) {
        (_, Some(kind)) => out.entries.push(Entry::Upsert {
            path: valid,
            kind,
            blob: entry.id.clone(),
        }),
        (Mode::Tree, None) => {
            for child in load(&entry.id)?.iter() {
                add(child, &join(path, &child.name), load, out)?;
            }
        }
        (_, None) => out.skips.push(Skip {
            path: valid.as_str().to_owned(),
            reason: Reason::Submodule,
        }),
    }
    Ok(())
}

/// `prefix/name` as bytes.
fn join(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    if prefix.is_empty() {
        name.to_vec()
    } else {
        [prefix, b"/", name].concat()
    }
}

/// The path as a `RepoPath`, when it is UTF-8 and valid.
fn repo_path(path: &[u8]) -> Option<RepoPath> {
    RepoPath::new(std::str::from_utf8(path).ok()?).ok()
}

#[cfg(test)]
mod test;
