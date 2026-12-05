//! `gw status`: list what a commit would record, without the server.

use std::path::Path;

use crate::Result;
use crate::workcopy;

/// What a commit would record for one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// An untracked file.
    Added,
    /// A tracked file whose kind or content changed.
    Modified,
    /// A tracked file that is gone.
    Deleted,
}

impl Mark {
    /// The letter `gw status` prints.
    pub(crate) fn letter(self) -> char {
        match self {
            Self::Added => 'A',
            Self::Modified => 'M',
            Self::Deleted => 'D',
        }
    }
}

/// The changes under the working copy at `root`, sorted by path. It reads the
/// disk and the state and nothing else: no server, and no write.
///
/// # Errors
///
/// Returns [`crate::Error::NotAWorkingCopy`] when `root` is not a working copy
/// and [`crate::Error::Io`] when the tree cannot be read.
pub(crate) fn status(root: &Path) -> Result<Vec<(Mark, String)>> {
    let mut state = workcopy::load(root)?;
    let found = workcopy::changes(root, &mut state)?;
    let mut marks: Vec<(Mark, String)> = found
        .found
        .into_iter()
        .map(|file| {
            let mark = if file.added {
                Mark::Added
            } else {
                Mark::Modified
            };
            (mark, file.path)
        })
        .chain(found.deleted.into_iter().map(|path| (Mark::Deleted, path)))
        .collect();
    marks.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(marks)
}
