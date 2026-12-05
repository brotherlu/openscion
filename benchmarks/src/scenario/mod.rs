//! The operations the harness times.
//!
//! Each scenario names one thing a developer or CI job waits for. Setup that
//! the scenario does not measure — writing the fixture, creating the history
//! it starts from — happens before the clock starts.

use std::fmt;

/// One timed operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scenario {
    /// Record a whole working tree as the first commit or changeset.
    Import,
    /// Change one file in an imported tree and record that change.
    CommitOneFile,
    /// Produce a complete local copy of an imported repository.
    FullClone,
    /// Produce a local copy of one top-level directory of an imported
    /// repository — the agent case, where a job needs a slice of the tree.
    SparseClone,
    /// Several writers, each with a sparse working copy of its own directory,
    /// commit at the same moment against one ref.
    ConcurrentCommits,
    /// Ask what changed in an imported tree where one file was edited.
    Status,
    /// [`Scenario::Status`] with a node daemon watching the working copy, so
    /// the answer comes from its journal instead of a walk of the tree.
    StatusWatched,
    /// [`Scenario::CommitOneFile`] with a node daemon watching the working
    /// copy.
    CommitOneFileWatched,
    /// Bring a git repository's history in. The fixture's file count is the
    /// number of commits: commit `k` adds file `k` and rewrites file `k / 2`,
    /// so every commit changes two files. Git's side of the comparison is
    /// `git fast-export`, which reads the same history out.
    GitImport,
}

impl Scenario {
    /// Every scenario, in report order.
    pub const ALL: [Self; 9] = [
        Self::Import,
        Self::CommitOneFile,
        Self::FullClone,
        Self::SparseClone,
        Self::ConcurrentCommits,
        Self::Status,
        Self::StatusWatched,
        Self::CommitOneFileWatched,
        Self::GitImport,
    ];

    /// The scenario's name in reports and on the command line.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::CommitOneFile => "commit-one-file",
            Self::FullClone => "full-clone",
            Self::SparseClone => "sparse-clone",
            Self::ConcurrentCommits => "concurrent-commits",
            Self::Status => "status",
            Self::StatusWatched => "status-watched",
            Self::CommitOneFileWatched => "commit-one-file-watched",
            Self::GitImport => "git-import",
        }
    }
}

impl fmt::Display for Scenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod test;
