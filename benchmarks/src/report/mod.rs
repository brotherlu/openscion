//! Collecting measurements and rendering them as a Markdown table.

use std::fmt::Write as _;
use std::time::Duration;

use crate::{Error, Result, Scenario};

/// All runs of one scenario on one backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measurement {
    /// The backend that ran, such as `git`.
    pub backend: &'static str,
    /// The scenario that ran.
    pub scenario: Scenario,
    /// The duration of every run, in run order.
    pub runs: Vec<Duration>,
}

impl Measurement {
    /// The median run time; the lower middle value for an even count.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroRuns`] when there are no runs.
    pub fn median(&self) -> Result<Duration> {
        let mut sorted = self.runs.clone();
        sorted.sort_unstable();
        sorted
            .get(sorted.len().saturating_sub(1) / 2)
            .copied()
            .ok_or(Error::ZeroRuns)
    }
}

impl Measurement {
    /// The fastest run: the least disturbed by whatever else the machine was
    /// doing, so the figure a regression check compares.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroRuns`] when there are no runs.
    pub fn min(&self) -> Result<Duration> {
        self.runs.iter().min().copied().ok_or(Error::ZeroRuns)
    }

    /// The slowest run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroRuns`] when there are no runs.
    pub fn max(&self) -> Result<Duration> {
        self.runs.iter().max().copied().ok_or(Error::ZeroRuns)
    }
}

/// A full benchmark run: what was measured and the fixture it ran on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    /// One-line description of the fixture, printed above the table.
    pub fixture: String,
    /// How many files the fixture has, for the chart's heading.
    pub files: usize,
    /// Every measurement, in the order it was taken.
    pub measurements: Vec<Measurement>,
}

impl Report {
    /// Renders the report as a Markdown table: one row per scenario, one
    /// median column per backend, and — when `git` is one of the backends —
    /// how many times faster each other backend is than git.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroRuns`] when a measurement has no runs.
    pub fn to_markdown(&self) -> Result<String> {
        let (backends, scenarios) = self.axes();
        let others: Vec<&str> = if backends.contains(&"git") {
            backends.iter().copied().filter(|b| *b != "git").collect()
        } else {
            Vec::new()
        };

        // Writing to a `String` cannot fail, so `write!` results are ignored.
        let mut out = format!("Fixture: {}\n\n| Scenario |", self.fixture);
        let mut rule = String::from("| --- |");
        for backend in &backends {
            let _ = write!(out, " {backend} |");
            rule.push_str(" ---: |");
        }
        for backend in &others {
            let _ = write!(out, " {backend} vs git |");
            rule.push_str(" ---: |");
        }
        let _ = writeln!(out, "\n{rule}");

        for scenario in scenarios {
            let _ = write!(out, "| {scenario} |");
            let mut medians = Vec::with_capacity(backends.len());
            for backend in &backends {
                let median = self.median(scenario, backend)?;
                match median {
                    Some(median) => {
                        let _ = write!(out, " {:.1} ms |", millis(median));
                    }
                    None => out.push_str(" — |"),
                }
                medians.push((*backend, median));
            }
            let git = medians
                .iter()
                .find(|(backend, _)| *backend == "git")
                .and_then(|(_, median)| *median);
            for backend in &others {
                let other = medians
                    .iter()
                    .find(|(name, _)| name == backend)
                    .and_then(|(_, median)| *median);
                match (git, other) {
                    (Some(git), Some(other)) if !other.is_zero() => {
                        let _ = write!(out, " {:.2}× |", millis(git) / millis(other));
                    }
                    _ => out.push_str(" — |"),
                }
            }
            out.push('\n');
        }
        Ok(out)
    }

    /// Renders how much each cell varied: the fastest and slowest of its runs.
    /// A median alone hides that the first and last runs of a scenario can differ
    /// by a factor of two, and a ratio to git built on one noisy run says nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ZeroRuns`] when a measurement has no runs.
    pub fn to_spread_markdown(&self) -> Result<String> {
        let (backends, scenarios) = self.axes();
        let mut out = String::from("| Scenario |");
        let mut rule = String::from("| --- |");
        for backend in &backends {
            let _ = write!(out, " {backend} (min – max) |");
            rule.push_str(" ---: |");
        }
        let _ = writeln!(out, "\n{rule}");
        for scenario in scenarios {
            let _ = write!(out, "| {scenario} |");
            for backend in &backends {
                match self.find(scenario, backend) {
                    Some(measurement) => {
                        let _ = write!(
                            out,
                            " {:.1} – {:.1} ms |",
                            millis(measurement.min()?),
                            millis(measurement.max()?)
                        );
                    }
                    None => out.push_str(" — |"),
                }
            }
            out.push('\n');
        }
        Ok(out)
    }

    /// Every run of every measurement as JSON, for `--json`, so a chart can be
    /// drawn from a run without measuring again.
    #[must_use]
    pub fn to_json(&self) -> String {
        let measurements: Vec<serde_json::Value> = self
            .measurements
            .iter()
            .map(|m| {
                serde_json::json!({
                    "backend": m.backend,
                    "scenario": m.scenario.name(),
                    "runs_ms": m.runs.iter().map(|run| millis(*run)).collect::<Vec<_>>(),
                })
            })
            .collect();
        let document = serde_json::json!({
            "fixture": self.fixture,
            "files": self.files,
            "measurements": measurements,
        });
        // Serializing a `Value` cannot fail.
        serde_json::to_string_pretty(&document).unwrap_or_default()
    }

    /// The backends and scenarios measured, each in the order first seen.
    fn axes(&self) -> (Vec<&str>, Vec<Scenario>) {
        let mut backends: Vec<&str> = Vec::new();
        let mut scenarios: Vec<Scenario> = Vec::new();
        for measurement in &self.measurements {
            if !backends.contains(&measurement.backend) {
                backends.push(measurement.backend);
            }
            if !scenarios.contains(&measurement.scenario) {
                scenarios.push(measurement.scenario);
            }
        }
        (backends, scenarios)
    }

    fn find(&self, scenario: Scenario, backend: &str) -> Option<&Measurement> {
        self.measurements
            .iter()
            .find(|m| m.scenario == scenario && m.backend == backend)
    }

    /// The median of `scenario` on `backend`, or `None` if it was not run.
    fn median(&self, scenario: Scenario, backend: &str) -> Result<Option<Duration>> {
        self.find(scenario, backend)
            .map(Measurement::median)
            .transpose()
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod test;
