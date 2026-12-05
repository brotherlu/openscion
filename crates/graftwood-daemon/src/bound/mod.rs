//! The bound on requests in flight to the upstream.
//!
//! A daemon that passed on every request at once would turn a busy machine
//! into a stampede on the server, which is what the tier exists to prevent
//! (`docs/specs/graftwood-architecture.md#uniform-rpcs-and-strict-tiering`). A
//! [`Bound`] lets a fixed number through and queues a fixed number behind
//! them; a request that finds both full is refused at once, and the caller
//! answers it `Unavailable`.

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{Semaphore, SemaphorePermit};

/// How many requests may be upstream, and how many may wait to be.
#[derive(Debug)]
pub(crate) struct Bound {
    slots: Semaphore,
    waiting: AtomicUsize,
    queue: usize,
}

impl Bound {
    /// A bound that lets `concurrency` requests through and queues up to
    /// `queue` more.
    pub(crate) fn new(concurrency: usize, queue: usize) -> Self {
        Self {
            slots: Semaphore::new(concurrency),
            waiting: AtomicUsize::new(0),
            queue,
        }
    }

    /// Takes a slot: at once if one is free, after waiting if the queue has
    /// room, and not at all if it is full. The slot is given back when the
    /// returned permit is dropped.
    pub(crate) async fn admit(&self) -> Option<SemaphorePermit<'_>> {
        if let Ok(permit) = self.slots.try_acquire() {
            return Some(permit);
        }
        // Reserve a place in the queue, or give it back and refuse.
        if self.waiting.fetch_add(1, Ordering::AcqRel) >= self.queue {
            self.waiting.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let permit = self.slots.acquire().await.ok();
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        permit
    }

    /// How many requests are waiting for a slot.
    #[cfg(test)]
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod test;
