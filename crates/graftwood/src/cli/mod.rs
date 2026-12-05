//! Command-line parsing and dispatch.
//!
//! [`Cli`] is the parsed command line; [`run`] executes it and writes the
//! result to any [`Write`], so commands are tested without spawning a process.

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand};
use graftwood_core::{Change, DiffRequest, LogRequest, PROTOCOL_VERSION, RepoPath};

use crate::{Error, Link, Result, ServerClient, commands};

/// The server `gw` talks to when neither `--server` nor `GRAFTWOOD_SERVER`
/// is set: a local `graftwood-server` on its default port.
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:7878";

/// The parsed `gw` command line.
#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(name = "gw", version, about = "The Graftwood command-line client")]
#[non_exhaustive]
pub struct Cli {
    /// Base URL of the Graftwood server.
    #[arg(long, global = true, env = "GRAFTWOOD_SERVER", default_value = DEFAULT_SERVER)]
    pub server: String,

    /// The node daemon's socket. Without it, `gw` looks for the daemon at
    /// `$XDG_RUNTIME_DIR/graftwood/daemon.sock`, or
    /// `/tmp/graftwood-<uid>/daemon.sock`, and uses it when it forwards to
    /// `--server`. `off` means no daemon.
    #[arg(long, global = true, env = "GRAFTWOOD_DAEMON")]
    pub daemon: Option<String>,

    /// Talk to the server directly, even when a daemon is running.
    #[arg(long, global = true)]
    pub no_daemon: bool,

    /// Scan working copies of fewer tracked files than this instead of asking
    /// the daemon's journal what changed. The default is 8000 on macOS, where
    /// the journal's freshness check waits about 11 ms for `FSEvents`, and 0
    /// elsewhere. `0` always uses the journal.
    #[arg(long, global = true, env = "GRAFTWOOD_JOURNAL_MIN_FILES")]
    pub journal_min_files: Option<usize>,

    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// A client for `server`: through the daemon this command line points at,
    /// or finds, when it forwards to `server`, and directly otherwise.
    fn client(&self, server: &str) -> ServerClient {
        self.link().client(server)
    }

    /// Where this command line looks for a daemon.
    fn link(&self) -> Link {
        Link::find(self.daemon.as_deref(), self.no_daemon)
            .with_journal_floor(self.journal_min_files)
    }
}

/// The ref commands read and move when `--ref` is not given.
pub const DEFAULT_REF: &str = "main";

/// The author recorded when neither `--author` nor `GRAFTWOOD_AUTHOR` is set.
pub const DEFAULT_AUTHOR: &str = "gw";

/// What `gw git` can do.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
#[non_exhaustive]
pub enum GitCommand {
    /// Import a git branch's first-parent history as changesets, one per
    /// commit, and keep up with new commits when run again. The repository
    /// must be empty of other history; the git repository is only read.
    Import {
        /// The git repository: a git directory or a working tree.
        repo: PathBuf,
        /// The branch to import; the one `HEAD` is on by default.
        #[arg(long)]
        branch: Option<String>,
        /// The ref to write; `git/<branch>` by default.
        #[arg(long = "ref")]
        ref_name: Option<String>,
        /// Read everything and report what would happen, writing nothing.
        #[arg(long)]
        dry_run: bool,
        /// Fail, writing nothing, if any entry cannot be imported: a
        /// submodule, a path that is not valid UTF-8, a file too large.
        #[arg(long)]
        strict: bool,
        /// Import only changes at or under this directory.
        #[arg(long)]
        paths: Option<String>,
        /// A file of `old = new` lines mapping git identities (`Name <email>`
        /// or an email alone) to authors.
        #[arg(long)]
        author_map: Option<PathBuf>,
    },
}

/// The commands `gw` understands.
#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
#[non_exhaustive]
pub enum Command {
    /// Print the client and protocol versions.
    Version,
    /// Ask the server for its version and check that its protocol binds.
    ServerInfo,
    /// Record a directory as the repository's first changeset and create the
    /// ref; the directory becomes a working copy.
    Import {
        /// The directory to import.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// The ref to create.
        #[arg(long = "ref", default_value = DEFAULT_REF)]
        ref_name: String,
        /// The changeset message.
        #[arg(short, long, default_value = "import")]
        message: String,
        /// Who the changeset is attributed to.
        #[arg(long, env = "GRAFTWOOD_AUTHOR", default_value = DEFAULT_AUTHOR)]
        author: String,
    },
    /// Work with git repositories.
    Git {
        /// What to do.
        #[command(subcommand)]
        command: GitCommand,
    },
    /// Record every change in a working copy and land it on its ref,
    /// rebasing it if another writer got there first, and take in what they
    /// changed. Talks to the server the working copy came from.
    Commit {
        /// The changeset message.
        #[arg(short, long)]
        message: String,
        /// The working copy.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Who the changeset is attributed to.
        #[arg(long, env = "GRAFTWOOD_AUTHOR", default_value = DEFAULT_AUTHOR)]
        author: String,
    },
    /// Print what a commit would record: one `A <path>` (untracked), `M
    /// <path>` (changed), or `D <path>` (gone) line per path. Does not contact
    /// the server.
    Status {
        /// The working copy.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Also say, on a last line starting `# `, whether the whole tree was
        /// scanned or only what the daemon named, and why.
        #[arg(long)]
        verbose: bool,
    },
    /// Bring a working copy to its ref's current tip, keeping local edits
    /// that do not collide with what changed. Fails, writing nothing, when a
    /// changed path also has a local change.
    Update {
        /// The working copy.
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Fetch a ref's snapshot into a new working copy, or only one directory
    /// of it with `--path`.
    Clone {
        /// Where to write the working copy; must be absent or empty.
        dest: PathBuf,
        /// The ref to clone.
        #[arg(long = "ref", default_value = DEFAULT_REF)]
        ref_name: String,
        /// Fetch only this directory (or file) of the snapshot.
        #[arg(long)]
        path: Option<String>,
    },
    /// Print first-parent history, newest first: one `<id> <subject>` line
    /// per changeset.
    Log {
        /// Where to start: a changeset id or a ref name.
        #[arg(default_value = DEFAULT_REF)]
        from: String,
        /// Stop before this changeset (an id or a ref name), which must be on
        /// the first-parent line.
        #[arg(long)]
        until: Option<String>,
        /// Only the changesets that changed this file or anything under this
        /// directory.
        #[arg(long)]
        path: Option<String>,
    },
    /// Print the changes from one snapshot to another: one `U <path>`
    /// (added or modified) or `D <path>` (deleted) line per change.
    Diff {
        /// The snapshot to diff from: a changeset id or a ref name.
        from: String,
        /// The snapshot to diff to: a changeset id or a ref name.
        to: String,
        /// Only changes to these files or under these directories; repeatable.
        #[arg(long)]
        path: Vec<String>,
    },
    /// Replay a changeset onto another and print the id of the result.
    Rebase {
        /// The changeset to replay: an id or a ref name.
        changeset: String,
        /// The changeset to replay it onto: an id or a ref name.
        onto: String,
    },
    /// Move a ref to include a changeset, rebasing it after every lost race.
    Land {
        /// The changeset to land: an id or a ref name.
        changeset: String,
        /// The ref to move.
        #[arg(long = "ref", default_value = DEFAULT_REF)]
        ref_name: String,
    },
    /// Undo a changeset on top of a ref's tip and land the result.
    Revert {
        /// The changeset to undo: an id or a ref name.
        changeset: String,
        /// The ref to revert on.
        #[arg(long = "ref", default_value = DEFAULT_REF)]
        ref_name: String,
        /// The revert's message; the default is `Revert "<subject>"`.
        #[arg(short, long)]
        message: Option<String>,
        /// Who the revert is attributed to.
        #[arg(long, env = "GRAFTWOOD_AUTHOR", default_value = DEFAULT_AUTHOR)]
        author: String,
    },
}

/// Runs `cli`, writing its output to `out`.
///
/// # Errors
///
/// Returns the [`ServerClient`] error for commands that reach a server,
/// [`Error::Io`] and the working-copy variants for commands that touch the
/// disk, and [`Error::Output`] when writing to `out` fails.
pub fn run(cli: &Cli, out: &mut impl Write) -> Result<()> {
    match &cli.command {
        Command::Version => {
            let (major, minor) = PROTOCOL_VERSION;
            writeln!(
                out,
                "gw {} (protocol {major}.{minor})",
                env!("CARGO_PKG_VERSION")
            )
            .map_err(Error::Output)
        }
        Command::ServerInfo => {
            let info = cli.client(&cli.server).info()?;
            let (major, minor) = info.protocol_version;
            writeln!(
                out,
                "{}: graftwood-server {} (protocol {major}.{minor})",
                cli.server, info.server_version
            )
            .map_err(Error::Output)
        }
        Command::Import {
            dir,
            ref_name,
            message,
            author,
        } => {
            let client = cli.client(&cli.server);
            let (info, files) = commands::import(&client, dir, ref_name, author, message)?;
            writeln!(out, "imported {files} files as {} on {ref_name}", info.id)
                .map_err(Error::Output)
        }
        Command::Git { command } => print_git(cli, command, out),
        Command::Commit {
            message,
            dir,
            author,
        } => {
            let done = commands::commit(&cli.link(), dir, author, message)?;
            if done.landed == done.changeset {
                writeln!(
                    out,
                    "committed {} changes as {}",
                    done.changes, done.changeset
                )
            } else {
                writeln!(
                    out,
                    "committed {} changes as {}, landed as {} with {} changes from others",
                    done.changes, done.changeset, done.landed, done.updated
                )
            }
            .map_err(Error::Output)
        }
        Command::Status { dir, verbose } => print_status(&cli.link(), dir, *verbose, out),
        Command::Update { dir } => print_update(&cli.link(), dir, out),
        Command::Clone {
            dest,
            ref_name,
            path,
        } => {
            let sparse = path.as_deref().map(RepoPath::new).transpose()?;
            let client = cli.client(&cli.server);
            let (target, files) = commands::clone(&client, ref_name, dest, sparse.as_ref())?;
            writeln!(
                out,
                "cloned {files} files of {target} into {}",
                dest.display()
            )
            .map_err(Error::Output)
        }
        Command::Log { from, until, path } => {
            let client = cli.client(&cli.server);
            print_log(&client, from, until.as_deref(), path.as_deref(), out)
        }
        Command::Diff { from, to, path } => {
            print_diff(&cli.client(&cli.server), from, to, path, out)
        }
        Command::Rebase { changeset, onto } => {
            let client = cli.client(&cli.server);
            let id = commands::rebase(&client, changeset, onto)?;
            writeln!(out, "{id}").map_err(Error::Output)
        }
        Command::Land {
            changeset,
            ref_name,
        } => print_land(&cli.client(&cli.server), changeset, ref_name, out),
        Command::Revert {
            changeset,
            ref_name,
            message,
            author,
        } => {
            let client = cli.client(&cli.server);
            let message = message.as_deref();
            print_revert(&client, changeset, ref_name, author, message, out)
        }
    }
}

/// `gw status`: one `<letter> <path>` line per change, and with `verbose` a
/// last line, starting `# `, saying how the tree was examined.
fn print_status(link: &Link, dir: &Path, verbose: bool, out: &mut impl Write) -> Result<()> {
    let found = commands::status(link, dir)?;
    for (mark, path) in &found.marks {
        writeln!(out, "{} {path}", mark.letter()).map_err(Error::Output)?;
    }
    if verbose {
        writeln!(out, "# {}", found.basis).map_err(Error::Output)?;
    }
    Ok(())
}

/// `gw update`: what it took in, or that there was nothing.
fn print_update(link: &Link, dir: &Path, out: &mut impl Write) -> Result<()> {
    let done = commands::update(link, dir)?;
    if done.changes == 0 {
        writeln!(out, "Already up to date").map_err(Error::Output)
    } else {
        writeln!(out, "updated {} changes to {}", done.changes, done.base).map_err(Error::Output)
    }
}

/// `gw log`: one `<id> <subject>` line per changeset.
fn print_log(
    client: &ServerClient,
    from: &str,
    until: Option<&str>,
    path: Option<&str>,
    out: &mut impl Write,
) -> Result<()> {
    // Check the path before any network call.
    let path = path.map(RepoPath::new).transpose()?;
    let mut request = LogRequest::new(commands::resolve(client, from)?);
    request.until = until
        .map(|until| commands::resolve(client, until))
        .transpose()?;
    request.path = path;
    commands::log(client, request, |summary| {
        let subject = summary.message.lines().next().unwrap_or_default();
        writeln!(out, "{} {subject}", summary.id).map_err(Error::Output)
    })?;
    Ok(())
}

/// `gw diff`: one `U <path>` or `D <path>` line per change.
fn print_diff(
    client: &ServerClient,
    from: &str,
    to: &str,
    paths: &[String],
    out: &mut impl Write,
) -> Result<()> {
    let paths = paths
        .iter()
        .map(RepoPath::new)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let from = commands::resolve(client, from)?;
    let mut request = DiffRequest::new(from, commands::resolve(client, to)?);
    request.paths = paths;
    commands::diff(client, request, |change| {
        let mark = match change {
            Change::Delete { .. } => 'D',
            Change::Upsert { .. } => 'U',
        };
        writeln!(out, "{mark} {}", change.path()).map_err(Error::Output)
    })?;
    Ok(())
}

/// `gw land`: says where the ref moved, or that it already held the change.
fn print_land(
    client: &ServerClient,
    changeset: &str,
    ref_name: &str,
    out: &mut impl Write,
) -> Result<()> {
    let landed = commands::land(client, changeset, ref_name)?;
    if landed.moved {
        writeln!(
            out,
            "landed {} on {ref_name} at version {}",
            landed.landed, landed.ref_version
        )
    } else {
        writeln!(out, "{ref_name} already holds {}", landed.landed)
    }
    .map_err(Error::Output)
}

/// `gw revert`: says what landed, or that the ref already undoes the change.
fn print_revert(
    client: &ServerClient,
    changeset: &str,
    ref_name: &str,
    author: &str,
    message: Option<&str>,
    out: &mut impl Write,
) -> Result<()> {
    if let Some((id, landed)) = commands::revert(client, changeset, ref_name, author, message)? {
        writeln!(out, "reverted {id} as {} on {ref_name}", landed.landed)
    } else {
        let id = commands::resolve(client, changeset)?;
        writeln!(out, "{ref_name} already undoes {id}")
    }
    .map_err(Error::Output)
}

/// Runs `gw git` and prints its summary.
fn print_git(cli: &Cli, command: &GitCommand, out: &mut impl Write) -> Result<()> {
    let GitCommand::Import {
        repo,
        branch,
        ref_name,
        dry_run,
        strict,
        paths,
        author_map,
    } = command;
    let args = commands::GitImport {
        repo,
        branch: branch.as_deref(),
        ref_name: ref_name.as_deref(),
        dry_run: *dry_run,
        strict: *strict,
        paths: paths.as_deref(),
        author_map: author_map.as_deref(),
    };
    let (ref_name, summary) = commands::git_import(&cli.client(&cli.server), &args)?;
    out.write_all(commands::report(&summary, &ref_name, *dry_run).as_bytes())
        .map_err(Error::Output)
}

#[cfg(test)]
mod test;
