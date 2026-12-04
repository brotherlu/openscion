//! The `graftwood-server` binary.
//!
//! Parses [`ServerConfig`] from the command line and environment, binds, and
//! serves until Ctrl-C or SIGTERM.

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
    println!(
        "graftwood-server listening on http://{}",
        server.local_addr()
    );
    // A second line, so the first stays exactly what scripts read the
    // address from.
    match &config.data_dir {
        Some(dir) => println!("graftwood-server: data directory {}", dir.display()),
        None => println!("graftwood-server: in memory, a restart starts empty"),
    }
    server.serve(shutdown_signal()).await
}
