//! The `ObjectStore` conformance suite.

use graftwood_proto::{ObjectId, ObjectKind};

use super::expect_err;
use crate::store::{NewObject, ObjectStore};
use crate::{Error, object_id};

fn blob(bytes: &[u8]) -> (ObjectId, &[u8]) {
    (object_id(ObjectKind::Blob, bytes), bytes)
}

fn new_blob(pair: &(ObjectId, &[u8])) -> NewObject<'static> {
    // The payloads in these tests are `'static` literals.
    NewObject::new(pair.0, ObjectKind::Blob, pair.1.to_vec().leak())
}

/// Checks that the stores `new_store` builds follow the [`ObjectStore`] rules.
///
/// # Panics
///
/// Panics, naming the rule, when a store breaks one.
pub fn object_store_conformance<S: ObjectStore>(new_store: impl Fn() -> S) {
    an_empty_store_holds_nothing(&new_store());
    puts_are_idempotent_and_readable(&new_store());
    a_batch_stores_every_object(&new_store());
    a_batch_with_a_wrong_id_stores_nothing(&new_store());
    only_blobs_and_trees_are_stored(&new_store());
    kinds_are_part_of_the_id(&new_store());
    empty_and_large_payloads_round_trip(&new_store());
}

fn an_empty_store_holds_nothing(store: &impl ObjectStore) {
    let id = ObjectId::from_bytes([7; 32]);
    assert!(
        !store.contains(id).unwrap(),
        "an empty store contains an id"
    );
    assert_eq!(
        expect_err(store.get(id), "a missing object must be NotFound"),
        Error::NotFound(id),
        "a missing object must be NotFound"
    );
    store.put_all(&[]).unwrap();
}

fn puts_are_idempotent_and_readable(store: &impl ObjectStore) {
    let pair = blob(b"hello");
    store.put_all(&[new_blob(&pair)]).unwrap();
    store.put_all(&[new_blob(&pair)]).unwrap();
    assert!(
        store.contains(pair.0).unwrap(),
        "a stored object is missing"
    );
    assert_eq!(&*store.get(pair.0).unwrap(), b"hello", "a read differs");
    // The same object twice in one batch is the same object once.
    let twin = blob(b"twin");
    store.put_all(&[new_blob(&twin), new_blob(&twin)]).unwrap();
    assert_eq!(&*store.get(twin.0).unwrap(), b"twin");
}

fn a_batch_stores_every_object(store: &impl ObjectStore) {
    let pairs: Vec<_> = (0..20)
        .map(|n| blob(format!("object {n}").leak().as_bytes()))
        .collect();
    let batch: Vec<_> = pairs.iter().map(new_blob).collect();
    store.put_all(&batch).unwrap();
    for (id, bytes) in &pairs {
        assert_eq!(
            &*store.get(*id).unwrap(),
            *bytes,
            "a batched object differs"
        );
    }
}

fn a_batch_with_a_wrong_id_stores_nothing(store: &impl ObjectStore) {
    let good = blob(b"good");
    let wrong = ObjectId::from_bytes([0; 32]);
    let bad = NewObject::new(wrong, ObjectKind::Blob, b"bad");
    let error = expect_err(
        store.put_all(&[new_blob(&good), bad]),
        "an object that does not hash to its id must be CorruptObject",
    );
    assert_eq!(
        error,
        Error::CorruptObject {
            expected: wrong,
            actual: object_id(ObjectKind::Blob, b"bad"),
        },
        "an object that does not hash to its id must be CorruptObject"
    );
    assert!(
        !store.contains(good.0).unwrap(),
        "a rejected batch must store nothing, not even its good objects"
    );
    assert!(!store.contains(wrong).unwrap());
}

fn only_blobs_and_trees_are_stored(store: &impl ObjectStore) {
    let id = object_id(ObjectKind::Changeset, b"c");
    let changeset = NewObject::new(id, ObjectKind::Changeset, b"c");
    assert!(
        matches!(
            store.put_all(&[changeset]),
            Err(Error::Malformed { what: "object", .. })
        ),
        "a changeset must be rejected by the object store"
    );
    assert!(!store.contains(id).unwrap());
}

fn kinds_are_part_of_the_id(store: &impl ObjectStore) {
    let as_blob = object_id(ObjectKind::Blob, b"same bytes");
    let as_tree = object_id(ObjectKind::Tree, b"same bytes");
    assert_ne!(as_blob, as_tree);
    store
        .put_all(&[
            NewObject::new(as_blob, ObjectKind::Blob, b"same bytes"),
            NewObject::new(as_tree, ObjectKind::Tree, b"same bytes"),
        ])
        .unwrap();
    assert!(store.contains(as_blob).unwrap() && store.contains(as_tree).unwrap());
    assert_eq!(&*store.get(as_tree).unwrap(), b"same bytes");
}

fn empty_and_large_payloads_round_trip(store: &impl ObjectStore) {
    let empty = blob(b"");
    let big_bytes: Vec<u8> = (0..300_000_u32).map(|n| (n % 251) as u8).collect();
    let big = (object_id(ObjectKind::Blob, &big_bytes), &big_bytes[..]);
    store
        .put_all(&[
            NewObject::new(empty.0, ObjectKind::Blob, b""),
            NewObject::new(big.0, ObjectKind::Blob, big.1),
        ])
        .unwrap();
    assert_eq!(
        store.get(empty.0).unwrap().len(),
        0,
        "the empty blob differs"
    );
    assert_eq!(&*store.get(big.0).unwrap(), big.1, "a large blob differs");
}
