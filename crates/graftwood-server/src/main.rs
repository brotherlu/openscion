//! The `graftwood-server` binary.
//!
//! Parses [`ServerConfig`] from the command line and environment, binds, and
//! serves until Ctrl-C or SIGTERM.

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use graftwood_server::{Result, Server, ServerConfig, shutdown_signal};

#[tokio::main]
async fn main() -> ExitCode {
    match run(ServerConfig::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("graftwood-server: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: ServerConfig) -> Result<()> {
    let server = Server::bind(&config).await?;
    say(format_args!(
        "graftwood-server listening on http://{}",
        server.local_addr()
    ));
    // A second line, so the first stays exactly what scripts read the
    // address from.
    match &config.data_dir {
        Some(dir) => say(format_args!(
            "graftwood-server: data directory {}",
            dir.display()
        )),
        None => say(format_args!(
            "graftwood-server: in memory, a restart starts empty"
        )),
    }
    server.serve(shutdown_signal()).await
}

/// Writes a line to standard output, and carries on if that fails.
///
/// `println!` panics when standard output is closed, so a script that reads the
/// address from the first line and then closes the pipe, or `graftwood-server |
/// head -1`, would kill a server that was serving fine.
fn say(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stdout(), "{line}");
}
