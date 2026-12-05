//! The working copies a daemon watches, and the answers about them.
//!
//! [`Registry::watch`] starts watching a root and returns a token: a point in
//! that root's journal. [`Registry::changes`] answers what changed since a
//! token, or says the client must scan.
//!
//! **Freshness.** A watcher reports events after the fact, so an answer built
//! from the journal alone could miss an edit whose event is still on its way.
//! Before answering, [`Registry::changes`] writes a uniquely named sentinel
//! file under the root's `.gw/` and waits until the watcher reports it. Events
//! arrive in order, so every event for an edit made before the sentinel was
//! written has been recorded by then. If the sentinel does not show up in
//! time, the answer is `unconfirmed` and the client scans.
//!
//! **Sequence numbers.** One counter serves the whole daemon, so a token from
//! before a root was dropped and watched again compares lower than the new
//! watch's start and is refused as `unregistered`.
//!
//! **Paths and directories.** What a path was when its event happened is not
//! knowable afterwards (a deleted path may have been a file or a directory), so
//! the answer is decided when it is read: a path that is a file now is listed
//! as a path, and one that is a directory or is gone is listed as a directory,
//! which the client takes to cover the path and everything under it.

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use graftwood_core::{ChangesRequest, ChangesResponse, RepoPath, Rescan, Token};

use super::backend::{Backend, Failure, Handle, Raw, Sink};
use super::journal::Journal;

/// The directory `gw` keeps its state in, under the root. Events here are not
/// working-copy changes, except the sentinels that confirm the watcher is
/// caught up.
const STATE_DIR: &str = ".gw";
/// What a sentinel's file name starts with.
const SENTINEL: &str = "sync-";

/// Why a root could not be watched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub(crate) enum WatchError {
    /// The root is not an absolute path to an existing directory.
    #[error("{0} is not an absolute path to a directory")]
    NotADirectory(String),
    /// The platform could not watch it.
    #[error("cannot watch the working copy: {0}")]
    Failed(String),
}

/// What events change, shared between a root and the thread delivering to it.
#[derive(Debug)]
struct Shared {
    path: PathBuf,
    journal: Mutex<Journal>,
    /// Sentinels waiting to be seen, by file name.
    fences: Mutex<HashMap<String, Sender<()>>>,
    /// The root was deleted or renamed away.
    gone: AtomicBool,
    /// The daemon-wide event counter.
    sequence: Arc<AtomicU64>,
}

impl Shared {
    /// Applies one backend report to the journal.
    fn apply(&self, raw: Raw) {
        match raw {
            Raw::Lost(reason) => self.lose(reason),
            Raw::Changed { path, removed } => {
                let Ok(relative) = path.strip_prefix(&self.path) else {
                    return;
                };
                let mut parts = relative.components();
                match parts.next() {
                    // The root itself. Its entries' own events say what
                    // changed inside it, so a write to the directory is
                    // nothing to report; its removal or move away ends the
                    // watch, and whoever holds a token must scan.
                    None => {
                        if removed {
                            self.gone.store(true, Ordering::SeqCst);
                            self.lose(Rescan::PlatformRescan);
                        }
                    }
                    Some(Component::Normal(first)) if first == STATE_DIR => {
                        self.sentinel(relative);
                    }
                    Some(_) => match RepoPath::new(relative.to_str().unwrap_or("")) {
                        Ok(path) => self.touch(path),
                        // A name that is not a repository path, such as one
                        // that is not UTF-8, cannot be reported.
                        Err(_) => self.lose(Rescan::PlatformRescan),
                    },
                }
            }
        }
    }

    fn touch(&self, path: RepoPath) {
        let mut journal = lock(&self.journal);
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        journal.touch(path, sequence);
    }

    fn lose(&self, reason: Rescan) {
        let mut journal = lock(&self.journal);
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        journal.lose(reason, sequence);
    }

    /// An event under `.gw/`: only a pending sentinel in it means anything.
    fn sentinel(&self, relative: &Path) {
        let mut parts = relative.components().skip(1);
        let (Some(Component::Normal(name)), None) = (parts.next(), parts.next()) else {
            return;
        };
        let Some(name) = name.to_str() else { return };
        if let Some(waiting) = lock(&self.fences).get(name) {
            let _ = waiting.send(());
        }
    }
}

/// One watched working copy.
#[derive(Debug)]
struct Root {
    shared: Arc<Shared>,
    /// The sequence number the watch started at.
    registered: u64,
    /// The platform's limit on watches was reached: every answer is a rescan.
    limited: bool,
    /// Keeps the platform watch alive; dropped with the root.
    _watch: Option<Handle>,
}

/// What the daemon watches.
#[derive(Debug)]
pub(crate) struct Registry {
    backend: Arc<dyn Backend>,
    instance: String,
    sequence: Arc<AtomicU64>,
    roots: Mutex<HashMap<String, Arc<Root>>>,
    journal_bound: usize,
    fence_timeout: Duration,
    fences: AtomicU64,
}

impl Registry {
    /// A registry that watches with `backend`, keeps at most `journal_bound`
    /// paths per root, and waits `fence_timeout` for a sentinel.
    pub(crate) fn new(
        backend: Arc<dyn Backend>,
        instance: String,
        journal_bound: usize,
        fence_timeout: Duration,
    ) -> Self {
        Self {
            backend,
            instance,
            sequence: Arc::new(AtomicU64::new(0)),
            roots: Mutex::new(HashMap::new()),
            journal_bound,
            fence_timeout,
            fences: AtomicU64::new(0),
        }
    }

    /// Starts watching `root`, if it is not watched already, and returns the
    /// journal's current point. Asking again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`WatchError::NotADirectory`] when `root` is not an absolute
    /// path to a directory, and [`WatchError::Failed`] when the platform
    /// refuses for a reason other than its limit. Reaching the limit is not an
    /// error: the root is then answered with `watch_limit` rescans.
    pub(crate) fn watch(&self, root: &str) -> Result<Token, WatchError> {
        let not_a_directory = || WatchError::NotADirectory(root.to_owned());
        if !Path::new(root).is_absolute() {
            return Err(not_a_directory());
        }
        // Events carry real paths, with symlinks resolved, so the root is
        // matched against them in that form. The root a client named stays the
        // key, because it is what the client's tokens say.
        let path = fs::canonicalize(root).map_err(|_| not_a_directory())?;
        if !path.is_dir() {
            return Err(not_a_directory());
        }
        if self.find(root).is_some() {
            return Ok(self.token(root));
        }
        let shared = Arc::new(Shared {
            path: path.clone(),
            journal: Mutex::new(Journal::new(self.journal_bound)),
            fences: Mutex::new(HashMap::new()),
            gone: AtomicBool::new(false),
            sequence: Arc::clone(&self.sequence),
        });
        let sink: Sink = {
            let shared = Arc::clone(&shared);
            Arc::new(move |raw| shared.apply(raw))
        };
        let (limited, handle) = match self.backend.watch(&path, sink) {
            Ok(handle) => (false, Some(handle)),
            Err(Failure::Limit) => (true, None),
            Err(Failure::Failed(message)) => return Err(WatchError::Failed(message)),
        };
        // Read after the watch is running, so no event before this point is
        // missed by a token taken from it.
        let registered = self.sequence.load(Ordering::SeqCst);
        let started = Arc::new(Root {
            shared,
            registered,
            limited,
            _watch: handle,
        });
        lock(&self.roots).insert(root.to_owned(), started);
        Ok(self.token(root))
    }

    /// What changed in `request.root` since `request.since`, or why the client
    /// must scan. It waits up to the fence timeout, so callers on an async
    /// runtime should run it on a blocking thread.
    pub(crate) fn changes(&self, request: &ChangesRequest) -> ChangesResponse {
        let since = &request.since;
        let rescan = |reason| ChangesResponse::rescan(reason, self.token(&request.root));
        if since.instance != self.instance {
            return rescan(Rescan::OtherInstance);
        }
        let Some(root) = self.find(&request.root) else {
            return rescan(Rescan::Unregistered);
        };
        if since.root != request.root {
            return rescan(Rescan::Unregistered);
        }
        if root.limited {
            return rescan(Rescan::WatchLimit);
        }
        if !self.fence(&root) {
            return rescan(Rescan::Unconfirmed);
        }
        let now = self.sequence.load(Ordering::SeqCst);
        if since.sequence > now {
            // A point the journal has not reached cannot be one it issued.
            return rescan(Rescan::OtherInstance);
        }
        let token = Token::new(self.instance.clone(), request.root.clone(), now);
        let touched = lock(&root.shared.journal).since(since.sequence, root.registered);
        match touched {
            Err(reason) => ChangesResponse::rescan(reason, token),
            Ok(paths) => {
                let (files, directories) = split(&root.shared.path, paths);
                ChangesResponse::changed(files, directories, token)
            }
        }
    }

    /// A token for the journal's current point.
    fn token(&self, root: &str) -> Token {
        Token::new(
            self.instance.clone(),
            root,
            self.sequence.load(Ordering::SeqCst),
        )
    }

    /// The watched root, forgetting it first if it has been deleted or moved.
    fn find(&self, root: &str) -> Option<Arc<Root>> {
        let mut roots = lock(&self.roots);
        let known = roots.get(root)?;
        if known.shared.gone.load(Ordering::SeqCst) {
            roots.remove(root);
            return None;
        }
        Some(Arc::clone(known))
    }

    /// Writes a sentinel and waits for the watcher to report it. Whether it
    /// did.
    fn fence(&self, root: &Root) -> bool {
        let tag: String = self.instance.chars().take(8).collect();
        let name = format!(
            "{SENTINEL}{tag}-{}",
            self.fences.fetch_add(1, Ordering::SeqCst)
        );
        let (sender, receiver) = mpsc::channel();
        lock(&root.shared.fences).insert(name.clone(), sender);
        let file = root.shared.path.join(STATE_DIR).join(&name);
        let created = fs::File::create_new(&file).is_ok();
        let seen = created && receiver.recv_timeout(self.fence_timeout).is_ok();
        lock(&root.shared.fences).remove(&name);
        if created {
            let _ = fs::remove_file(&file);
        }
        seen
    }
}

/// Sorts touched paths into those that are files now, and those that are
/// directories or gone.
fn split(root: &Path, paths: Vec<RepoPath>) -> (Vec<RepoPath>, Vec<RepoPath>) {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    for path in paths {
        match fs::symlink_metadata(root.join(path.as_str())) {
            Ok(meta) if !meta.is_dir() => files.push(path),
            _ => directories.push(path),
        }
    }
    (files, directories)
}

/// Locks, ignoring poisoning: what these mutexes guard is a map or a journal
/// that a panicking holder cannot leave half-updated in a way that matters.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod test;
