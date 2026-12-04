//! `Land`: moving a ref to include a changeset, absorbing lost races.
//!
//! Each attempt reads the ref's tip, plans a rebase of the *original*
//! changeset onto it, and then, under the write lock, appends the planned
//! changeset and swaps the ref only if it still points at the tip that was
//! read. Planning, the expensive step, runs under the read lock beside every
//! other reader; only the check, the append, and the swap are exclusive, and
//! they touch one changeset and one ref. A lost race retries from the new tip;
//! a conflict ends the call at once.
//!
//! The loop is written against the crate-private [`Landing`] trait so a test
//! can move the ref between its steps and force a lost race deterministically.
//! `RwLock<Repository>` implements it.

use std::cell::RefCell;
use std::sync::{PoisonError, RwLock};

use graftwood_proto::{LandRequest, LandResponse, ObjectId, RefValue};

use super::RebasePlan;
use super::types::Attempt;
use crate::{Error, Repository, Result};

/// How many attempts a `Land` makes when it does not say.
const DEFAULT_ATTEMPTS: u32 = 10;

/// The most attempts a `Land` may ask for.
const MAX_ATTEMPTS: u32 = 100;

/// The steps of one landing attempt, so a test can interleave another writer
/// between them.
pub(crate) trait Landing {
    /// The ref's current value, or [`Error::NoSuchRef`].
    fn tip(&self, name: &str) -> Result<RefValue>;
    /// Whether `ancestor` is reachable from `descendant`.
    fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool>;
    /// Plans rebasing `changeset` onto `onto`, appending nothing.
    fn plan(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan>;
    /// Appends what the plan calls for and moves `name` from `tip` to it, as
    /// one step, or reports that the ref no longer points at `tip`.
    fn commit_if_tip(&self, name: &str, tip: ObjectId, plan: RebasePlan) -> Result<Attempt>;
}

impl Landing for RwLock<Repository> {
    fn tip(&self, name: &str) -> Result<RefValue> {
        self.read()
            .unwrap_or_else(PoisonError::into_inner)
            .get_ref(name)
    }

    fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        self.read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_ancestor(ancestor, descendant)
    }

    fn plan(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan> {
        self.read()
            .unwrap_or_else(PoisonError::into_inner)
            .plan_rebase(changeset, onto)
    }

    fn commit_if_tip(&self, name: &str, tip: ObjectId, plan: RebasePlan) -> Result<Attempt> {
        self.write()
            .unwrap_or_else(PoisonError::into_inner)
            .commit_if_tip(name, tip, plan)
    }
}

/// Moves `request.ref_name` so that it includes `request.changeset`,
/// rebasing it onto the new tip after every lost race.
///
/// # Errors
///
/// Returns [`Error::LimitExceeded`] when `max_attempts` is zero or above 100,
/// [`Error::NoSuchRef`] for a missing ref, [`Error::NotFound`] for an unknown
/// changeset, [`Error::MergeConflict`] as soon as a rebase conflicts, and
/// [`Error::RefConflict`] when every attempt lost its race.
pub fn land(repository: &RwLock<Repository>, request: &LandRequest) -> Result<LandResponse> {
    land_with(repository, request)
}

/// A repository the caller already holds exclusively, as a [`Landing`]: every
/// step runs against the same state, so no other writer can move the ref
/// between them and an attempt never loses.
impl Landing for RefCell<&mut Repository> {
    fn tip(&self, name: &str) -> Result<RefValue> {
        self.borrow().get_ref(name)
    }

    fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        self.borrow().is_ancestor(ancestor, descendant)
    }

    fn plan(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan> {
        self.borrow().plan_rebase(changeset, onto)
    }

    fn commit_if_tip(&self, name: &str, tip: ObjectId, plan: RebasePlan) -> Result<Attempt> {
        self.borrow_mut().commit_if_tip(name, tip, plan)
    }
}

impl Repository {
    /// Moves `request.ref_name` so that it includes `request.changeset`,
    /// rebasing it onto the tip when it has moved, like [`land`], for a caller
    /// that already holds the repository exclusively. Nothing can move the ref
    /// between the steps, so the landing succeeds on its first attempt unless it
    /// conflicts. A server uses this to land many changesets in one write group.
    ///
    /// # Errors
    ///
    /// As for [`land`], except that [`Error::RefConflict`] cannot occur.
    pub fn land(&mut self, request: &LandRequest) -> Result<LandResponse> {
        land_with(&RefCell::new(self), request)
    }
}

/// The retry loop, over any [`Landing`]. It takes a trait object so there is
/// one compiled loop, whichever implementation a caller passes.
pub(crate) fn land_with(landing: &dyn Landing, request: &LandRequest) -> Result<LandResponse> {
    let max = request.max_attempts.unwrap_or(DEFAULT_ATTEMPTS);
    if max == 0 || max > MAX_ATTEMPTS {
        return Err(Error::LimitExceeded {
            limit: u64::from(MAX_ATTEMPTS),
        });
    }
    let (changeset, name) = (request.changeset, request.ref_name.as_str());
    let mut current = None;
    for attempt in 1..=max {
        let tip = landing.tip(name)?;
        if landing.is_ancestor(changeset, tip.target)? {
            return Ok(LandResponse::new(changeset, tip.version, false, attempt));
        }
        let plan = landing.plan(changeset, tip.target)?;
        if plan == RebasePlan::Unchanged(tip.target) {
            // Every change is already on the tip.
            return Ok(LandResponse::new(tip.target, tip.version, false, attempt));
        }
        match landing.commit_if_tip(name, tip.target, plan)? {
            Attempt::Won {
                landed,
                ref_version,
            } => return Ok(LandResponse::new(landed, ref_version, true, attempt)),
            Attempt::Lost { current: moved_to } => current = Some(moved_to),
        }
    }
    Err(Error::RefConflict {
        name: name.to_owned(),
        current,
    })
}
