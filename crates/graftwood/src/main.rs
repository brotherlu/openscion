//! The `gw` binary.

use std::process::ExitCode;

use clap::Parser;
use graftwood::{Cli, run};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli, &mut std::io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gw: {error}");
            ExitCode::FAILURE
        }
    }
}
