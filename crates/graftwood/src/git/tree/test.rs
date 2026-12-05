//! Tests for parsing git trees and diffing them: synthetic trees for every
//! case, and a comparison with `git diff-tree` on a real history.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use graftwood_core::EntryKind;

use super::{Diff, Entry, Mode, Reason, TreeEntry, diff, parse};
use crate::git::commit::parse as parse_commit;
use crate::git::fixture::Fixture;
use crate::git::{Kind, Reader};
use crate::{Error, Result};

const FILE: u32 = 0o100_644;
const EXEC: u32 = 0o100_755;
const LINK: u32 = 0o120_000;
const DIR: u32 = 0o040_000;
const SUB: u32 = 0o160_000;

fn entry(bits: u32, name: &str, id: &str) -> TreeEntry {
    named(bits, name.as_bytes(), id)
}

fn named(bits: u32, name: &[u8], id: &str) -> TreeEntry {
    TreeEntry {
        mode: Mode::from_bits(bits),
        bits,
        name: name.to_vec(),
        id: id.to_owned(),
    }
}

/// Trees by id, remembering which were read.
#[derive(Default)]
struct Store {
    trees: HashMap<String, Rc<Vec<TreeEntry>>>,
    loads: RefCell<Vec<String>>,
}

impl Store {
    fn put(&mut self, id: &str, entries: Vec<TreeEntry>) -> &mut Self {
        self.trees.insert(id.to_owned(), Rc::new(entries));
        self
    }

    fn diff(&self, old: Option<&str>, new: &str) -> Diff {
        diff(old, new, &mut |id| self.load(id)).unwrap()
    }

    fn load(&self, id: &str) -> Result<Rc<Vec<TreeEntry>>> {
        self.loads.borrow_mut().push(id.to_owned());
        self.trees.get(id).cloned().ok_or(Error::BadGitObject {
            id: id.to_owned(),
            message: "not in the store".to_owned(),
        })
    }

    fn loaded(&self) -> Vec<String> {
        let mut loads = self.loads.borrow().clone();
        loads.sort();
        loads
    }
}

fn upsert(path: &str, kind: EntryKind, blob: &str) -> Entry {
    Entry::Upsert {
        path: graftwood_core::RepoPath::new(path).unwrap(),
        kind,
        blob: blob.to_owned(),
    }
}

fn delete(path: &str) -> Entry {
    Entry::Delete {
        path: graftwood_core::RepoPath::new(path).unwrap(),
    }
}

#[test]
fn modes_are_read_as_git_records_them() {
    assert_eq!(Mode::from_bits(0o040_000), Mode::Tree);
    assert_eq!(Mode::from_bits(0o160_000), Mode::Submodule);
    assert_eq!(Mode::from_bits(0o120_000), Mode::Symlink);
    assert_eq!(Mode::from_bits(0o100_755), Mode::Executable);
    assert_eq!(Mode::from_bits(0o100_644), Mode::File);
    assert_eq!(
        Mode::from_bits(0o100_664),
        Mode::File,
        "old group-writable files"
    );
    assert_eq!(Mode::from_bits(0o100_775), Mode::Executable);
    assert_eq!(Mode::Tree.kind(), None);
    assert_eq!(Mode::Submodule.kind(), None);
    assert_eq!(Mode::File.kind(), Some(EntryKind::File));
    assert_eq!(Mode::Executable.kind(), Some(EntryKind::Executable));
    assert_eq!(Mode::Symlink.kind(), Some(EntryKind::Symlink));
}

#[test]
fn reasons_have_names_for_the_summary() {
    assert_eq!(Reason::Submodule.name(), "submodule");
    assert_eq!(Reason::InvalidPath.name(), "invalid path");
    assert_eq!(Reason::TooLarge.name(), "file too large");
    assert_eq!(Reason::NotUtf8.name(), "text not UTF-8");
}

fn raw(entries: &[(&str, &[u8], u8)], width: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (mode, name, fill) in entries {
        bytes.extend_from_slice(mode.as_bytes());
        bytes.push(b' ');
        bytes.extend_from_slice(name);
        bytes.push(0);
        bytes.extend(std::iter::repeat_n(*fill, width));
    }
    bytes
}

#[test]
fn a_tree_object_parses_at_either_id_width() {
    for width in [20, 32] {
        let bytes = raw(
            &[
                ("100644", b"a b.txt", 0xab),
                ("40000", b"dir", 0x01),
                ("160000", b"sub", 0x02),
                ("100755", b"\xff\xfe", 0x03),
            ],
            width,
        );
        let entries = parse("t", &bytes, width).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, b"a b.txt");
        assert_eq!(entries[0].mode, Mode::File);
        assert_eq!(entries[0].id, "ab".repeat(width));
        assert_eq!(
            entries[1].mode,
            Mode::Tree,
            "git writes 40000, without a zero"
        );
        assert_eq!(entries[2].mode, Mode::Submodule);
        assert_eq!(entries[3].name, b"\xff\xfe", "names are bytes");
        assert_eq!(entries[3].mode, Mode::Executable);
    }
    assert_eq!(parse("t", b"", 20).unwrap(), vec![]);
}

#[test]
fn a_malformed_tree_is_a_bad_object() {
    let good = raw(&[("100644", b"a", 1)], 20);
    for (bytes, what) in [
        (b"100644".to_vec(), "no mode"),
        (b"100644 name".to_vec(), "no name"),
        (good[..good.len() - 1].to_vec(), "truncated id"),
        (b"10x644 a\0".to_vec(), "not octal"),
        (b"\xff\xfe a\0".to_vec(), "not utf-8"),
    ] {
        let error = parse("t", &bytes, 20).unwrap_err();
        assert!(
            matches!(&error, Error::BadGitObject { id, .. } if id == "t"),
            "{what}: {error}"
        );
    }
}

#[test]
fn an_added_changed_deleted_and_retyped_file_are_found() {
    let mut store = Store::default();
    store
        .put(
            "old",
            vec![
                entry(FILE, "changed", "b1"),
                entry(FILE, "gone", "b2"),
                entry(FILE, "retyped", "b3"),
                entry(FILE, "same", "b4"),
                entry(FILE, "chmod", "b5"),
            ],
        )
        .put(
            "new",
            vec![
                entry(FILE, "added", "b6"),
                entry(FILE, "changed", "b7"),
                entry(LINK, "retyped", "b3"),
                entry(FILE, "same", "b4"),
                entry(EXEC, "chmod", "b5"),
            ],
        );
    let found = store.diff(Some("old"), "new");
    assert_eq!(
        found.entries,
        vec![
            upsert("added", EntryKind::File, "b6"),
            upsert("changed", EntryKind::File, "b7"),
            upsert("chmod", EntryKind::Executable, "b5"),
            delete("gone"),
            upsert("retyped", EntryKind::Symlink, "b3"),
        ]
    );
    assert_eq!(found.skips, vec![]);
}

#[test]
fn only_directories_whose_ids_differ_are_read() {
    let mut store = Store::default();
    store
        .put(
            "r1",
            vec![
                entry(DIR, "a", "a1"),
                entry(DIR, "b", "bs"),
                entry(DIR, "c", "cs"),
            ],
        )
        .put(
            "r2",
            vec![
                entry(DIR, "a", "a2"),
                entry(DIR, "b", "bs"),
                entry(DIR, "c", "cs"),
            ],
        )
        .put("a1", vec![entry(DIR, "deep", "d1"), entry(FILE, "x", "x1")])
        .put("a2", vec![entry(DIR, "deep", "d2"), entry(FILE, "x", "x1")])
        .put("d1", vec![entry(FILE, "f", "f1")])
        .put("d2", vec![entry(FILE, "f", "f2")]);
    let found = store.diff(Some("r1"), "r2");
    assert_eq!(
        found.entries,
        vec![upsert("a/deep/f", EntryKind::File, "f2")]
    );
    assert_eq!(
        store.loaded(),
        ["a1", "a2", "d1", "d2", "r1", "r2"],
        "b and c were identical and never read"
    );
}

#[test]
fn a_new_tree_is_everything_in_it() {
    let mut store = Store::default();
    store
        .put("r", vec![entry(DIR, "d", "d1"), entry(EXEC, "run", "b1")])
        .put("d1", vec![entry(FILE, "f", "b2")]);
    let found = store.diff(None, "r");
    assert_eq!(
        found.entries,
        vec![
            upsert("d/f", EntryKind::File, "b2"),
            upsert("run", EntryKind::Executable, "b1"),
        ]
    );
}

#[test]
fn a_directory_replaced_by_a_file_deletes_what_was_in_it() {
    let mut store = Store::default();
    store
        .put("old", vec![entry(DIR, "x", "x1")])
        .put("new", vec![entry(FILE, "x", "b9")])
        .put("x1", vec![entry(DIR, "n", "n1"), entry(FILE, "f", "b1")])
        .put("n1", vec![entry(FILE, "g", "b2")]);
    assert_eq!(
        store.diff(Some("old"), "new").entries,
        vec![
            upsert("x", EntryKind::File, "b9"),
            delete("x/f"),
            delete("x/n/g"),
        ]
    );
}

#[test]
fn a_file_replaced_by_a_directory_deletes_the_file_and_adds_what_is_in_it() {
    let mut store = Store::default();
    store
        .put("old", vec![entry(FILE, "x", "b1")])
        .put("new", vec![entry(DIR, "x", "x1")])
        .put("x1", vec![entry(FILE, "f", "b2")]);
    assert_eq!(
        store.diff(Some("old"), "new").entries,
        vec![delete("x"), upsert("x/f", EntryKind::File, "b2")]
    );
}

#[test]
fn submodules_are_skipped_when_added_and_ignored_when_removed() {
    let mut store = Store::default();
    store
        .put(
            "old",
            vec![entry(FILE, "becomes", "b1"), entry(SUB, "removed", "c1")],
        )
        .put(
            "new",
            vec![entry(SUB, "added", "c2"), entry(SUB, "becomes", "c3")],
        );
    let found = store.diff(Some("old"), "new");
    assert_eq!(found.entries, vec![delete("becomes")]);
    let skipped: Vec<_> = found
        .skips
        .iter()
        .map(|skip| (skip.path.as_str(), skip.reason))
        .collect();
    assert_eq!(
        skipped,
        vec![("added", Reason::Submodule), ("becomes", Reason::Submodule)]
    );
}

#[test]
fn a_submodule_becoming_a_file_is_an_upsert() {
    let mut store = Store::default();
    store
        .put("old", vec![entry(SUB, "m", "c1")])
        .put("new", vec![entry(FILE, "m", "b1")]);
    let found = store.diff(Some("old"), "new");
    assert_eq!(found.entries, vec![upsert("m", EntryKind::File, "b1")]);
    assert_eq!(found.skips, vec![]);
}

#[test]
fn paths_the_data_model_forbids_are_skipped_and_reported() {
    let long = "x".repeat(256);
    let mut store = Store::default();
    store
        .put(
            "new",
            vec![
                named(FILE, b"bad\xffname", "b1"),
                entry(FILE, &long, "b2"),
                entry(DIR, "bad dir\u{0}", "d1"),
                entry(FILE, "fine", "b3"),
            ],
        )
        .put("d1", vec![entry(FILE, "inside", "b4")]);
    let found = store.diff(None, "new");
    assert_eq!(found.entries, vec![upsert("fine", EntryKind::File, "b3")]);
    let reasons: Vec<_> = found.skips.iter().map(|skip| skip.reason).collect();
    assert_eq!(
        reasons.len(),
        3,
        "the directory is one skip, not one per file"
    );
    assert!(reasons.iter().all(|&reason| reason == Reason::InvalidPath));
    assert!(
        found
            .skips
            .iter()
            .any(|skip| skip.path == "bad\u{fffd}name")
    );
    assert!(
        !store.loaded().contains(&"d1".to_owned()),
        "an invalid directory is not read"
    );
}

#[test]
fn removing_what_could_never_have_been_imported_deletes_nothing() {
    let mut store = Store::default();
    store
        .put(
            "old",
            vec![named(FILE, b"bad\xff", "b1"), entry(DIR, "d", "d1")],
        )
        .put("new", vec![])
        .put(
            "d1",
            vec![named(FILE, b"\xfe", "b2"), entry(FILE, "ok", "b3")],
        );
    assert_eq!(store.diff(Some("old"), "new").entries, vec![delete("d/ok")]);
}

#[test]
fn a_directory_invalid_on_both_sides_is_not_compared() {
    let mut store = Store::default();
    store
        .put("old", vec![named(DIR, b"bad\xff", "d1")])
        .put("new", vec![named(DIR, b"bad\xff", "d2")]);
    let found = store.diff(Some("old"), "new");
    assert_eq!(found, Diff::default());
    assert_eq!(store.loaded(), ["new", "old"]);
}

#[test]
fn a_tree_that_cannot_be_read_is_an_error() {
    let mut store = Store::default();
    store.put("new", vec![entry(DIR, "d", "missing")]);
    let error = diff(None, "new", &mut |id| store.load(id)).unwrap_err();
    assert!(matches!(error, Error::BadGitObject { id, .. } if id == "missing"));
    assert!(diff(None, "absent", &mut |id| store.load(id)).is_err());
}

/// What `git diff-tree` says changed, as `U path` and `D path` lines.
fn git_says(repo: &Fixture, commit: &str) -> Vec<String> {
    let out = repo.git(&[
        "diff-tree",
        "--root",
        "-r",
        "--no-renames",
        "--no-commit-id",
        "--name-status",
        commit,
    ]);
    let mut lines: Vec<String> = out
        .lines()
        .map(|line| {
            let (status, path) = line.split_once('\t').unwrap();
            format!("{} {path}", if status == "D" { "D" } else { "U" })
        })
        .collect();
    lines.sort();
    lines
}

fn we_say(diff: &Diff) -> Vec<String> {
    let mut lines: Vec<String> = diff
        .entries
        .iter()
        .map(|entry| match entry {
            Entry::Upsert { path, .. } => format!("U {path}"),
            Entry::Delete { path } => format!("D {path}"),
        })
        .collect();
    lines.sort();
    lines
}

#[test]
fn the_diff_of_every_commit_in_a_real_history_matches_git_diff_tree() {
    let mut repo = Fixture::new("tree-real");
    repo.write("README", b"hello\n");
    repo.executable("bin/run", b"#!/bin/sh\n");
    repo.write("src/lib.rs", b"fn a() {}\n");
    repo.write("src/deep/er/x.txt", b"x\n");
    repo.symlink("link", "README");
    repo.commit("initial");
    repo.write("src/lib.rs", b"fn a() { 1 }\n");
    repo.remove("src/deep");
    repo.commit("edit and remove a directory");
    repo.remove("README");
    repo.write("README/inside", b"now a directory\n");
    repo.commit("file becomes a directory");
    repo.remove("README");
    repo.write("README", b"a file again\n");
    repo.commit("directory becomes a file");
    repo.remove("link");
    repo.write("link", b"no longer a symlink\n");
    repo.commit("symlink becomes a file");
    repo.executable("link", b"no longer a symlink\n");
    repo.commit("mode change alone");
    repo.commit("empty commit");
    repo.write("a b/c d.txt", b"spaces\n");
    repo.write("bin/run", b"#!/bin/sh\necho\n");
    repo.commit("spaces and a modified executable");

    let reader = Reader::open(repo.dir()).unwrap();
    let width = reader.id_width();
    let tip = reader.resolve(None).unwrap();
    let chain = reader.first_parents(&tip, None).unwrap();
    assert_eq!(chain.len(), 8);
    let cache: RefCell<HashMap<String, Rc<Vec<TreeEntry>>>> = RefCell::default();
    let reader = RefCell::new(reader);
    let mut load = |id: &str| -> Result<Rc<Vec<TreeEntry>>> {
        if let Some(found) = cache.borrow().get(id) {
            return Ok(found.clone());
        }
        let object = reader.borrow_mut().object(id)?.unwrap();
        assert_eq!(object.kind, Kind::Tree);
        let parsed = Rc::new(parse(id, &object.bytes, width)?);
        cache.borrow_mut().insert(id.to_owned(), parsed.clone());
        Ok(parsed)
    };
    let tree_of = |commit: &str| -> String {
        let object = reader.borrow_mut().object(commit).unwrap().unwrap();
        parse_commit(commit, &object.bytes).unwrap().tree
    };
    let mut previous: Option<String> = None;
    for commit in &chain {
        let tree = tree_of(commit);
        let found = diff(previous.as_deref(), &tree, &mut load).unwrap();
        assert_eq!(we_say(&found), git_says(&repo, commit), "commit {commit}");
        assert_eq!(found.skips, vec![]);
        previous = Some(tree);
    }
}
