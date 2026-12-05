//! The Graftwood backends: each scenario performed with `gw` against a
//! `graftwood-server`.
//!
//! Both run in this process. A fresh server with an empty repository starts
//! on a loopback port before each run, outside the timed region, and `gw`
//! commands run through [`graftwood::run`] exactly as the binary would run
//! them — over real HTTP, but without spawning a process. Git pays a process
//! start per command (about a millisecond); `gw` does not. The README states
//! this alongside the results.
//!
//! The watched scenarios put a node daemon between `gw` and the server, in this
//! process too, and import through it, so the working copy holds a journal token
//! when the clock starts: that is the machine with a daemon running, in steady
//! state. `status-watched` and `commit-one-file-watched` are the same operations as
//! `status` and `commit-one-file`, and the difference is what the journal saves.
//!
//! [`run`] keeps the repository in memory. [`run_durable`] gives the server a
//! data directory inside the run's work directory, so every object, changeset,
//! and ref is written and synced to disk before it is acknowledged, as a real
//! deployment's would be; the difference between the two is what durability
//! costs.

use std::net::SocketAddr;
use std::path::Path;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use clap::Parser;
use graftwood::Cli;
use graftwood_daemon::{Daemon, DaemonConfig};
use graftwood_server::{Server, ServerConfig};
use tokio::sync::oneshot;

use crate::{Error, Fixture, Result, Scenario};

/// Runs `scenario` once against `fixture` inside `workdir` and returns how
/// long the measured part took. `workdir` is emptied first.
///
/// # Errors
///
/// Returns [`Error::Io`] when the work directory cannot be prepared,
/// [`Error::Server`] when the server cannot start, and [`Error::Graftwood`]
/// when a `gw` command fails.
pub fn run(scenario: Scenario, fixture: &Fixture, workdir: &Path) -> Result<Duration> {
    run_with(scenario, fixture, workdir, false)
}

/// Runs `scenario` as [`run`] does, against a server that keeps its
/// repository in a data directory under `workdir`, so every write is synced
/// to disk before it is acknowledged.
///
/// # Errors
///
/// As for [`run`], and [`Error::Server`] when the data directory cannot be
/// opened.
pub fn run_durable(scenario: Scenario, fixture: &Fixture, workdir: &Path) -> Result<Duration> {
    run_with(scenario, fixture, workdir, true)
}

fn run_with(
    scenario: Scenario,
    fixture: &Fixture,
    workdir: &Path,
    durable: bool,
) -> Result<Duration> {
    crate::git::reset(workdir)?;
    let repo = workdir.join("repo");
    fixture.write_to(&repo)?;
    let data = durable.then(|| workdir.join("data"));
    let server = RunningServer::start(data)?;
    let base = server.base();
    let repo_arg = path_arg(&repo)?;
    let clone_arg = path_arg(&workdir.join("clone"))?;
    let import = || gw(&["--server", &base, "import", &repo_arg]);
    match scenario {
        Scenario::Import => timed(import),
        Scenario::CommitOneFile => {
            import()?;
            let changed = repo.join(&fixture.files()[0].path);
            std::fs::write(&changed, b"changed\n").map_err(|source| Error::Io {
                path: changed,
                source,
            })?;
            timed(|| gw(&["commit", "-m", "change one file", "--dir", &repo_arg]))
        }
        Scenario::Status => {
            import()?;
            edit_first_file(&repo, fixture, b"changed\n")?;
            timed(|| gw(&["--no-daemon", "status", "--dir", &repo_arg]))
        }
        Scenario::StatusWatched => {
            let watched = Watched::start(&server, workdir)?;
            edit_first_file(&watched.repo, fixture, b"changed\n")?;
            timed(|| {
                gw(&[
                    "--daemon",
                    &watched.socket,
                    "--journal-min-files",
                    "0",
                    "status",
                    "--dir",
                    &watched.repo_arg,
                ])
            })
        }
        Scenario::CommitOneFileWatched => {
            let watched = Watched::start(&server, workdir)?;
            edit_first_file(&watched.repo, fixture, b"changed\n")?;
            timed(|| {
                gw(&[
                    "--daemon",
                    &watched.socket,
                    "--journal-min-files",
                    "0",
                    "commit",
                    "-m",
                    "change one file",
                    "--dir",
                    &watched.repo_arg,
                ])
            })
        }
        Scenario::FullClone => {
            import()?;
            timed(|| gw(&["--server", &base, "clone", &clone_arg]))
        }
        Scenario::SparseClone => {
            let directory = fixture.first_directory().ok_or(Error::NoDirectory)?;
            import()?;
            timed(|| gw(&["--server", &base, "clone", &clone_arg, "--path", directory]))
        }
        Scenario::ConcurrentCommits => concurrent_commits(fixture, workdir, &base, &repo_arg),
        Scenario::GitImport => {
            let source = workdir.join("source");
            crate::git::history(fixture, &source)?;
            let source_arg = path_arg(&source)?;
            timed(|| {
                gw(&[
                    "--server",
                    &base,
                    "--no-daemon",
                    "git",
                    "import",
                    &source_arg,
                ])
            })
        }
    }
}

/// The concurrent scenario: several sparse working copies, each with one file
/// edited, commit at once against the one ref.
fn concurrent_commits(
    fixture: &Fixture,
    workdir: &Path,
    base: &str,
    repo_arg: &str,
) -> Result<Duration> {
    let directories = fixture.directories();
    if directories.is_empty() {
        return Err(Error::NoDirectory);
    }
    gw(&["--server", base, "import", repo_arg])?;
    // One sparse working copy per writer, each of its own directory and
    // each with one file edited, so the commits do not conflict and
    // every one of them has to land on the same moving ref.
    let mut copies = Vec::new();
    for (index, directory) in directories.iter().take(CONCURRENT_WRITERS).enumerate() {
        let copy = workdir.join(format!("writer{index}"));
        let copy_arg = path_arg(&copy)?;
        gw(&["--server", base, "clone", &copy_arg, "--path", directory])?;
        let prefix = format!("{directory}/");
        let file = fixture
            .files()
            .iter()
            .find(|file| file.path.starts_with(&prefix))
            .ok_or(Error::NoDirectory)?;
        let changed = copy.join(&file.path);
        std::fs::write(&changed, format!("writer {index}\n")).map_err(|source| Error::Io {
            path: changed,
            source,
        })?;
        copies.push(copy_arg);
    }
    timed(|| {
        std::thread::scope(|scope| {
            let writers: Vec<_> = copies
                .iter()
                .map(|copy| scope.spawn(|| gw(&["commit", "-m", "concurrent", "--dir", copy])))
                .collect();
            // Every writer is waited for; the first failure is the one
            // reported.
            let results: Vec<_> = writers
                .into_iter()
                .map(|writer| {
                    writer
                        .join()
                        .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
                })
                .collect();
            results.into_iter().collect::<Result<Vec<()>>>().map(drop)
        })
    })
}

/// Writes `contents` over the fixture's first file.
fn edit_first_file(repo: &Path, fixture: &Fixture, contents: &[u8]) -> Result<()> {
    let changed = repo.join(&fixture.files()[0].path);
    std::fs::write(&changed, contents).map_err(|source| Error::Io {
        path: changed,
        source,
    })
}

/// A node daemon in front of the run's server, and the working copy already on
/// disk in `workdir`, imported through it, so that it holds a journal token.
struct Watched {
    repo: std::path::PathBuf,
    repo_arg: String,
    socket: String,
    base: String,
    _daemon: RunningDaemon,
}

impl Watched {
    fn start(server: &RunningServer, workdir: &Path) -> Result<Self> {
        let base = server.base();
        let repo = workdir.join("repo");
        let repo_arg = path_arg(&repo)?;
        // A directory only this user can enter, as the daemon insists, and a
        // short path: a socket path is limited to about a hundred bytes, which
        // a work directory deep in a build tree can pass on its own.
        let home = std::env::temp_dir().join(format!(
            "gwb-{}-{}",
            std::process::id(),
            NEXT_DAEMON.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&home);
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&home)
                .map_err(|source| Error::Io {
                    path: home.clone(),
                    source,
                })?;
        }
        let socket = path_arg(&home.join("d.sock"))?;
        let daemon = RunningDaemon::start(&base, &home)?;
        gw(&["--server", &base, "--daemon", &socket, "import", &repo_arg])?;
        Ok(Self {
            repo,
            repo_arg,
            socket,
            base,
            _daemon: daemon,
        })
    }
}

/// `gw status --verbose` for the watched working copy after one file is edited,
/// as text, so a test can check the daemon's journal was what answered.
///
/// # Errors
///
/// As for [`run`].
pub fn watched_status(fixture: &Fixture, workdir: &Path) -> Result<String> {
    crate::git::reset(workdir)?;
    fixture.write_to(&workdir.join("repo"))?;
    let server = RunningServer::start(None)?;
    let watched = Watched::start(&server, workdir)?;
    edit_first_file(&watched.repo, fixture, b"changed\n")?;
    let cli = Cli::parse_from([
        "gw",
        "--server",
        &watched.base,
        "--daemon",
        &watched.socket,
        "--journal-min-files",
        "0",
        "status",
        "--verbose",
        "--dir",
        &watched.repo_arg,
    ]);
    let mut out = Vec::new();
    graftwood::run(&cli, &mut out)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// How many writers the concurrent scenario runs at once, fewer if the
/// fixture has fewer directories.
pub const CONCURRENT_WRITERS: usize = 8;

fn path_arg(path: &Path) -> Result<String> {
    path.to_str().map(str::to_owned).ok_or_else(|| Error::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "path is not UTF-8"),
    })
}

fn gw(args: &[&str]) -> Result<()> {
    let cli = Cli::parse_from(std::iter::once("gw").chain(args.iter().copied()));
    graftwood::run(&cli, &mut std::io::sink())?;
    Ok(())
}

fn timed(operation: impl FnOnce() -> Result<()>) -> Result<Duration> {
    let start = Instant::now();
    operation()?;
    Ok(start.elapsed())
}

/// A node daemon on a background runtime, stopped on drop.
struct RunningDaemon {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// The private directory holding its socket and store, removed on drop.
    home: std::path::PathBuf,
}

/// Makes each daemon's directory name unique within the process.
static NEXT_DAEMON: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl RunningDaemon {
    fn start(upstream: &str, home: &Path) -> Result<Self> {
        let (ready, bound) = std::sync::mpsc::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let config = DaemonConfig::new(home.join("d.sock"), upstream);
        let thread = std::thread::spawn(move || {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            runtime.block_on(async move {
                let daemon = match Daemon::bind(&config) {
                    Ok(daemon) => daemon,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                let _ = daemon
                    .serve(async {
                        let _ = stopped.await;
                    })
                    .await;
            });
        });
        bound
            .recv()
            .map_err(|error| Error::Server(error.to_string()))?
            .map_err(Error::Server)?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
            home: home.to_path_buf(),
        })
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

/// A `graftwood-server` on a background runtime, stopped on drop.
struct RunningServer {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl RunningServer {
    fn start(data_dir: Option<std::path::PathBuf>) -> Result<Self> {
        let (ready, bound) = std::sync::mpsc::channel();
        let (stop, stopped) = oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            runtime.block_on(async move {
                let mut config = ServerConfig::new(SocketAddr::from(([127, 0, 0, 1], 0)));
                config.data_dir = data_dir;
                let server = match Server::bind(&config).await {
                    Ok(server) => server,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let _ = ready.send(Ok(server.local_addr()));
                let _ = server
                    .serve(async {
                        let _ = stopped.await;
                    })
                    .await;
            });
        });
        let addr = bound
            .recv()
            .map_err(|error| Error::Server(error.to_string()))?
            .map_err(Error::Server)?;
        Ok(Self {
            addr,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
