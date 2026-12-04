//! The error body type.

use serde::{Deserialize, Serialize};

use crate::RepoPath;

/// A machine-readable code and a human-readable message, plus the paths a
/// `MergeConflict` names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ErrorBody {
    /// The error variant, such as `RefConflict` or `NotFound`.
    pub code: String,
    /// What went wrong, for people.
    pub message: String,
    /// The conflicting paths, in path order, for a `MergeConflict`; empty, and
    /// absent from the JSON, for every other error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<RepoPath>,
}

impl ErrorBody {
    /// Builds an error body.
    #[must_use]
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            paths: Vec::new(),
        }
    }

    /// The same body, naming `paths`.
    #[must_use]
    pub fn with_paths(mut self, paths: Vec<RepoPath>) -> Self {
        self.paths = paths;
        self
    }
}
