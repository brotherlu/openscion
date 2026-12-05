//! The change journal of one working copy.
//!
//! A journal remembers, for each path under a root, the sequence number of the
//! latest event that touched it. A client that holds a sequence number asks
//! for every path touched since, and that list is complete: a path missing from
//! it has had no event. Whenever the journal cannot promise that, because
//! events were lost, or because it has forgotten the part the client needs, it
//! says so with a [`Rescan`] reason instead of a list, and the client scans the
//! whole tree.
//!
//! The journal is bounded. When it holds more paths than its bound it drops the
//! older half and remembers the highest sequence number it dropped, its
//! *floor*: a client holding a sequence number below the floor needs events the
//! journal no longer has.

use std::collections::HashMap;

use graftwood_core::{RepoPath, Rescan};

/// What is known to have happened under one root.
#[derive(Debug)]
pub(crate) struct Journal {
    /// The latest event's sequence number, by path.
    touched: HashMap<RepoPath, u64>,
    /// The most paths to keep.
    bound: usize,
    /// The highest sequence number dropped to stay within the bound.
    floor: u64,
    /// The latest moment events were known to be lost, and why.
    lost: Option<(u64, Rescan)>,
}

impl Journal {
    /// An empty journal that keeps at most `bound` paths.
    pub(crate) fn new(bound: usize) -> Self {
        Self {
            touched: HashMap::new(),
            bound: bound.max(2),
            floor: 0,
            lost: None,
        }
    }

    /// Records an event on `path` at `sequence`, which must be higher than
    /// every sequence recorded before.
    pub(crate) fn touch(&mut self, path: RepoPath, sequence: u64) {
        self.touched.insert(path, sequence);
        if self.touched.len() > self.bound {
            self.trim();
        }
    }

    /// Records that events were lost at `sequence`: every client holding an
    /// earlier sequence number must scan.
    pub(crate) fn lose(&mut self, reason: Rescan, sequence: u64) {
        self.lost = Some((sequence, reason));
        // Nothing before this can be answered, so there is no use keeping it.
        self.touched.clear();
        self.floor = sequence;
    }

    /// Every path touched after `since`, or why that cannot be promised.
    ///
    /// `registered` is the sequence number the journal started at: a `since`
    /// before it comes from before the working copy was watched.
    ///
    /// # Errors
    ///
    /// Returns [`Rescan::Unregistered`] for a `since` before `registered`, the
    /// reason events were lost if they were lost after `since`, and
    /// [`Rescan::JournalBound`] if the journal has dropped entries after
    /// `since`.
    pub(crate) fn since(&self, since: u64, registered: u64) -> Result<Vec<RepoPath>, Rescan> {
        if since < registered {
            return Err(Rescan::Unregistered);
        }
        if let Some((at, reason)) = self.lost
            && at > since
        {
            return Err(reason);
        }
        if self.floor > since {
            return Err(Rescan::JournalBound);
        }
        let mut paths: Vec<_> = self
            .touched
            .iter()
            .filter(|&(_, &sequence)| sequence > since)
            .map(|(path, _)| path.clone())
            .collect();
        paths.sort();
        Ok(paths)
    }

    /// Drops the older half of the paths and raises the floor to the highest
    /// sequence number dropped.
    fn trim(&mut self) {
        let mut sequences: Vec<u64> = self.touched.values().copied().collect();
        sequences.sort_unstable();
        let keep = self.bound / 2;
        let cutoff = sequences[sequences.len() - keep - 1];
        self.touched.retain(|_, sequence| *sequence > cutoff);
        self.floor = self.floor.max(cutoff);
    }

    /// How many paths are held.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.touched.len()
    }
}

#[cfg(test)]
mod test;
