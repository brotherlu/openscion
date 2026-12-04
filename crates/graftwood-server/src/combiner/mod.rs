//! The write combiner: many writers, one flush.
//!
//! A durable write costs a flush, and flushes are what the drive is slow at.
//! Left alone, every write holds the repository's write lock through its own, so
//! eight writers take eight flushes' time. The combiner makes them share:
//! each writer queues its write and then waits to become the *leader*; the
//! leader takes everything queued, runs it under the write lock as one
//! [`Repository::group`], so the stores flush once, and then hands every writer
//! its own result. Writers that arrive while the leader flushes queue up and are
//! the next group, so the group size follows the load, and a lone writer is a
//! group of one that pays what it always did.
//!
//! A write is acknowledged only after the group's flush has returned. If the
//! flush fails, every writer in the group gets the error and none is
//! acknowledged, whatever its own write returned.

#[cfg(test)]
mod test;

use std::sync::{Arc, Mutex, PoisonError, RwLock};

use graftwood_core::{Error, Repository, Result};

/// One queued write: the work, and how to tell its writer the group failed.
struct Job {
    run: Box<dyn FnOnce(&mut Repository) + Send>,
    fail: Box<dyn FnOnce(Error) + Send>,
}

/// Queues writes and runs them in groups. See the module documentation.
pub(crate) struct Combiner {
    repository: Arc<RwLock<Repository>>,
    queue: Mutex<Vec<Job>>,
    /// Held by the thread that is running a group.
    leader: Mutex<()>,
}

impl std::fmt::Debug for Combiner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Combiner").finish_non_exhaustive()
    }
}

impl Combiner {
    pub(crate) fn new(repository: Arc<RwLock<Repository>>) -> Self {
        Self {
            repository,
            queue: Mutex::new(Vec::new()),
            leader: Mutex::new(()),
        }
    }

    /// Runs `write` against the repository, in a group with whatever other
    /// writes are queued, and returns its result once the group is durable.
    /// The call blocks while a group ahead of it flushes, so a caller on an
    /// async runtime should run it on a thread that may block.
    ///
    /// # Errors
    ///
    /// Returns what `write` returns, or [`Error::Storage`] when the group could
    /// not be started or flushed, or when the thread running the group failed.
    pub(crate) fn submit<T: Send + 'static>(
        &self,
        write: impl FnOnce(&mut Repository) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let slot: Arc<Mutex<Option<Result<T>>>> = Arc::new(Mutex::new(None));
        let (for_run, for_fail) = (Arc::clone(&slot), Arc::clone(&slot));
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Job {
                run: Box::new(move |repository| {
                    let outcome = write(repository);
                    *for_run.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
                }),
                fail: Box::new(move |error| {
                    *for_fail.lock().unwrap_or_else(PoisonError::into_inner) = Some(Err(error));
                }),
            });
        // Blocks while another thread runs a group; that thread may well have
        // taken this write along with its own.
        let _leading = self.leader.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(outcome) = take(&slot) {
            return outcome;
        }
        let jobs = std::mem::take(&mut *self.queue.lock().unwrap_or_else(PoisonError::into_inner));
        self.run_group(jobs);
        take(&slot).unwrap_or_else(|| {
            Err(Error::Storage {
                operation: "write",
                message: "the thread running this write's group failed".to_owned(),
            })
        })
    }

    fn run_group(&self, jobs: Vec<Job>) {
        if jobs.is_empty() {
            return;
        }
        let (runs, fails): (Vec<_>, Vec<_>) =
            jobs.into_iter().map(|job| (job.run, job.fail)).unzip();
        let mut repository = self
            .repository
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let outcome = repository.group(|repository| {
            for run in runs {
                run(repository);
            }
        });
        drop(repository);
        if let Err(error) = outcome {
            // Nothing in the group is durable, so nothing may be acknowledged,
            // including the writes that returned `Ok` inside it.
            for fail in fails {
                fail(again(&error));
            }
        }
    }
}

fn take<T>(slot: &Mutex<Option<Result<T>>>) -> Option<Result<T>> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

/// A copy of a group's error for each writer: errors are not `Clone`.
fn again(error: &Error) -> Error {
    match error {
        Error::Storage { operation, message } => Error::Storage {
            operation,
            message: message.clone(),
        },
        other => Error::Storage {
            operation: "group",
            message: other.to_string(),
        },
    }
}
