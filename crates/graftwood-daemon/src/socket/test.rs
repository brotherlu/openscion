//! Unit tests for binding the daemon's socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use super::listen;
use crate::Error;

/// A fresh directory only its owner can enter.
fn private(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gwd-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[tokio::test]
async fn the_socket_is_private_and_its_new_directory_is_too() {
    let base = private("fresh");
    let path = base.join("a/b/d.sock");
    let _listener = listen(&path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    let directory = fs::metadata(path.parent().unwrap()).unwrap();
    assert_eq!(directory.mode() & 0o777, 0o700);
}

#[tokio::test]
async fn a_directory_others_can_enter_is_refused() {
    let base = private("open");
    fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
    let error = listen(&base.join("daemon.sock")).unwrap_err();
    assert!(matches!(error, Error::InsecureDirectory { .. }), "{error}");
}

#[tokio::test]
async fn a_socket_left_by_a_dead_daemon_is_replaced() {
    let base = private("stale");
    let path = base.join("daemon.sock");
    drop(listen(&path).unwrap());
    assert!(path.exists(), "the file outlives its listener");
    let _again = listen(&path).unwrap();
}

#[tokio::test]
async fn a_socket_with_a_daemon_behind_it_is_not_taken() {
    let base = private("live");
    let path = base.join("daemon.sock");
    let _first = listen(&path).unwrap();
    let error = listen(&path).unwrap_err();
    assert!(matches!(error, Error::AlreadyRunning { .. }), "{error}");
}

#[tokio::test]
async fn something_that_is_not_a_socket_is_not_deleted() {
    let base = private("file");
    let path = base.join("daemon.sock");
    fs::write(&path, b"mine").unwrap();
    let error = listen(&path).unwrap_err();
    assert!(matches!(error, Error::Bind { .. }), "{error}");
    assert_eq!(fs::read(&path).unwrap(), b"mine");
}

#[tokio::test]
async fn a_directory_that_cannot_be_made_is_an_error() {
    let base = private("blocked");
    let file = base.join("file");
    fs::write(&file, b"x").unwrap();
    let error = listen(&file.join("graftwood/daemon.sock")).unwrap_err();
    assert!(matches!(error, Error::Directory { .. }), "{error}");
}

#[tokio::test]
async fn a_symlinked_directory_is_refused() {
    let base = private("linked-target");
    let link = base.with_file_name(format!("gwd-{}-linked", std::process::id()));
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&base, &link).unwrap();
    let error = listen(&link.join("daemon.sock")).unwrap_err();
    assert!(
        matches!(
            error,
            Error::UntrustedDirectory {
                reason: graftwood::Untrusted::Symlink,
                ..
            }
        ),
        "{error}"
    );
    assert!(!base.join("daemon.sock").exists());
}
