//! First-parent skip lists, and the first-parent lift they make O(log n).
//!
//! Entry `k` of a changeset's skip list is its first-parent ancestor at
//! distance `2^k`, so entry 0 is the first parent and entry `k` is entry
//! `k-1`'s own entry `k-1`. Deriving a list reads one older list per entry, so
//! an append reads O(log n) lists and stores at most 64 ids.
//!
//! Generation strictly decreases along a first-parent line, so "is `a` on
//! `d`'s first-parent line?" is a binary lift: from the highest level down,
//! jump whenever the target's generation is still at least `a`'s. The walk
//! ends at the oldest ancestor on the line with a generation at least `a`'s,
//! which is `a` exactly when `a` is on the line.

use graftwood_proto::{Changeset, ObjectId};

use super::{DerivedKind, Parents, Values};
use crate::{Error, Result};

/// The first-parent skip-list kind.
#[derive(Debug)]
pub(crate) struct SkipList;

impl DerivedKind for SkipList {
    const NAME: &'static str = "first-parent-skip-list";
    const VERSION: u32 = 1;
    const PARENTS: Parents = Parents::First;
    type Value = Vec<ObjectId>;

    fn derive(
        changeset: &Changeset,
        _parents: &[&Vec<ObjectId>],
        values: &impl Values<Vec<ObjectId>>,
    ) -> Result<Vec<ObjectId>> {
        let Some(&first) = changeset.parents.first() else {
            return Ok(Vec::new());
        };
        let mut skip = vec![first];
        loop {
            let level = skip.len() - 1;
            let reached = skip[level];
            let list = values.value(reached).ok_or(Error::NotFound(reached))?;
            match list.get(level) {
                Some(&next) => skip.push(next),
                None => return Ok(skip),
            }
        }
    }
}

/// Whether `ancestor` is on `descendant`'s first-parent line, a changeset
/// being on its own.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when either changeset, or any changeset the
/// lift reaches, has no generation or skip list.
pub(crate) fn is_first_parent_ancestor(
    generations: &impl Values<u64>,
    skips: &impl Values<Vec<ObjectId>>,
    ancestor: ObjectId,
    descendant: ObjectId,
) -> Result<bool> {
    let generation = |id| generations.value(id).copied().ok_or(Error::NotFound(id));
    let skip = |id| skips.value(id).ok_or(Error::NotFound(id));
    let target = generation(ancestor)?;
    generation(descendant)?;
    let mut current = descendant;
    for level in (0..skip(current)?.len()).rev() {
        if let Some(&next) = skip(current)?.get(level)
            && generation(next)? >= target
        {
            current = next;
        }
    }
    Ok(current == ancestor)
}
