//! Unit tests for the storage ports and the in-memory stores: the shared
//! conformance suites, the rules each memory store adds, and proof that the
//! suites reject a store that breaks a rule.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use graftwood_proto::{ChangesetInfo, ObjectId, ObjectKind, RefValue};

use super::{
    LogRecord, MemoryMetadataStore, MemoryObjectStore, MetadataStore, NewObject, ObjectStore,
    Replayed,
};
use crate::testing::{
    atomic_append_and_swap_conformance, metadata_store_conformance, object_store_conformance,
};
use crate::{Error, Result, object_id};

#[test]
fn the_memory_object_store_conforms() {
    object_store_conformance(MemoryObjectStore::new);
}

#[test]
fn the_memory_metadata_store_conforms() {
    metadata_store_conformance(MemoryMetadataStore::new);
}

#[test]
fn stores_and_returns_objects_by_id() {
    let store = MemoryObjectStore::new();
    assert!(store.is_empty());
    let id = store.put(ObjectKind::Blob, b"hello");
    assert_eq!(id, object_id(ObjectKind::Blob, b"hello"));
    assert_eq!(&*store.get(id).unwrap(), b"hello");
    assert!(store.contains(id));
    assert_eq!(store.len(), 1);
    assert_eq!(store.total_bytes(), 5);
}

#[test]
fn storing_the_same_object_twice_is_a_no_op() {
    let store = MemoryObjectStore::new();
    store.put(ObjectKind::Blob, b"x");
    store.put(ObjectKind::Blob, b"x");
    assert_eq!(store.len(), 1);
    assert_eq!(store.total_bytes(), 1);
}

#[test]
fn verified_puts_reject_a_mismatched_id() {
    let store = MemoryObjectStore::new();
    let wrong = ObjectId::from_bytes([0; 32]);
    let error = store
        .put_verified(ObjectKind::Blob, wrong, b"hello")
        .unwrap_err();
    assert_eq!(
        error,
        Error::CorruptObject {
            expected: wrong,
            actual: object_id(ObjectKind::Blob, b"hello"),
        }
    );
    assert!(store.is_empty());
    let right = object_id(ObjectKind::Blob, b"hello");
    store
        .put_verified(ObjectKind::Blob, right, b"hello")
        .unwrap();
    assert!(store.contains(right));
}

#[test]
fn missing_objects_are_not_found() {
    let store = MemoryObjectStore::new();
    let id = ObjectId::from_bytes([1; 32]);
    assert_eq!(store.get(id).unwrap_err(), Error::NotFound(id));
}

#[test]
fn a_batch_counts_each_new_object_once() {
    let store = MemoryObjectStore::new();
    let id = object_id(ObjectKind::Blob, b"abc");
    let object = NewObject::new(id, ObjectKind::Blob, b"abc");
    ObjectStore::put_all(&store, &[object, object]).unwrap();
    ObjectStore::put_all(&store, &[object]).unwrap();
    assert_eq!((store.len(), store.total_bytes()), (1, 3));
    assert!(ObjectStore::contains(&store, id).unwrap());
}

#[test]
fn a_poisoned_store_still_answers() {
    let store = Arc::new(MemoryObjectStore::new());
    let id = store.put(ObjectKind::Blob, b"kept");
    let held = Arc::clone(&store);
    let died = std::thread::spawn(move || {
        let _guard = held.state.write().unwrap();
        panic!("a writer died holding the lock");
    })
    .join();
    assert!(died.is_err());
    assert_eq!(&*store.get(id).unwrap(), b"kept");
    store.put(ObjectKind::Blob, b"after");
    assert_eq!(store.len(), 2);
}

#[test]
fn the_memory_metadata_store_survives_a_poisoned_lock() {
    let store = Arc::new(MemoryMetadataStore::new());
    store
        .swap_ref("main", None, ObjectId::from_bytes([1; 32]))
        .unwrap();
    let held = Arc::clone(&store);
    let died = std::thread::spawn(move || {
        let _guard = held.state.lock().unwrap();
        panic!("a writer died holding the lock");
    })
    .join();
    assert!(died.is_err());
    let moved = store
        .swap_ref(
            "main",
            Some(ObjectId::from_bytes([1; 32])),
            ObjectId::from_bytes([2; 32]),
        )
        .unwrap();
    assert_eq!(moved.version, 2);
}

/// An object store that trusts its caller: it files bytes under whatever id
/// it is given.
#[derive(Debug, Default)]
struct Careless(Mutex<HashMap<ObjectId, Arc<[u8]>>>);

impl ObjectStore for Careless {
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        let mut map = self.0.lock().unwrap();
        for object in objects {
            map.insert(object.id, Arc::from(object.payload));
        }
        Ok(())
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        self.0
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or(Error::NotFound(id))
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        Ok(self.0.lock().unwrap().contains_key(&id))
    }
}

#[test]
#[should_panic(expected = "must be CorruptObject")]
fn the_object_suite_rejects_a_store_that_does_not_verify_ids() {
    object_store_conformance(Careless::default);
}

/// A metadata store that accepts any log sequence number.
#[derive(Debug, Default)]
struct AnyLsn(Mutex<Vec<LogRecord>>);

impl MetadataStore for AnyLsn {
    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        for record in self.0.lock().unwrap().iter() {
            each(Replayed::Record(record.clone()))?;
        }
        Ok(())
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        self.0.lock().unwrap().push(record.clone());
        Ok(())
    }

    fn swap_ref(&self, name: &str, _: Option<ObjectId>, new: ObjectId) -> Result<RefValueOf> {
        Ok(RefValueOf::new(name, new, 1))
    }
}

type RefValueOf = RefValue;

#[test]
#[should_panic(expected = "must be rejected")]
fn the_metadata_suite_rejects_a_store_that_accepts_any_lsn() {
    metadata_store_conformance(AnyLsn::default);
}

#[test]
fn the_memory_metadata_store_names_the_out_of_order_record() {
    let store = MemoryMetadataStore::new();
    let changeset = graftwood_proto::Changeset::from_request(
        graftwood_proto::CreateChangeset::new(vec![], vec![], "t", "m"),
        0,
    );
    let id = object_id(ObjectKind::Changeset, &crate::encode_changeset(&changeset));
    let record = LogRecord::new(ChangesetInfo::new(id, 3, id), changeset);
    assert_eq!(
        store.append(&record).unwrap_err(),
        Error::Storage {
            operation: "append",
            message: "log record 3 does not follow 0".to_owned(),
        }
    );
}

#[test]
fn the_memory_metadata_store_lands_atomically() {
    atomic_append_and_swap_conformance(MemoryMetadataStore::new);
}

/// A store that implements only the three required operations, so it gets the
/// default two-commit `append_and_swap`.
#[derive(Debug, Default)]
struct TwoCommit(MemoryMetadataStore);

impl MetadataStore for TwoCommit {
    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        self.0.replay(each)
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        self.0.append(record)
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        self.0.swap_ref(name, expected, new)
    }
}

#[test]
fn the_default_two_commit_landing_is_correct() {
    metadata_store_conformance(TwoCommit::default);
}

#[test]
#[should_panic(expected = "must not leave its record behind")]
fn the_atomic_suite_rejects_a_store_that_lands_in_two_commits() {
    atomic_append_and_swap_conformance(TwoCommit::default);
}
