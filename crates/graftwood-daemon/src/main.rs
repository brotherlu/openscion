//! The `graftwood-daemon` binary.
//!
//! Parses [`Cli`] from the command line and environment. With no subcommand it
//! binds the socket and serves until Ctrl-C or SIGTERM; `snapshot` writes the
//! node object store's current generation to a file and exits.

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use graftwood_daemon::{
    Cli, Command, Daemon, DaemonConfig, Result, shutdown_signal, write_snapshot,
};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let outcome = match cli.command {
        Some(Command::Snapshot { store, out }) => snapshot(&store, &out),
        None => run(cli.config).await,
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("graftwood-daemon: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `graftwood-daemon snapshot`: write the snapshot and say what is in it.
fn snapshot(store: &std::path::Path, out: &std::path::Path) -> Result<()> {
    let done = write_snapshot(store, out)?;
    say(format_args!(
        "graftwood-daemon: wrote {} objects to {} ({} skipped)",
        done.objects,
        out.display(),
        done.skipped
    ));
    Ok(())
}

async fn run(config: DaemonConfig) -> Result<()> {
    // Before anything is printed, so that stopping the daemon the moment it
    // reports that it is up is always a clean shutdown.
    let shutdown = shutdown_signal();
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
    if let (Some(path), Some(loaded)) = (&config.boot_from, daemon.booted()) {
        say(format_args!(
            "graftwood-daemon: booted from {}: {} objects, {} skipped{}",
            path.display(),
            loaded.stored,
            loaded.skipped,
            if loaded.truncated {
                ", and the snapshot ended early"
            } else {
                ""
            }
        ));
    }
    daemon.serve(shutdown).await
}

/// Writes a line to standard output, and carries on if that fails: a launcher
/// that closes the pipe after the first line must not kill a daemon that is
/// serving.
fn say(line: std::fmt::Arguments<'_>) {
    let _ = writeln!(std::io::stdout(), "{line}");
}
