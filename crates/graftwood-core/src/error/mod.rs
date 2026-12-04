//! Crate-wide error and result types.
//!
//! Every fallible public function in this crate returns [`Result`], and every
//! failure mode is a distinct [`Error`] variant. Add a variant rather than
//! encoding new context into an existing message: callers match on variants,
//! and message text is not a stable API.
//!
//! Variants carry the data a caller needs to react, keep their `#[error]`
//! message lowercase and free of trailing punctuation, and are documented so
//! the rendered rustdoc explains when each one occurs. [`Error::code`] gives
//! the stable name a server puts on the wire.

use graftwood_proto::{ObjectId, PathError, RepoPath};

/// Errors returned by this crate.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A path or ref name breaks the path rules.
    #[error(transparent)]
    InvalidPath(#[from] PathError),
    /// A changeset breaks one of the validity rules.
    #[error("invalid change at {path:?}: {rule}")]
    InvalidChange {
        /// The offending path, or empty when the rule is about the whole
        /// changeset.
        path: String,
        /// The rule it breaks.
        rule: &'static str,
    },
    /// No object or changeset has this id.
    #[error("object {0} not found")]
    NotFound(ObjectId),
    /// No ref has this name.
    #[error("ref {0:?} not found")]
    NoSuchRef(String),
    /// A ref did not hold the value a compare-and-swap expected.
    #[error("ref {name:?} conflict: it points at {}", display_target(*.current))]
    RefConflict {
        /// The ref's name.
        name: String,
        /// What it actually points at, or `None` if it does not exist.
        current: Option<ObjectId>,
    },
    /// Uploaded bytes do not hash to the id they were sent with.
    #[error("object {expected} hashes to {actual}")]
    CorruptObject {
        /// The id the bytes were sent with.
        expected: ObjectId,
        /// The id they actually hash to.
        actual: ObjectId,
    },
    /// Bytes are not a valid encoding of what they claim to be.
    #[error("malformed {what}: {reason}")]
    Malformed {
        /// What was being decoded, such as `tree` or `frame`.
        what: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A changeset's snapshot has nothing of the requested kind at a path:
    /// the path is absent, passes through a file, or names a file where a
    /// directory is wanted or the reverse.
    #[error("path {:?} not found in changeset {changeset}", path.as_str())]
    NoSuchPath {
        /// The changeset whose snapshot was read.
        changeset: ObjectId,
        /// The path that was looked up.
        path: RepoPath,
    },
    /// A requested page size is zero or above the operation's maximum.
    #[error("limit exceeded: at most {limit}")]
    LimitExceeded {
        /// The largest value the request may ask for.
        limit: u64,
    },
    /// `Log`'s `until` is not on `from`'s first-parent line, so the walk
    /// would never reach it.
    #[error("{until} is not on the first-parent line being walked")]
    NotOnFirstParentLine {
        /// The changeset the walk was asked to stop at.
        until: ObjectId,
    },
    /// A store failed to read or write: an I/O error, a full disk, a database
    /// error, or a caller that broke a store's rules. Whether a write that
    /// failed reached the store may be unknown.
    #[error("storage failed during {operation}: {message}")]
    Storage {
        /// What was being done, such as `append` or `put_all`.
        operation: &'static str,
        /// What went wrong.
        message: String,
    },
    /// Opening a store found it inconsistent: a gap in the log, a changeset
    /// that does not hash to its id, a missing parent, a missing root tree, or
    /// a ref to an unknown changeset.
    #[error("corrupt store: {reason}")]
    CorruptStore {
        /// What is wrong, naming the record or ref.
        reason: String,
    },
    /// A rebase, revert, or land found paths whose changes cannot be replayed
    /// onto the target. Every conflicting path is listed, in path order, and
    /// nothing was created.
    #[error("{}", display_conflict(.paths))]
    MergeConflict {
        /// The conflicting paths, in path order.
        paths: Vec<RepoPath>,
    },
}

fn display_conflict(paths: &[RepoPath]) -> String {
    let names: Vec<_> = paths.iter().map(RepoPath::as_str).collect();
    let verb = if paths.len() == 1 {
        "path conflicts"
    } else {
        "paths conflict"
    };
    format!("{} {verb}: {}", paths.len(), names.join(", "))
}

fn display_target(current: Option<ObjectId>) -> String {
    current.map_or_else(|| "nothing".to_owned(), |id| id.to_string())
}

impl Error {
    /// The variant's stable name, used as the `code` in an error body.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidPath(_) => "InvalidPath",
            Self::InvalidChange { .. } => "InvalidChange",
            Self::NotFound(_) | Self::NoSuchRef(_) | Self::NoSuchPath { .. } => "NotFound",
            Self::RefConflict { .. } => "RefConflict",
            Self::CorruptObject { .. } => "CorruptObject",
            Self::Malformed { .. } => "Malformed",
            Self::LimitExceeded { .. } => "LimitExceeded",
            Self::NotOnFirstParentLine { .. } => "NotOnFirstParentLine",
            Self::MergeConflict { .. } => "MergeConflict",
            Self::Storage { .. } => "StorageError",
            Self::CorruptStore { .. } => "CorruptStore",
        }
    }
}

/// The crate's standard result type.
///
/// Use this alias in public signatures instead of spelling out
/// `std::result::Result<T, Error>`.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod test;
