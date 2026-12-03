//! Derived data: values computed per changeset from the changeset and its
//! parents' values, never stored in the changeset itself.
//!
//! A [`DerivedKind`] names a value, versions it, and computes it with a pure
//! function. A [`DerivedStore`] holds one kind's values, keyed by
//! `(kind, version, changeset id)`. Eager kinds are derived inside
//! `Repository::create_changeset`, before the append is acknowledged, so every
//! visible changeset has them. Values live in memory and can be rebuilt from
//! the log; persisting them is phase 4's job. See `README.md` for the design.
//!
//! Kinds today: [`Generation`]. The root tree predates this framework and
//! stays in the log entry.

mod generation;
mod types;

use std::collections::HashMap;
use std::marker::PhantomData;

use graftwood_proto::{Changeset, ObjectId};

use crate::{Error, Result};
pub(crate) use generation::Generation;
pub(crate) use types::{DerivedKey, DerivedKind};

/// One kind's values, one per changeset.
#[derive(Debug)]
pub(crate) struct DerivedStore<K: DerivedKind> {
    values: HashMap<DerivedKey, K::Value>,
    kind: PhantomData<K>,
}

impl<K: DerivedKind> DerivedStore<K> {
    /// An empty store.
    pub(crate) fn new() -> Self {
        Self {
            values: HashMap::new(),
            kind: PhantomData,
        }
    }

    /// The key `changeset`'s value of this kind is stored under.
    pub(crate) fn key(changeset: ObjectId) -> DerivedKey {
        DerivedKey::new(K::NAME, K::VERSION, changeset)
    }

    /// The stored value for `changeset`, if it has one.
    pub(crate) fn get(&self, changeset: ObjectId) -> Option<&K::Value> {
        self.values.get(&Self::key(changeset))
    }

    /// Computes the value for `changeset` from its parents' stored values,
    /// without storing it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] naming the first parent without a value.
    /// The log is topological, so that only happens for a changeset whose
    /// parents were never appended.
    pub(crate) fn derive(&self, changeset: &Changeset) -> Result<K::Value> {
        let parents = changeset
            .parents
            .iter()
            .map(|&parent| self.get(parent).ok_or(Error::NotFound(parent)))
            .collect::<Result<Vec<_>>>()?;
        Ok(K::derive(changeset, &parents))
    }

    /// Stores `changeset`'s value.
    pub(crate) fn insert(&mut self, changeset: ObjectId, value: K::Value) {
        self.values.insert(Self::key(changeset), value);
    }
}

#[cfg(test)]
mod test;
