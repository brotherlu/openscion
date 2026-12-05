//! Unit tests for the bound on requests in flight.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;

use super::Bound;

#[tokio::test]
async fn requests_up_to_the_limit_pass_at_once() {
    let bound = Bound::new(2, 0);
    let first = bound.admit().await;
    let second = bound.admit().await;
    assert!(first.is_some() && second.is_some());
}

#[tokio::test]
async fn with_no_queue_a_request_over_the_limit_is_refused() {
    let bound = Bound::new(1, 0);
    let held = bound.admit().await;
    assert!(held.is_some());
    assert!(bound.admit().await.is_none());
    assert_eq!(bound.waiting(), 0);
    drop(held);
    assert!(bound.admit().await.is_some(), "the slot came back");
}

#[tokio::test]
async fn a_queued_request_waits_for_a_slot_and_a_full_queue_refuses() {
    let bound = Arc::new(Bound::new(1, 1));
    let held = bound.admit().await;
    assert!(held.is_some());

    let waiter = {
        let bound = Arc::clone(&bound);
        tokio::spawn(async move { bound.admit().await.is_some() })
    };
    while bound.waiting() < 1 {
        tokio::task::yield_now().await;
    }
    assert!(bound.admit().await.is_none(), "the queue is full");
    assert_eq!(bound.waiting(), 1, "a refusal leaves the queue as it was");

    drop(held);
    assert!(waiter.await.unwrap(), "the queued request got the slot");
    assert_eq!(bound.waiting(), 0);
}
