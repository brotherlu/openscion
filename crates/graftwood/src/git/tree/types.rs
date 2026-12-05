//! The values tree parsing and diffing work with.

use graftwood_core::{EntryKind, RepoPath};

/// What a git tree entry's mode says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// A directory: the entry's id is a tree.
    Tree,
    /// A submodule: the entry's id is a commit in another repository.
    Submodule,
    /// A symbolic link.
    Symlink,
    /// An executable file.
    Executable,
    /// Any other file, which git records as `100644`.
    File,
}

impl Mode {
    /// Reads git's octal mode. Anything that is not a directory, submodule, or
    /// symlink is a file, executable when the owner's execute bit is set.
    pub(crate) fn from_bits(bits: u32) -> Self {
        match bits & 0o170_000 {
            0o040_000 => Self::Tree,
            0o160_000 => Self::Submodule,
            0o120_000 => Self::Symlink,
            _ if bits & 0o100 != 0 => Self::Executable,
            _ => Self::File,
        }
    }

    /// The entry kind of a file in this mode, or `None` for a directory or a
    /// submodule.
    pub(crate) fn kind(self) -> Option<EntryKind> {
        match self {
            Self::Symlink => Some(EntryKind::Symlink),
            Self::Executable => Some(EntryKind::Executable),
            Self::File => Some(EntryKind::File),
            Self::Tree | Self::Submodule => None,
        }
    }
}

/// One line of a tree object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TreeEntry {
    /// The entry's mode.
    pub(crate) mode: Mode,
    /// The raw mode bits, kept so that a change of mode alone is seen.
    pub(crate) bits: u32,
    /// The entry's name: a single path component, as bytes.
    pub(crate) name: Vec<u8>,
    /// The id of the entry's object, in hex.
    pub(crate) id: String,
}

/// One change to a file between two trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    /// The file at `path` is new or different.
    Upsert {
        /// Where the file is.
        path: RepoPath,
        /// File, executable, or symlink.
        kind: EntryKind,
        /// The id of its git blob, in hex.
        blob: String,
    },
    /// The file at `path` is gone.
    Delete {
        /// Where the file was.
        path: RepoPath,
    },
}

impl Entry {
    /// The path the change touches.
    pub(crate) fn path(&self) -> &RepoPath {
        match self {
            Self::Upsert { path, .. } | Self::Delete { path } => path,
        }
    }
}

/// Why something in a tree is not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reason {
    /// A submodule has no representation.
    Submodule,
    /// The path is not a valid `RepoPath`: not UTF-8, an empty or oversized
    /// component, or a name the data model forbids.
    InvalidPath,
    /// A file larger than the server accepts in one request.
    TooLarge,
    /// A commit message, identity, or encoding name that is not UTF-8, which
    /// was kept with replacement characters.
    NotUtf8,
}

impl Reason {
    /// The name the summary and `git.skipped` use.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Submodule => "submodule",
            Self::InvalidPath => "invalid path",
            Self::TooLarge => "file too large",
            Self::NotUtf8 => "text not UTF-8",
        }
    }
}

/// An entry that was left out, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Skip {
    /// The path as far as it can be shown: non-UTF-8 bytes are replaced.
    pub(crate) path: String,
    /// Why it was left out.
    pub(crate) reason: Reason,
}

/// Everything that differs between two trees.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Diff {
    /// File changes, sorted by path, at most one per path.
    pub(crate) entries: Vec<Entry>,
    /// What was left out of them.
    pub(crate) skips: Vec<Skip>,
}
