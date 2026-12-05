//! Unit tests for working-copy scanning and state.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;

use graftwood_core::{EntryKind, ObjectId, RepoPath, Token};

use super::format;
use super::{
    Checkout, FileState, Scanned, State, load, remove_file, save, scan, unchanged, write_file,
    write_files,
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
        token: None,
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
        token: Some(Token::new("daemon-1", "/work/tree", 42)),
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

/// The state as `GWS1` wrote it: the same, without the token.
fn version_one(state: &State) -> Vec<u8> {
    let mut v2 = format::encode(state);
    // The token line sits right after `written_at`, which ends with the base.
    let token_at = 4
        + 4
        + state.server.len()
        + 4
        + state.ref_name.len()
        + 1
        + state.sparse.as_ref().map_or(0, |s| 4 + s.len())
        + 32
        + 8;
    let token_len = 1 + state
        .token
        .as_ref()
        .map_or(0, |t| 4 + t.instance.len() + 4 + t.root.len() + 8);
    v2.drain(token_at..token_at + token_len);
    v2[3] = b'1';
    v2
}

#[test]
fn a_version_one_state_without_a_token_is_still_read() {
    let mut state = sample_state();
    let bytes = version_one(&state);
    assert!(bytes.starts_with(b"GWS1"));
    state.token = None;
    assert_eq!(format::decode(&bytes), Ok(state));
}

#[test]
fn a_token_flag_that_is_neither_zero_nor_one_is_refused() {
    let mut state = sample_state();
    state.token = None;
    let mut bytes = format::encode(&state);
    let token_at = 4
        + 4
        + state.server.len()
        + 4
        + state.ref_name.len()
        + 1
        + state.sparse.as_ref().map_or(0, |s| 4 + s.len())
        + 32
        + 8;
    bytes[token_at] = 7;
    assert_eq!(format::decode(&bytes), Err("bad token flag"));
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
    let token = 1 + 4 + "daemon-1".len() + 4 + "/work/tree".len() + 8;
    let first_kind =
        sparse_flag + 1 + 4 + "dir".len() + 32 + 8 + token + 4 + 2 + "dir/файл-0.txt".len();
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
            .starts_with(b"GWS2")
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

/// A state that matches `root` exactly, trusting every file's stat data.
fn tracked(root: &std::path::Path) -> State {
    let mut state = State {
        server: "http://h:1".to_owned(),
        ref_name: "main".to_owned(),
        base: ObjectId::from_bytes([1; 32]),
        sparse: None,
        written_at: u64::MAX,
        token: None,
        files: BTreeMap::new(),
    };
    super::changes(root, &mut state).unwrap();
    state
}

/// What the daemon would list for `touched`: a path that is a file now is a
/// path, one that is a directory or gone is a directory.
fn named(root: &std::path::Path, touched: &[&str]) -> (Vec<RepoPath>, Vec<RepoPath>) {
    let (mut paths, mut dirs) = (Vec::new(), Vec::new());
    for path in touched {
        let path = RepoPath::new(*path).unwrap();
        match fs::symlink_metadata(root.join(path.as_str())) {
            Ok(meta) if !meta.is_dir() => paths.push(path),
            _ => dirs.push(path),
        }
    }
    (paths, dirs)
}

/// Asserts that looking only at `touched` finds what a full scan finds, and
/// leaves the state the same.
fn assert_guided_equals_full(root: &std::path::Path, before: &State, touched: &[&str]) {
    let (mut by_scan, mut by_hint) = (before.clone(), before.clone());
    let full = super::changes(root, &mut by_scan).unwrap();
    let (paths, dirs) = named(root, touched);
    let guided = super::changes_guided(root, &mut by_hint, &paths, &dirs).unwrap();
    let summary = |changes: &super::Changes| {
        let found: Vec<_> = changes
            .found
            .iter()
            .map(|f| (f.path.clone(), f.kind, f.blob, f.added))
            .collect();
        (found, changes.deleted.clone())
    };
    assert_eq!(summary(&guided), summary(&full), "touched {touched:?}");
    assert_eq!(by_hint.files, by_scan.files, "touched {touched:?}");
}

fn fixture(name: &str) -> std::path::PathBuf {
    let root = scratch(name);
    for (path, body) in [
        ("a.txt", "a"),
        ("b.txt", "b"),
        ("src/lib.rs", "lib"),
        ("src/deep/mod.rs", "mod"),
        ("src/deep/more.rs", "more"),
        ("docs/guide.md", "guide"),
        ("docs/copy.md", "guide"),
    ] {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }
    root
}

#[test]
fn a_guided_look_at_exactly_what_changed_finds_what_a_scan_finds() {
    let root = fixture("guided-files");
    let state = tracked(&root);
    fs::write(root.join("a.txt"), b"changed!").unwrap();
    fs::write(root.join("new.txt"), b"new").unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    fs::rename(root.join("docs/copy.md"), root.join("docs/moved.md")).unwrap();
    assert_guided_equals_full(
        &root,
        &state,
        &["a.txt", "new.txt", "b.txt", "docs/copy.md", "docs/moved.md"],
    );
}

#[test]
fn a_guided_look_follows_directories_renamed_removed_and_replaced() {
    let root = fixture("guided-dirs");
    let state = tracked(&root);
    // A directory renamed: the old name is gone, the new one holds its files.
    fs::rename(root.join("src/deep"), root.join("src/shallow")).unwrap();
    assert_guided_equals_full(&root, &state, &["src/deep", "src/shallow"]);

    // A directory removed with everything in it, and named only as itself.
    let root = fixture("guided-removed");
    let state = tracked(&root);
    fs::remove_dir_all(root.join("src")).unwrap();
    assert_guided_equals_full(&root, &state, &["src"]);

    // A file replaced by a directory, and a directory by a file.
    let root = fixture("guided-swap");
    let state = tracked(&root);
    fs::remove_file(root.join("a.txt")).unwrap();
    fs::create_dir(root.join("a.txt")).unwrap();
    fs::write(root.join("a.txt/inner"), b"inner").unwrap();
    fs::remove_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs"), b"now a file").unwrap();
    assert_guided_equals_full(&root, &state, &["a.txt", "docs"]);
}

#[cfg(unix)]
#[test]
fn a_guided_look_sees_modes_symlinks_and_touches_that_changed_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let root = fixture("guided-kinds");
    let state = tracked(&root);
    fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    std::os::unix::fs::symlink("a.txt", root.join("b.txt")).unwrap();
    // Rewritten with the same bytes: touched, not changed.
    fs::write(root.join("src/lib.rs"), b"lib").unwrap();
    assert_guided_equals_full(&root, &state, &["a.txt", "b.txt", "src/lib.rs"]);
}

#[test]
fn a_guided_look_with_nothing_named_finds_nothing_and_examines_nothing() {
    let root = fixture("guided-none");
    let mut state = tracked(&root);
    let guided = super::changes_guided(&root, &mut state, &[], &[]).unwrap();
    assert!(guided.is_empty());
    assert_eq!(guided.examined, 0);
}

#[test]
fn one_edit_in_ten_thousand_files_examines_one_file_when_guided() {
    let root = scratch("guided-big");
    for dir in 0..100 {
        let directory = root.join(format!("d{dir:03}"));
        fs::create_dir_all(&directory).unwrap();
        for file in 0..100 {
            fs::write(
                directory.join(format!("f{file:03}.txt")),
                format!("{dir} {file}"),
            )
            .unwrap();
        }
    }
    let mut state = tracked(&root);
    assert_eq!(state.files.len(), 10_000);
    fs::write(root.join("d042/f007.txt"), b"edited").unwrap();

    let mut scanned = state.clone();
    let full = super::changes(&root, &mut scanned).unwrap();
    assert_eq!(full.examined, 10_000);

    let (paths, dirs) = named(&root, &["d042/f007.txt"]);
    let guided = super::changes_guided(&root, &mut state, &paths, &dirs).unwrap();
    assert_eq!(guided.examined, 1, "only the named path was stat'ed");
    assert_eq!(
        guided
            .found
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>(),
        ["d042/f007.txt"]
    );
    assert_eq!(state.files, scanned.files);
}

fn file<'a>(path: &'a str, kind: EntryKind, bytes: &'a [u8]) -> Checkout<'a> {
    Checkout {
        path,
        kind,
        bytes,
        replace: false,
    }
}

fn refused(result: crate::Result<impl std::fmt::Debug>, path: &str) {
    match result {
        Err(Error::UnsafePath { path: got, .. }) => assert_eq!(got, path),
        other => panic!("{path}: expected UnsafePath, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn a_file_is_never_written_or_removed_through_a_symlinked_directory() {
    let root = scratch("through-link");
    let outside = scratch("through-link-outside");
    fs::write(outside.join("kept"), b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
    fs::create_dir_all(root.join("real")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("real/deeper")).unwrap();
    for path in [
        "link/new",
        "link/kept",
        "real/deeper/new",
        "real/deeper/x/y",
    ] {
        refused(write_file(&root, path, EntryKind::File, b"in"), path);
        refused(
            write_files(&root, &[file(path, EntryKind::Symlink, b"target")]),
            path,
        );
    }
    refused(remove_file(&root, "link/kept"), "link/kept");
    assert_eq!(fs::read(outside.join("kept")).unwrap(), b"outside");
    let mut left: Vec<_> = fs::read_dir(&outside)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["kept"], "nothing was written outside");
    // The symlink itself is an ordinary entry: it can be replaced and removed.
    write_files(
        &root,
        &[Checkout {
            path: "link",
            kind: EntryKind::File,
            bytes: b"now a file",
            replace: true,
        }],
    )
    .unwrap();
    assert_eq!(fs::read(root.join("link")).unwrap(), b"now a file");
    remove_file(&root, "real/deeper").unwrap();
    assert!(fs::symlink_metadata(root.join("real/deeper")).is_err());
}

#[cfg(unix)]
#[test]
fn a_checkout_cannot_reach_outside_through_a_symlink_it_writes_itself() {
    // On a case-insensitive filesystem (macOS, Windows) `A` and `a` are one
    // name, so a tree holding a symlink `A` and a file `a/x` could have the
    // file written through the symlink. Files are written before any symlink,
    // so here `a/` is a directory by the time `A` is attempted, which fails.
    // On a case-sensitive filesystem both are written, side by side.
    let root = scratch("own-link");
    let outside = scratch("own-link-outside");
    let target = outside.to_str().unwrap().as_bytes().to_vec();
    let mut files = vec![
        file("A", EntryKind::Symlink, &target),
        file("a/pwned", EntryKind::File, b"from the tree"),
    ];
    // Enough files that the two would share one writer thread, in tree order.
    let names: Vec<String> = (0..20).map(|n| format!("filler{n:02}")).collect();
    files.extend(names.iter().map(|name| file(name, EntryKind::File, b"")));
    let written = write_files(&root, &files);
    assert!(!outside.join("pwned").exists(), "written outside the copy");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    if written.is_ok() {
        assert_eq!(fs::read(root.join("a/pwned")).unwrap(), b"from the tree");
        assert!(fs::symlink_metadata(root.join("A")).unwrap().is_symlink());
    }
}

#[test]
fn the_state_directory_is_never_written_by_a_checkout() {
    let root = scratch("reserved");
    for path in [".gw/state", ".gw/junk", ".GW/state", ".Gw/x/y", ".gw"] {
        refused(write_file(&root, path, EntryKind::File, b"x"), path);
        refused(remove_file(&root, path), path);
    }
    // One reserved path refuses the whole checkout, before anything is written.
    let files = [
        file("a.txt", EntryKind::File, b"a"),
        file(".gw/state", EntryKind::File, b"x"),
    ];
    refused(write_files(&root, &files), ".gw/state");
    assert!(!root.join("a.txt").exists());
    assert!(!root.join(".gw").exists());
    // Only the top level is reserved; `.gw` deeper down, or a longer name, is
    // an ordinary path.
    write_files(
        &root,
        &[
            file("x/.gw/kept", EntryKind::File, b"k"),
            file(".gwx", EntryKind::File, b"g"),
        ],
    )
    .unwrap();
    assert_eq!(fs::read(root.join("x/.gw/kept")).unwrap(), b"k");
}

#[test]
fn unsafe_paths_name_the_path_and_the_reason() {
    let error = Error::UnsafePath {
        path: ".gw/state".to_owned(),
        reason: "the working copy's own state directory",
    };
    assert_eq!(
        error.to_string(),
        "refusing to write .gw/state: the working copy's own state directory"
    );
}
