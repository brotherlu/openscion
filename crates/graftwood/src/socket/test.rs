//! Unit tests for the default socket location.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use super::{current_uid, default_socket_path, socket_path};

#[test]
fn a_runtime_directory_holds_the_socket_in_a_graftwood_directory() {
    let path = socket_path(Some("/run/user/1000"), || panic!("no uid needed"));
    assert_eq!(
        path,
        Some(PathBuf::from("/run/user/1000/graftwood/daemon.sock"))
    );
}

#[test]
fn without_a_runtime_directory_the_socket_is_under_tmp_by_user_id() {
    let path = socket_path(None, || Some("501".to_owned()));
    assert_eq!(path, Some(PathBuf::from("/tmp/graftwood-501/daemon.sock")));
    let empty = socket_path(Some(""), || Some("7".to_owned()));
    assert_eq!(empty, Some(PathBuf::from("/tmp/graftwood-7/daemon.sock")));
}

#[test]
fn with_neither_there_is_no_default() {
    assert_eq!(socket_path(None, || None), None);
}

#[cfg(unix)]
#[test]
fn the_user_id_is_a_number() {
    let uid = current_uid().unwrap();
    assert!(uid.bytes().all(|b| b.is_ascii_digit()), "{uid}");
}

#[cfg(unix)]
#[test]
fn the_default_path_names_a_socket_file() {
    let path = default_socket_path().unwrap();
    assert!(path.ends_with("daemon.sock"), "{}", path.display());
}
