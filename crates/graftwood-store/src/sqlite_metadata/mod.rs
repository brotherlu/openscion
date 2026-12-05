//! The SQLite metadata store: the changeset log and the refs in one database.
//!
//! The database runs in WAL mode with `synchronous = FULL`, so a commit that
//! has returned is on disk, and in exclusive locking mode, which keeps every
//! other process out for as long as the store is open: that is what makes a
//! second server on the same data directory fail to start instead of
//! interleaving writes. Each `append` and each `swap_ref` is one transaction.
//!
//! The log holds each changeset as its canonical encoding, so it can be
//! checked against its id when it is read back; the schema, and the version
//! that guards it, are in `types.rs` and pinned by a test.

mod types;

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use graftwood_core::{
    ChangesetInfo, Error, LogRecord, MetadataStore, ObjectId, RefValue, Replayed, Result,
    decode_changeset, encode_changeset,
};
use rusqlite::{Connection, OptionalExtension, params};

use types::{EXCLUSIVE, LOG_TABLE, REFS_TABLE, SCHEMA_VERSION, WAL};

/// The log and the refs, in a SQLite database file.
pub struct SqliteMetadataStore {
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for SqliteMetadataStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteMetadataStore")
            .finish_non_exhaustive()
    }
}

impl SqliteMetadataStore {
    /// Opens the database at `path`, creating it with the current schema if it
    /// does not exist, and takes an exclusive lock on it that lasts until the
    /// store is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the file cannot be opened or another
    /// process holds it, when WAL mode or the exclusive lock cannot be
    /// obtained, when the database has tables but not this schema's version,
    /// and when it was written by a different schema version.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let connection = settle("open", connect(path.as_ref()))?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why an operation failed, before it is turned into an [`Error`]: SQLite
/// said no, or the engine's own error (a damaged row, a lost compare-and-swap)
/// has to be returned as it is. Letting both convert with `?` keeps each
/// operation a straight line, and the translation happens once, in [`settle`].
enum Failure {
    Db(rusqlite::Error),
    Engine(Error),
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error)
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Engine(error)
    }
}

/// Turns the outcome of an operation into the engine's [`Result`], naming the
/// operation when SQLite is what failed.
fn settle<T>(operation: &'static str, outcome: std::result::Result<T, Failure>) -> Result<T> {
    match outcome {
        Ok(value) => Ok(value),
        Err(Failure::Engine(error)) => Err(error),
        Err(Failure::Db(error)) => Err(Error::Storage {
            operation,
            message: error.to_string(),
        }),
    }
}

type Outcome<T> = std::result::Result<T, Failure>;

/// Opens the file and brings it to the settings and schema the store needs.
fn connect(path: &Path) -> Outcome<Connection> {
    let connection = Connection::open(path)?;
    // Fail at once if another process has the file, rather than waiting.
    connection.busy_timeout(Duration::ZERO)?;
    // The lock is taken at the first read or write after this, and held.
    expect_pragma(&connection, "locking_mode", "EXCLUSIVE", EXCLUSIVE)?;
    expect_pragma(&connection, "journal_mode", "WAL", WAL)?;
    connection.execute_batch("PRAGMA synchronous = FULL")?;
    // `synchronous = FULL` syncs the log on every commit, but on macOS SQLite
    // then uses a plain `fsync`, which does not make the drive flush its own
    // cache: a commit measured 0.2 ms there, against 6 ms with a full flush. The
    // object store's files are synced with `F_FULLFSYNC` there, so without these
    // two the metadata would be the weaker of the two. Elsewhere they do nothing.
    connection.execute_batch("PRAGMA fullfsync = ON; PRAGMA checkpoint_fullfsync = ON")?;
    prepare_schema(&connection)?;
    Ok(connection)
}

/// Sets a pragma and checks that SQLite answers with the value the store
/// needs, since SQLite reports a mode it could not enter rather than failing.
fn expect_pragma(connection: &Connection, name: &str, value: &str, expected: &str) -> Outcome<()> {
    let answer: String =
        connection.query_row(&format!("PRAGMA {name} = {value}"), [], |row| row.get(0))?;
    if answer.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(storage_failure(
            "open",
            format!("{name} is {answer}, and the store needs {expected}"),
        ))
    }
}

/// Creates the schema in a new database, and refuses a database that is not
/// one of ours.
fn prepare_schema(connection: &Connection) -> Outcome<()> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let tables: i64 =
        connection.query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))?;
    match (version, tables) {
        (0, 0) => Ok(connection.execute_batch(&format!(
            "BEGIN; {LOG_TABLE}; {REFS_TABLE}; PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
        ))?),
        (SCHEMA_VERSION, _) => Ok(()),
        (0, _) => Err(storage_failure(
            "open",
            "the database has tables but no schema version, so it is not a graftwood metadata database"
                .to_owned(),
        )),
        (other, _) => Err(storage_failure(
            "open",
            format!(
                "the database has schema version {other}, and this build reads version {SCHEMA_VERSION}"
            ),
        )),
    }
}

fn storage_failure(operation: &'static str, message: String) -> Failure {
    Failure::Engine(Error::Storage { operation, message })
}

impl MetadataStore for SqliteMetadataStore {
    fn begin_group(&self) -> Result<()> {
        // One transaction around the group's writes, which each nest in it as a
        // savepoint: a write that fails undoes only itself, and the commit in
        // `end_group` is the group's one flush.
        settle(
            "begin_group",
            self.lock()
                .execute_batch("BEGIN IMMEDIATE")
                .map_err(Failure::from),
        )
    }

    fn end_group(&self) -> Result<()> {
        settle(
            "end_group",
            self.lock().execute_batch("COMMIT").map_err(Failure::from),
        )
    }

    fn abort_group(&self) -> Result<()> {
        // The savepoint of a write that was cut short rolled itself back as it
        // was dropped; this undoes the group's transaction around them. With
        // no transaction open there is nothing to undo.
        let connection = self.lock();
        if connection.is_autocommit() {
            return Ok(());
        }
        settle(
            "abort_group",
            connection.execute_batch("ROLLBACK").map_err(Failure::from),
        )
    }

    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        settle("replay", replay_all(&self.lock(), each))
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        settle("append", append_one(&mut self.lock(), record))
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        settle("swap_ref", swap_one(&mut self.lock(), name, expected, new))
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        settle(
            "append_and_swap",
            land_one(&mut self.lock(), record, name, expected, new),
        )
    }
}

/// Hands every log record, then every ref, to `each`.
fn replay_all(
    connection: &Connection,
    each: &mut dyn FnMut(Replayed) -> Result<()>,
) -> Outcome<()> {
    let mut log =
        connection.prepare("SELECT lsn, id, root_tree, changeset FROM log ORDER BY lsn")?;
    let mut rows = log.query([])?;
    while let Some(row) = rows.next()? {
        let lsn: i64 = row.get(0)?;
        let lsn = u64::try_from(lsn)
            .map_err(|_| corrupt(format!("log record {lsn} has a negative sequence number")))?;
        let id = to_id(&row.get::<_, Vec<u8>>(1)?, || {
            format!("log record {lsn}: id")
        })?;
        let root_tree = to_id(&row.get::<_, Vec<u8>>(2)?, || {
            format!("log record {lsn}: root tree")
        })?;
        let changeset = decode_changeset(&row.get::<_, Vec<u8>>(3)?)
            .map_err(|error| corrupt(format!("log record {lsn}: {error}")))?;
        each(Replayed::Record(LogRecord::new(
            ChangesetInfo::new(id, lsn, root_tree),
            changeset,
        )))?;
    }
    let mut refs = connection.prepare("SELECT name, target, version FROM refs ORDER BY name")?;
    let mut rows = refs.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        let target = to_id(&row.get::<_, Vec<u8>>(1)?, || {
            format!("ref {name:?}: target")
        })?;
        let version: i64 = row.get(2)?;
        let version = u64::try_from(version)
            .map_err(|_| corrupt(format!("ref {name:?} has a negative version")))?;
        each(Replayed::Ref(RefValue::new(name, target, version)))?;
    }
    Ok(())
}

/// Adds one record to the log, in a transaction: a savepoint, which is the
/// transaction itself outside a group and nests inside the group's otherwise.
fn append_one(connection: &mut Connection, record: &LogRecord) -> Outcome<()> {
    let transaction = connection.savepoint()?;
    insert_record(&transaction, record)?;
    Ok(transaction.commit()?)
}

/// Moves one ref by compare-and-swap, in a transaction.
fn swap_one(
    connection: &mut Connection,
    name: &str,
    expected: Option<ObjectId>,
    new: ObjectId,
) -> Outcome<RefValue> {
    let transaction = connection.savepoint()?;
    let value = move_ref(&transaction, name, expected, new)?;
    transaction.commit()?;
    Ok(value)
}

/// Adds one record and moves one ref in the same transaction, so a failure of
/// either undoes both: dropping the transaction without committing rolls back.
fn land_one(
    connection: &mut Connection,
    record: &LogRecord,
    name: &str,
    expected: Option<ObjectId>,
    new: ObjectId,
) -> Outcome<RefValue> {
    let transaction = connection.savepoint()?;
    insert_record(&transaction, record)?;
    let value = move_ref(&transaction, name, expected, new)?;
    transaction.commit()?;
    Ok(value)
}

/// Inserts a log record whose number follows the last.
fn insert_record(transaction: &Connection, record: &LogRecord) -> Outcome<()> {
    let last: i64 = transaction.query_row("SELECT COALESCE(MAX(lsn), 0) FROM log", [], |row| {
        row.get(0)
    })?;
    let lsn = i64::try_from(record.info.lsn).unwrap_or(i64::MAX);
    if lsn != last + 1 {
        return Err(storage_failure(
            "append",
            format!("log record {} does not follow {last}", record.info.lsn),
        ));
    }
    transaction.execute(
        "INSERT INTO log (lsn, id, root_tree, changeset) VALUES (?1, ?2, ?3, ?4)",
        params![
            lsn,
            &record.info.id.as_bytes()[..],
            &record.info.root_tree.as_bytes()[..],
            encode_changeset(&record.changeset),
        ],
    )?;
    Ok(())
}

/// Moves a ref from `expected` to `new` inside `transaction`, and returns its
/// new value.
fn move_ref(
    transaction: &Connection,
    name: &str,
    expected: Option<ObjectId>,
    new: ObjectId,
) -> Outcome<RefValue> {
    let stored: Option<(Vec<u8>, i64)> = transaction
        .query_row(
            "SELECT target, version FROM refs WHERE name = ?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let current = match stored {
        Some((target, version)) => {
            Some((to_id(&target, || format!("ref {name:?}: target"))?, version))
        }
        None => None,
    };
    if current.map(|(target, _)| target) != expected {
        return Err(Failure::Engine(Error::RefConflict {
            name: name.to_owned(),
            current: current.map(|(target, _)| target),
        }));
    }
    let version = current.map_or(1, |(_, version)| version + 1);
    transaction.execute(
        "INSERT INTO refs (name, target, version) VALUES (?1, ?2, ?3) \
         ON CONFLICT(name) DO UPDATE SET target = excluded.target, version = excluded.version",
        params![name, &new.as_bytes()[..], version],
    )?;
    Ok(RefValue::new(
        name,
        new,
        u64::try_from(version).unwrap_or(0),
    ))
}

fn to_id(bytes: &[u8], what: impl Fn() -> String) -> std::result::Result<ObjectId, Error> {
    let array: [u8; ObjectId::LEN] = bytes.try_into().map_err(|_| {
        corrupt(format!(
            "{} holds {} bytes, not {}",
            what(),
            bytes.len(),
            ObjectId::LEN
        ))
    })?;
    Ok(ObjectId::from_bytes(array))
}

fn corrupt(reason: String) -> Error {
    Error::CorruptStore { reason }
}

#[cfg(test)]
mod test;
