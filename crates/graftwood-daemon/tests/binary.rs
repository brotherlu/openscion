//! Runs the `graftwood-daemon` binary the way an operator would.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const BINARY: &str = env!("CARGO_BIN_EXE_graftwood-daemon");

#[test]
fn serves_until_sigterm_then_exits_cleanly_and_removes_its_socket() {
    let socket = support::private_dir("binary").join("daemon.sock");
    let mut child = Command::new(BINARY)
        .args(["--socket", socket.to_str().unwrap()])
        .args(["--upstream", &support::unreachable()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(
        line.trim(),
        format!("graftwood-daemon listening on {}", socket.display())
    );

    assert_eq!(support::ask(&socket, "GET", "/healthz", b"").body, b"ok");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(child.wait().unwrap().success());
    assert!(!socket.exists());
}

#[test]
fn exits_with_failure_when_another_daemon_holds_the_socket() {
    let socket = support::private_dir("taken").join("daemon.sock");
    let mut first = Command::new(BINARY)
        .args(["--socket", socket.to_str().unwrap()])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(first.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();

    let output = Command::new(BINARY)
        .args(["--socket", socket.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr.trim(),
        format!(
            "graftwood-daemon: a daemon is already listening on {}",
            socket.display()
        )
    );
    first.kill().unwrap();
    first.wait().unwrap();
}
