//! The `graftwood-bench` binary: generate a fixture, run every scenario, and
//! print a Markdown table of median times.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use graftwood_benchmarks::{
    Error, Fixture, FixtureShape, Measurement, Report, Result, Scenario, chart, check, git,
    graftwood,
};

/// Benchmark Graftwood against git on a synthetic repository.
#[derive(Debug, Parser)]
#[command(name = "graftwood-bench", version)]
struct Args {
    /// Number of top-level directories in the fixture.
    #[arg(long, default_value_t = 10)]
    directories: usize,
    /// Number of files in each directory.
    #[arg(long, default_value_t = 100)]
    files_per_directory: usize,
    /// Size of every file, in bytes.
    #[arg(long, default_value_t = 4096)]
    file_bytes: usize,
    /// Fixture seed; the same seed always produces the same files.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Runs per scenario; the report shows the median.
    #[arg(long, default_value_t = 5)]
    runs: usize,
    /// Scratch directory, emptied before every run.
    #[arg(long, default_value = "target/graftwood-bench")]
    workdir: PathBuf,
    /// Also print each cell's fastest and slowest run.
    #[arg(long)]
    spread: bool,
    /// Write every run of every measurement to this file, as JSON.
    #[arg(long)]
    json: Option<PathBuf>,
    /// Fail if a budget on relative cost is exceeded (see `check`).
    #[arg(long)]
    check: bool,
    /// Draw the chart from results files written by `--json`, print the SVG,
    /// and measure nothing.
    #[arg(long, num_args = 1.., value_name = "JSON", conflicts_with_all = ["spread", "json", "check"])]
    chart: Vec<PathBuf>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let outcome = if args.chart.is_empty() {
        run(&args)
    } else {
        draw(&args.chart).map(|svg| (svg, Vec::new()))
    };
    match outcome {
        Ok((text, over)) => {
            print!("{text}");
            for message in &over {
                eprintln!("graftwood-bench: over budget: {message}");
            }
            if over.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("graftwood-bench: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Draws the chart from results files.
fn draw(paths: &[PathBuf]) -> Result<String> {
    let panels = paths
        .iter()
        .map(|path| {
            let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
                path: path.clone(),
                source,
            })?;
            chart::Panel::from_json(&text)
        })
        .collect::<Result<Vec<_>>>()?;
    chart::render(&panels)
}

/// One backend's entry point: run a scenario once and time it.
type Backend = fn(Scenario, &Fixture, &std::path::Path) -> Result<std::time::Duration>;

/// Runs every scenario and returns the report to print and any budgets that are
/// over their limits.
fn run(args: &Args) -> Result<(String, Vec<String>)> {
    if args.runs == 0 {
        return Err(Error::ZeroRuns);
    }
    let shape = FixtureShape {
        directories: args.directories,
        files_per_directory: args.files_per_directory,
        file_bytes: args.file_bytes,
    };
    let fixture = Fixture::generate(shape, args.seed);
    let mut report = Report {
        fixture: format!(
            "{} files of {} bytes in {} directories (seed {})",
            fixture.files().len(),
            args.file_bytes,
            args.directories,
            args.seed
        ),
        files: fixture.files().len(),
        measurements: Vec::new(),
    };
    let backends: [(&'static str, Backend); 3] = [
        ("git", git::run),
        ("graftwood", graftwood::run),
        ("graftwood-durable", graftwood::run_durable),
    ];
    for scenario in Scenario::ALL {
        for (backend, run) in backends {
            let workdir = args.workdir.join(format!("{backend}-{scenario}"));
            let runs = (0..args.runs)
                .map(|_| run(scenario, &fixture, &workdir))
                .collect::<Result<Vec<_>>>();
            match runs {
                Ok(runs) => report.measurements.push(Measurement {
                    backend,
                    scenario,
                    runs,
                }),
                // A backend that cannot run a scenario leaves its cell empty.
                Err(Error::Unsupported { .. }) => {}
                Err(error) => return Err(error),
            }
        }
    }
    let mut text = report.to_markdown()?;
    if args.spread {
        text.push_str("\nSpread of each cell (fastest – slowest of the runs):\n\n");
        text.push_str(&report.to_spread_markdown()?);
    }
    if let Some(path) = &args.json {
        std::fs::write(path, report.to_json()).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
    }
    let over = if args.check {
        check::violations(&report, &check::BUDGETS)?
    } else {
        Vec::new()
    };
    Ok((text, over))
}
