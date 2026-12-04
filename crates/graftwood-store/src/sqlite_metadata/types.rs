//! The schema and the settings the store depends on, pinned by a test.

/// The schema version this code reads and writes, kept in SQLite's
/// `user_version`. A database with another version is refused.
pub(super) const SCHEMA_VERSION: i64 = 1;

/// The log: one row per changeset, keyed by its sequence number. The
/// changeset is its canonical encoding, byte for byte, so a row can be checked
/// against its id when it is read.
pub(super) const LOG_TABLE: &str = "CREATE TABLE log (\
    lsn INTEGER PRIMARY KEY, \
    id BLOB NOT NULL UNIQUE, \
    root_tree BLOB NOT NULL, \
    changeset BLOB NOT NULL\
) STRICT";

/// The refs: a name, its target changeset, and the version that rises on
/// every move.
pub(super) const REFS_TABLE: &str = "CREATE TABLE refs (\
    name TEXT PRIMARY KEY, \
    target BLOB NOT NULL, \
    version INTEGER NOT NULL\
) STRICT";

/// What `PRAGMA journal_mode` must answer once WAL mode is on.
pub(super) const WAL: &str = "wal";

/// What `PRAGMA locking_mode` must answer once the lock is exclusive.
pub(super) const EXCLUSIVE: &str = "exclusive";
