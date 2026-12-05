//! `gw` through a real daemon in front of a real server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use clap::Parser;
use graftwood::{Cli, Link, ServerClient, run};
use graftwood_daemon::{Daemon, DaemonConfig};
use graftwood_server::{Server, ServerConfig};

/// A real server on a free port: its base URL.
fn server() -> String {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let server = Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()))
                .await
                .unwrap();
            sender.send(server.local_addr()).unwrap();
            server.serve(std::future::pending()).await.unwrap();
        });
    });
    format!("http://{}", receiver.recv().unwrap())
}

/// A daemon in front of `upstream`: its socket.
fn daemon(upstream: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gwe-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.join("d.sock");
    let config = DaemonConfig::new(&socket, upstream);
    let (ready, bound) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let daemon = Daemon::bind(&config).unwrap();
            ready.send(()).unwrap();
            daemon.serve(std::future::pending()).await.unwrap();
        });
    });
    bound.recv().unwrap();
    socket
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gwe-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Runs `gw` with `args` and returns what it printed.
fn gw(args: &[&str]) -> String {
    let cli = Cli::try_parse_from(std::iter::once("gw").chain(args.iter().copied())).unwrap();
    let mut out = Vec::new();
    run(&cli, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn tree(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().is_some_and(|name| name == ".gw") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                files.push((relative, fs::read(&path).unwrap()));
            }
        }
    }
    files.sort();
    files
}

#[test]
fn every_working_copy_command_works_through_a_daemon() {
    let server = server();
    let socket = daemon(&server);
    let sock = socket.to_str().unwrap();
    assert!(
        Link::at(&socket).client(&server).is_through_daemon(),
        "discovery picks the daemon for its own server"
    );

    let source = scratch("source");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::write(source.join("README.md"), b"# demo\n").unwrap();
    fs::write(source.join("src/lib.rs"), b"pub fn f() {}\n").unwrap();
    let args = |rest: &[&str]| -> Vec<String> {
        ["--server", &server, "--daemon", sock]
            .iter()
            .chain(rest)
            .map(ToString::to_string)
            .collect()
    };
    let go = |rest: &[&str]| {
        let owned = args(rest);
        gw(&owned.iter().map(String::as_str).collect::<Vec<_>>())
    };

    assert!(go(&["import", source.to_str().unwrap()]).starts_with("imported 2 files"));

    let mine = scratch("mine");
    let theirs = scratch("theirs");
    go(&["clone", mine.to_str().unwrap()]);
    go(&["clone", theirs.to_str().unwrap()]);
    assert_eq!(
        tree(&mine),
        tree(&source),
        "a clone through the daemon matches"
    );

    fs::write(theirs.join("theirs.txt"), b"theirs\n").unwrap();
    go(&["commit", "-m", "theirs", "--dir", theirs.to_str().unwrap()]);

    fs::write(mine.join("mine.txt"), b"mine\n").unwrap();
    assert_eq!(
        go(&["status", "--dir", mine.to_str().unwrap()]),
        "A mine.txt\n"
    );
    let updated = go(&["update", "--dir", mine.to_str().unwrap()]);
    assert!(updated.starts_with("updated 1 changes to "), "{updated}");
    assert!(
        go(&["commit", "-m", "mine", "--dir", mine.to_str().unwrap()])
            .starts_with("committed 1 changes")
    );

    go(&["update", "--dir", theirs.to_str().unwrap()]);
    assert_eq!(tree(&mine), tree(&theirs));

    // The same repository, read straight from the server, agrees.
    let direct = scratch("direct");
    gw(&[
        "--server",
        &server,
        "--no-daemon",
        "clone",
        direct.to_str().unwrap(),
    ]);
    assert_eq!(tree(&direct), tree(&mine));
    assert!(!ServerClient::new(&server).is_through_daemon());
}
