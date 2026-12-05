//! The `graftwood-daemon` binary.
//!
//! Parses [`DaemonConfig`] from the command line and environment, binds the
//! socket, and serves until Ctrl-C or SIGTERM.

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use graftwood_daemon::{Daemon, DaemonConfig, Result, shutdown_signal};

#[tokio::main]
async fn main() -> ExitCode {
    match run(DaemonConfig::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("graftwood-daemon: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: DaemonConfig) -> Result<()> {
    let daemon = Daemon::bind(&config)?;
    say(format_args!(
        "graftwood-daemon listening on {}",
        daemon.socket().display()
    ));
    // A second line, so the first stays exactly what scripts read the
    // socket from.
    say(format_args!(
        "graftwood-daemon: forwarding to {}",
        config.upstream
    ));
    daemon.serve(shutdown_signal()).await
}

/// Writes a line to standard output, and carries on if that fails: a launcher
/// that closes the pipe after the first line must not kill a daemon that is
/// serving.
fn say(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stdout(), "{line}");
}
