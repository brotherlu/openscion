//! The in-memory stores: every object, the log, and the refs held in process
//! memory. They are the default `Repository` uses, and the reference
//! implementations the port conformance suites are written against.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use graftwood_proto::{ObjectId, ObjectKind, RefValue};

use super::{LogRecord, MetadataStore, NewObject, ObjectStore, Replayed};
use crate::{Error, Result, object_id};

/// Every object the server holds, in memory.
#[derive(Debug, Default)]
pub struct MemoryObjectStore {
    pub(super) state: RwLock<Objects>,
}

#[derive(Debug, Default)]
pub(super) struct Objects {
    objects: HashMap<ObjectId, Arc<[u8]>>,
    bytes: u64,
}

impl MemoryObjectStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Hashes `payload` as an object of `kind`, stores it, and returns its id.
    pub fn put(&self, kind: ObjectKind, payload: &[u8]) -> ObjectId {
        let id = object_id(kind, payload);
        self.insert(id, payload);
        id
    }

    /// Stores `payload` under `expected` after checking that it hashes to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptObject`] when the payload hashes to a different
    /// id; nothing is stored.
    pub fn put_verified(&self, kind: ObjectKind, expected: ObjectId, payload: &[u8]) -> Result<()> {
        let actual = object_id(kind, payload);
        if actual != expected {
            return Err(Error::CorruptObject { expected, actual });
        }
        self.insert(actual, payload);
        Ok(())
    }

    fn insert(&self, id: ObjectId, payload: &[u8]) {
        let mut state = self.state.write().unwrap_or_else(PoisonError::into_inner);
        if !state.objects.contains_key(&id) {
            state.bytes += payload.len() as u64;
            state.objects.insert(id, Arc::from(payload));
        }
    }

    /// The object's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no object has this id.
    pub fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state.objects.get(&id).cloned().ok_or(Error::NotFound(id))
    }

    /// Whether an object with this id is stored.
    #[must_use]
    pub fn contains(&self, id: ObjectId) -> bool {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state.objects.contains_key(&id)
    }

    /// The number of distinct objects stored.
    #[must_use]
    pub fn len(&self) -> usize {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state.objects.len()
    }

    /// Whether the store holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The total size of every stored payload, in bytes.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        let state = self.state.read().unwrap_or_else(PoisonError::into_inner);
        state.bytes
    }
}

impl ObjectStore for MemoryObjectStore {
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        super::check_batch(objects)?;
        for object in objects {
            self.insert(object.id, object.payload);
        }
        Ok(())
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        Self::get(self, id)
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        Ok(Self::contains(self, id))
    }
}

/// The log and the refs, in memory.
#[derive(Debug, Default)]
pub struct MemoryMetadataStore {
    pub(super) state: Mutex<Metadata>,
}

#[derive(Debug, Default)]
pub(super) struct Metadata {
    log: Vec<LogRecord>,
    refs: BTreeMap<String, RefValue>,
}

impl MemoryMetadataStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl MetadataStore for MemoryMetadataStore {
    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for record in &state.log {
            each(Replayed::Record(record.clone()))?;
        }
        for value in state.refs.values() {
            each(Replayed::Ref(value.clone()))?;
        }
        Ok(())
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let last = state.log.len() as u64;
        if record.info.lsn != last + 1 {
            return Err(super::out_of_order(record.info.lsn, last));
        }
        state.log.push(record.clone());
        Ok(())
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        swap(&mut state, name, expected, new)
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let last = state.log.len() as u64;
        if record.info.lsn != last + 1 {
            return Err(super::out_of_order(record.info.lsn, last));
        }
        // Check the swap before changing anything, so a loss appends nothing.
        check_swap(&state, name, expected)?;
        state.log.push(record.clone());
        swap(&mut state, name, expected, new)
    }
}

/// Fails with [`Error::RefConflict`] unless `name` holds `expected`.
fn check_swap(state: &Metadata, name: &str, expected: Option<ObjectId>) -> Result<()> {
    let current = state.refs.get(name);
    if current.map(|value| value.target) != expected {
        return Err(Error::RefConflict {
            name: name.to_owned(),
            current: current.map(|value| value.target),
        });
    }
    Ok(())
}

/// Moves a ref by compare-and-swap.
fn swap(
    state: &mut Metadata,
    name: &str,
    expected: Option<ObjectId>,
    new: ObjectId,
) -> Result<RefValue> {
    check_swap(state, name, expected)?;
    let version = state.refs.get(name).map_or(1, |value| value.version + 1);
    let value = RefValue::new(name, new, version);
    state.refs.insert(name.to_owned(), value.clone());
    Ok(value)
}
