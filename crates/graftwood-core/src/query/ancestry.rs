//! `IsAncestor` and `MergeBase` (`docs/specs/graftwood-api.md#history-and-ancestry`).
//!
//! Both walk parents in generation order, newest first. A changeset's
//! generation is greater than every parent's, so by the time the walk reaches
//! a changeset it has already visited every descendant of it that the walk
//! will ever visit. That ordering is what lets each search stop early.

use std::cmp::{Ordering, Reverse};
use std::collections::hash_map::Entry;
use std::collections::{BinaryHeap, HashMap, HashSet};

use graftwood_proto::ObjectId;

use super::History;
use crate::Result;

/// Whether `ancestor` is reachable from `descendant` through any parents. A
/// changeset is its own ancestor.
///
/// Returns early on equal ids and when the generations rule it out, tries the
/// O(log n) first-parent lift, and otherwise searches every parent from
/// `descendant` newest first, never below `ancestor`'s generation.
///
/// # Errors
///
/// Returns [`crate::Error::NotFound`] when either id is not a changeset.
pub(crate) fn is_ancestor(
    history: &impl History,
    ancestor: ObjectId,
    descendant: ObjectId,
) -> Result<bool> {
    let target = history.generation(ancestor)?;
    if history.generation(descendant)? <= target {
        return Ok(ancestor == descendant);
    }
    if history.is_first_parent_ancestor(ancestor, descendant)? {
        return Ok(true);
    }
    let mut queue = BinaryHeap::from([Newest::new(history, descendant)?]);
    let mut seen = HashSet::from([descendant]);
    while let Some(Newest { id, .. }) = queue.pop() {
        if id == ancestor {
            return Ok(true);
        }
        for &parent in history.parents(id)? {
            if history.generation(parent)? >= target && seen.insert(parent) {
                queue.push(Newest::new(history, parent)?);
            }
        }
    }
    Ok(false)
}

/// The best common ancestor of `a` and `b`: the one with the highest
/// generation, ties broken by the lowest log position. `None` when the two
/// share no ancestor, which cannot happen within one repository: every
/// changeset descends from its one root.
///
/// The walk paints changesets as reachable from `a`, from `b`, or both, newest
/// first, and stops at the first one painted both ways. A changeset is reached
/// only after all its painted descendants, so its paint is final by then, and
/// nothing below the merge base is ever expanded.
///
/// # Errors
///
/// Returns [`crate::Error::NotFound`] when either id is not a changeset.
pub(crate) fn merge_base(
    history: &impl History,
    a: ObjectId,
    b: ObjectId,
) -> Result<Option<ObjectId>> {
    let mut paint = HashMap::from([(a, Paint::A)]);
    let mut queue = BinaryHeap::from([Newest::new(history, a)?]);
    match paint.entry(b) {
        Entry::Occupied(mut entry) => *entry.get_mut() = entry.get().with(Paint::B),
        Entry::Vacant(entry) => {
            entry.insert(Paint::B);
            queue.push(Newest::new(history, b)?);
        }
    }
    while let Some(Newest { id, .. }) = queue.pop() {
        let color = paint[&id];
        if color == Paint::Both {
            return Ok(Some(id));
        }
        for &parent in history.parents(id)? {
            match paint.entry(parent) {
                Entry::Occupied(mut entry) => *entry.get_mut() = entry.get().with(color),
                Entry::Vacant(entry) => {
                    entry.insert(color);
                    queue.push(Newest::new(history, parent)?);
                }
            }
        }
    }
    Ok(None)
}

/// Which side a changeset was reached from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    A,
    B,
    Both,
}

impl Paint {
    fn with(self, other: Self) -> Self {
        if self == other { self } else { Self::Both }
    }
}

/// A queued changeset, ordered so the heap pops the highest generation
/// first, then the lowest log position.
#[derive(Debug, PartialEq, Eq)]
struct Newest {
    rank: (u64, Reverse<u64>),
    id: ObjectId,
}

impl Newest {
    fn new(history: &impl History, id: ObjectId) -> Result<Self> {
        Ok(Self {
            rank: (history.generation(id)?, Reverse(history.lsn(id)?)),
            id,
        })
    }
}

impl Ord for Newest {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank.cmp(&other.rank)
    }
}

impl PartialOrd for Newest {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
