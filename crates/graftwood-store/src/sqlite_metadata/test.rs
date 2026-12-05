//! Unit tests for the SQLite metadata store: the conformance suite, the
//! exclusive lock, durability across a reopen, the schema pinned byte for
//! byte, a database that is not ours, damaged rows, and a repository opened
//! over it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;

use graftwood_core::testing::{
    assert_equivalent, atomic_append_and_swap_conformance, build_history,
    metadata_store_conformance,
};
use graftwood_core::{
    Changeset, ChangesetInfo, CreateChangeset, Error, FixedClock, LogRecord, MemoryObjectStore,
    MetadataStore, ObjectId, ObjectKind, RefValue, Replayed, Repository, encode_changeset,
    object_id,
};

use super::SqliteMetadataStore;
use crate::test_support::Scratch;

fn database(scratch: &Scratch) -> PathBuf {
    scratch.path().join("metadata.sqlite3")
}

/// A store and the directory it lives in, dropped together.
#[derive(Debug)]
struct Owned {
    store: SqliteMetadataStore,
    _scratch: Scratch,
}

impl MetadataStore for Owned {
    fn replay(
        &self,
        each: &mut dyn FnMut(Replayed) -> graftwood_core::Result<()>,
    ) -> graftwood_core::Result<()> {
        self.store.replay(each)
    }

    fn append(&self, record: &LogRecord) -> graftwood_core::Result<()> {
        self.store.append(record)
    }

    fn swap_ref(
        &self,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> graftwood_core::Result<RefValue> {
        self.store.swap_ref(name, expected, new)
    }

    fn begin_group(&self) -> graftwood_core::Result<()> {
        self.store.begin_group()
    }

    fn end_group(&self) -> graftwood_core::Result<()> {
        self.store.end_group()
    }

    fn abort_group(&self) -> graftwood_core::Result<()> {
        self.store.abort_group()
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> graftwood_core::Result<RefValue> {
        self.store.append_and_swap(record, name, expected, new)
    }
}

#[test]
fn the_sqlite_store_conforms() {
    metadata_store_conformance(|| {
        let scratch = Scratch::new("conformance");
        let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
        Owned {
            store,
            _scratch: scratch,
        }
    });
}

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
}

/// A record at `lsn`, distinct for every `n`.
fn record(lsn: u64, n: u32) -> LogRecord {
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![], vec![], "t", format!("record {n}")),
        u64::from(n),
    );
    let changeset_id = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
    LogRecord::new(ChangesetInfo::new(changeset_id, lsn, id(200)), changeset)
}

fn replayed(store: &SqliteMetadataStore) -> Vec<Replayed> {
    let mut out = Vec::new();
    store
        .replay(&mut |item| {
            out.push(item);
            Ok(())
        })
        .unwrap();
    out
}

#[test]
fn a_second_open_fails_while_the_first_is_open_and_works_after_it_is_dropped() {
    let scratch = Scratch::new("exclusive");
    let path = database(&scratch);
    let first = SqliteMetadataStore::open(&path).unwrap();
    first.append(&record(1, 1)).unwrap();
    let error = SqliteMetadataStore::open(&path).unwrap_err();
    assert!(
        matches!(&error, Error::Storage { operation: "open", message } if message.contains("locked")),
        "{error:?}"
    );
    // The failed attempt did not disturb the holder.
    first.append(&record(2, 2)).unwrap();
    drop(first);

    let second = SqliteMetadataStore::open(&path).unwrap();
    assert_eq!(replayed(&second).len(), 2);
}

#[test]
fn the_log_and_the_refs_survive_a_reopen() {
    let scratch = Scratch::new("reopen");
    let path = database(&scratch);
    let store = SqliteMetadataStore::open(&path).unwrap();
    let records: Vec<_> = (1..=3).map(|n| record(u64::from(n), n)).collect();
    for record in &records {
        store.append(record).unwrap();
    }
    store.swap_ref("main", None, id(1)).unwrap();
    store.swap_ref("main", Some(id(1)), id(2)).unwrap();
    store.swap_ref("release/1", None, id(3)).unwrap();
    drop(store);

    let reopened = SqliteMetadataStore::open(&path).unwrap();
    let mut expected: Vec<_> = records.into_iter().map(Replayed::Record).collect();
    expected.push(Replayed::Ref(RefValue::new("main", id(2), 2)));
    expected.push(Replayed::Ref(RefValue::new("release/1", id(3), 1)));
    assert_eq!(replayed(&reopened), expected);
    // It carries on from where it was.
    reopened.append(&record(4, 4)).unwrap();
    assert_eq!(
        reopened
            .swap_ref("main", Some(id(2)), id(9))
            .unwrap()
            .version,
        3
    );
}

#[test]
fn the_schema_and_the_settings_are_pinned() {
    let scratch = Scratch::new("golden");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    let connection = store.lock();
    let tables: Vec<(String, String)> = connection
        .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        tables,
        [
            (
                "log".to_owned(),
                "CREATE TABLE log (lsn INTEGER PRIMARY KEY, id BLOB NOT NULL UNIQUE, \
                 root_tree BLOB NOT NULL, changeset BLOB NOT NULL) STRICT"
                    .to_owned()
            ),
            (
                "refs".to_owned(),
                "CREATE TABLE refs (name TEXT PRIMARY KEY, target BLOB NOT NULL, \
                 version INTEGER NOT NULL) STRICT"
                    .to_owned()
            ),
        ]
    );
    let pragma = |name: &str| -> String {
        connection
            .query_row(&format!("PRAGMA {name}"), [], |row| {
                row.get::<_, rusqlite::types::Value>(0)
            })
            .map(|value| match value {
                rusqlite::types::Value::Integer(n) => n.to_string(),
                rusqlite::types::Value::Text(text) => text,
                other => format!("{other:?}"),
            })
            .unwrap()
    };
    assert_eq!(pragma("user_version"), "1");
    assert_eq!(pragma("journal_mode"), "wal");
    // 2 is FULL: a commit returns only once it is on disk.
    assert_eq!(pragma("synchronous"), "2");
    assert_eq!(pragma("locking_mode"), "exclusive");
    // On macOS these make a commit flush the drive, as the object files do.
    assert_eq!(pragma("fullfsync"), "1");
    assert_eq!(pragma("checkpoint_fullfsync"), "1");
}

#[test]
fn a_database_that_is_not_ours_is_refused() {
    let scratch = Scratch::new("foreign");
    // Tables, but no schema version.
    let foreign = scratch.path().join("foreign.sqlite3");
    {
        let connection = rusqlite::Connection::open(&foreign).unwrap();
        connection
            .execute_batch("CREATE TABLE notes (text TEXT)")
            .unwrap();
    }
    let error = SqliteMetadataStore::open(&foreign).unwrap_err();
    assert!(
        matches!(&error, Error::Storage { operation: "open", message }
            if message.contains("not a graftwood metadata database")),
        "{error:?}"
    );
    // A schema version this build does not read.
    let future = scratch.path().join("future.sqlite3");
    {
        let connection = rusqlite::Connection::open(&future).unwrap();
        connection
            .execute_batch("CREATE TABLE log (x); PRAGMA user_version = 2")
            .unwrap();
    }
    let error = SqliteMetadataStore::open(&future).unwrap_err();
    assert!(
        matches!(&error, Error::Storage { operation: "open", message }
            if message.contains("schema version 2")),
        "{error:?}"
    );
}

#[test]
fn a_path_that_cannot_be_a_database_is_a_storage_error() {
    let scratch = Scratch::new("bad-path");
    assert!(matches!(
        SqliteMetadataStore::open(scratch.path()),
        Err(Error::Storage {
            operation: "open",
            ..
        })
    ));
    assert!(matches!(
        SqliteMetadataStore::open(scratch.path().join("missing/dir/db")),
        Err(Error::Storage {
            operation: "open",
            ..
        })
    ));
}

/// Writes raw SQL into a store, bypassing everything the port checks.
fn tamper(store: &SqliteMetadataStore, sql: &str) {
    store.lock().execute_batch(sql).unwrap();
}

fn corrupt_reason(store: &SqliteMetadataStore) -> String {
    match store.replay(&mut |_| Ok(())).unwrap_err() {
        Error::CorruptStore { reason } => reason,
        other => panic!("expected a corrupt store, got {other:?}"),
    }
}

#[test]
fn damaged_rows_are_reported_when_they_are_replayed() {
    let good = format!("x'{}'", "ab".repeat(32));
    let cases = [
        (
            format!("INSERT INTO log VALUES (1, x'0102030405', {good}, x'00')"),
            "log record 1: id holds 5 bytes, not 32",
        ),
        (
            format!("INSERT INTO log VALUES (1, {good}, x'01', x'00')"),
            "log record 1: root tree holds 1 bytes, not 32",
        ),
        (
            format!("INSERT INTO log VALUES (1, {good}, {good}, x'ff')"),
            "log record 1: malformed changeset: unknown format version",
        ),
        (
            format!("INSERT INTO log VALUES (-3, {good}, {good}, x'00')"),
            "log record -3 has a negative sequence number",
        ),
        (
            "INSERT INTO refs VALUES ('main', x'0102', 1)".to_owned(),
            "ref \"main\": target holds 2 bytes, not 32",
        ),
        (
            format!("INSERT INTO refs VALUES ('main', {good}, -1)"),
            "ref \"main\" has a negative version",
        ),
    ];
    for (sql, expected) in cases {
        let scratch = Scratch::new("damaged");
        let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
        tamper(&store, &sql);
        assert_eq!(corrupt_reason(&store), expected, "{sql}");
    }
    // A damaged ref is also found when the log before it is fine.
    let scratch = Scratch::new("damaged-ref");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    store.append(&record(1, 1)).unwrap();
    tamper(&store, "INSERT INTO refs VALUES ('main', x'01', 1)");
    assert!(corrupt_reason(&store).starts_with("ref \"main\": target holds 1 bytes"));
    // And an existing ref with a damaged target cannot be swapped.
    let error = store.swap_ref("main", Some(id(1)), id(2)).unwrap_err();
    assert!(matches!(error, Error::CorruptStore { .. }), "{error:?}");
}

#[test]
fn a_changeset_that_does_not_hash_to_its_id_is_caught_when_the_repository_opens() {
    let scratch = Scratch::new("hash");
    let objects = Arc::new(MemoryObjectStore::new());
    let metadata = Arc::new(SqliteMetadataStore::open(database(&scratch)).unwrap());
    let mut repo = Repository::open(
        Box::new(Arc::clone(&objects)),
        Box::new(Arc::clone(&metadata)),
        FixedClock(0),
    )
    .unwrap();
    let ids = build_history(&mut repo, 5);
    drop(repo);
    // Put one record's changeset under another's id.
    tamper(
        &metadata,
        "UPDATE log SET changeset = (SELECT changeset FROM log WHERE lsn = 2) WHERE lsn = 1",
    );
    let error = Repository::open(Box::new(objects), Box::new(metadata), FixedClock(0)).unwrap_err();
    assert!(
        matches!(error, Error::CorruptObject { expected, .. } if expected == ids[0]),
        "{error:?}"
    );
}

#[test]
fn a_repository_reopened_from_the_file_answers_like_an_in_memory_one() {
    for seed in [1, 2] {
        let scratch = Scratch::new("equivalence");
        let objects = Arc::new(MemoryObjectStore::new());
        let metadata = SqliteMetadataStore::open(database(&scratch)).unwrap();
        let mut written = Repository::open(
            Box::new(Arc::clone(&objects)),
            Box::new(metadata),
            FixedClock(0),
        )
        .unwrap();
        let ids = build_history(&mut written, seed);
        // Drop the repository, and with it the database connection.
        drop(written);

        let reopened = Repository::open(
            Box::new(objects),
            Box::new(SqliteMetadataStore::open(database(&scratch)).unwrap()),
            FixedClock(0),
        )
        .unwrap();
        let mut twin = Repository::with_clock(FixedClock(0));
        assert_eq!(build_history(&mut twin, seed), ids);
        assert_equivalent(&twin, &reopened, &ids);
    }
}

#[test]
fn a_record_that_repeats_a_changeset_or_overflows_the_numbering_is_refused() {
    let scratch = Scratch::new("refused");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    store.append(&record(1, 1)).unwrap();
    // The same changeset again, at the next number: the id is unique.
    let repeat = LogRecord::new(
        ChangesetInfo::new(record(1, 1).info.id, 2, id(200)),
        record(1, 1).changeset,
    );
    assert!(matches!(
        store.append(&repeat),
        Err(Error::Storage {
            operation: "append",
            ..
        })
    ));
    assert_eq!(replayed(&store).len(), 1, "a refused record was stored");
    assert!(matches!(
        store.append(&record(u64::MAX, 7)),
        Err(Error::Storage {
            operation: "append",
            ..
        })
    ));
    store.append(&record(2, 2)).unwrap();
}

#[test]
fn two_threads_creating_one_ref_let_exactly_one_win() {
    let scratch = Scratch::new("contention");
    let store = Arc::new(SqliteMetadataStore::open(database(&scratch)).unwrap());
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (1..=2_u8)
            .map(|n| {
                let store = Arc::clone(&store);
                scope.spawn(move || store.swap_ref("main", None, id(n)))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(outcomes.iter().filter(|o| o.is_ok()).count(), 1);
    assert!(outcomes.iter().any(|o| matches!(
        o,
        Err(Error::RefConflict {
            current: Some(_),
            ..
        })
    )));
}

#[test]
fn a_poisoned_connection_lock_does_not_stop_the_store() {
    let scratch = Scratch::new("poison");
    let store = Arc::new(SqliteMetadataStore::open(database(&scratch)).unwrap());
    let held = Arc::clone(&store);
    let died = std::thread::spawn(move || {
        let _guard = held.connection.lock().unwrap();
        panic!("a writer died holding the lock");
    })
    .join();
    assert!(died.is_err());
    store.append(&record(1, 1)).unwrap();
    assert_eq!(replayed(&store).len(), 1);
}

#[test]
fn the_store_has_a_debug_form() {
    let scratch = Scratch::new("debug");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    assert!(format!("{store:?}").starts_with("SqliteMetadataStore"));
}

#[test]
fn a_landing_is_one_transaction() {
    atomic_append_and_swap_conformance(|| {
        let scratch = Scratch::new("atomic-land");
        let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
        Owned {
            store,
            _scratch: scratch,
        }
    });
}

#[test]
fn a_landing_survives_a_reopen_as_a_record_and_a_ref() {
    let scratch = Scratch::new("land-reopen");
    let path = database(&scratch);
    let store = SqliteMetadataStore::open(&path).unwrap();
    store.append(&record(1, 1)).unwrap();
    store.swap_ref("main", None, id(1)).unwrap();
    let landed = record(2, 2);
    let value = store
        .append_and_swap(&landed, "main", Some(id(1)), landed.info.id)
        .unwrap();
    assert_eq!((value.target, value.version), (landed.info.id, 2));
    drop(store);

    let reopened = SqliteMetadataStore::open(&path).unwrap();
    let items = replayed(&reopened);
    assert_eq!(items[1], Replayed::Record(landed.clone()));
    assert_eq!(
        items[2],
        Replayed::Ref(RefValue::new("main", landed.info.id, 2))
    );
}

#[test]
fn a_group_commits_its_writes_together_and_a_failed_write_inside_undoes_only_itself() {
    let scratch = Scratch::new("group");
    let path = database(&scratch);
    let store = SqliteMetadataStore::open(&path).unwrap();
    store.begin_group().unwrap();
    store.append(&record(1, 1)).unwrap();
    store.swap_ref("main", None, id(1)).unwrap();
    // A swap that loses, and a record that does not follow the log, inside.
    assert!(store.swap_ref("main", None, id(2)).is_err());
    assert!(store.append(&record(9, 9)).is_err());
    // A landing, and one that loses and must append nothing.
    let landed = record(2, 2);
    store
        .append_and_swap(&landed, "main", Some(id(1)), landed.info.id)
        .unwrap();
    assert!(
        store
            .append_and_swap(&record(3, 3), "main", Some(id(9)), id(3))
            .is_err()
    );
    store.end_group().unwrap();
    drop(store);

    let reopened = SqliteMetadataStore::open(&path).unwrap();
    let items = replayed(&reopened);
    assert_eq!(items.len(), 3, "two records and a ref");
    assert_eq!(items[1], Replayed::Record(landed.clone()));
    assert_eq!(
        items[2],
        Replayed::Ref(RefValue::new("main", landed.info.id, 2))
    );
}

#[test]
fn a_group_that_is_never_committed_leaves_nothing_behind() {
    let scratch = Scratch::new("group-abandoned");
    let path = database(&scratch);
    let store = SqliteMetadataStore::open(&path).unwrap();
    store.append(&record(1, 1)).unwrap();
    store.begin_group().unwrap();
    store.append(&record(2, 2)).unwrap();
    drop(store);
    let reopened = SqliteMetadataStore::open(&path).unwrap();
    assert_eq!(replayed(&reopened).len(), 1, "only the committed record");
}

#[test]
fn ending_a_group_that_was_not_begun_is_a_storage_error() {
    let scratch = Scratch::new("group-unbegun");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    let error = store.end_group().unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "end_group",
                ..
            }
        ),
        "{error:?}"
    );
    // And beginning twice fails the second time, leaving the first group open.
    store.begin_group().unwrap();
    let error = store.begin_group().unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "begin_group",
                ..
            }
        ),
        "{error:?}"
    );
    store.end_group().unwrap();
}

#[test]
fn an_abandoned_group_is_rolled_back_and_the_next_one_begins() {
    let scratch = Scratch::new("group-aborted");
    let store = SqliteMetadataStore::open(database(&scratch)).unwrap();
    store.append(&record(1, 1)).unwrap();
    // With no group open there is nothing to undo.
    store.abort_group().unwrap();
    store.begin_group().unwrap();
    store.append(&record(2, 2)).unwrap();
    store.swap_ref("main", None, id(1)).unwrap();
    store.abort_group().unwrap();
    assert_eq!(
        replayed(&store).len(),
        1,
        "only the record before the group"
    );
    store.begin_group().unwrap();
    store.append(&record(2, 2)).unwrap();
    store.end_group().unwrap();
    assert_eq!(replayed(&store).len(), 2);
}
