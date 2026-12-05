//! Git repositories for tests, built with the real `git`.
//!
//! Every command runs with a fixed identity, increasing dates, and no
//! configuration files, so a repository is the same on every machine and the
//! developer's own git configuration cannot change a test.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::test_support::scratch;

/// A git repository in a scratch directory.
pub(crate) struct Fixture {
    dir: PathBuf,
    tick: u64,
}

impl Fixture {
    /// A new empty repository whose branch is `main`.
    pub(crate) fn new(name: &str) -> Self {
        Self::init(name, &[])
    }

    /// A new repository with extra `git init` arguments, such as
    /// `--object-format=sha256`.
    pub(crate) fn init(name: &str, extra: &[&str]) -> Self {
        let fixture = Self {
            dir: scratch(name),
            tick: 1_700_000_000,
        };
        let mut args = vec!["init", "-q", "-b", "main"];
        args.extend_from_slice(extra);
        fixture.git(&args);
        fixture
    }

    /// The repository's working tree.
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes a regular file, creating its directories.
    pub(crate) fn write(&self, path: &str, bytes: &[u8]) {
        let full = self.dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&full);
        fs::write(full, bytes).unwrap();
    }

    /// Writes an executable file.
    pub(crate) fn executable(&self, path: &str, bytes: &[u8]) {
        self.write(path, bytes);
        let full = self.dir.join(path);
        fs::set_permissions(full, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Writes a symlink pointing at `target`.
    pub(crate) fn symlink(&self, path: &str, target: &str) {
        let full = self.dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        let _ = fs::remove_file(&full);
        symlink(target, full).unwrap();
    }

    /// Removes a file or a directory.
    pub(crate) fn remove(&self, path: &str) {
        let full = self.dir.join(path);
        if full.is_dir() {
            fs::remove_dir_all(full).unwrap();
        } else {
            fs::remove_file(full).unwrap();
        }
    }

    /// Commits everything in the working tree, even when nothing changed, and
    /// returns the commit id.
    pub(crate) fn commit(&mut self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Creates a branch at `HEAD` and checks it out.
    pub(crate) fn branch(&self, name: &str) {
        self.git(&["checkout", "-q", "-b", name]);
    }

    /// Checks out an existing branch.
    pub(crate) fn checkout(&self, name: &str) {
        self.git(&["checkout", "-q", name]);
    }

    /// Merges `branch` into the current one with a merge commit and returns
    /// its id.
    pub(crate) fn merge(&mut self, branch: &str, message: &str) -> String {
        self.git(&["merge", "-q", "--no-ff", "-m", message, branch]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Runs `git` in the repository and returns its trimmed output, with the
    /// fixture's current time as author and committer date.
    pub(crate) fn git(&self, args: &[&str]) -> String {
        let when = format!("{} +0000", self.tick);
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Ada Author")
            .env("GIT_AUTHOR_EMAIL", "ada@example.com")
            .env("GIT_AUTHOR_DATE", &when)
            .env("GIT_COMMITTER_NAME", "Cy Committer")
            .env("GIT_COMMITTER_EMAIL", "cy@example.com")
            .env("GIT_COMMITTER_DATE", &when)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Moves the fixture's clock forward a minute, so the next commit has a
    /// later time.
    pub(crate) fn tick(&mut self) {
        self.tick += 60;
    }
}
