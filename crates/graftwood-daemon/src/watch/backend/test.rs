//! Unit tests for the backend vocabulary.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::Handle;

/// Records that it was dropped.
struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[test]
fn dropping_a_handle_stops_the_watch_it_holds() {
    let stopped = Arc::new(AtomicBool::new(false));
    let handle = Handle::new(Watch(Arc::clone(&stopped)));
    assert!(!stopped.load(Ordering::SeqCst));
    drop(handle);
    assert!(stopped.load(Ordering::SeqCst));
}

#[test]
fn a_handle_describes_itself_without_exposing_the_watch() {
    let handle = Handle::new(Watch(Arc::new(AtomicBool::new(false))));
    assert_eq!(format!("{handle:?}"), "Handle { .. }");
}
