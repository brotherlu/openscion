//! The types the storage ports exchange with the repository.

use graftwood_proto::{Changeset, ChangesetInfo, ObjectId, ObjectKind, RefValue};

/// An object to store: its id, its kind, and the payload the id was computed
/// over.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct NewObject<'a> {
    /// The id the payload must hash to, with `kind`.
    pub id: ObjectId,
    /// Blob or tree. Changesets live in the log, not the object store.
    pub kind: ObjectKind,
    /// The bytes the id was computed over.
    pub payload: &'a [u8],
}

impl<'a> NewObject<'a> {
    /// Builds an object to store.
    #[must_use]
    pub fn new(id: ObjectId, kind: ObjectKind, payload: &'a [u8]) -> Self {
        Self { id, kind, payload }
    }
}

/// One entry of the log as a store holds it: the changeset, its position, and
/// the root tree of its snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LogRecord {
    /// The changeset's id, its log sequence number, and its root tree.
    pub info: ChangesetInfo,
    /// The changeset itself.
    pub changeset: Changeset,
}

impl LogRecord {
    /// Builds a log record.
    #[must_use]
    pub fn new(info: ChangesetInfo, changeset: Changeset) -> Self {
        Self { info, changeset }
    }
}

/// What a [`MetadataStore`](super::MetadataStore) hands back when a
/// repository opens: every log record in order, then every ref.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Replayed {
    /// A log record.
    Record(LogRecord),
    /// A ref and its current value.
    Ref(RefValue),
}
