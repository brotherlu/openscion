//! Unit tests for reading results and drawing the chart.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{Panel, format_ms, group_thousands, nice_axis, ratio, render};
use crate::Error;

fn cell(backend: &str, scenario: &str, runs: &[f64]) -> String {
    format!("{{\"backend\":\"{backend}\",\"scenario\":\"{scenario}\",\"runs_ms\":{runs:?}}}")
}

/// A results file with every drawn scenario for the three backends, whose
/// runs are `[base, base * 3, base * 2]` so the median is `base * 2`.
fn results(files: usize, base: f64) -> String {
    let mut cells = Vec::new();
    for (scenario, scale) in [
        ("import", 4.0),
        ("full-clone", 3.0),
        ("commit-one-file", 1.0),
        ("sparse-clone", 2.0),
    ] {
        for (backend, factor) in [
            ("git", 10.0),
            ("graftwood", 1.0),
            ("graftwood-durable", 2.0),
        ] {
            let unit = base * scale * factor;
            cells.push(cell(backend, scenario, &[unit, unit * 3.0, unit * 2.0]));
        }
    }
    // A scenario with no git bar is not drawn.
    cells.push(cell("graftwood-durable", "concurrent-commits", &[50.0]));
    format!(
        "{{\"fixture\":\"f\",\"files\":{files},\"measurements\":[{}]}}",
        cells.join(",")
    )
}

#[test]
fn a_panel_reads_the_lower_middle_run_of_every_measurement() {
    let panel = Panel::from_json(&results(1000, 1.0)).unwrap();
    assert_eq!(panel.files, 1000);
    assert!((panel.cell("import", "git").unwrap() - 80.0).abs() < 1e-9);
    assert!(panel.cell("import", "nope").is_none());
    assert!(panel.cell("nope", "git").is_none());
    // An even number of runs takes the lower middle, like the report.
    let even = Panel::from_json(&format!(
        "{{\"files\":1,\"measurements\":[{}]}}",
        cell("git", "import", &[4.0, 1.0, 3.0, 2.0])
    ))
    .unwrap();
    assert!((even.cell("import", "git").unwrap() - 2.0).abs() < 1e-9);
}

#[test]
fn results_that_are_not_what_json_writes_are_refused() {
    let bad = |text: &str| match Panel::from_json(text) {
        Err(Error::BadResults(message)) => message,
        other => panic!("expected BadResults for {text:?}, got {other:?}"),
    };
    assert_ne!(bad("not json"), "");
    assert!(bad("{}").contains("files"));
    assert!(bad("{\"files\":1}").contains("measurements"));
    assert!(bad("{\"files\":1,\"measurements\":[{}]}").contains("backend"));
    assert!(
        bad(
            "{\"files\":1,\"measurements\":[{\"backend\":\"g\",\"scenario\":\"s\",\"runs_ms\":[]}]}"
        )
        .contains("no runs")
    );
    assert!(
        bad("{\"files\":1,\"measurements\":[{\"backend\":\"g\",\"scenario\":\"s\"}]}")
            .contains("no runs")
    );
}

#[test]
fn the_chart_has_a_panel_per_file_with_bars_labels_and_ratios() {
    let small = Panel::from_json(&results(1000, 1.0)).unwrap();
    let large = Panel::from_json(&results(10_000, 100.0)).unwrap();
    let svg = render(&[small, large]).unwrap();
    assert!(svg.starts_with("<svg "));
    assert!(svg.trim_end().ends_with("</svg>"));
    assert!(svg.contains("Repository with 1,000 files"));
    assert!(svg.contains("Repository with 10,000 files"));
    for label in [
        "Import a repository",
        "Clone everything",
        "Commit one changed file",
        "Clone one directory",
    ] {
        assert!(svg.contains(label), "{label}");
    }
    // The legend appears once, and a scenario without a git bar is absent.
    assert_eq!(svg.matches(">gw (memory)</text>").count(), 1);
    assert!(!svg.contains("concurrent"));
    // Durable is 5× faster than git in every scenario of this data: 10 / 2.
    assert!(svg.contains("×5.0"), "{svg}");
    // The large panel's values are in seconds, so its axis says so.
    assert!(svg.contains(" s</text>"));
    assert!(svg.contains(" ms</text>"));
}

#[test]
fn a_chart_of_nothing_drawable_is_an_error() {
    assert!(matches!(render(&[]), Err(Error::NoResults)));
    let only_durable = Panel::from_json(&format!(
        "{{\"files\":1,\"measurements\":[{}]}}",
        cell("graftwood-durable", "concurrent-commits", &[1.0])
    ))
    .unwrap();
    assert!(matches!(render(&[only_durable]), Err(Error::NoResults)));
}

#[test]
fn axes_take_the_smallest_nice_step_that_fits_in_four() {
    assert_eq!(nice_axis(0.5), (0.2, 3));
    assert_eq!(nice_axis(80.0), (20.0, 4));
    assert_eq!(nice_axis(100.0), (25.0, 4));
    assert_eq!(nice_axis(3.9), (1.0, 4));
    assert_eq!(nice_axis(0.0), (0.1, 1));
    // Past the largest step it gives up with one step to the maximum.
    assert_eq!(nice_axis(1e12), (1e12, 1));
}

#[test]
fn values_and_ratios_are_written_the_way_the_chart_shows_them() {
    assert_eq!(format_ms(0.55), "0.6 ms");
    assert_eq!(format_ms(12.4), "12 ms");
    assert_eq!(format_ms(2500.0), "2.5 s");
    assert_eq!(ratio(10.0, 10.5).0, "same");
    assert_eq!(ratio(4.0, 8.0).0, "×0.50");
    assert_eq!(ratio(30.0, 2.0).0, "×15");
    assert_eq!(ratio(5.0, 2.0).0, "×2.5");
    assert_eq!(ratio(5.0, 0.0).0, "×inf");
    assert_eq!(group_thousands(0), "0");
    assert_eq!(group_thousands(999), "999");
    assert_eq!(group_thousands(1_234_567), "1,234,567");
}
