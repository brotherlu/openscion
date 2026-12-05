//! Stores that fail on demand, for crash-recovery tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use graftwood_proto::{ObjectId, RefValue};

use crate::store::{LogRecord, MetadataStore, NewObject, ObjectStore, Replayed};
use crate::{Error, Result};

/// Where in a durable operation an injected fault strikes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultMode {
    /// The operation fails before it changes anything, as if the process died
    /// just before the write.
    BeforeWrite,
    /// The operation is carried out and then reports failure, as if the
    /// process died after the write but before it could answer.
    AfterWrite,
}

#[derive(Debug)]
struct State {
    fail_at: Option<(usize, FaultMode)>,
    count: AtomicUsize,
    trace: Mutex<Vec<&'static str>>,
}

/// Counts the durable operations of the stores it is shared with, and fails
/// the chosen one. Clones share one count, so one plan covers an object store
/// and a metadata store together.
#[derive(Debug, Clone)]
pub struct Faults {
    state: Arc<State>,
}

impl Faults {
    /// Never fails; only counts and records operations.
    #[must_use]
    pub fn never() -> Self {
        Self::with(None)
    }

    /// Fails the `n`th durable operation, counting from 1, in `mode`.
    #[must_use]
    pub fn at(n: usize, mode: FaultMode) -> Self {
        Self::with(Some((n, mode)))
    }

    fn with(fail_at: Option<(usize, FaultMode)>) -> Self {
        Self {
            state: Arc::new(State {
                fail_at,
                count: AtomicUsize::new(0),
                trace: Mutex::new(Vec::new()),
            }),
        }
    }

    /// How many durable operations have been attempted.
    #[must_use]
    pub fn operations(&self) -> usize {
        self.state.count.load(Ordering::SeqCst)
    }

    /// The names of the durable operations attempted, in order.
    #[must_use]
    pub fn trace(&self) -> Vec<&'static str> {
        self.state
            .trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records an operation and says whether, and how, it must fail.
    fn next(&self, operation: &'static str) -> Option<FaultMode> {
        self.state
            .trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(operation);
        let n = self.state.count.fetch_add(1, Ordering::SeqCst) + 1;
        self.state
            .fail_at
            .and_then(|(at, mode)| (at == n).then_some(mode))
    }

    /// Runs `operation`, honoring the fault plan.
    fn run<T>(&self, name: &'static str, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        match self.next(name) {
            None => operation(),
            Some(FaultMode::BeforeWrite) => Err(injected(name)),
            Some(FaultMode::AfterWrite) => {
                operation()?;
                Err(injected(name))
            }
        }
    }
}

fn injected(operation: &'static str) -> Error {
    Error::Storage {
        operation,
        message: "injected fault".to_owned(),
    }
}

/// An [`ObjectStore`] whose `put_all` can be made to fail.
#[derive(Debug)]
pub struct FaultyObjectStore<S> {
    inner: S,
    faults: Faults,
}

impl<S: ObjectStore> FaultyObjectStore<S> {
    /// Wraps `inner`, failing as `faults` says.
    #[must_use]
    pub fn new(inner: S, faults: Faults) -> Self {
        Self { inner, faults }
    }
}

impl<S: ObjectStore> ObjectStore for FaultyObjectStore<S> {
    fn begin_group(&self) -> Result<()> {
        self.faults.run("begin_group", || self.inner.begin_group())
    }

    fn end_group(&self) -> Result<()> {
        self.faults.run("end_group", || self.inner.end_group())
    }

    fn abort_group(&self) -> Result<()> {
        self.faults.run("abort_group", || self.inner.abort_group())
    }

    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        self.faults.run("put_all", || self.inner.put_all(objects))
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        self.inner.get(id)
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        self.inner.contains(id)
    }
}

/// A [`MetadataStore`] whose `append`, `swap_ref`, and `append_and_swap` can be
/// made to fail.
#[derive(Debug)]
pub struct FaultyMetadataStore<S> {
    inner: S,
    faults: Faults,
}

impl<S: MetadataStore> FaultyMetadataStore<S> {
    /// Wraps `inner`, failing as `faults` says.
    #[must_use]
    pub fn new(inner: S, faults: Faults) -> Self {
        Self { inner, faults }
    }
}

impl<S: MetadataStore> MetadataStore for FaultyMetadataStore<S> {
    fn begin_group(&self) -> Result<()> {
        self.faults
            .run("metadata_begin_group", || self.inner.begin_group())
    }

    fn end_group(&self) -> Result<()> {
        self.faults
            .run("metadata_end_group", || self.inner.end_group())
    }

    fn abort_group(&self) -> Result<()> {
        self.faults
            .run("metadata_abort_group", || self.inner.abort_group())
    }

    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        self.inner.replay(each)
    }

    fn append(&self, record: &LogRecord) -> Result<()> {
        self.faults.run("append", || self.inner.append(record))
    }

    fn swap_ref(&self, name: &str, expected: Option<ObjectId>, new: ObjectId) -> Result<RefValue> {
        self.faults
            .run("swap_ref", || self.inner.swap_ref(name, expected, new))
    }

    fn append_and_swap(
        &self,
        record: &LogRecord,
        name: &str,
        expected: Option<ObjectId>,
        new: ObjectId,
    ) -> Result<RefValue> {
        self.faults.run("append_and_swap", || {
            self.inner.append_and_swap(record, name, expected, new)
        })
    }
}
