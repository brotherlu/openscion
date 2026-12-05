//! Unit tests for the default socket location.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use super::{
    Untrusted, check_directory, check_socket_directory, current_uid, default_socket_path,
    socket_path, user_id,
};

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

/// A fresh directory with `mode`, owned by whoever runs the tests.
fn directory(name: &str, mode: u32) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gws-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
    dir
}

#[test]
fn the_user_id_is_the_owner_of_what_this_process_creates() {
    let dir = directory("uid", 0o700);
    assert_eq!(user_id(), Some(fs::metadata(&dir).unwrap().uid()));
}

#[test]
fn a_private_directory_of_our_own_may_hold_the_socket() {
    assert_eq!(check_socket_directory(&directory("private", 0o700)), Ok(()));
}

#[test]
fn a_directory_someone_else_could_control_may_not_hold_the_socket() {
    // Anyone may create `/tmp/graftwood-<uid>` before the user's daemon does,
    // and put a daemon of their own in it.
    let mine = directory("mine", 0o700);
    let uid = user_id().unwrap();
    for mode in [0o755, 0o710, 0o701, 0o770, 0o707] {
        let open = directory(&format!("open-{mode:o}"), mode);
        assert_eq!(
            check_socket_directory(&open),
            Err(Untrusted::OpenToOthers),
            "{mode:o}"
        );
    }
    assert_eq!(
        check_directory(&mine, Some(uid + 1)),
        Err(Untrusted::OtherOwner)
    );
    assert_eq!(check_directory(&mine, None), Err(Untrusted::UnknownUser));
    let link = mine.with_file_name(format!("gws-{}-link", std::process::id()));
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(&mine, &link).unwrap();
    assert_eq!(check_socket_directory(&link), Err(Untrusted::Symlink));
    let file = mine.join("a-file");
    fs::write(&file, b"").unwrap();
    assert_eq!(check_socket_directory(&file), Err(Untrusted::NotADirectory));
    assert_eq!(
        check_socket_directory(&mine.join("missing")),
        Err(Untrusted::Missing)
    );
}

#[test]
fn each_reason_reads_as_a_sentence() {
    for (reason, says) in [
        (Untrusted::Missing, "does not exist"),
        (Untrusted::Symlink, "symlink"),
        (Untrusted::NotADirectory, "not a directory"),
        (Untrusted::OtherOwner, "another user"),
        (Untrusted::OpenToOthers, "other users can enter"),
        (Untrusted::UnknownUser, "user id"),
    ] {
        assert!(reason.to_string().contains(says), "{reason}");
    }
}
