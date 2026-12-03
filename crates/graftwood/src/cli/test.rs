//! Unit tests for command parsing and dispatch.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{self, Write};

use clap::Parser;
use graftwood_core::PROTOCOL_VERSION;

use super::{Cli, Command, DEFAULT_AUTHOR, DEFAULT_REF, DEFAULT_SERVER, run};
use crate::Error;
use crate::ServerClient;
use crate::test_support::{history, real_server, scratch, unreachable_server};

fn output(cli: &Cli) -> String {
    let mut out = Vec::new();
    run(cli, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn the_server_defaults_to_a_local_graftwood_server() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    assert_eq!(cli.server, DEFAULT_SERVER);
    assert_eq!(cli.command, Command::Version);
}

#[test]
fn server_is_accepted_after_the_subcommand() {
    let cli = Cli::try_parse_from(["gw", "server-info", "--server", "http://h:1"]).unwrap();
    assert_eq!(cli.server, "http://h:1");
    assert_eq!(cli.command, Command::ServerInfo);
}

#[test]
fn an_unknown_command_is_rejected() {
    assert!(Cli::try_parse_from(["gw", "frobnicate"]).is_err());
}

#[test]
fn version_prints_the_client_and_protocol_versions() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    let (major, minor) = PROTOCOL_VERSION;
    assert_eq!(
        output(&cli),
        format!(
            "gw {} (protocol {major}.{minor})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn server_info_prints_what_the_server_reports() {
    let base = real_server();
    let cli = Cli::try_parse_from(["gw", "--server", &base, "server-info"]).unwrap();
    let (major, minor) = PROTOCOL_VERSION;
    assert_eq!(
        output(&cli),
        format!(
            "{base}: graftwood-server {} (protocol {major}.{minor})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn server_info_fails_when_the_server_is_unreachable() {
    let cli =
        Cli::try_parse_from(["gw", "--server", &unreachable_server(), "server-info"]).unwrap();
    assert!(matches!(
        run(&cli, &mut Vec::new()),
        Err(Error::Request { .. })
    ));
}

struct BrokenPipe;

impl Write for BrokenPipe {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_write_is_an_output_error() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    let error = run(&cli, &mut BrokenPipe).unwrap_err();
    assert!(matches!(error, Error::Output(_)));
    assert!(error.to_string().starts_with("cannot write output: "));

    let cli = Cli::try_parse_from(["gw", "--server", &real_server(), "server-info"]).unwrap();
    assert!(matches!(run(&cli, &mut BrokenPipe), Err(Error::Output(_))));
}

#[test]
fn import_commit_and_clone_run_from_the_command_line() {
    let base = real_server();
    let source = scratch("cli-source");
    std::fs::write(source.join("a.txt"), b"a").unwrap();
    let dir = source.to_str().unwrap();

    let cli = Cli::try_parse_from(["gw", "--server", &base, "import", dir]).unwrap();
    assert!(output(&cli).starts_with("imported 1 files as "));

    std::fs::write(source.join("b.txt"), b"b").unwrap();
    let cli = Cli::try_parse_from(["gw", "commit", "-m", "add b", "--dir", dir]).unwrap();
    assert!(output(&cli).starts_with("committed 1 changes as "));

    let dest = scratch("cli-clone").join("copy");
    let dest = dest.to_str().unwrap();
    let cli =
        Cli::try_parse_from(["gw", "--server", &base, "clone", dest, "--path", "b.txt"]).unwrap();
    assert!(output(&cli).starts_with("cloned 1 files of "));
}

#[test]
fn clone_rejects_an_invalid_path() {
    let cli = Cli::try_parse_from(["gw", "clone", "x", "--path", "../up"]).unwrap();
    assert!(matches!(run(&cli, &mut Vec::new()), Err(Error::Engine(_))));
}

#[test]
fn commands_default_their_ref_and_author() {
    let cli = Cli::try_parse_from(["gw", "import"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Import {
            dir: ".".into(),
            ref_name: DEFAULT_REF.to_owned(),
            message: "import".to_owned(),
            author: std::env::var("GRAFTWOOD_AUTHOR").unwrap_or_else(|_| DEFAULT_AUTHOR.to_owned()),
        }
    );
}

fn gw(args: &[&str]) -> String {
    output(&Cli::try_parse_from(std::iter::once("gw").chain(args.iter().copied())).unwrap())
}

#[test]
fn log_prints_one_line_per_changeset() {
    let base = real_server();
    let h = history(&ServerClient::new(&base));
    let (merge, second, root) = (
        h.merge.to_string(),
        h.second.to_string(),
        h.root.to_string(),
    );
    assert_eq!(
        gw(&["--server", &base, "log"]),
        format!("{merge} merge\n{second} second\n{root} root\n")
    );
    assert_eq!(
        gw(&["--server", &base, "log", &second, "--until", &root]),
        format!("{second} second\n")
    );
    assert_eq!(
        gw(&["--server", &base, "log", "--path", "src"]),
        format!("{second} second\n{root} root\n")
    );
}

#[test]
fn diff_prints_one_line_per_change() {
    let base = real_server();
    let h = history(&ServerClient::new(&base));
    let side = h.side.to_string();
    assert_eq!(
        gw(&["--server", &base, "diff", &side, "main"]),
        "D side.txt\nU src/lib.rs\n"
    );
    assert_eq!(
        gw(&[
            "--server", &base, "diff", &side, "main", "--path", "src", "--path", "x"
        ]),
        "U src/lib.rs\n"
    );
}

#[test]
fn log_and_diff_default_and_check_their_arguments() {
    let cli = Cli::try_parse_from(["gw", "log"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Log {
            from: DEFAULT_REF.to_owned(),
            until: None,
            path: None,
        }
    );
    let bad = Cli::try_parse_from(["gw", "log", "--path", "a//b"]).unwrap();
    assert!(matches!(run(&bad, &mut Vec::new()), Err(Error::Engine(_))));
    let bad = Cli::try_parse_from(["gw", "diff", "a", "b", "--path", ".."]).unwrap();
    assert!(matches!(run(&bad, &mut Vec::new()), Err(Error::Engine(_))));
    assert!(Cli::try_parse_from(["gw", "diff", "a"]).is_err());
}
