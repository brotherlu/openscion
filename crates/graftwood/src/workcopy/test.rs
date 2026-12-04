//! Unit tests for working-copy scanning and state.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;

use graftwood_core::{EntryKind, ObjectId};

use super::format;
use super::{
    Checkout, FileState, Scanned, State, load, save, scan, unchanged, write_file, write_files,
};
use crate::Error;
use crate::test_support::scratch;

#[test]
fn scan_lists_files_sorted_and_skips_the_state_directory() {
    let root = scratch("scan");
    fs::create_dir_all(root.join("b/c")).unwrap();
    fs::create_dir_all(root.join(".gw")).unwrap();
    fs::write(root.join("b/c/d.txt"), b"d").unwrap();
    fs::write(root.join("a.txt"), b"aa").unwrap();
    fs::write(root.join(".gw/state.json"), b"{}").unwrap();
    fs::create_dir_all(root.join("x/.gw")).unwrap();
    fs::write(root.join("x/.gw/kept"), b"").unwrap();
    let paths: Vec<_> = scan(&root).unwrap().into_iter().map(|f| f.path).collect();
    assert_eq!(paths, ["a.txt", "b/c/d.txt", "x/.gw/kept"]);
}

#[cfg(unix)]
#[test]
fn scan_detects_executables_and_symlinks() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("kinds");
    fs::write(root.join("run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("run.sh", root.join("link")).unwrap();
    let files = scan(&root).unwrap();
    assert_eq!(files[0].kind, EntryKind::Symlink);
    assert_eq!(files[1].kind, EntryKind::Executable);
    assert_eq!(super::read_content(&root, &files[0]).unwrap(), b"run.sh");
}

#[test]
fn scanning_a_missing_directory_is_an_io_error() {
    let root = scratch("missing").join("nope");
    assert!(matches!(scan(&root), Err(Error::Io { .. })));
}

#[test]
fn state_round_trips_and_stamps_its_write_time() {
    let root = scratch("state");
    let mut state = State {
        server: "http://h:1".to_owned(),
        ref_name: "main".to_owned(),
        base: ObjectId::from_bytes([1; 32]),
        sparse: Some("dir".to_owned()),
        written_at: 0,
        files: BTreeMap::from([(
            "a".to_owned(),
            FileState {
                kind: EntryKind::File,
                blob: ObjectId::from_bytes([2; 32]),
                size: 1,
                mtime: 2,
            },
        )]),
    };
    save(&root, &mut state).unwrap();
    assert!(state.written_at > 0);
    assert_eq!(load(&root).unwrap(), state);
    assert!(super::is_working_copy(&root));
}

#[test]
fn loading_a_missing_or_corrupt_state_fails() {
    let root = scratch("bad-state");
    assert!(matches!(load(&root), Err(Error::NotAWorkingCopy(_))));
    fs::create_dir_all(root.join(".gw")).unwrap();
    fs::write(root.join(".gw/state.json"), b"not json").unwrap();
    let error = load(&root).unwrap_err();
    assert!(matches!(error, Error::BadState { .. }));
    assert!(error.to_string().contains("corrupt working-copy state"));
    fs::remove_file(root.join(".gw/state.json")).unwrap();
    fs::create_dir(root.join(".gw/state.json")).unwrap();
    assert!(matches!(load(&root), Err(Error::Io { .. })));
}

#[test]
fn a_file_is_unchanged_only_if_its_stat_data_matches_and_predates_the_state() {
    let blob = ObjectId::from_bytes([3; 32]);
    let known = FileState {
        kind: EntryKind::File,
        blob,
        size: 5,
        mtime: 100,
    };
    let file = Scanned {
        path: "a".to_owned(),
        kind: EntryKind::File,
        size: 5,
        mtime: 100,
    };
    assert!(unchanged(&file, &known, 101));
    assert!(!unchanged(&file, &known, 100), "racily clean");
    assert!(!unchanged(
        &Scanned {
            size: 6,
            ..file.clone()
        },
        &known,
        101
    ));
    assert!(!unchanged(
        &Scanned {
            mtime: 99,
            ..file.clone()
        },
        &known,
        101
    ));
    let executable = Scanned {
        kind: EntryKind::Executable,
        ..file
    };
    assert!(!unchanged(&executable, &known, 101));
}

#[test]
fn write_file_creates_parents_and_honours_the_kind() {
    let root = scratch("write");
    write_file(&root, "a/b/c.txt", EntryKind::File, b"c").unwrap();
    write_file(&root, "a/run", EntryKind::Executable, b"x").unwrap();
    write_file(&root, "a/link", EntryKind::Symlink, b"run").unwrap();
    assert_eq!(fs::read(root.join("a/b/c.txt")).unwrap(), b"c");
    let kinds: Vec<_> = scan(&root).unwrap().into_iter().map(|f| f.kind).collect();
    if cfg!(unix) {
        assert_eq!(
            kinds,
            [EntryKind::File, EntryKind::Symlink, EntryKind::Executable]
        );
    }
    // A file cannot be written where a file already sits as its parent.
    let error = write_file(&root, "a/b/c.txt/d", EntryKind::File, b"d").unwrap_err();
    assert!(matches!(error, Error::Io { .. }));
}

#[test]
fn write_files_writes_many_files_across_directories_and_reports_each_one_in_order() {
    let root = scratch("write-files");
    let names: Vec<String> = (0..200).map(|n| format!("d{}/f{n}.txt", n % 7)).collect();
    let contents: Vec<Vec<u8>> = (0..200usize).map(|n| vec![b'a'; n + 1]).collect();
    let files: Vec<_> = names
        .iter()
        .zip(&contents)
        .map(|(path, bytes)| Checkout {
            path,
            kind: EntryKind::File,
            bytes,
            replace: false,
        })
        .collect();
    let stats = write_files(&root, &files).unwrap();
    assert_eq!(stats.len(), 200);
    for (n, ((path, bytes), (size, _))) in names.iter().zip(&contents).zip(&stats).enumerate() {
        assert_eq!(fs::read(root.join(path)).unwrap(), *bytes, "file {n}");
        assert_eq!(*size, bytes.len() as u64, "the size of file {n}");
    }
    // Nothing to write, and one file, are fine too.
    assert_eq!(write_files(&root, &[]).unwrap().len(), 0);
    assert_eq!(write_files(&root, &files[..1]).unwrap().len(), 1);
}

#[test]
fn write_files_replaces_what_is_there_and_fails_with_the_first_error() {
    let root = scratch("write-files-replace");
    fs::create_dir_all(root.join("d")).unwrap();
    fs::write(root.join("d/old.txt"), b"old").unwrap();
    let replacing = |path, bytes| Checkout {
        path,
        kind: EntryKind::File,
        bytes,
        replace: true,
    };
    // A replaced file ends up with the new content, and a missing one is fine.
    write_files(
        &root,
        &[
            replacing("d/old.txt", b"new"),
            replacing("d/fresh.txt", b"x"),
        ],
    )
    .unwrap();
    assert_eq!(fs::read(root.join("d/old.txt")).unwrap(), b"new");
    assert_eq!(fs::read(root.join("d/fresh.txt")).unwrap(), b"x");

    // A path whose parent is a file cannot be written; the others still are.
    fs::write(root.join("blocked"), b"a file").unwrap();
    let files = [
        replacing("ok-1.txt", b"1"),
        replacing("blocked/inside.txt", b"2"),
        replacing("ok-2.txt", b"3"),
    ];
    let error = write_files(&root, &files).unwrap_err();
    assert!(matches!(error, Error::Io { .. }), "{error:?}");
    assert!(root.join("ok-1.txt").exists() && root.join("ok-2.txt").exists());
}

#[cfg(unix)]
#[test]
fn write_files_cannot_remove_a_file_it_has_no_right_to() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("write-files-remove");
    fs::create_dir_all(root.join("locked")).unwrap();
    fs::write(root.join("locked/f.txt"), b"x").unwrap();
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o500)).unwrap();
    let files = [Checkout {
        path: "locked/f.txt",
        kind: EntryKind::File,
        bytes: b"y",
        replace: true,
    }];
    let outcome = write_files(&root, &files);
    fs::set_permissions(root.join("locked"), fs::Permissions::from_mode(0o700)).unwrap();
    // Running as root can remove it anyway; everyone else gets an I/O error.
    if let Err(error) = outcome {
        assert!(matches!(error, Error::Io { .. }), "{error:?}");
    }
}

fn sample_state() -> State {
    let kinds = [
        EntryKind::File,
        EntryKind::Executable,
        EntryKind::Symlink,
        EntryKind::Tree,
    ];
    State {
        server: "http://h:1".to_owned(),
        ref_name: "main".to_owned(),
        base: ObjectId::from_bytes([1; 32]),
        sparse: Some("dir".to_owned()),
        written_at: 77,
        files: (0u8..)
            .zip(kinds)
            .map(|(n, kind)| {
                (
                    format!("dir/файл-{n}.txt"),
                    FileState {
                        kind,
                        blob: ObjectId::from_bytes([n + 10; 32]),
                        size: u64::from(n) * 1000,
                        mtime: u64::MAX - u64::from(n),
                    },
                )
            })
            .collect(),
    }
}

#[test]
fn the_binary_state_round_trips_every_kind_with_and_without_a_sparse_directory() {
    let mut state = sample_state();
    assert_eq!(format::decode(&format::encode(&state)), Ok(state.clone()));
    state.sparse = None;
    state.files.clear();
    assert_eq!(format::decode(&format::encode(&state)), Ok(state));
}

#[test]
fn a_truncated_or_damaged_binary_state_is_refused_at_every_length() {
    let bytes = format::encode(&sample_state());
    for length in 0..bytes.len() {
        assert!(format::decode(&bytes[..length]).is_err(), "cut to {length}");
    }
    let mut extra = bytes.clone();
    extra.push(0);
    assert_eq!(
        format::decode(&extra),
        Err("trailing bytes after the last file")
    );

    // Each field that can be wrong, patched at its known offset.
    let patch = |at: usize, value: u8| {
        let mut changed = bytes.clone();
        changed[at] = value;
        format::decode(&changed)
    };
    assert_eq!(patch(0, b'X'), Err("not a binary state file"));
    let sparse_flag = 4 + 4 + "http://h:1".len() + 4 + "main".len();
    assert_eq!(patch(sparse_flag, 9), Err("bad sparse flag"));
    let first_kind = sparse_flag + 1 + 4 + "dir".len() + 32 + 8 + 4 + 2 + "dir/файл-0.txt".len();
    assert_eq!(patch(first_kind, 9), Err("unknown entry kind"));
    // A server name that is not UTF-8.
    assert_eq!(patch(8, 0xff), Err("a string is not UTF-8"));
    // A path that is not UTF-8.
    assert_eq!(patch(first_kind - 3, 0xff), Err("a path is not UTF-8"));
}

#[test]
fn state_is_saved_in_binary_and_a_json_state_from_an_earlier_version_is_read_then_retired() {
    let root = scratch("state-migrate");
    let mut state = sample_state();
    fs::create_dir_all(root.join(".gw")).unwrap();
    fs::write(
        root.join(".gw/state.json"),
        serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
    assert!(super::is_working_copy(&root));
    assert_eq!(load(&root).unwrap(), state);

    save(&root, &mut state).unwrap();
    assert!(
        !root.join(".gw/state.json").exists(),
        "the old file is retired"
    );
    assert!(
        fs::read(root.join(".gw/state"))
            .unwrap()
            .starts_with(b"GWS1")
    );
    assert_eq!(load(&root).unwrap(), state);

    // A damaged binary file is a bad state, not a panic.
    fs::write(root.join(".gw/state"), b"GWS1 and then nothing sensible").unwrap();
    assert!(matches!(load(&root), Err(Error::BadState { .. })));

    // A file the legacy path cannot be removed from is an I/O error on save.
    fs::create_dir(root.join(".gw/state.json")).unwrap();
    fs::write(root.join(".gw/state.json/keep"), b"x").unwrap();
    assert!(matches!(save(&root, &mut state), Err(Error::Io { .. })));
}
