//! Unit tests for medians and Markdown rendering.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use super::{Measurement, Report};
use crate::{Error, Scenario};

fn measurement(runs: &[u64]) -> Measurement {
    Measurement {
        backend: "git",
        scenario: Scenario::Import,
        runs: runs.iter().copied().map(Duration::from_millis).collect(),
    }
}

#[test]
fn the_median_of_an_odd_count_is_the_middle_run() {
    assert_eq!(
        measurement(&[9, 1, 5]).median().unwrap(),
        Duration::from_millis(5)
    );
}

#[test]
fn the_median_of_an_even_count_is_the_lower_middle_run() {
    assert_eq!(
        measurement(&[4, 1, 3, 2]).median().unwrap(),
        Duration::from_millis(2)
    );
}

#[test]
fn a_measurement_without_runs_has_no_median() {
    assert!(matches!(measurement(&[]).median(), Err(Error::ZeroRuns)));
}

fn on(backend: &'static str, scenario: Scenario, runs: &[u64]) -> Measurement {
    Measurement {
        backend,
        scenario,
        ..measurement(runs)
    }
}

#[test]
fn a_git_only_report_has_one_median_column() {
    let report = Report {
        fixture: "2 files".to_owned(),
        files: 2,
        measurements: vec![measurement(&[3, 1, 2])],
    };
    assert_eq!(
        report.to_markdown().unwrap(),
        "Fixture: 2 files\n\n| Scenario | git |\n| --- | ---: |\n| import | 2.0 ms |\n"
    );
}

#[test]
fn other_backends_are_compared_with_git() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 0,
        measurements: vec![
            on("git", Scenario::Import, &[8]),
            on("graftwood", Scenario::Import, &[2]),
            on("git", Scenario::FullClone, &[5]),
        ],
    };
    assert_eq!(
        report.to_markdown().unwrap(),
        "Fixture: f\n\n\
         | Scenario | git | graftwood | graftwood vs git |\n\
         | --- | ---: | ---: | ---: |\n\
         | import | 8.0 ms | 2.0 ms | 4.00× |\n\
         | full-clone | 5.0 ms | — | — |\n"
    );
}

#[test]
fn without_git_there_is_no_comparison_column() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 0,
        measurements: vec![on("graftwood", Scenario::Import, &[0])],
    };
    assert!(
        report
            .to_markdown()
            .unwrap()
            .contains("| Scenario | graftwood |\n")
    );
}

#[test]
fn a_zero_median_is_not_divided_by() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 0,
        measurements: vec![
            on("git", Scenario::Import, &[1]),
            on("graftwood", Scenario::Import, &[0]),
        ],
    };
    assert!(report.to_markdown().unwrap().ends_with("| 0.0 ms | — |\n"));
}

#[test]
fn rendering_a_measurement_without_runs_fails() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 0,
        measurements: vec![measurement(&[])],
    };
    assert!(matches!(report.to_markdown(), Err(Error::ZeroRuns)));
}

#[test]
fn min_and_max_are_the_fastest_and_slowest_runs() {
    let m = measurement(&[9, 1, 5]);
    assert_eq!(m.min().unwrap(), Duration::from_millis(1));
    assert_eq!(m.max().unwrap(), Duration::from_millis(9));
    assert!(matches!(measurement(&[]).min(), Err(Error::ZeroRuns)));
    assert!(matches!(measurement(&[]).max(), Err(Error::ZeroRuns)));
}

#[test]
fn the_spread_table_shows_each_cells_fastest_and_slowest_run() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 1,
        measurements: vec![
            on("git", Scenario::Import, &[8, 12, 10]),
            on("graftwood", Scenario::Import, &[2, 2]),
            on("git", Scenario::FullClone, &[5]),
        ],
    };
    assert_eq!(
        report.to_spread_markdown().unwrap(),
        "| Scenario | git (min – max) | graftwood (min – max) |\n\
         | --- | ---: | ---: |\n\
         | import | 8.0 – 12.0 ms | 2.0 – 2.0 ms |\n\
         | full-clone | 5.0 – 5.0 ms | — |\n"
    );
    let empty = Report {
        fixture: "f".to_owned(),
        files: 1,
        measurements: vec![measurement(&[])],
    };
    assert!(matches!(empty.to_spread_markdown(), Err(Error::ZeroRuns)));
}

#[test]
fn json_holds_every_run_so_a_chart_can_be_drawn_without_measuring_again() {
    let report = Report {
        fixture: "f".to_owned(),
        files: 7,
        measurements: vec![on("git", Scenario::CommitOneFile, &[8, 12])],
    };
    let value: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(value["files"], 7);
    assert_eq!(value["fixture"], "f");
    assert_eq!(value["measurements"][0]["backend"], "git");
    assert_eq!(value["measurements"][0]["scenario"], "commit-one-file");
    assert_eq!(
        value["measurements"][0]["runs_ms"],
        serde_json::json!([8.0, 12.0])
    );
}
