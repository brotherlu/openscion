//! Drawing the benchmark chart from `--json` results.
//!
//! The chart in `docs/images/gw-benchmarks.svg` used to be drawn by a script
//! that was never committed, so nobody else could redraw it from a new run.
//! `graftwood-bench --chart a.json b.json` draws one panel per results file,
//! with a bar for git, for Graftwood in memory, and for Graftwood durable in
//! each scenario, and beside each the ratio of git to durable Graftwood.
//!
//! The chart shows medians. The spread of each cell is in the table
//! (`--spread`), because a bar cannot say how much to trust it.

#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::{Error, Result};

const GIT: &str = "#6f6d66";
const MEMORY: &str = "#d97757";
const DURABLE: &str = "#b4472a";
const INK: &str = "#141413";
const MUTED: &str = "#6b6a65";
const GRID: &str = "#e3e1d9";
const TEXT: &str = "#3d3d3a";

/// The scenarios drawn, in two blocks per panel, and how each is labelled.
/// `concurrent-commits` has no git bar, so it is a table row and not a bar.
const GROUPS: [[(&str, &str); 2]; 2] = [
    [
        ("import", "Import a repository"),
        ("full-clone", "Clone everything"),
    ],
    [
        ("commit-one-file", "Commit one changed file"),
        ("sparse-clone", "Clone one directory"),
    ],
];

/// The backends drawn, with their bar colors.
const BARS: [(&str, &str); 3] = [
    ("git", GIT),
    ("graftwood", MEMORY),
    ("graftwood-durable", DURABLE),
];

/// Where the axis starts and ends, left to right.
const X0: f64 = 420.0;
const X1: f64 = 940.0;
const BAR_H: f64 = 22.0;
const BAR_GAP: f64 = 4.0;
const BLOCK_GAP: f64 = 24.0;
const TOP_PAD: f64 = 8.0;

/// One panel: the median of every drawn cell for one fixture.
#[derive(Debug, Clone, PartialEq)]
pub struct Panel {
    /// How many files the fixture had.
    pub files: usize,
    /// Median milliseconds, by scenario and then backend.
    pub medians: BTreeMap<String, BTreeMap<String, f64>>,
}

impl Panel {
    /// Reads a panel from the JSON that `--json` wrote: the median of each
    /// measurement's runs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadResults`] when the text is not that JSON.
    pub fn from_json(text: &str) -> Result<Self> {
        let bad = |what: &str| Error::BadResults(what.to_owned());
        let document: serde_json::Value =
            serde_json::from_str(text).map_err(|error| Error::BadResults(error.to_string()))?;
        let files = document
            .get("files")
            .and_then(serde_json::Value::as_u64)
            .and_then(|files| usize::try_from(files).ok())
            .ok_or_else(|| bad("no \"files\" count"))?;
        let measurements = document
            .get("measurements")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| bad("no \"measurements\" list"))?;
        let mut medians: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
        for measurement in measurements {
            let field = |name: &str| measurement.get(name).and_then(serde_json::Value::as_str);
            let (Some(backend), Some(scenario)) = (field("backend"), field("scenario")) else {
                return Err(bad("a measurement has no backend or scenario"));
            };
            let mut runs: Vec<f64> = measurement
                .get("runs_ms")
                .and_then(serde_json::Value::as_array)
                .map(|runs| runs.iter().filter_map(serde_json::Value::as_f64).collect())
                .unwrap_or_default();
            if runs.is_empty() {
                return Err(bad("a measurement has no runs"));
            }
            runs.sort_by(f64::total_cmp);
            // The lower middle value, as the report's median is.
            let median = runs[(runs.len() - 1) / 2];
            medians
                .entry(scenario.to_owned())
                .or_default()
                .insert(backend.to_owned(), median);
        }
        Ok(Self { files, medians })
    }

    fn cell(&self, scenario: &str, backend: &str) -> Option<f64> {
        self.medians.get(scenario)?.get(backend).copied()
    }
}

/// Draws the panels as one SVG document.
///
/// # Errors
///
/// Returns [`Error::NoResults`] when there are no panels or no panel has a
/// drawable scenario.
pub fn render(panels: &[Panel]) -> Result<String> {
    let mut body = String::new();
    let mut y = 190.0;
    let mut last_bottom = None;
    for (index, panel) in panels.iter().enumerate() {
        let _ = write!(
            body,
            "<text x=\"420\" y=\"{y}\" font-size=\"21\" font-weight=\"700\" fill=\"{INK}\" text-anchor=\"start\">Repository with {} files</text>",
            group_thousands(panel.files)
        );
        if index == 0 {
            body.push_str(&legend(y));
        }
        y += 28.0;
        for group in GROUPS {
            let scenarios: Vec<_> = group
                .iter()
                .filter(|(name, _)| drawable(panel, name))
                .collect();
            if scenarios.is_empty() {
                continue;
            }
            let bottom = draw_block(&mut body, panel, &scenarios, y);
            last_bottom = Some(bottom);
            y = bottom + 62.0;
        }
        if let Some(bottom) = last_bottom {
            y = bottom + 84.0;
        }
    }
    let last_bottom = last_bottom.ok_or(Error::NoResults)?;
    let footer_y = last_bottom + 54.0;
    let card_bottom = last_bottom + 132.0;
    let height = card_bottom + 32.0;
    let mut out = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1200\" height=\"{height}\" viewBox=\"0 0 1200 {height}\" font-family=\"'Helvetica Neue', Helvetica, Arial, sans-serif\">\n\
         <rect width=\"1200\" height=\"{height}\" fill=\"#e8e6dc\"/>\n\
         <text x=\"600\" y=\"62\" font-size=\"36\" font-weight=\"700\" fill=\"{INK}\" text-anchor=\"middle\">Graftwood vs git on synthetic repositories</text>\n\
         <rect x=\"32\" y=\"92\" width=\"1136\" height=\"{}\" rx=\"22\" fill=\"#faf9f5\"/>\n",
        card_bottom - 92.0
    );
    out.push_str(&body);
    let _ = write!(
        out,
        "\n<text x=\"680\" y=\"{footer_y}\" font-size=\"16\" fill=\"{MUTED}\" text-anchor=\"middle\">Median time</text>\n\
         <text x=\"600\" y=\"{}\" font-size=\"14\" fill=\"{MUTED}\" text-anchor=\"middle\">Synthetic repositories of 4 KiB files on a single machine; median of 5–7 runs per command.</text>\n\
         <text x=\"600\" y=\"{}\" font-size=\"14\" fill=\"{MUTED}\" text-anchor=\"middle\">gw (durable) syncs every write to disk before it answers; gw (memory) does not. Methodology, spreads and raw numbers: benchmarks/README.md</text>\n\
         </svg>\n",
        footer_y + 34.0,
        footer_y + 54.0
    );
    Ok(out)
}

/// Whether a scenario has all three bars, so a ratio to git exists.
fn drawable(panel: &Panel, scenario: &str) -> bool {
    BARS.iter()
        .all(|(backend, _)| panel.cell(scenario, backend).is_some())
}

fn legend(title_y: f64) -> String {
    let top = 126.0;
    let mut out = format!(
        "<rect x=\"420\" y=\"{top}\" width=\"380\" height=\"34\" rx=\"9\" fill=\"none\" stroke=\"{MUTED}\" stroke-width=\"1.5\"/>"
    );
    for (x, color, name) in [
        (436, GIT, "git"),
        (506, MEMORY, "gw (memory)"),
        (642, DURABLE, "gw (durable)"),
    ] {
        let _ = write!(
            out,
            "<rect x=\"{x}\" y=\"{}\" width=\"16\" height=\"16\" rx=\"3\" fill=\"{color}\"/><text x=\"{}\" y=\"{}\" font-size=\"16\" fill=\"{MUTED}\" text-anchor=\"start\">{name}</text>",
            top + 9.0,
            x + 23,
            top + 23.0
        );
    }
    let _ = write!(
        out,
        "<text x=\"1010\" y=\"{title_y}\" font-size=\"16\" fill=\"{MUTED}\" text-anchor=\"start\">gw (durable) vs git</text>"
    );
    out
}

/// Draws one block of scenarios with its axis, and returns where it ends.
fn draw_block(out: &mut String, panel: &Panel, scenarios: &[&(&str, &str)], top: f64) -> f64 {
    let block = 3.0 * BAR_H + 2.0 * BAR_GAP;
    let height = TOP_PAD + small(scenarios.len()) * (block + BLOCK_GAP);
    let peak = scenarios
        .iter()
        .flat_map(|(name, _)| {
            BARS.iter()
                .filter_map(|(backend, _)| panel.cell(name, backend))
        })
        .fold(0.0_f64, f64::max);
    let (unit, divisor) = if peak >= 1000.0 {
        ("s", 1000.0)
    } else {
        ("ms", 1.0)
    };
    let (step, count) = nice_axis(peak / divisor);
    let axis_max = step * f64::from(count) * divisor;
    let bottom = top + height;
    for i in 0..=count {
        let x = X0 + (X1 - X0) * f64::from(i) / f64::from(count);
        let _ = write!(
            out,
            "<line x1=\"{x:.1}\" y1=\"{top}\" x2=\"{x:.1}\" y2=\"{bottom}\" stroke=\"{GRID}\" stroke-width=\"1.5\"/>"
        );
    }
    for (index, (name, label)) in scenarios.iter().enumerate() {
        let by = top + TOP_PAD + small(index) * (block + BLOCK_GAP);
        let label_y = by + block / 2.0 + 6.0;
        let _ = write!(
            out,
            "<text x=\"400\" y=\"{label_y}\" font-size=\"17\" fill=\"{TEXT}\" text-anchor=\"end\">{label}</text>"
        );
        for (n, (backend, color)) in BARS.iter().enumerate() {
            let value = panel.cell(name, backend).unwrap_or_default();
            let width = (value / axis_max * (X1 - X0)).max(1.0);
            let ry = by + small(n) * (BAR_H + BAR_GAP);
            let _ = write!(
                out,
                "<rect x=\"{X0}\" y=\"{ry}\" width=\"{width:.1}\" height=\"{BAR_H}\" rx=\"3\" fill=\"{color}\"/><text x=\"{:.1}\" y=\"{}\" font-size=\"15\" font-weight=\"500\" fill=\"{TEXT}\" text-anchor=\"start\">{}</text>",
                X0 + width + 8.0,
                ry + 17.0,
                format_ms(value)
            );
        }
        let git = panel.cell(name, "git").unwrap_or_default();
        let durable = panel.cell(name, "graftwood-durable").unwrap_or_default();
        let (text, color) = ratio(git, durable);
        let _ = write!(
            out,
            "<text x=\"1010\" y=\"{label_y}\" font-size=\"17\" font-weight=\"700\" fill=\"{color}\" text-anchor=\"start\">{text}</text>"
        );
    }
    let _ = write!(
        out,
        "<line x1=\"{X0}\" y1=\"{top}\" x2=\"{X0}\" y2=\"{bottom}\" stroke=\"{MUTED}\" stroke-width=\"1.5\"/><line x1=\"{X0}\" y1=\"{bottom}\" x2=\"{X1}\" y2=\"{bottom}\" stroke=\"{MUTED}\" stroke-width=\"1.5\"/>"
    );
    for i in 0..=count {
        let x = X0 + (X1 - X0) * f64::from(i) / f64::from(count);
        let _ = write!(
            out,
            "<line x1=\"{x:.1}\" y1=\"{bottom}\" x2=\"{x:.1}\" y2=\"{}\" stroke=\"{MUTED}\" stroke-width=\"1.5\"/><text x=\"{x:.1}\" y=\"{}\" font-size=\"15\" fill=\"{MUTED}\" text-anchor=\"middle\">{} {unit}</text>",
            bottom + 6.0,
            bottom + 28.0,
            step * f64::from(i)
        );
    }
    bottom
}

/// The smallest 1, 2, 2.5 or 5 times a power of ten that covers `maximum` in
/// at most four steps, and how many steps it takes.
fn nice_axis(maximum: f64) -> (f64, u32) {
    for exponent in -1..8 {
        for base in [1.0, 2.0, 2.5, 5.0] {
            let step = base * 10f64.powi(exponent);
            if let Some(count) = (1..=4u32).find(|count| step * f64::from(*count) >= maximum) {
                return (step, count);
            }
        }
    }
    (maximum, 1)
}

/// A small count as a float: a bar or block index, never more than a few.
fn small(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

fn format_ms(ms: f64) -> String {
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else if ms >= 10.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{ms:.1} ms")
    }
}

/// How many times faster durable Graftwood is than git, as the chart says it.
fn ratio(git: f64, durable: f64) -> (String, &'static str) {
    let r = if durable > 0.0 {
        git / durable
    } else {
        f64::INFINITY
    };
    if (0.9..=1.1).contains(&r) {
        ("same".to_owned(), MUTED)
    } else if r < 0.9 {
        (format!("×{r:.2}"), MUTED)
    } else if r >= 10.0 {
        (format!("×{r:.0}"), INK)
    } else {
        (format!("×{r:.1}"), INK)
    }
}

fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
