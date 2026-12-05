//! The node-local object store: every object a working copy on this machine
//! has needed, fetched from the server once.
//!
//! Objects are immutable and named by their content, so a copy can be served
//! to anyone without asking the server anything. This module is the logic of
//! that, apart from HTTP: [`Objects::lookup`] says what the store already
//! holds and what must be fetched; [`Lead::fill`] takes what the server
//! answered, checks every object against its id, stores it, and tells whoever
//! was waiting for it.
//!
//! **One fetch per object.** When two requests want an object the store does
//! not hold, the first *leads* it, fetching it from the server, and the second
//! *follows*, waiting for the leader's answer. Eight working copies cloning the
//! same snapshot at once cost the server one fetch of each object, not eight.
//! Leaders always finish their own fetch before waiting on anyone else's, so
//! no two requests can wait for each other.
//!
//! **Nothing unchecked is kept or served.** The server's frames carry no kind,
//! so an object is checked by hashing it as a blob and as a tree and seeing
//! which, if either, is the id it was asked for by. One that is neither is
//! refused, stored nowhere, and fails every request waiting for it.
//!
//! **The store is a cache.** It is opened without flushing
//! (`Durability::Cache`) and kept within a bound (`generations/mod.rs`); losing
//! it, or part of it, costs a refetch. An
//! object found damaged is fetched again but not replaced: the segment store
//! never overwrites an id it holds, so the damaged copy stays until its
//! generation is dropped.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use graftwood::Forwarded;
use graftwood_core::{NewObject, ObjectId, ObjectKind, ObjectStore, decode_frames, object_id};

/// Why an object could not be had from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The server answered with an error, which is passed back unchanged.
    Upstream(Forwarded),
    /// The server could not be reached.
    Unreachable(String),
    /// The daemon was at its limit of requests to the server.
    Busy,
    /// The server sent bytes that are not what the id names.
    Forged(ObjectId),
    /// The server's answer did not include an object that was asked for.
    Missing(ObjectId),
    /// The request that was fetching the object went away before it answered.
    Abandoned,
}

/// What a request for one object came to.
pub(crate) type Outcome = Result<Arc<[u8]>, Arc<Failure>>;

/// One object being fetched, and whoever is waiting for it.
#[derive(Debug, Default)]
pub(crate) struct Flight {
    outcome: Mutex<Option<Outcome>>,
    done: Condvar,
}

impl Flight {
    fn complete(&self, outcome: Outcome) {
        let mut slot = lock(&self.outcome);
        if slot.is_none() {
            *slot = Some(outcome);
        }
        self.done.notify_all();
    }

    fn wait(&self) -> Outcome {
        let mut slot = lock(&self.outcome);
        loop {
            if let Some(outcome) = slot.as_ref() {
                return outcome.clone();
            }
            slot = self.done.wait(slot).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// The node's objects.
#[derive(Debug)]
pub(crate) struct Objects {
    store: Box<dyn ObjectStore>,
    flights: Mutex<HashMap<ObjectId, Arc<Flight>>>,
}

/// What a request for some objects found.
#[derive(Debug)]
pub(crate) struct Plan {
    /// The objects the store held.
    pub(crate) found: HashMap<ObjectId, Arc<[u8]>>,
    /// The objects this request must fetch, if there are any.
    pub(crate) lead: Option<Lead>,
    /// The objects another request is already fetching.
    pub(crate) follow: Vec<(ObjectId, Arc<Flight>)>,
}

/// The right to fetch some objects, and the duty to answer for them.
///
/// Dropping a `Lead` without filling it fails every object it still owes, so
/// nobody waits for a fetch that will never happen.
#[derive(Debug)]
pub(crate) struct Lead {
    objects: Arc<Objects>,
    owed: Vec<(ObjectId, Arc<Flight>)>,
}

impl Objects {
    /// A node store over `store`.
    pub(crate) fn new(store: impl ObjectStore + 'static) -> Self {
        Self {
            store: Box::new(store),
            flights: Mutex::new(HashMap::new()),
        }
    }

    /// Sorts `ids` into what the store holds, what this request must fetch,
    /// and what another request is fetching.
    pub(crate) fn lookup(self: &Arc<Self>, ids: &[ObjectId]) -> Plan {
        let mut seen = HashSet::new();
        let unique: Vec<ObjectId> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let mut found = HashMap::new();
        let mut missed = Vec::new();
        for id in unique {
            match self.store.get(id) {
                Ok(bytes) => {
                    found.insert(id, bytes);
                }
                // Missing, or damaged: either way the server has the answer.
                Err(_) => missed.push(id),
            }
        }
        let mut owed = Vec::new();
        let mut follow = Vec::new();
        let mut flights = lock(&self.flights);
        for id in missed {
            // A leader may have finished since the store was asked.
            if let Ok(bytes) = self.store.get(id) {
                found.insert(id, bytes);
            } else if let Some(flight) = flights.get(&id) {
                follow.push((id, Arc::clone(flight)));
            } else {
                let flight = Arc::new(Flight::default());
                flights.insert(id, Arc::clone(&flight));
                owed.push((id, flight));
            }
        }
        drop(flights);
        let lead = (!owed.is_empty()).then(|| Lead {
            objects: Arc::clone(self),
            owed,
        });
        Plan {
            found,
            lead,
            follow,
        }
    }

    /// Stores the blobs of an upload the server accepted. A frame that is not
    /// the blob it claims to be is skipped, and a store that cannot write is
    /// not an error: this is only a cache.
    pub(crate) fn remember_blobs(&self, frames: &[u8]) {
        let Ok(frames) = decode_frames(frames) else {
            return;
        };
        let blobs: Vec<NewObject<'_>> = frames
            .iter()
            .filter(|&&(id, payload)| object_id(ObjectKind::Blob, payload) == id)
            .map(|&(id, payload)| NewObject::new(id, ObjectKind::Blob, payload))
            .collect();
        if !blobs.is_empty() {
            let _ = self.store.put_all(&blobs);
        }
    }

    /// Takes `id` out of the table of fetches in progress.
    fn finish(&self, id: ObjectId) {
        lock(&self.flights).remove(&id);
    }
}

impl Lead {
    /// The objects to fetch from the server.
    pub(crate) fn ids(&self) -> Vec<ObjectId> {
        self.owed.iter().map(|(id, _)| *id).collect()
    }

    /// Takes the server's answer to a fetch of [`Lead::ids`]: checks each
    /// object against its id, stores the ones that pass, answers everyone
    /// waiting, and returns what each of these objects came to.
    pub(crate) fn fill(
        mut self,
        fetched: Result<Forwarded, Failure>,
    ) -> HashMap<ObjectId, Outcome> {
        let owed = std::mem::take(&mut self.owed);
        let objects = Arc::clone(&self.objects);
        let mut outcomes: HashMap<ObjectId, Outcome> = HashMap::new();
        match fetched {
            Err(failure) => {
                let failure = Arc::new(failure);
                for (id, _) in &owed {
                    outcomes.insert(*id, Err(Arc::clone(&failure)));
                }
            }
            Ok(answer) if answer.status != 200 => {
                let failure = Arc::new(Failure::Upstream(answer));
                for (id, _) in &owed {
                    outcomes.insert(*id, Err(Arc::clone(&failure)));
                }
            }
            Ok(answer) => outcomes = objects.verify_and_store(&owed, &answer.body),
        }
        for (id, flight) in owed {
            let outcome = outcomes
                .get(&id)
                .cloned()
                .unwrap_or_else(|| Err(Arc::new(Failure::Missing(id))));
            outcomes.insert(id, outcome.clone());
            // Stored first, so a request arriving once the flight is gone finds
            // the object in the store.
            flight.complete(outcome);
            objects.finish(id);
        }
        outcomes
    }
}

impl Drop for Lead {
    fn drop(&mut self) {
        for (id, flight) in self.owed.drain(..) {
            flight.complete(Err(Arc::new(Failure::Abandoned)));
            self.objects.finish(id);
        }
    }
}

impl Objects {
    /// Checks the frames of a server answer against the ids owed, stores the
    /// objects that pass, and says what each owed id came to.
    fn verify_and_store(
        &self,
        owed: &[(ObjectId, Arc<Flight>)],
        body: &[u8],
    ) -> HashMap<ObjectId, Outcome> {
        let mut outcomes: HashMap<ObjectId, Outcome> = HashMap::new();
        let Ok(frames) = decode_frames(body) else {
            for (id, _) in owed {
                outcomes.insert(*id, Err(Arc::new(Failure::Forged(*id))));
            }
            return outcomes;
        };
        let wanted: HashSet<ObjectId> = owed.iter().map(|(id, _)| *id).collect();
        let mut passed: Vec<(ObjectId, ObjectKind, Arc<[u8]>)> = Vec::new();
        for (id, payload) in frames {
            // Frames for objects nobody asked for are not ours to keep.
            if !wanted.contains(&id) || outcomes.contains_key(&id) {
                continue;
            }
            match kind_of(id, payload) {
                Some(kind) => {
                    let bytes: Arc<[u8]> = Arc::from(payload);
                    outcomes.insert(id, Ok(Arc::clone(&bytes)));
                    passed.push((id, kind, bytes));
                }
                None => {
                    outcomes.insert(id, Err(Arc::new(Failure::Forged(id))));
                }
            }
        }
        let batch: Vec<NewObject<'_>> = passed
            .iter()
            .map(|(id, kind, bytes)| NewObject::new(*id, *kind, bytes))
            .collect();
        if !batch.is_empty() {
            // A store that cannot write still lets this request be answered.
            let _ = self.store.put_all(&batch);
        }
        outcomes
    }
}

/// Waits for the objects other requests are fetching, and returns what each
/// came to. Call it only after finishing your own fetch.
pub(crate) fn wait_for(follow: &[(ObjectId, Arc<Flight>)]) -> HashMap<ObjectId, Outcome> {
    follow
        .iter()
        .map(|(id, flight)| (*id, flight.wait()))
        .collect()
}

/// Whether `payload` is the blob or the tree that `id` names, and which.
fn kind_of(id: ObjectId, payload: &[u8]) -> Option<ObjectKind> {
    [ObjectKind::Blob, ObjectKind::Tree]
        .into_iter()
        .find(|&kind| object_id(kind, payload) == id)
}

/// Locks, ignoring poisoning: what these mutexes guard is a table or a slot
/// that a panicking holder cannot leave half-updated in a way that matters.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod test;
