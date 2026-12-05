//! A backend the tests drive: it reports what a test tells it to, after a delay
//! the test chooses, and sees the sentinel files the registry writes by polling
//! for them, so the registry's freshness check works without a real watcher.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Backend, Failure, Handle, Raw, Sink};

/// One watched root's queue of events waiting for their moment.
#[derive(Debug, Default)]
struct Feed {
    queue: Mutex<VecDeque<(Instant, Raw)>>,
}

/// A watch the test can feed events to.
#[derive(Debug)]
pub(crate) struct Scripted {
    delay: Duration,
    limit: AtomicBool,
    feeds: Mutex<Vec<(PathBuf, Arc<Feed>)>>,
}

impl Scripted {
    /// A backend that delivers each event `delay` after it was emitted.
    pub(crate) fn delayed(delay: Duration) -> Self {
        Self {
            delay,
            limit: AtomicBool::new(false),
            feeds: Mutex::new(Vec::new()),
        }
    }

    /// A backend that delivers at once.
    pub(crate) fn new() -> Self {
        Self::delayed(Duration::ZERO)
    }

    /// From now on, refuses to watch anything: the platform's limit.
    pub(crate) fn hit_the_limit(&self) {
        self.limit.store(true, Ordering::SeqCst);
    }

    /// Reports `raw` on the watch of `root`.
    pub(crate) fn emit(&self, root: &Path, raw: Raw) {
        let due = Instant::now() + self.delay;
        let feeds = self.feeds.lock().unwrap();
        let (_, feed) = feeds
            .iter()
            .rev()
            .find(|(watched, _)| watched == root)
            .unwrap();
        feed.queue.lock().unwrap().push_back((due, raw));
    }

    /// Reports that `path` changed, as a file event.
    pub(crate) fn touch(&self, root: &Path, relative: &str) {
        self.emit(
            root,
            Raw::Changed {
                path: root.join(relative),
                removed: false,
            },
        );
    }
}

impl Backend for Scripted {
    fn watch(&self, root: &Path, sink: Sink) -> Result<Handle, Failure> {
        if self.limit.load(Ordering::SeqCst) {
            return Err(Failure::Limit);
        }
        let feed = Arc::new(Feed::default());
        self.feeds
            .lock()
            .unwrap()
            .push((root.to_path_buf(), Arc::clone(&feed)));
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, delay, root) = (Arc::clone(&stop), self.delay, root.to_path_buf());
        std::thread::spawn(move || {
            let mut seen = HashSet::new();
            while !flag.load(Ordering::SeqCst) {
                // Sentinel files appear as events, as a real watcher reports
                // them, in order with everything else.
                if let Ok(entries) = std::fs::read_dir(root.join(".gw")) {
                    for entry in entries.flatten() {
                        if seen.insert(entry.path()) {
                            let raw = Raw::Changed {
                                path: entry.path(),
                                removed: false,
                            };
                            feed.queue
                                .lock()
                                .unwrap()
                                .push_back((Instant::now() + delay, raw));
                        }
                    }
                }
                let due = {
                    let mut queue = feed.queue.lock().unwrap();
                    match queue.front() {
                        Some((when, _)) if *when <= Instant::now() => queue.pop_front(),
                        _ => None,
                    }
                };
                match due {
                    Some((_, raw)) => sink(raw),
                    None => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        });
        Ok(Handle::new(Stopper(stop)))
    }
}

/// Stops the polling thread when the watch is dropped.
#[derive(Debug)]
struct Stopper(Arc<AtomicBool>);

impl Drop for Stopper {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
