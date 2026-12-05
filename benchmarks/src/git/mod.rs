//! The git backend: each scenario performed with the `git` command-line tool.
//!
//! Git runs with an isolated configuration — no system or global config, no
//! hooks, no signing, no automatic gc or maintenance — so neither a
//! developer's setup nor a background repack can land inside a timed run.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::{Error, Fixture, Result, Scenario};

/// Runs `scenario` once against `fixture` inside `workdir` and returns how
/// long the measured part took. `workdir` is emptied first.
///
/// # Errors
///
/// Returns [`Error::Io`] when the work directory cannot be prepared,
/// [`Error::Spawn`] when `git` cannot be started, and
/// [`Error::CommandFailed`] when a git command exits unsuccessfully.
pub fn run(scenario: Scenario, fixture: &Fixture, workdir: &Path) -> Result<Duration> {
    reset(workdir)?;
    let repo = workdir.join("repo");
    fixture.write_to(&repo)?;
    match scenario {
        Scenario::Import => timed(|| import(&repo)),
        Scenario::CommitOneFile => {
            import(&repo)?;
            let changed = repo.join(&fixture.files()[0].path);
            std::fs::write(&changed, b"changed\n").map_err(|source| Error::Io {
                path: changed,
                source,
            })?;
            timed(|| git(&repo, &["commit", "-q", "-a", "-m", "change one file"]))
        }
        Scenario::FullClone => {
            import(&repo)?;
            // Both paths are relative to `workdir`, where git runs, so a
            // relative `workdir` resolves the same way for every command.
            timed(|| git(workdir, &["clone", "-q", "--no-local", "repo", "clone"]))
        }
        Scenario::GitImport => {
            let source = workdir.join("source");
            history(fixture, &source)?;
            timed(|| export(&source))
        }
        Scenario::Status => {
            import(&repo)?;
            let changed = repo.join(&fixture.files()[0].path);
            std::fs::write(&changed, b"changed\n").map_err(|source| Error::Io {
                path: changed,
                source,
            })?;
            timed(|| git(&repo, &["status", "--porcelain"]))
        }
        // Git has no server to land concurrent commits on: pushing to one ref
        // from several clones is a retry loop each client writes for itself.
        // Nor has it a daemon watching the working copy for it, unless a
        // filesystem monitor is set up, which is not what git does by default.
        Scenario::ConcurrentCommits | Scenario::StatusWatched | Scenario::CommitOneFileWatched => {
            Err(Error::Unsupported {
                backend: "git",
                scenario: scenario.name(),
            })
        }
        Scenario::SparseClone => {
            let directory = fixture.first_directory().ok_or(Error::NoDirectory)?;
            import(&repo)?;
            // A partial clone needs the source to serve filtered packs.
            git(&repo, &["config", "uploadpack.allowFilter", "true"])?;
            timed(|| {
                git(
                    workdir,
                    &[
                        "clone",
                        "-q",
                        "--no-local",
                        "--filter=blob:none",
                        "--sparse",
                        "repo",
                        "clone",
                    ],
                )?;
                git(
                    &workdir.join("clone"),
                    &["sparse-checkout", "set", directory],
                )
            })
        }
    }
}

/// Builds a repository at `dir` whose history has one commit for each file of
/// the fixture: commit `k` adds file `k` and rewrites file `k / 2`. It is
/// written with `git fast-import`, which is how a history of thousands of
/// commits is made in a moment.
///
/// # Errors
///
/// Returns [`Error::Spawn`] when `git` cannot be started and
/// [`Error::CommandFailed`] when `git fast-import` fails.
pub(crate) fn history(fixture: &Fixture, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|source| Error::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    git(dir, &["init", "-q"])?;
    let mut stream = Vec::new();
    for (k, file) in fixture.files().iter().enumerate() {
        let message = format!("commit {k}\n");
        stream.extend_from_slice(
            format!(
                "commit refs/heads/main\ncommitter bench <bench@graftwood.invalid> {} +0000\ndata {}\n{message}",
                1_700_000_000 + k,
                message.len()
            )
            .as_bytes(),
        );
        let mut put = |path: &str, bytes: &[u8]| {
            stream.extend_from_slice(
                format!("M 100644 inline {path}\ndata {}\n", bytes.len()).as_bytes(),
            );
            stream.extend_from_slice(bytes);
            stream.push(b'\n');
        };
        put(&file.path, &file.contents);
        if k > 0 {
            put(
                &fixture.files()[k / 2].path,
                format!("rev {k}\n").as_bytes(),
            );
        }
        stream.push(b'\n');
    }
    pipe(dir, &["fast-import", "--quiet"], &stream)
}

/// Reads the whole history out of the repository at `dir`, as a stream of
/// commands another repository could replay, and throws it away.
fn export(dir: &Path) -> Result<()> {
    let mut child = command(dir, &["fast-export", "main"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|source| Error::Spawn {
            program: "git".to_owned(),
            source,
        })?;
    if let Some(mut out) = child.stdout.take() {
        std::io::copy(&mut out, &mut std::io::sink()).map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let status = child.wait().map_err(|source| Error::Spawn {
        program: "git".to_owned(),
        source,
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::CommandFailed {
            command: "git fast-export main".to_owned(),
            stderr: String::new(),
        })
    }
}

/// Runs a git command feeding it `input`.
fn pipe(dir: &Path, args: &[&str], input: &[u8]) -> Result<()> {
    use std::io::Write;
    let spawn_error = |source| Error::Spawn {
        program: "git".to_owned(),
        source,
    };
    let mut child = command(dir, args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|source| Error::Io {
            path: dir.to_path_buf(),
            source,
        })?;
    }
    let output = child.wait_with_output().map_err(spawn_error)?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::CommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

fn import(repo: &Path) -> Result<()> {
    git(repo, &["init", "-q"])?;
    git(repo, &["add", "-A"])?;
    git(repo, &["commit", "-q", "-m", "import"])
}

fn timed(operation: impl FnOnce() -> Result<()>) -> Result<Duration> {
    let start = Instant::now();
    operation()?;
    Ok(start.elapsed())
}

pub(crate) fn reset(workdir: &Path) -> Result<()> {
    if workdir.exists() {
        std::fs::remove_dir_all(workdir).map_err(|source| Error::Io {
            path: workdir.to_path_buf(),
            source,
        })?;
    }
    std::fs::create_dir_all(workdir).map_err(|source| Error::Io {
        path: workdir.to_path_buf(),
        source,
    })
}

fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let output = command(dir, args).output().map_err(|source| Error::Spawn {
        program: "git".to_owned(),
        source,
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(Error::CommandFailed {
            command: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }
}

/// A git command in `dir` with the benchmarks' isolated configuration.
fn command(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device())
        .args([
            "-c",
            "user.name=graftwood-bench",
            "-c",
            "user.email=bench@graftwood.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "core.hooksPath=",
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
        ])
        .args(args);
    command
}

fn null_device() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from("NUL")
    } else {
        PathBuf::from("/dev/null")
    }
}

#[cfg(test)]
mod test;
