//! The storage ports and their in-memory implementations.
//!
//! The engine never names a backend. It reads and writes through two ports
//! (`docs/specs/graftwood-persistence.md`):
//!
//! - [`ObjectStore`] holds blobs and trees by id. A batch of puts is durable
//!   when it returns, and a read is verified against its id.
//! - [`MetadataStore`] holds the changeset log and the refs: an append-only
//!   log with consecutive log sequence numbers, and compare-and-swap refs.
//!
//! Nothing here needs a transaction across records, which is what lets a later
//! store shard. [`MemoryObjectStore`] and [`MemoryMetadataStore`] keep
//! everything in process memory, and are what a `Repository` uses unless it is
//! given others. The `testing` feature adds conformance suites any
//! implementation must pass.

mod memory;
mod types;

use std::fmt::Debug;
use std::sync::Arc;

use graftwood_proto::{ObjectId, ObjectKind, RefValue};

use crate::{Error, Result, object_id};
pub use memory::{MemoryMetadataStore, MemoryObjectStore};
pub use types::{LogRecord, NewObject, Replayed};

/// Blobs and trees by id.
///
/// Objects are immutable and content-addressed, so a put of an object that is
/// already present changes nothing.
pub trait ObjectStore: Debug + Send + Sync {
    /// Stores every object in the batch that is not already present, and
    /// returns once all of them are durable. The batch is checked first: if
    /// any object does not hash to its id, nothing is stored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptObject`] for an object that does not hash to
    /// its id, [`Error::Malformed`] for a kind other than blob or tree, and
    /// [`Error::Storage`] when the store fails.
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()>;

    /// The object's payload.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no object has this id,
    /// [`Error::CorruptObject`] when the stored bytes do not hash to it, and
    /// [`Error::Storage`] when the store fails.
    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>>;

    /// Whether an object with this id is stored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the store fails.
    fn contains(&self, id: ObjectId) -> Result<bool>;

    /// Starts a group: until [`ObjectStore::end_group`], a `put_all` may
    /// return before its objects are durable, and **none of them may be
    /// acknowledged to anyone until `end_group` has returned `Ok`**. A store
    /// that can share one flush among a group's writes defers them; the default
    /// does nothing, and every `put_all` stays durable on its own, which is
    /// correct and only slower.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the group cannot be started.
    fn begin_group(&self) -> Result<()> {
        Ok(())
    }

    /// Ends a group: makes every write since [`ObjectStore::begin_group`]
    /// durable, in one flush where the store can.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the flush fails, in which case none of
    /// the group's writes may be treated as stored.
    fn end_group(&self) -> Result<()> {
        Ok(())
    }

    /// Abandons a group instead of ending it, when the work inside it panicked:
    /// drops every write since [`ObjectStore::begin_group`] that is not yet
    /// durable, and leaves the store ready for the next group. None of the
    /// group's writes may be acknowledged. Objects that did become durable may
    /// stay, unreferenced, as after a crash. The default does nothing: every
    /// write was already durable on its own.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the store cannot undo the group.
    fn abort_group(&self) -> Result<()> {
        Ok(())
    }
}

/// The changeset log and the refs.
pub trait MetadataStore: Debug + Send + Sync {
    /// Hands every log record, in log order, and then every ref to `each`.
    /// A repository calls it once, when it opens.
    ///
    /// # Errors
    ///
    /// Returns whatever `each` returns, and [`Error::Storage`] when the store
    /// fails.
    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()>;

    /// Adds a record to the log, durably. Its log sequence number must be
    /// exactly one more than the last record's, or 1 for the first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the number does not follow the last, or
    /// when the store fails.
    fn append(&self, record: &LogRecord) -> Result<()>;

    /// Moves the ref `name` from `expected` to `new`, durably; `None` means
    /// the ref must not exist yet. Returns the ref's new value, whose version
    /// is one more than before, or 1 for a new ref.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RefConflict`] with the current target when the ref
    /// does not hold `expected`, and [`Error::Storage`] when the store fails.
    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue>;

    /// Appends `record` and moves the ref `name` from `expected` to `new`,
    /// durably, as the two steps of one landing. A store that can do both in
    /// one transaction should, so that a landing costs one durable commit and
    /// a failure cannot leave the record behind with the ref unmoved: if the
    /// swap loses, nothing is appended.
    ///
    /// The default appends and then swaps, as two commits. It is correct, and
    /// a failure between them leaves one valid changeset that no ref names,
    /// which is the case the persistence spec allows; a store that cannot
    /// span its log and its refs with one transaction, such as one that shards
    /// them, keeps it.
    ///
    /// # Errors
    ///
    /// As for [`MetadataStore::append`] and [`MetadataStore::swap_ref`].
    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        self.append(record)?;
        self.swap_ref(name, expected, new)
    }

    /// Starts a group, as [`ObjectStore::begin_group`] does for objects: until
    /// [`MetadataStore::end_group`], an `append`, `swap_ref`, or
    /// `append_and_swap` may return before it is durable, and none of them may
    /// be acknowledged until `end_group` returns `Ok`. A write that fails inside
    /// a group changes nothing, as it would outside one. The default does
    /// nothing and every write stays durable on its own.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the group cannot be started.
    fn begin_group(&self) -> Result<()> {
        Ok(())
    }

    /// Ends a group: makes every write since [`MetadataStore::begin_group`]
    /// durable together.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the flush fails.
    fn end_group(&self) -> Result<()> {
        Ok(())
    }

    /// Abandons a group instead of ending it, when the work inside it panicked:
    /// undoes every write since [`MetadataStore::begin_group`], so none of them
    /// is ever durable, and leaves the store ready for the next group. The
    /// default does nothing: every write was already durable on its own.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the store cannot undo the group.
    fn abort_group(&self) -> Result<()> {
        Ok(())
    }
}

impl<T: ObjectStore + ?Sized> ObjectStore for Arc<T> {
    fn begin_group(&self) -> Result<()> {
        (**self).begin_group()
    }

    fn end_group(&self) -> Result<()> {
        (**self).end_group()
    }

    fn abort_group(&self) -> Result<()> {
        (**self).abort_group()
    }

    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        (**self).put_all(objects)
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        (**self).get(id)
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        (**self).contains(id)
    }
}

impl<T: ObjectStore + ?Sized> ObjectStore for Box<T> {
    fn begin_group(&self) -> Result<()> {
        (**self).begin_group()
    }

    fn end_group(&self) -> Result<()> {
        (**self).end_group()
    }

    fn abort_group(&self) -> Result<()> {
        (**self).abort_group()
    }

    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        (**self).put_all(objects)
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        (**self).get(id)
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        (**self).contains(id)
    }
}

impl<T: MetadataStore + ?Sized> MetadataStore for Box<T> {
    fn begin_group(&self) -> Result<()> {
        (**self).begin_group()
    }

    fn end_group(&self) -> Result<()> {
        (**self).end_group()
    }

    fn abort_group(&self) -> Result<()> {
        (**self).abort_group()
    }

    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        (**self).replay(each)
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        (**self).append(record)
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        (**self).swap_ref(name, expected, new)
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        (**self).append_and_swap(record, name, expected, new)
    }
}

impl<T: MetadataStore + ?Sized> MetadataStore for Arc<T> {
    fn begin_group(&self) -> Result<()> {
        (**self).begin_group()
    }

    fn end_group(&self) -> Result<()> {
        (**self).end_group()
    }

    fn abort_group(&self) -> Result<()> {
        (**self).abort_group()
    }

    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        (**self).replay(each)
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        (**self).append(record)
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        (**self).swap_ref(name, expected, new)
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        (**self).append_and_swap(record, name, expected, new)
    }
}

/// Checks a batch before anything in it is stored: only blobs and trees, each
/// hashing to its id. Every [`ObjectStore`] applies this to a batch before it
/// stores any of it, so all of them refuse the same objects the same way.
///
/// # Errors
///
/// Returns [`Error::Malformed`] for a kind other than blob or tree, and
/// [`Error::CorruptObject`] for an object that does not hash to its id.
pub fn check_batch(objects: &[NewObject<'_>]) -> Result<()> {
    for object in objects {
        if object.kind == ObjectKind::Changeset {
            return Err(Error::Malformed {
                what: "object",
                reason: "changesets live in the log, not the object store",
            });
        }
        let actual = object_id(object.kind, object.payload);
        if actual != object.id {
            return Err(Error::CorruptObject {
                expected: object.id,
                actual,
            });
        }
    }
    Ok(())
}

/// The error for a log record whose number does not follow the last.
pub(crate) fn out_of_order(lsn: u64, last: u64) -> Error {
    Error::Storage {
        operation: "append",
        message: format!("log record {lsn} does not follow {last}"),
    }
}

#[cfg(test)]
mod test;
