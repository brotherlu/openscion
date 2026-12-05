//! Runs the `graftwood-daemon` binary the way an operator would.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

const BINARY: &str = env!("CARGO_BIN_EXE_graftwood-daemon");

/// Stops a daemon the way an operator does, with SIGTERM, and checks that it
/// exits cleanly. (A daemon that is killed outright cannot report its coverage.)
///
/// It first waits for the daemon to answer a request on `socket`: the signal
/// handler is installed when serving starts, a moment after the daemon has
/// printed its first lines, and a SIGTERM that arrives sooner kills it.
#[cfg(unix)]
fn terminate(child: &mut std::process::Child, socket: &std::path::Path) {
    assert_eq!(support::ask(socket, "GET", "/healthz", b"").body, b"ok");
    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    assert!(child.wait().unwrap().success());
}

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
    terminate(&mut first, &socket);
}

#[test]
fn snapshot_writes_a_file_a_second_daemon_boots_from() {
    let first_home = support::private_dir("snap-first");
    let socket = first_home.join("d.sock");
    let server = support::real_server();

    // A first daemon whose store gets one object, through an upload.
    let mut first = Command::new(BINARY)
        .args(["--socket", socket.to_str().unwrap(), "--upstream", &server])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(first.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let payload = b"an object for the snapshot";
    let id = graftwood_core::object_id(graftwood_core::ObjectKind::Blob, payload);
    let mut frames = graftwood_core::FrameWriter::new();
    frames.push(id, payload);
    assert_eq!(
        support::ask(&socket, "POST", "/v1/blobs", &frames.finish()).status,
        200
    );

    let file = support::private_dir("snap-file").join("objects.snapshot");
    let output = Command::new(BINARY)
        .args(["snapshot", "--store"])
        .arg(first_home.join("store"))
        .arg("--out")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!(
            "graftwood-daemon: wrote 1 objects to {} (0 skipped)",
            file.display()
        )
    );
    terminate(&mut first, &socket);

    // A second daemon boots from it, and says so after its first line.
    let second_socket = support::private_dir("snap-second").join("d.sock");
    let mut second = Command::new(BINARY)
        .args([
            "--socket",
            second_socket.to_str().unwrap(),
            "--upstream",
            &server,
        ])
        .arg("--boot-from")
        .arg(&file)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(second.stdout.take().unwrap());
    let mut lines = Vec::new();
    for _ in 0..3 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        lines.push(line.trim().to_owned());
    }
    assert!(
        lines[0].starts_with("graftwood-daemon listening on "),
        "{lines:?}"
    );
    assert_eq!(
        lines[2],
        format!(
            "graftwood-daemon: booted from {}: 1 objects, 0 skipped",
            file.display()
        )
    );
    terminate(&mut second, &second_socket);
}

#[test]
fn snapshot_of_a_directory_with_no_store_fails_with_a_message() {
    let out = support::private_dir("snap-nothing").join("objects.snapshot");
    let output = Command::new(BINARY)
        .args(["snapshot", "--store", "/definitely/not/a/store", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .starts_with("graftwood-daemon: snapshot ")
    );
    assert!(!out.exists());
}

#[test]
fn a_snapshot_that_is_not_one_boots_empty_and_the_daemon_says_it_ended_early() {
    let junk = support::private_dir("snap-junk").join("junk.snapshot");
    std::fs::write(&junk, b"this is not a snapshot").unwrap();
    let socket = support::private_dir("snap-junk-daemon").join("d.sock");
    let mut daemon = Command::new(BINARY)
        .args(["--socket", socket.to_str().unwrap()])
        .arg("--boot-from")
        .arg(&junk)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(daemon.stdout.take().unwrap());
    let mut lines = Vec::new();
    for _ in 0..3 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        lines.push(line.trim().to_owned());
    }
    assert_eq!(
        lines[2],
        format!(
            "graftwood-daemon: booted from {}: 0 objects, 0 skipped, and the snapshot ended early",
            junk.display()
        )
    );
    terminate(&mut daemon, &socket);
}
