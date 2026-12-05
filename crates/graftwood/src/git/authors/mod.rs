//! The `--author-map` file: turning git identities into the ones a team uses
//! elsewhere.
//!
//! The file has one rule per line, `old = new`, with blank lines and lines
//! starting with `#` ignored. `old` is either a whole identity,
//! `Name <email>`, matched exactly, or an email address alone, matched without
//! regard to case. A whole-identity rule beats an email rule, and an identity
//! no rule names is kept as git wrote it.
//!
//! ```text
//! # people who changed their address
//! Ada Author <ada@old.example> = Ada Author <ada@example.com>
//! ci@build.example = ci-bot
//! ```

use std::collections::HashMap;
use std::path::Path;

use crate::git::commit::Ident;
use crate::{Error, Result};

/// Rules for renaming identities.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AuthorMap {
    idents: HashMap<String, String>,
    emails: HashMap<String, String>,
}

impl AuthorMap {
    /// Parses the text of an author map.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadAuthorMap`] for a line with no `=`, an empty side,
    /// or a rule for something an earlier line already names.
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let mut map = Self::default();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |message: &str| Error::BadAuthorMap {
                line: index + 1,
                message: message.to_owned(),
            };
            let at = equals(line).ok_or_else(|| bad("expected `old = new`"))?;
            let (old, new) = (line[..at].trim(), line[at + 1..].trim());
            if old.is_empty() || new.is_empty() {
                return Err(bad("both sides of `=` must be given"));
            }
            let (rules, key) = if old.contains('<') {
                (&mut map.idents, old.to_owned())
            } else {
                (&mut map.emails, old.to_lowercase())
            };
            if rules.insert(key, new.to_owned()).is_some() {
                return Err(bad("this identity is already mapped"));
            }
        }
        Ok(map)
    }

    /// Reads and parses the author map at `path`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be read, and as
    /// [`AuthorMap::parse`].
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text)
    }

    /// The author a changeset gets for `ident`.
    pub(crate) fn author(&self, ident: &Ident) -> String {
        let shown = ident.display();
        self.idents
            .get(&shown)
            .or_else(|| self.emails.get(&ident.email.to_lowercase()))
            .cloned()
            .unwrap_or(shown)
    }
}

/// The position of the first `=` that is not inside `<...>`, since an email
/// may contain one.
fn equals(line: &str) -> Option<usize> {
    let mut inside = false;
    for (at, character) in line.char_indices() {
        match character {
            '<' => inside = true,
            '>' => inside = false,
            '=' if !inside => return Some(at),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod test;
