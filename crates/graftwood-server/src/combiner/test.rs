//! Tests for the write combiner: that writers queued together share one flush,
//! that every writer gets its own result, and that a failed flush
//! acknowledges nobody.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use graftwood_core::testing::{FaultMode, Faults, FaultyMetadataStore, FaultyObjectStore};
use graftwood_core::{
    Error, FixedClock, MemoryMetadataStore, MemoryObjectStore, ObjectId, Repository,
};

use super::Combiner;

fn combiner(faults: &Faults) -> Arc<Combiner> {
    let repository = Repository::open(
        Box::new(FaultyObjectStore::new(
            MemoryObjectStore::new(),
            faults.clone(),
        )),
        Box::new(FaultyMetadataStore::new(
            MemoryMetadataStore::new(),
            faults.clone(),
        )),
        FixedClock(0),
    )
    .unwrap();
    Arc::new(Combiner::new(Arc::new(RwLock::new(repository))))
}

fn put(combiner: &Combiner, bytes: &'static [u8]) -> graftwood_core::Result<ObjectId> {
    combiner.submit(move |repository| repository.put_blob(bytes))
}

/// Waits until `count` writes are queued behind a leader that is held back.
fn wait_for_queue(combiner: &Combiner, count: usize) {
    let started = Instant::now();
    while combiner.queue.lock().unwrap().len() < count {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "writers never queued"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_lone_write_is_a_group_of_one() {
    let faults = Faults::never();
    let combiner = combiner(&faults);
    let id = put(&combiner, b"alone").unwrap();
    assert_eq!(
        id,
        graftwood_core::object_id(graftwood_core::ObjectKind::Blob, b"alone")
    );
    let trace = faults.trace();
    assert_eq!(trace.iter().filter(|op| **op == "end_group").count(), 1);
    // Nothing queued means an empty group is never run.
    combiner.run_group(Vec::new());
    assert_eq!(faults.trace().len(), trace.len());
}

#[test]
fn writers_queued_together_share_one_flush_and_each_gets_its_own_result() {
    let faults = Faults::never();
    let combiner = combiner(&faults);
    let held = combiner.leader.lock().unwrap();
    let blobs: [&'static [u8]; 8] = [b"0", b"1", b"2", b"3", b"4", b"5", b"6", b"7"];
    let handles: Vec<_> = blobs
        .into_iter()
        .map(|bytes| {
            let combiner = Arc::clone(&combiner);
            std::thread::spawn(move || (bytes, put(&combiner, bytes)))
        })
        .collect();
    wait_for_queue(&combiner, 8);
    drop(held);
    for handle in handles {
        let (bytes, outcome) = handle.join().unwrap();
        let expected = graftwood_core::object_id(graftwood_core::ObjectKind::Blob, bytes);
        assert_eq!(outcome.unwrap(), expected);
    }
    let trace = faults.trace();
    let flushes = trace.iter().filter(|op| **op == "end_group").count();
    assert_eq!(flushes, 1, "eight writers, one flush: {trace:?}");
    assert_eq!(trace.iter().filter(|op| **op == "put_all").count(), 8);
}

#[test]
fn a_write_that_fails_by_itself_does_not_fail_the_group() {
    let faults = Faults::never();
    let combiner = combiner(&faults);
    let held = combiner.leader.lock().unwrap();
    let good = {
        let combiner = Arc::clone(&combiner);
        std::thread::spawn(move || put(&combiner, b"fine"))
    };
    let bad = {
        let combiner = Arc::clone(&combiner);
        std::thread::spawn(move || {
            combiner.submit(|repository| {
                repository.update_ref(
                    "main",
                    graftwood_core::UpdateRef::new(
                        Some(ObjectId::from_bytes([9; 32])),
                        ObjectId::from_bytes([8; 32]),
                    ),
                )
            })
        })
    };
    wait_for_queue(&combiner, 2);
    drop(held);
    assert!(good.join().unwrap().is_ok());
    let error = bad.join().unwrap().unwrap_err();
    assert!(!matches!(error, Error::Storage { .. }), "{error:?}");
}

#[test]
fn a_flush_that_fails_acknowledges_nobody() {
    // Operations: begin, begin (metadata), then the writes' put_alls, then the
    // flush. Fail the objects' flush, which is the fourth for two writers.
    for mode in [FaultMode::BeforeWrite, FaultMode::AfterWrite] {
        let faults = Faults::at(5, mode);
        let combiner = combiner(&faults);
        let held = combiner.leader.lock().unwrap();
        let handles: Vec<_> = [&b"a"[..], b"b"]
            .into_iter()
            .map(|bytes| {
                let combiner = Arc::clone(&combiner);
                std::thread::spawn(move || put(&combiner, bytes))
            })
            .collect();
        wait_for_queue(&combiner, 2);
        drop(held);
        for handle in handles {
            let error = handle.join().unwrap().unwrap_err();
            assert!(
                matches!(
                    &error,
                    Error::Storage {
                        operation: "end_group",
                        ..
                    }
                ),
                "{mode:?}: {error:?}"
            );
        }
        // The repository then refuses writes, and the combiner reports that.
        let refused = put(&combiner, b"later").unwrap_err();
        assert!(refused.to_string().contains("read-only"), "{refused}");
    }
}

#[test]
fn a_group_error_of_another_kind_reaches_every_writer_as_a_storage_error() {
    let error = super::again(&Error::NotFound(ObjectId::from_bytes([1; 32])));
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "group",
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_panicking_write_does_not_wedge_the_combiner() {
    let faults = Faults::never();
    let combiner = combiner(&faults);
    let crashing = {
        let combiner = Arc::clone(&combiner);
        std::thread::spawn(move || {
            let _ = combiner.submit::<()>(|_| panic!("a write that panics"));
        })
    };
    assert!(crashing.join().is_err());
    // Later writers still get through, on the poisoned locks.
    assert!(put(&combiner, b"after").is_ok());
    assert!(format!("{combiner:?}").starts_with("Combiner"));
}

#[test]
fn a_writer_whose_work_was_lost_is_told_so() {
    let faults = Faults::never();
    let combiner = combiner(&faults);
    // A leader that dies after draining the queue leaves writers with no
    // result: simulate it by draining the queue by hand while one is waiting.
    let held = combiner.leader.lock().unwrap();
    let waiter = {
        let combiner = Arc::clone(&combiner);
        std::thread::spawn(move || put(&combiner, b"lost"))
    };
    wait_for_queue(&combiner, 1);
    drop(combiner.queue.lock().unwrap().drain(..).collect::<Vec<_>>());
    drop(held);
    let error = waiter.join().unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "write",
                ..
            }
        ),
        "{error:?}"
    );
}
