//! What an import is told, and what it reports.

use std::collections::BTreeMap;

use graftwood_core::ObjectId;

use crate::git::plan::Options;
use crate::git::tree::{Reason, Skip};

/// How many examples of each kind of skip the summary keeps.
const EXAMPLES: usize = 5;

/// How an import runs.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    /// How commits become changesets.
    pub(crate) plan: Options,
    /// Read everything and report, write nothing.
    pub(crate) dry_run: bool,
    /// How many commits are planned, uploaded, created, and then recorded in
    /// the ref together. A killed import resumes from the last one recorded.
    pub(crate) window: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            plan: Options::default(),
            dry_run: false,
            window: 500,
        }
    }
}

/// What was left out for one reason.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Skipped {
    /// How many entries.
    pub(crate) count: usize,
    /// The paths of the first few.
    pub(crate) examples: Vec<String>,
}

/// What an import did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Summary {
    /// Commits on the first-parent line that were looked at.
    pub(crate) commits: usize,
    /// Changesets created and recorded in the ref, or, in a dry run, that
    /// would have been.
    pub(crate) created: usize,
    /// Commits that changed nothing this import carries, so made no
    /// changeset.
    pub(crate) without_changeset: usize,
    /// Everything left out, by reason.
    pub(crate) skipped: BTreeMap<Reason, Skipped>,
    /// Changesets created and then not recorded, because another import
    /// moved the ref first. They are in the log and harmless.
    pub(crate) orphaned: usize,
    /// What the ref points at afterwards, or `None` if it does not exist.
    pub(crate) tip: Option<ObjectId>,
}

impl Summary {
    /// Counts the skips of one commit.
    pub(crate) fn skip(&mut self, skips: &[Skip]) {
        for skip in skips {
            let entry = self.skipped.entry(skip.reason).or_default();
            entry.count += 1;
            if entry.examples.len() < EXAMPLES {
                entry.examples.push(skip.path.clone());
            }
        }
    }

    /// How many entries were left out in all.
    pub(crate) fn skipped_total(&self) -> usize {
        self.skipped.values().map(|skipped| skipped.count).sum()
    }

    /// Adds what another window did.
    pub(crate) fn absorb(&mut self, other: Self) {
        self.commits += other.commits;
        self.created += other.created;
        self.without_changeset += other.without_changeset;
        for (reason, skipped) in other.skipped {
            let entry = self.skipped.entry(reason).or_default();
            entry.count += skipped.count;
            for example in skipped.examples {
                if entry.examples.len() < EXAMPLES {
                    entry.examples.push(example);
                }
            }
        }
    }
}
