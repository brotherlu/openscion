//! The `MetadataStore` conformance suite.

use graftwood_proto::{
    Change, Changeset, ChangesetInfo, CreateChangeset, EntryKind, ObjectId, ObjectKind, RepoPath,
};

use super::expect_err;
use crate::store::{LogRecord, MetadataStore, Replayed};
use crate::{Error, encode_changeset, object_id};

/// A record at `lsn` whose changeset is distinct for every `n`.
fn record(lsn: u64, n: u32) -> LogRecord {
    let blob = object_id(ObjectKind::Blob, format!("file {n}").as_bytes());
    let change = Change::Upsert {
        path: RepoPath::new(format!("f{n}")).unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![], vec![change], "conformance", format!("record {n}")),
        1_000 + u64::from(n),
    );
    let id = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
    let root = object_id(ObjectKind::Tree, format!("tree {n}").as_bytes());
    LogRecord::new(ChangesetInfo::new(id, lsn, root), changeset)
}

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
}

fn replayed(store: &impl MetadataStore) -> Vec<Replayed> {
    let mut out = Vec::new();
    store
        .replay(&mut |item| {
            out.push(item);
            Ok(())
        })
        .unwrap();
    out
}

/// Checks that the stores `new_store` builds follow the [`MetadataStore`]
/// rules.
///
/// # Panics
///
/// Panics, naming the rule, when a store breaks one.
pub fn metadata_store_conformance<S: MetadataStore>(new_store: impl Fn() -> S) {
    a_fresh_store_replays_nothing(&new_store());
    records_replay_in_order(&new_store());
    the_log_must_be_consecutive(&new_store());
    refs_are_compare_and_swap(&new_store());
    refs_are_independent_and_replayed_after_the_log(&new_store());
    a_replay_callback_error_stops_the_replay(&new_store());
    append_and_swap_does_both(&new_store);
}

/// Checks the part of [`MetadataStore::append_and_swap`] every store owes,
/// including one that keeps the default two-commit version: on success the
/// record is appended and the ref moved; a record that does not follow the log
/// moves nothing; and a swap that loses reports the current target.
fn append_and_swap_does_both<S: MetadataStore>(new_store: &impl Fn() -> S) {
    let store = new_store();
    let first = store
        .append_and_swap(&record(1, 1), "main", None, id(1))
        .unwrap();
    assert_eq!((first.target, first.version), (id(1), 1));
    let second = store
        .append_and_swap(&record(2, 2), "main", Some(id(1)), id(2))
        .unwrap();
    assert_eq!((second.target, second.version), (id(2), 2));
    let items = replayed(&store);
    assert_eq!(items.len(), 3, "two records and one ref");
    assert_eq!(items[0], Replayed::Record(record(1, 1)));
    assert_eq!(items[1], Replayed::Record(record(2, 2)));

    // A record that does not follow the log is refused and the ref stays.
    let store = new_store();
    store.swap_ref("main", None, id(1)).unwrap();
    let error = expect_err(
        store.append_and_swap(&record(5, 5), "main", Some(id(1)), id(2)),
        "a landing whose record does not follow the log must be refused",
    );
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "append",
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        store.swap_ref("main", Some(id(1)), id(3)).unwrap().version,
        2
    );

    // A swap that loses reports where the ref really is.
    let store = new_store();
    store.swap_ref("main", None, id(1)).unwrap();
    assert_eq!(
        expect_err(
            store.append_and_swap(&record(1, 1), "main", Some(id(9)), id(2)),
            "a landing whose swap loses must be RefConflict"
        ),
        Error::RefConflict {
            name: "main".to_owned(),
            current: Some(id(1)),
        }
    );
}

/// Checks that a store's [`MetadataStore::append_and_swap`] is one atomic step:
/// when the swap loses, the record is not appended either. A store that keeps
/// the default two-commit version does not owe this, and is not run through it.
///
/// # Panics
///
/// Panics, naming the rule, when the store appends a record for a landing that
/// lost.
pub fn atomic_append_and_swap_conformance<S: MetadataStore>(new_store: impl Fn() -> S) {
    let store = new_store();
    store.swap_ref("main", None, id(1)).unwrap();
    let before = replayed(&store);
    expect_err(
        store.append_and_swap(&record(1, 1), "main", Some(id(9)), id(2)),
        "a landing whose swap loses must fail",
    );
    assert_eq!(
        replayed(&store),
        before,
        "a landing that lost must not leave its record behind"
    );
    // And the record number it would have used is still free.
    store.append(&record(1, 1)).unwrap();
}

fn a_fresh_store_replays_nothing(store: &impl MetadataStore) {
    assert!(
        replayed(store).is_empty(),
        "a fresh store replayed something"
    );
}

fn records_replay_in_order(store: &impl MetadataStore) {
    let records: Vec<_> = (1..=3).map(|n| record(u64::from(n), n)).collect();
    for record in &records {
        store.append(record).unwrap();
    }
    let expected: Vec<_> = records.into_iter().map(Replayed::Record).collect();
    assert_eq!(
        replayed(store),
        expected,
        "the log must replay in order, intact"
    );
}

fn the_log_must_be_consecutive(store: &impl MetadataStore) {
    for bad in [0, 2, 5] {
        let error = expect_err(
            store.append(&record(bad, 9)),
            &format!("the first record at {bad} must be rejected"),
        );
        assert!(
            matches!(
                error,
                Error::Storage {
                    operation: "append",
                    ..
                }
            ),
            "the first record at {bad} must be rejected, got {error:?}"
        );
    }
    assert!(replayed(store).is_empty(), "a rejected record was stored");
    store.append(&record(1, 1)).unwrap();
    for bad in [1, 3] {
        assert!(
            store.append(&record(bad, 2)).is_err(),
            "a record at {bad} after 1 must be rejected"
        );
    }
    assert_eq!(replayed(store).len(), 1, "a rejected record was stored");
    store.append(&record(2, 2)).unwrap();
    assert_eq!(replayed(store).len(), 2);
}

fn refs_are_compare_and_swap(store: &impl MetadataStore) {
    let created = store.swap_ref("main", None, id(1)).unwrap();
    assert_eq!((created.target, created.version), (id(1), 1));
    assert_eq!(created.name, "main");
    let moved = store.swap_ref("main", Some(id(1)), id(2)).unwrap();
    assert_eq!((moved.target, moved.version), (id(2), 2));

    // A stale expectation loses, and reports where the ref really is.
    assert_eq!(
        expect_err(
            store.swap_ref("main", Some(id(1)), id(3)),
            "a stale expectation must be RefConflict"
        ),
        Error::RefConflict {
            name: "main".to_owned(),
            current: Some(id(2)),
        },
        "a stale expectation must be RefConflict with the current target"
    );
    // Creating a ref that exists loses too.
    assert_eq!(
        expect_err(
            store.swap_ref("main", None, id(3)),
            "creating an existing ref must be RefConflict"
        ),
        Error::RefConflict {
            name: "main".to_owned(),
            current: Some(id(2)),
        }
    );
    // Moving a ref that does not exist loses, with no current target.
    assert_eq!(
        expect_err(
            store.swap_ref("absent", Some(id(1)), id(3)),
            "moving a missing ref must be RefConflict"
        ),
        Error::RefConflict {
            name: "absent".to_owned(),
            current: None,
        }
    );
    // The losses changed nothing.
    let again = store.swap_ref("main", Some(id(2)), id(4)).unwrap();
    assert_eq!((again.target, again.version), (id(4), 3));
}

fn refs_are_independent_and_replayed_after_the_log(store: &impl MetadataStore) {
    store.swap_ref("release/1", None, id(5)).unwrap();
    store.append(&record(1, 1)).unwrap();
    store.swap_ref("main", None, id(6)).unwrap();
    store.swap_ref("main", Some(id(6)), id(7)).unwrap();
    let items = replayed(store);
    assert!(
        matches!(items[0], Replayed::Record(_)),
        "records must replay before refs"
    );
    let mut refs: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            Replayed::Ref(value) => Some((value.name.clone(), value.target, value.version)),
            Replayed::Record(_) => None,
        })
        .collect();
    refs.sort();
    assert_eq!(
        refs,
        [
            ("main".to_owned(), id(7), 2),
            ("release/1".to_owned(), id(5), 1)
        ],
        "each ref replays with its current target and version"
    );
}

fn a_replay_callback_error_stops_the_replay(store: &impl MetadataStore) {
    store.append(&record(1, 1)).unwrap();
    store.append(&record(2, 2)).unwrap();
    let mut seen = 0;
    let error = expect_err(
        store.replay(&mut |_| {
            seen += 1;
            Err(Error::CorruptStore {
                reason: "stop".to_owned(),
            })
        }),
        "a replay must return the callback's error",
    );
    assert_eq!(seen, 1, "a replay must stop at the first error");
    assert_eq!(
        error,
        Error::CorruptStore {
            reason: "stop".to_owned()
        },
        "a replay must return the callback's error"
    );
}
