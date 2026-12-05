//! The regression check: budgets on *relative* cost.
//!
//! A benchmark that compares milliseconds against a number from another
//! machine, or another day, fails for reasons that are not regressions. These
//! budgets compare two cells **of the same run**: Graftwood against git on the
//! same machine in the same minute, or one Graftwood scenario against another.
//! Each cell is its fastest run (the one least disturbed by the rest of the
//! machine), and the limits are loose: they are set far enough from today's
//! measurements that noise does not trip them, and close enough that losing an
//! optimization does.
//!
//! The limits assume a fixture of a thousand files or more. On a tiny one the
//! fixed costs (starting a server, a process per `git` command) dominate and
//! Graftwood's ratios are worse: the CI smoke run on twenty files measured durable
//! import at 0.69 of git's, so it does not pass `--check`.
//!
//! The budgets and what each guards:
//!
//! | Budget | Measured (1,000 files, a laptop) | Limit | Guards |
//! | --- | ---: | ---: | --- |
//! | durable import / git | 0.11 | 0.5 | the segment object store |
//! | durable full clone / git | 0.15 | 0.6 | reads, and the parallel checkout |
//! | durable sparse clone / git | 0.07 | 0.6 | the same, for a slice |
//! | durable commit / git | 0.3 to 1.2 | 3.0 | the commit path |
//! | 8 concurrent commits / 1 commit | 4 | 10 | group commit |
//! | watched commit / unwatched, 10k files | 0.35 (Linux), 0.9 (macOS) | 0.5 | the change journal |
//! | watched status / unwatched, 10k files | 0.17 (Linux), 1.0 (macOS) | 0.5 | the change journal |
//!
//! The last is not against git, which has no server to land on: it is the cost
//! of eight writers in units of one writer, which was 8.5 before writers shared
//! a flush and is 4 now.
//!
//! The last two compare a working copy a node daemon watches with one it does
//! not, and apply only to a fixture of ten thousand files or more
//! ([`Budget::min_files`]): on a thousand, the walk they save is cheaper than the
//! daemon's own round trips. What the journal saves is the walk, and what it
//! costs is a round trip to the daemon that waits for the platform's watcher to
//! confirm it is caught up. On Linux that wait is a fraction of a millisecond. On
//! macOS it is about eleven, which is more than a walk of ten thousand files
//! costs there, so the two budgets are not met on a laptop and are checked on
//! the Linux runner.

use crate::{Report, Result, Scenario};

/// One limit: `scenario` on `backend`, divided by `against_scenario` on
/// `against_backend`, must not exceed `limit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    /// What each limit guards, in a few words, for the failure message.
    pub name: &'static str,
    /// The numerator's scenario.
    pub scenario: Scenario,
    /// The numerator's backend.
    pub backend: &'static str,
    /// The denominator's scenario.
    pub against_scenario: Scenario,
    /// The denominator's backend.
    pub against_backend: &'static str,
    /// The largest allowed ratio.
    pub limit: f64,
    /// The fewest files in the fixture for which the budget applies; a smaller
    /// fixture skips it.
    pub min_files: usize,
}

/// The budgets, as the table in the module documentation lists them.
pub const BUDGETS: [Budget; 7] = [
    against_git(
        "durable import is not slower than half of git",
        Scenario::Import,
        0.5,
    ),
    against_git(
        "durable full clone stays well ahead of git",
        Scenario::FullClone,
        0.6,
    ),
    against_git(
        "durable sparse clone stays well ahead of git",
        Scenario::SparseClone,
        0.6,
    ),
    against_git(
        "durable commit stays within 3× of git",
        Scenario::CommitOneFile,
        3.0,
    ),
    Budget {
        name: "eight concurrent commits cost under ten times one (group commit)",
        scenario: Scenario::ConcurrentCommits,
        backend: "graftwood-durable",
        against_scenario: Scenario::CommitOneFile,
        against_backend: "graftwood-durable",
        limit: 10.0,
        min_files: 0,
    },
    watched(
        "a watched commit costs at most half an unwatched one (the change journal)",
        Scenario::CommitOneFileWatched,
        Scenario::CommitOneFile,
    ),
    watched(
        "a watched status costs at most half an unwatched one (the change journal)",
        Scenario::StatusWatched,
        Scenario::Status,
    ),
];

/// A budget on a watched scenario against its unwatched twin, for a fixture big
/// enough that the walk the journal saves is worth more than the daemon's round
/// trips.
const fn watched(name: &'static str, scenario: Scenario, against: Scenario) -> Budget {
    Budget {
        name,
        scenario,
        backend: "graftwood-durable",
        against_scenario: against,
        against_backend: "graftwood-durable",
        limit: 0.5,
        min_files: 10_000,
    }
}

const fn against_git(name: &'static str, scenario: Scenario, limit: f64) -> Budget {
    Budget {
        name,
        scenario,
        backend: "graftwood-durable",
        against_scenario: scenario,
        against_backend: "git",
        limit,
        min_files: 0,
    }
}

/// Checks `report` against `budgets` and returns one message per budget that
/// is over its limit. A budget whose cells were not measured, or whose fixture
/// is smaller than [`Budget::min_files`], is skipped.
///
/// # Errors
///
/// Returns [`crate::Error::ZeroRuns`] when a measurement has no runs.
pub fn violations(report: &Report, budgets: &[Budget]) -> Result<Vec<String>> {
    let mut over = Vec::new();
    for budget in budgets {
        if report.files < budget.min_files {
            continue;
        }
        let cell = |scenario, backend| {
            report
                .measurements
                .iter()
                .find(|m| m.scenario == scenario && m.backend == backend)
        };
        let (Some(top), Some(bottom)) = (
            cell(budget.scenario, budget.backend),
            cell(budget.against_scenario, budget.against_backend),
        ) else {
            continue;
        };
        let (top, bottom) = (top.min()?, bottom.min()?);
        if bottom.is_zero() {
            continue;
        }
        let ratio = top.as_secs_f64() / bottom.as_secs_f64();
        if ratio > budget.limit {
            over.push(format!(
                "{}: {} on {} took {:.1} ms against {} on {} at {:.1} ms, a ratio of {ratio:.2}; the limit is {}",
                budget.name,
                budget.scenario,
                budget.backend,
                top.as_secs_f64() * 1000.0,
                budget.against_scenario,
                budget.against_backend,
                bottom.as_secs_f64() * 1000.0,
                budget.limit
            ));
        }
    }
    Ok(over)
}

#[cfg(test)]
mod test;
