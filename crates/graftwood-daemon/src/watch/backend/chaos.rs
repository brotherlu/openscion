//! A backend that makes another one misbehave in the ways a platform can:
//! events arrive late, a burst of them is replaced by one "something under this
//! directory changed", and the queue overflows. It never drops an event without
//! saying so, because the journal cannot know about a silent loss; the
//! guarantee under test is that every loss the platform admits to is answered
//! with a rescan, and every delay is waited out.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use graftwood_core::Rescan;

use super::{Backend, Failure, Handle, Raw, Sink};

/// How a [`Chaos`] backend misbehaves.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mischief {
    /// The longest an event may be held back, in milliseconds.
    pub(crate) max_delay_ms: u64,
    /// One event in this many is followed by an overflow report; 0 for never.
    pub(crate) overflow_one_in: u64,
    /// One event in this many is replaced by a report of its parent directory;
    /// 0 for never.
    pub(crate) coalesce_one_in: u64,
}

/// Wraps `inner` and applies [`Mischief`] to what it reports.
#[derive(Debug)]
pub(crate) struct Chaos {
    inner: Arc<dyn Backend>,
    mischief: Mischief,
    seed: u64,
}

impl Chaos {
    pub(crate) fn new(inner: Arc<dyn Backend>, mischief: Mischief, seed: u64) -> Self {
        Self {
            inner,
            mischief,
            seed: seed | 1,
        }
    }
}

/// A small, seedable random source.
#[derive(Debug)]
struct Dice(u64);

impl Dice {
    fn roll(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if below == 0 { 0 } else { self.0 % below }
    }

    fn one_in(&mut self, n: u64) -> bool {
        n != 0 && self.roll(n) == 0
    }
}

impl Backend for Chaos {
    fn watch(&self, root: &Path, sink: Sink) -> Result<Handle, Failure> {
        let queue: Arc<Mutex<VecDeque<(Instant, Raw)>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let dice = Arc::new(Mutex::new(Dice(self.seed)));
        let mischief = self.mischief;
        let root = root.to_path_buf();

        let feed = {
            let queue = Arc::clone(&queue);
            let root = root.clone();
            let last_due = Mutex::new(Instant::now());
            Arc::new(move |raw: Raw| {
                let mut dice = dice.lock().unwrap();
                let mut reports = Vec::new();
                match raw {
                    Raw::Changed { path, removed } if dice.one_in(mischief.coalesce_one_in) => {
                        // The platform saw a burst and reports the directory.
                        match path.parent() {
                            Some(parent) if parent != root && parent.starts_with(&root) => {
                                reports.push(Raw::Changed {
                                    path: parent.to_path_buf(),
                                    removed: false,
                                });
                            }
                            _ => reports.push(Raw::Lost(Rescan::PlatformRescan)),
                        }
                        let _ = removed;
                    }
                    other => reports.push(other),
                }
                if dice.one_in(mischief.overflow_one_in) {
                    reports.push(Raw::Lost(Rescan::Overflow));
                }
                for report in reports {
                    // Held back by a random while, but never overtaking an
                    // earlier event: the platform's order is kept.
                    let wanted = Instant::now()
                        + Duration::from_millis(dice.roll(mischief.max_delay_ms + 1));
                    let mut last = last_due.lock().unwrap();
                    let due = wanted.max(*last);
                    *last = due;
                    queue.lock().unwrap().push_back((due, report));
                }
            })
        };

        let watch = self.inner.watch(&root, feed)?;
        let flag = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                let due = {
                    let mut queue = queue.lock().unwrap();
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
        Ok(Handle::new((watch, Stopper(stop))))
    }
}

/// Stops the delivery thread when the watch is dropped.
#[derive(Debug)]
struct Stopper(Arc<AtomicBool>);

impl Drop for Stopper {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}
