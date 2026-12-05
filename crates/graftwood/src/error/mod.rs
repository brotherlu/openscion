//! Crate-wide error and result types for the client.

use std::path::PathBuf;

use graftwood_core::{ObjectId, PROTOCOL_VERSION, RepoPath};

/// Errors returned by `gw`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The server could not be reached, or answered with an error status and
    /// no error body.
    #[error("request to {url} failed: {message}")]
    Request {
        /// The URL that was requested.
        url: String,
        /// What went wrong, as reported by the HTTP client.
        message: String,
    },
    /// The server answered, but not with the payload the protocol defines.
    #[error("unexpected response from {url}: {message}")]
    Decode {
        /// The URL that was requested.
        url: String,
        /// Why the body could not be decoded.
        message: String,
    },
    /// The server speaks a protocol version this client cannot bind to.
    #[error(
        "server speaks protocol {}.{}, which this client ({}.{}) cannot use",
        server.0, server.1, PROTOCOL_VERSION.0, PROTOCOL_VERSION.1
    )]
    IncompatibleProtocol {
        /// The server's protocol version.
        server: (u32, u32),
    },
    /// The server rejected a request and said why.
    #[error("{url} answered {status} {code}: {message}")]
    Server {
        /// The URL that was requested.
        url: String,
        /// The HTTP status.
        status: u16,
        /// The error code, such as `RefConflict`.
        code: String,
        /// The server's explanation.
        message: String,
    },
    /// A rebase, revert, or land conflicts with what the target changed. The
    /// server created nothing and moved nothing; `paths` lists every
    /// conflicting path.
    #[error("{url} answered 409 MergeConflict: {}", conflict_summary(.paths))]
    MergeConflict {
        /// The URL that was requested.
        url: String,
        /// The conflicting paths, in path order.
        paths: Vec<RepoPath>,
    },
    /// `gw update` found local changes where the ref's changes would write.
    /// Nothing was written; commit or revert the paths, then update again.
    #[error(
        "cannot update: local changes collide with the ref's changes; {}",
        conflict_summary(.paths)
    )]
    UpdateConflict {
        /// The paths the ref changed that also have local changes, in path
        /// order. A local file and a ref directory of the same name collide
        /// too.
        paths: Vec<RepoPath>,
    },
    /// `gw commit` created its changeset, but landing it conflicts with what
    /// other writers changed. Nothing was moved and the working copy is
    /// untouched; the changeset stays in the log, unreferenced, so it can be
    /// landed once the conflict is resolved.
    #[error(
        "cannot land {changeset}: {}; the changeset stays in the log, unreferenced",
        conflict_summary(.paths)
    )]
    CommitConflict {
        /// The changeset the commit created.
        changeset: ObjectId,
        /// The conflicting paths, in path order.
        paths: Vec<RepoPath>,
    },
    /// The engine rejected local data: a bad path, or an object whose bytes
    /// do not match its id.
    #[error(transparent)]
    Engine(#[from] graftwood_core::Error),
    /// A file in the working copy could not be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying failure.
        #[source]
        source: std::io::Error,
    },
    /// A file name in the working copy is not UTF-8.
    #[error("{} is not a UTF-8 path", .0.display())]
    NonUtf8Path(PathBuf),
    /// A checkout would write or remove a path it must not touch: through a
    /// symlinked directory, which could reach outside the working copy, or in
    /// the working copy's own state directory. Paths come from the server, so
    /// this is how `gw` keeps a repository's contents inside the working copy.
    #[error("refusing to write {path}: {reason}")]
    UnsafePath {
        /// The path in the repository.
        path: String,
        /// Why it is refused.
        reason: &'static str,
    },
    /// The directory is not a `gw` working copy.
    #[error("{} is not a gw working copy (no .gw/state)", .0.display())]
    NotAWorkingCopy(PathBuf),
    /// The directory is already a `gw` working copy, or is not empty.
    #[error("{} already holds a working copy or other files", .0.display())]
    AlreadyExists(PathBuf),
    /// The working copy's state file is not valid.
    #[error("{}: corrupt working-copy state: {message}", path.display())]
    BadState {
        /// The state file.
        path: PathBuf,
        /// Why it could not be read.
        message: String,
    },
    /// `gw commit` found no changes.
    #[error("nothing to commit")]
    NothingToCommit,
    /// Writing command output failed.
    #[error("cannot write output: {0}")]
    Output(#[source] std::io::Error),
    /// Running `git` to read a repository failed: it is not installed, the
    /// path is not a repository, a name did not resolve, or it stopped
    /// answering.
    #[error("git {command} failed: {message}")]
    GitFailed {
        /// The `git` arguments that were run, without `-C <repo>`.
        command: String,
        /// What `git` or the operating system reported.
        message: String,
    },
    /// An object read from git is not what its kind requires.
    #[error("git object {id} is malformed: {message}")]
    BadGitObject {
        /// The object's id, in hex.
        id: String,
        /// What is wrong with it.
        message: String,
    },
    /// A git commit changes more files than one changeset can hold, so it
    /// cannot be imported as one changeset. Nothing of it was written.
    #[error("git commit {commit} changes {count} files, more than the {limit} one changeset holds")]
    TooManyChanges {
        /// The commit's id, in hex.
        commit: String,
        /// How many files it changes.
        count: usize,
        /// The most a changeset holds.
        limit: usize,
    },
    /// The ref a git import writes holds a changeset the import did not
    /// create (someone landed a native change on it), so the import will not
    /// guess where to continue. Nothing was written.
    #[error("ref {ref_name} points at {tip}, which was not imported from git")]
    NotAnImportRef {
        /// The ref's name.
        ref_name: String,
        /// The changeset it points at.
        tip: ObjectId,
    },
    /// The git commit the ref's last import recorded is no longer on the
    /// branch's first-parent line: the branch was rewritten. Nothing was
    /// written; import into a fresh ref to start over.
    #[error("the ref's last imported commit {recorded} is not on the first-parent line of {tip}")]
    Diverged {
        /// The commit the ref's tip records, in hex.
        recorded: String,
        /// The branch's tip commit, in hex.
        tip: String,
    },
    /// A git import must create a root changeset, and a repository holds only
    /// one, which it already has (or an earlier import was killed before it
    /// recorded its first changeset). Nothing was written; import into an
    /// empty repository.
    #[error("the repository already has a root changeset, so a git import cannot create one")]
    RepositoryNotEmpty,
    /// `--strict` was given and the import would leave something out. Nothing
    /// was written.
    #[error("--strict was given and the import would leave out entries ({count})")]
    SkipsRefused {
        /// How many entries would be left out.
        count: usize,
    },
    /// A git import kept losing the race for its ref to other imports, and
    /// gave up. Run it again; what it created is in the log, unreferenced.
    #[error("ref {ref_name} kept moving while it was being imported into")]
    RefRaced {
        /// The ref's name.
        ref_name: String,
    },
    /// A line of an `--author-map` file is not a rule.
    #[error("author map line {line}: {message}")]
    BadAuthorMap {
        /// The line's number, from 1.
        line: usize,
        /// What is wrong with it.
        message: String,
    },
}

/// Words for a list of conflicting paths, as the engine writes them.
fn conflict_summary(paths: &[RepoPath]) -> String {
    graftwood_core::Error::MergeConflict {
        paths: paths.to_vec(),
    }
    .to_string()
}

impl From<graftwood_core::PathError> for Error {
    fn from(error: graftwood_core::PathError) -> Self {
        Self::Engine(error.into())
    }
}

/// The client's standard result type.
pub type Result<T> = std::result::Result<T, Error>;
