//! `gw git import`, run as the binary, against a real server and a real git
//! repository: the acceptance test for phase 6 from a user's side.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use graftwood_server::{Server, ServerConfig};

const BINARY: &str = env!("CARGO_BIN_EXE_gw");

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

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Ada Author")
        .env("GIT_AUTHOR_EMAIL", "ada@example.com")
        .env("GIT_COMMITTER_NAME", "Cy Committer")
        .env("GIT_COMMITTER_EMAIL", "cy@example.com")
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn repository(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gw-gitimport-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.txt"), b"a\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "first"]);
    std::fs::write(dir.join("b.txt"), b"b\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "second"]);
    dir
}

fn gw(server: &str, args: &[&str]) -> Output {
    Command::new(BINARY)
        .args(["--server", server, "--no-daemon", "git", "import"])
        .args(args)
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn a_history_is_imported_then_kept_current_and_then_left_alone() {
    let server = server();
    let repo = repository("history");
    let path = repo.to_str().unwrap();

    let first = gw(&server, &[path]);
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(
        stdout(&first).starts_with("imported 2 changesets from 2 commits into git/main, now at "),
        "{}",
        stdout(&first)
    );

    let again = gw(&server, &[path]);
    assert!(
        stdout(&again).starts_with("git/main is up to date at "),
        "{}",
        stdout(&again)
    );

    std::fs::write(repo.join("c.txt"), b"c\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "third"]);
    let more = gw(&server, &[path]);
    assert!(
        stdout(&more).starts_with("imported 1 changeset from 1 commit into git/main"),
        "{}",
        stdout(&more)
    );

    let log = Command::new(BINARY)
        .args(["--server", &server, "--no-daemon", "log", "git/main"])
        .output()
        .unwrap();
    let lines: Vec<String> = stdout(&log).lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].ends_with("third"), "{lines:?}");
    assert!(lines[2].ends_with("first"), "{lines:?}");
}

#[test]
fn a_dry_run_says_what_would_happen_and_writes_nothing() {
    let server = server();
    let repo = repository("dry");
    let path = repo.to_str().unwrap();
    let dry = gw(&server, &[path, "--dry-run"]);
    assert_eq!(
        stdout(&dry),
        "would import 2 changesets from 2 commits into git/main\n"
    );
    let real = gw(&server, &[path]);
    assert!(
        stdout(&real).starts_with("imported 2 changesets"),
        "imported after a dry run"
    );
}

#[test]
fn flags_choose_the_branch_the_ref_and_the_directory() {
    let server = server();
    let repo = repository("flags");
    let path = repo.to_str().unwrap();
    git(&repo, &["branch", "release"]);
    let out = gw(
        &server,
        &[
            path, "--branch", "release", "--ref", "mirror", "--paths", "a.txt",
        ],
    );
    assert!(
        stdout(&out).starts_with("imported 1 changeset from 2 commits into mirror"),
        "{}\n{}",
        stdout(&out),
        stderr(&out)
    );
    assert!(stdout(&out).contains("1 commit changed nothing this import carries"));
}

#[test]
fn strict_fails_with_a_message_and_a_failure_status() {
    let server = server();
    let repo = repository("strict");
    let blob = git(&repo, &["rev-parse", "HEAD"]);
    git(
        &repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{blob},vendor/lib"),
        ],
    );
    git(&repo, &["commit", "-q", "-m", "a submodule"]);
    let path = repo.to_str().unwrap();
    let strict = gw(&server, &[path, "--strict"]);
    assert!(!strict.status.success());
    assert_eq!(
        stderr(&strict),
        "gw: --strict was given and the import would leave out entries (1)\n"
    );
    let lenient = gw(&server, &[path]);
    assert!(lenient.status.success(), "{}", stderr(&lenient));
    assert!(stdout(&lenient).contains("skipped 1 entry:\n  submodule: 1 (vendor/lib)\n"));
}

#[test]
fn a_directory_that_is_not_a_repository_fails_with_a_message() {
    let server = server();
    let dir = std::env::temp_dir().join(format!("gw-gitimport-{}-none", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = gw(&server, &[dir.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).starts_with("gw: git rev-parse --git-dir failed: "),
        "{}",
        stderr(&out)
    );
}
