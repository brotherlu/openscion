//! Parsing a commit object as `git cat-file` returns it.
//!
//! A commit is header lines, a blank line, and the message. Headers that
//! continue on following lines (a signature, a merge tag) start those lines
//! with a space and are skipped: the importer reports signatures as not
//! representable instead of carrying them. Text that is not UTF-8 is decoded
//! with replacement characters and the commit is marked
//! [`GitCommit::lossy`], so the importer can say so.

mod types;

pub(crate) use types::{GitCommit, Ident};

use crate::{Error, Result};

/// Parses the commit whose hex id is `id` from its raw object bytes.
///
/// # Errors
///
/// Returns [`Error::BadGitObject`] when a required header (`tree`, `author`,
/// `committer`) is missing, or an id is not hex of a valid width.
pub(crate) fn parse(id: &str, bytes: &[u8]) -> Result<GitCommit> {
    let (head, message) = split(bytes);
    let mut lossy = false;
    let mut text = |bytes: &[u8]| {
        std::str::from_utf8(bytes).map_or_else(
            |_| {
                lossy = true;
                String::from_utf8_lossy(bytes).into_owned()
            },
            str::to_owned,
        )
    };
    let (mut tree, mut author, mut committer, mut encoding) = (None, None, None, None);
    let mut parents = Vec::new();
    for line in head.split(|&byte| byte == b'\n') {
        if line.first() == Some(&b' ') || line.is_empty() {
            continue;
        }
        let (key, value) = match line.iter().position(|&byte| byte == b' ') {
            Some(at) => (&line[..at], &line[at + 1..]),
            None => (line, &line[line.len()..]),
        };
        match key {
            b"tree" => tree = Some(hex(id, "tree", value)?),
            b"parent" => parents.push(hex(id, "parent", value)?),
            b"author" => author = Some(ident(&text(value))),
            b"committer" => committer = Some(ident(&text(value))),
            b"encoding" => encoding = Some(text(value)),
            _ => {}
        }
    }
    let message = text(message);
    let missing = |header: &str| Error::BadGitObject {
        id: id.to_owned(),
        message: format!("commit has no {header} header"),
    };
    Ok(GitCommit {
        tree: tree.ok_or_else(|| missing("tree"))?,
        parents,
        author: author.ok_or_else(|| missing("author"))?,
        committer: committer.ok_or_else(|| missing("committer"))?,
        encoding,
        message,
        lossy,
    })
}

/// Splits a commit at its first blank line into headers and message. A commit
/// with no blank line has no message.
fn split(bytes: &[u8]) -> (&[u8], &[u8]) {
    match bytes.windows(2).position(|pair| pair == b"\n\n") {
        Some(at) => (&bytes[..at], &bytes[at + 2..]),
        None => (bytes, &bytes[bytes.len()..]),
    }
}

/// A header value that must be a hex object id.
fn hex(id: &str, header: &str, value: &[u8]) -> Result<String> {
    let valid = matches!(value.len(), 40 | 64)
        && value
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte));
    if valid {
        Ok(String::from_utf8_lossy(value).into_owned())
    } else {
        Err(Error::BadGitObject {
            id: id.to_owned(),
            message: format!("{header} header is not an object id"),
        })
    }
}

/// Splits `Name <email> <seconds> <±hhmm>` into its name and email. A line
/// with no angle brackets keeps all of it as the name.
fn ident(raw: &str) -> Ident {
    let (name, email) = match (raw.find('<'), raw.rfind('>')) {
        (Some(open), Some(close)) if open < close => {
            (raw[..open].trim_end(), &raw[open + 1..close])
        }
        _ => (raw, ""),
    };
    Ident {
        raw: raw.to_owned(),
        name: name.to_owned(),
        email: email.to_owned(),
    }
}

#[cfg(test)]
mod test;
