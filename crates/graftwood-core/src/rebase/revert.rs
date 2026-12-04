//! `Revert`: undoing a changeset on top of any later snapshot.
//!
//! The inverse of a changeset `c` restores each path it changed to what its
//! base held, and a revert is a rebase of that inverse. The inverse is a
//! change *from* `c`'s snapshot, so `c` itself is the base the rules compare
//! against: a path the target changed since `c` conflicts, and a path the
//! target already restored is dropped.

use std::collections::BTreeMap;

use graftwood_proto::{Change, CreateChangeset, RevertRequest};

use super::plan::{Entry, lookup, replay};
use super::{RebasePlan, Source};
use crate::Result;

/// Plans undoing `request.changeset` on top of `request.onto`.
///
/// # Errors
///
/// Returns [`crate::Error::NotFound`] for an unknown changeset or target, and
/// [`crate::Error::MergeConflict`] listing every conflicting path.
pub(crate) fn plan_revert(source: &impl Source, request: &RevertRequest) -> Result<RebasePlan> {
    let stored = source.stored(request.changeset)?;
    let target = source.root_tree(request.onto)?;
    let before = match stored.parents.first() {
        Some(&parent) => Some(source.root_tree(parent)?),
        None => None,
    };
    let mut inverse = Vec::with_capacity(stored.changes.len());
    for change in &stored.changes {
        let path = change.path();
        // A directory the changeset replaced with a file comes back through
        // the `Delete`s of the files that were under it; here the file goes.
        inverse.push(match lookup(source, before, path)?.entry {
            Entry::File(kind, blob) => Change::Upsert {
                path: path.clone(),
                kind,
                blob,
            },
            Entry::Nothing | Entry::Dir(_) => Change::Delete { path: path.clone() },
        });
    }
    let after = source.root_tree(request.changeset)?;
    let kept = replay(source, &inverse, Some(after), target)?;
    if kept.is_empty() {
        return Ok(RebasePlan::Unchanged(request.onto));
    }
    let mut plan = CreateChangeset::new(
        vec![request.onto],
        kept,
        request.author.clone(),
        request.message.clone(),
    );
    plan.metadata = BTreeMap::from([("reverts".to_owned(), request.changeset.to_string())]);
    Ok(RebasePlan::Create(plan))
}
