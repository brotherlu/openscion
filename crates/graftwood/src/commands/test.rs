//! End-to-end tests for import, commit, and clone against a real server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use graftwood_core::{FrameWriter, ObjectId, ObjectKind, RepoPath, object_id};

use super::{Basis, clone, commit, diff, import, land, log, resolve, revert, status, update};
use crate::test_support::{
    History, daemon_for, durable_server, durable_server_at, history, real_server, scratch,
};
use crate::{Error, Link, ServerClient};

/// Every file under `root` except the state directory, with its contents.
fn contents(root: &Path) -> BTreeMap<String, Vec<u8>> {
    crate::workcopy::scan(root)
        .unwrap()
        .into_iter()
        .map(|file| {
            let bytes = crate::workcopy::read_content(root, &file).unwrap();
            (file.path, bytes)
        })
        .collect()
}

fn seed(root: &Path) {
    for (path, body) in [
        ("README.md", "# demo\n"),
        ("src/lib.rs", "pub fn f() {}\n"),
        ("src/bin/main.rs", "fn main() {}\n"),
        ("docs/guide.md", "guide\n"),
        ("docs/copy.md", "guide\n"),
    ] {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, body).unwrap();
    }
}

fn imported() -> (ServerClient, std::path::PathBuf) {
    let client = ServerClient::new(real_server());
    let root = scratch("source");
    seed(&root);
    let (_, files) = import(&client, &root, "main", "test", "import").unwrap();
    assert_eq!(files, 5);
    (client, root)
}

#[test]
fn a_clone_reproduces_the_imported_tree() {
    let (client, root) = imported();
    let dest = scratch("clone").join("copy");
    let (target, files) = clone(&client, "main", &dest, None).unwrap();
    assert_eq!(files, 5);
    assert_eq!(contents(&dest), contents(&root));
    assert_eq!(client.get_ref("main").unwrap().target, target);
}

#[cfg(unix)]
#[test]
fn executables_and_symlinks_survive_a_round_trip() {
    use std::os::unix::fs::PermissionsExt;
    let client = ServerClient::new(real_server());
    let root = scratch("kinds-source");
    fs::write(root.join("run.sh"), b"#!/bin/sh\n").unwrap();
    fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("run.sh", root.join("link")).unwrap();
    import(&client, &root, "main", "t", "m").unwrap();
    let dest = scratch("kinds-clone");
    clone(&client, "main", &dest, None).unwrap();
    let kinds: Vec<_> = crate::workcopy::scan(&dest)
        .unwrap()
        .into_iter()
        .map(|file| file.kind)
        .collect();
    let source: Vec<_> = crate::workcopy::scan(&root)
        .unwrap()
        .into_iter()
        .map(|file| file.kind)
        .collect();
    assert_eq!(kinds, source);
}

#[test]
fn commit_records_edits_additions_and_deletions() {
    let (client, root) = imported();
    fs::write(root.join("README.md"), b"# changed\n").unwrap();
    fs::write(root.join("src/new.rs"), b"// new\n").unwrap();
    fs::remove_file(root.join("docs/guide.md")).unwrap();
    let done = commit(&Link::direct(), &root, "test", "edit").unwrap();
    assert_eq!(done.changes, 3);
    // Nothing raced it, so the changeset itself landed.
    assert_eq!((done.landed, done.updated), (done.changeset, 0));
    assert_eq!(client.get_ref("main").unwrap().target, done.changeset);

    let dest = scratch("after-commit");
    clone(&client, "main", &dest, None).unwrap();
    assert_eq!(contents(&dest), contents(&root));
}

#[test]
fn a_clean_or_merely_touched_tree_has_nothing_to_commit() {
    let (_, root) = imported();
    assert!(matches!(
        commit(&Link::direct(), &root, "t", "m"),
        Err(Error::NothingToCommit)
    ));
    // Rewrite a file with identical bytes: its stat data changes, its
    // content does not.
    fs::write(root.join("README.md"), b"# demo\n").unwrap();
    assert!(matches!(
        commit(&Link::direct(), &root, "t", "m"),
        Err(Error::NothingToCommit)
    ));
}

/// The status of `root` as printed: one `<letter> <path>` string per path.
fn marks(root: &Path) -> Vec<String> {
    status(&Link::direct(), root)
        .unwrap()
        .marks
        .into_iter()
        .map(|(mark, path)| format!("{} {path}", mark.letter()))
        .collect()
}

#[test]
fn status_of_a_clean_tree_is_empty_and_of_a_touched_one_too() {
    let (_, root) = imported();
    assert_eq!(marks(&root), Vec::<String>::new());
    fs::write(root.join("README.md"), b"# demo\n").unwrap();
    assert_eq!(marks(&root), Vec::<String>::new());
}

#[test]
fn status_lists_added_modified_and_deleted_files_by_path() {
    let (_, root) = imported();
    fs::write(root.join("README.md"), b"# changed\n").unwrap();
    fs::write(root.join("new.txt"), b"new\n").unwrap();
    fs::write(root.join("docs/a-new.md"), b"new\n").unwrap();
    fs::remove_file(root.join("docs/guide.md")).unwrap();
    assert_eq!(
        marks(&root),
        [
            "M README.md",
            "A docs/a-new.md",
            "D docs/guide.md",
            "A new.txt"
        ]
    );
}

#[test]
fn status_reads_an_edit_that_keeps_the_size_and_lands_in_the_same_instant() {
    let (_, root) = imported();
    // The same length as `# demo\n`, written right after the state was.
    fs::write(root.join("README.md"), b"# demX\n").unwrap();
    assert_eq!(marks(&root), ["M README.md"]);
}

#[cfg(unix)]
#[test]
fn status_sees_an_executable_bit_a_symlink_and_a_file_that_became_one() {
    use std::os::unix::fs::PermissionsExt;
    let (_, root) = imported();
    let lib = root.join("src/lib.rs");
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("README.md", root.join("link")).unwrap();
    fs::remove_file(root.join("docs/copy.md")).unwrap();
    std::os::unix::fs::symlink("guide.md", root.join("docs/copy.md")).unwrap();
    assert_eq!(marks(&root), ["M docs/copy.md", "A link", "M src/lib.rs"]);
}

#[cfg(unix)]
#[test]
fn what_status_lists_is_what_commit_records() {
    use std::os::unix::fs::PermissionsExt;
    let (client, root) = imported();
    let base = crate::workcopy::load(&root).unwrap().base;
    fs::write(root.join("README.md"), b"# changed\n").unwrap();
    fs::write(root.join("new.txt"), b"new\n").unwrap();
    fs::remove_file(root.join("docs/guide.md")).unwrap();
    fs::set_permissions(root.join("src/lib.rs"), fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("README.md", root.join("link")).unwrap();
    let listed: Vec<String> = status(&Link::direct(), &root)
        .unwrap()
        .marks
        .into_iter()
        .map(|(mark, path)| {
            let kind = if mark.letter() == 'D' { 'D' } else { 'U' };
            format!("{kind} {path}")
        })
        .collect();

    let done = commit(&Link::direct(), &root, "t", "m").unwrap();
    let mut recorded = Vec::new();
    diff(
        &client,
        graftwood_core::DiffRequest::new(base, done.changeset),
        |change| {
            let kind = match change {
                graftwood_core::Change::Delete { .. } => 'D',
                graftwood_core::Change::Upsert { .. } => 'U',
            };
            recorded.push(format!("{kind} {}", change.path().as_str()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(done.changes, listed.len());
    assert_eq!(recorded, listed);
    assert_eq!(
        marks(&root),
        Vec::<String>::new(),
        "nothing is left after the commit"
    );
}

#[test]
fn status_needs_no_server_and_writes_nothing() {
    let (_, root) = imported();
    let mut state = crate::workcopy::load(&root).unwrap();
    // Nothing listens here, so a status that tried to reach it would fail.
    state.server = "http://127.0.0.1:9".to_owned();
    crate::workcopy::save(&root, &mut state).unwrap();
    fs::write(root.join("new.txt"), b"new\n").unwrap();
    let before = fs::read(root.join(".gw/state")).unwrap();
    assert_eq!(marks(&root), ["A new.txt"]);
    assert_eq!(fs::read(root.join(".gw/state")).unwrap(), before);
}

#[test]
fn status_outside_a_working_copy_fails() {
    assert!(matches!(
        status(&Link::direct(), &scratch("not-a-working-copy")),
        Err(Error::NotAWorkingCopy(_))
    ));
}

#[test]
fn a_commit_from_a_clone_is_visible_to_the_next_clone() {
    let (client, _) = imported();
    let work = scratch("work");
    clone(&client, "main", &work, None).unwrap();
    fs::write(work.join("src/lib.rs"), b"pub fn g() {}\n").unwrap();
    commit(&Link::direct(), &work, "agent", "rename f").unwrap();
    let check = scratch("check");
    clone(&client, "main", &check, None).unwrap();
    assert_eq!(
        fs::read(check.join("src/lib.rs")).unwrap(),
        b"pub fn g() {}\n"
    );
}

/// Two working copies cloned from the same tip.
fn two_clones() -> (ServerClient, std::path::PathBuf, std::path::PathBuf) {
    let (client, _) = imported();
    let first = scratch("race-a");
    let second = scratch("race-b");
    clone(&client, "main", &first, None).unwrap();
    clone(&client, "main", &second, None).unwrap();
    (client, first, second)
}

#[test]
fn a_commit_that_loses_a_race_lands_rebased_and_takes_the_other_writers_files() {
    let (client, first, second) = two_clones();
    fs::write(first.join("a.txt"), b"a").unwrap();
    fs::write(second.join("b.txt"), b"b").unwrap();
    let won = commit(&Link::direct(), &first, "a", "first").unwrap();
    let lost = commit(&Link::direct(), &second, "b", "second").unwrap();

    // The second commit was rebased onto the first and landed.
    assert_ne!(lost.landed, lost.changeset);
    assert_eq!(client.get_ref("main").unwrap().target, lost.landed);
    assert!(
        client
            .is_ancestor(won.landed, lost.landed)
            .unwrap()
            .is_ancestor
    );
    assert_eq!((lost.changes, lost.updated), (1, 1));
    // Its working copy took the first writer's file, and now matches the
    // snapshot it landed.
    assert_eq!(fs::read(second.join("a.txt")).unwrap(), b"a");
    let check = scratch("race-check");
    clone(&client, "main", &check, None).unwrap();
    assert_eq!(contents(&second), contents(&check));
    assert!(check.join("a.txt").exists() && check.join("b.txt").exists());
    assert_eq!(crate::workcopy::load(&second).unwrap().base, lost.landed);

    // With nothing new to take, the next commit lands directly.
    fs::write(second.join("c.txt"), b"c").unwrap();
    let next = commit(&Link::direct(), &second, "b", "third").unwrap();
    assert_eq!((next.landed, next.updated), (next.changeset, 0));
}

#[test]
fn a_rebased_commit_applies_the_other_writers_deletions_and_replacements() {
    let (client, first, second) = two_clones();
    // The first writer removes a file, turns the `docs` directory into a
    // file, and turns `README.md` into a directory.
    fs::remove_dir_all(first.join("docs")).unwrap();
    fs::write(first.join("docs"), b"now a file").unwrap();
    fs::remove_file(first.join("README.md")).unwrap();
    fs::create_dir(first.join("README.md")).unwrap();
    fs::write(first.join("README.md/part.md"), b"part").unwrap();
    fs::remove_file(first.join("src/bin/main.rs")).unwrap();
    commit(&Link::direct(), &first, "a", "reshape").unwrap();

    fs::write(second.join("extra.txt"), b"x").unwrap();
    let lost = commit(&Link::direct(), &second, "b", "extra").unwrap();
    assert_eq!(lost.updated, 6);
    let check = scratch("reshape-check");
    clone(&client, "main", &check, None).unwrap();
    assert_eq!(contents(&second), contents(&check));
    assert!(second.join("docs").is_file());
    assert!(second.join("README.md").is_dir());
    // The emptied directory is gone with its last file.
    assert!(!second.join("src/bin").exists());
}

#[test]
fn a_rebased_commit_from_a_sparse_clone_takes_only_changes_under_its_path() {
    let (client, _) = imported();
    let writer = scratch("sparse-writer");
    clone(&client, "main", &writer, None).unwrap();
    let sparse = scratch("sparse-reader");
    let docs = RepoPath::new("docs").unwrap();
    clone(&client, "main", &sparse, Some(&docs)).unwrap();

    fs::write(writer.join("docs/new.md"), b"new doc").unwrap();
    fs::write(writer.join("src/other.rs"), b"other").unwrap();
    commit(&Link::direct(), &writer, "a", "docs and code").unwrap();

    fs::write(sparse.join("docs/mine.md"), b"mine").unwrap();
    let lost = commit(&Link::direct(), &sparse, "b", "my doc").unwrap();
    assert_eq!(lost.updated, 1);
    let paths: Vec<_> = contents(&sparse).into_keys().collect();
    assert_eq!(
        paths,
        [
            "docs/copy.md",
            "docs/guide.md",
            "docs/mine.md",
            "docs/new.md"
        ]
    );
    let state = crate::workcopy::load(&sparse).unwrap();
    assert_eq!(state.base, lost.landed);
    assert_eq!(state.sparse.as_deref(), Some("docs"));
    assert!(state.files.keys().all(|path| path.starts_with("docs/")));
}

/// Another writer's commit on `main`, from a clone of its own.
fn another_writer(client: &ServerClient, edits: impl FnOnce(&Path)) {
    let writer = scratch("other-writer");
    clone(client, "main", &writer, None).unwrap();
    edits(&writer);
    commit(&Link::direct(), &writer, "other", "their change").unwrap();
}

#[test]
fn update_takes_in_another_writers_changes() {
    let (client, _) = imported();
    let mine = scratch("update-mine");
    clone(&client, "main", &mine, None).unwrap();
    another_writer(&client, |theirs| {
        fs::write(theirs.join("README.md"), b"# theirs\n").unwrap();
        fs::write(theirs.join("added.txt"), b"added\n").unwrap();
        fs::remove_file(theirs.join("docs/guide.md")).unwrap();
    });

    let done = update(&Link::direct(), &mine).unwrap();
    assert_eq!(done.changes, 3);
    let fresh = scratch("update-fresh");
    clone(&client, "main", &fresh, None).unwrap();
    assert_eq!(contents(&mine), contents(&fresh));
    assert_eq!(crate::workcopy::load(&mine).unwrap().base, done.base);
    assert_eq!(marks(&mine), Vec::<String>::new());
}

#[test]
fn update_keeps_local_edits_and_a_later_commit_still_records_them() {
    let (client, _) = imported();
    let mine = scratch("update-keeps");
    clone(&client, "main", &mine, None).unwrap();
    another_writer(&client, |theirs| {
        fs::write(theirs.join("added.txt"), b"added\n").unwrap();
    });
    fs::write(mine.join("src/lib.rs"), b"pub fn mine() {}\n").unwrap();
    fs::write(mine.join("mine.txt"), b"mine\n").unwrap();
    fs::remove_file(mine.join("docs/copy.md")).unwrap();

    assert_eq!(update(&Link::direct(), &mine).unwrap().changes, 1);
    assert_eq!(
        fs::read(mine.join("src/lib.rs")).unwrap(),
        b"pub fn mine() {}\n"
    );
    assert_eq!(
        marks(&mine),
        ["D docs/copy.md", "A mine.txt", "M src/lib.rs"]
    );
    let done = commit(&Link::direct(), &mine, "me", "my work").unwrap();
    assert_eq!(done.changes, 3);
    assert_eq!(done.updated, 0);
}

#[test]
fn a_collision_lists_every_path_and_writes_nothing() {
    let (client, _) = imported();
    let mine = scratch("update-collides");
    clone(&client, "main", &mine, None).unwrap();
    another_writer(&client, |theirs| {
        fs::write(theirs.join("README.md"), b"# theirs\n").unwrap();
        fs::write(theirs.join("src/lib.rs"), b"theirs\n").unwrap();
        fs::write(theirs.join("shape"), b"a file\n").unwrap();
        fs::write(theirs.join("clear.txt"), b"clear\n").unwrap();
    });
    fs::write(mine.join("README.md"), b"# mine\n").unwrap();
    fs::remove_file(mine.join("src/lib.rs")).unwrap();
    fs::create_dir(mine.join("shape")).unwrap();
    fs::write(mine.join("shape/inner.txt"), b"inner\n").unwrap();
    let before = contents(&mine);
    let base = crate::workcopy::load(&mine).unwrap().base;

    let Err(Error::UpdateConflict { paths }) = update(&Link::direct(), &mine) else {
        panic!("expected a conflict");
    };
    let names: Vec<_> = paths.iter().map(RepoPath::as_str).collect();
    assert_eq!(names, ["README.md", "shape", "src/lib.rs"]);
    assert_eq!(contents(&mine), before);
    assert_eq!(crate::workcopy::load(&mine).unwrap().base, base);
    assert!(!mine.join("clear.txt").exists());
}

#[test]
fn updating_a_current_working_copy_changes_nothing() {
    let (client, _) = imported();
    let mine = scratch("update-current");
    clone(&client, "main", &mine, None).unwrap();
    fs::write(mine.join("README.md"), b"# local\n").unwrap();
    let base = crate::workcopy::load(&mine).unwrap().base;
    let done = update(&Link::direct(), &mine).unwrap();
    assert_eq!((done.base, done.changes), (base, 0));
    assert_eq!(fs::read(mine.join("README.md")).unwrap(), b"# local\n");
}

#[test]
fn a_sparse_update_takes_in_only_changes_under_its_path() {
    let (client, _) = imported();
    let sparse = scratch("update-sparse");
    let docs = RepoPath::new("docs").unwrap();
    clone(&client, "main", &sparse, Some(&docs)).unwrap();
    another_writer(&client, |theirs| {
        fs::write(theirs.join("docs/new.md"), b"new doc").unwrap();
        fs::write(theirs.join("src/other.rs"), b"other").unwrap();
    });
    assert_eq!(update(&Link::direct(), &sparse).unwrap().changes, 1);
    let paths: Vec<_> = contents(&sparse).into_keys().collect();
    assert_eq!(paths, ["docs/copy.md", "docs/guide.md", "docs/new.md"]);
}

#[test]
fn updating_outside_a_working_copy_fails() {
    assert!(matches!(
        update(&Link::direct(), &scratch("update-nowhere")),
        Err(Error::NotAWorkingCopy(_))
    ));
}

/// A server, a daemon in front of it, and a working copy cloned through it.
fn watched() -> (String, Link, std::path::PathBuf) {
    let server = real_server();
    let setup = ServerClient::new(&server);
    let seeded = scratch("watched-source");
    seed(&seeded);
    import(&setup, &seeded, "main", "t", "m").unwrap();
    let link = Link::at(daemon_for(&server)).with_journal_floor(Some(0));
    let client = link.client(&server);
    assert!(client.is_through_daemon());
    let root = scratch("watched");
    clone(&client, "main", &root, None).unwrap();
    (server, link, root)
}

fn basis(link: &Link, root: &Path) -> Basis {
    status(link, root).unwrap().basis
}

fn listed(link: &Link, root: &Path) -> Vec<String> {
    status(link, root)
        .unwrap()
        .marks
        .into_iter()
        .map(|(mark, path)| format!("{} {path}", mark.letter()))
        .collect()
}

#[test]
fn a_clone_through_a_daemon_stores_a_token_and_status_uses_the_journal() {
    let (_, link, root) = watched();
    assert!(crate::workcopy::load(&root).unwrap().token.is_some());
    // The clone's own writes came after the token, so the journal names them.
    assert!(matches!(basis(&link, &root), Basis::Journal { .. }));
    // Then the working copy is refreshed, and the next look has little to do.
    let quiet = basis(&link, &root);
    assert!(matches!(quiet, Basis::Journal { .. }), "{quiet:?}");
}

#[test]
fn status_through_the_daemon_names_an_edit_and_agrees_with_a_scan() {
    let (_, link, root) = watched();
    let _ = status(&link, &root).unwrap();
    fs::write(root.join("README.md"), b"# edited\n").unwrap();
    fs::write(root.join("new.txt"), b"new\n").unwrap();
    fs::remove_file(root.join("docs/guide.md")).unwrap();
    let through = status(&link, &root).unwrap();
    assert!(
        matches!(through.basis, Basis::Journal { .. }),
        "{:?}",
        through.basis
    );
    assert_eq!(listed(&link, &root), marks(&root));
    assert_eq!(
        marks(&root),
        ["M README.md", "D docs/guide.md", "A new.txt"]
    );
}

#[test]
fn without_a_daemon_status_scans_the_whole_tree() {
    let (_, _, root) = watched();
    assert_eq!(
        basis(&Link::direct(), &root),
        Basis::Scan("no daemon".to_owned())
    );
}

#[test]
fn a_restarted_daemon_means_one_full_scan_and_then_the_journal_again() {
    let (server, link, root) = watched();
    let _ = status(&link, &root).unwrap();
    fs::write(root.join("edited.txt"), b"x").unwrap();

    // A new daemon process: a new instance, which the stored token is not from.
    let restarted = Link::at(daemon_for(&server)).with_journal_floor(Some(0));
    let first = status(&restarted, &root).unwrap();
    assert!(
        matches!(&first.basis, Basis::Scan(reason) if reason.contains("other_instance")),
        "{:?}",
        first.basis
    );
    assert_eq!(first.marks.len(), 1, "the edit is found by the scan");

    // The scan found a dirty tree, so no token was stored. Commit it, which
    // leaves the tree clean and stores one.
    assert!(matches!(
        status(&restarted, &root).unwrap().basis,
        Basis::Scan(_)
    ));
    commit(&restarted, &root, "t", "edited").unwrap();
    assert!(matches!(basis(&restarted, &root), Basis::Journal { .. }));
}

#[test]
fn a_clean_scan_after_a_restart_stores_a_token_for_the_next_look() {
    let (server, link, root) = watched();
    let _ = status(&link, &root).unwrap();
    let restarted = Link::at(daemon_for(&server)).with_journal_floor(Some(0));
    assert!(matches!(basis(&restarted, &root), Basis::Scan(_)));
    assert!(matches!(basis(&restarted, &root), Basis::Journal { .. }));
}

#[test]
fn a_dirty_working_copy_never_stores_a_token_but_a_commit_does() {
    let (_, link, root) = watched();
    let _ = status(&link, &root).unwrap();
    let before = crate::workcopy::load(&root).unwrap().token;
    assert!(before.is_some());

    fs::write(root.join("README.md"), b"# dirty\n").unwrap();
    assert_eq!(listed(&link, &root), ["M README.md"]);
    assert_eq!(
        crate::workcopy::load(&root).unwrap().token,
        before,
        "status over a dirty tree keeps the token it had"
    );
    // The edit is still found, because the old token names everything since.
    assert_eq!(listed(&link, &root), ["M README.md"]);

    commit(&link, &root, "t", "dirty").unwrap();
    let after = crate::workcopy::load(&root).unwrap().token;
    assert!(after.is_some());
    assert_ne!(
        after, before,
        "a commit stores the token taken before it began"
    );
    assert_eq!(listed(&link, &root), Vec::<String>::new());
}

#[test]
fn update_through_the_daemon_takes_in_changes_and_keeps_edits() {
    let (server, link, root) = watched();
    let _ = status(&link, &root).unwrap();
    let other = scratch("watched-other");
    clone(&ServerClient::new(&server), "main", &other, None).unwrap();
    fs::write(other.join("theirs.txt"), b"theirs\n").unwrap();
    commit(&Link::direct(), &other, "o", "theirs").unwrap();

    fs::write(root.join("README.md"), b"# mine\n").unwrap();
    assert_eq!(update(&link, &root).unwrap().changes, 1);
    assert_eq!(fs::read(root.join("theirs.txt")).unwrap(), b"theirs\n");
    assert_eq!(listed(&link, &root), ["M README.md"]);
    assert_eq!(marks(&root), ["M README.md"]);
}

#[test]
fn a_daemon_that_cannot_watch_a_working_copy_means_a_scan_not_a_failure() {
    let (_, link, root) = watched();
    // A working copy that is not where the daemon can resolve it any more.
    let moved = scratch("moved-away");
    fs::rename(&root, &moved).unwrap();
    let found = status(&link, &moved).unwrap();
    assert!(matches!(found.basis, Basis::Scan(_)), "{:?}", found.basis);
}

#[test]
fn a_conflicting_commit_changes_neither_the_working_copy_nor_the_ref() {
    let (client, first, second) = two_clones();
    fs::write(first.join("README.md"), b"first's readme\n").unwrap();
    commit(&Link::direct(), &first, "a", "first").unwrap();
    let tip = client.get_ref("main").unwrap();

    fs::write(second.join("README.md"), b"second's readme\n").unwrap();
    fs::write(second.join("other.txt"), b"other").unwrap();
    let state_before = fs::read(second.join(".gw/state")).unwrap();
    let files_before = contents(&second);

    let error = commit(&Link::direct(), &second, "b", "second").unwrap_err();
    let Error::CommitConflict { changeset, paths } = &error else {
        panic!("expected a commit conflict, got {error:?}");
    };
    assert_eq!(
        paths.iter().map(RepoPath::as_str).collect::<Vec<_>>(),
        ["README.md"]
    );
    // The message names the paths and the changeset that can be landed later.
    let text = error.to_string();
    assert!(text.contains("1 path conflicts: README.md"), "{text}");
    assert!(text.contains(&changeset.to_string()), "{text}");
    // The ref, the files, and the state file are untouched; the changeset is
    // in the log, unreferenced.
    assert_eq!(client.get_ref("main").unwrap(), tip);
    assert_eq!(contents(&second), files_before);
    assert_eq!(fs::read(second.join(".gw/state")).unwrap(), state_before);
    let record = client.changeset(*changeset).unwrap();
    assert_eq!(record.changeset.message, "second");
    assert!(
        !client
            .is_ancestor(*changeset, tip.target)
            .unwrap()
            .is_ancestor
    );
}

#[test]
fn a_sparse_clone_fetches_only_the_named_directory() {
    let (client, _) = imported();
    let dest = scratch("sparse");
    let path = RepoPath::new("src").unwrap();
    let (_, files) = clone(&client, "main", &dest, Some(&path)).unwrap();
    assert_eq!(files, 2);
    let paths: Vec<_> = contents(&dest).into_keys().collect();
    assert_eq!(paths, ["src/bin/main.rs", "src/lib.rs"]);

    let nested = scratch("sparse-nested");
    let path = RepoPath::new("src/bin").unwrap();
    clone(&client, "main", &nested, Some(&path)).unwrap();
    assert_eq!(
        contents(&nested).into_keys().collect::<Vec<_>>(),
        ["src/bin/main.rs"]
    );

    let single = scratch("sparse-file");
    let path = RepoPath::new("README.md").unwrap();
    clone(&client, "main", &single, Some(&path)).unwrap();
    assert_eq!(
        contents(&single).into_keys().collect::<Vec<_>>(),
        ["README.md"]
    );

    let none = scratch("sparse-none");
    let path = RepoPath::new("README.md/inside").unwrap();
    assert_eq!(clone(&client, "main", &none, Some(&path)).unwrap().1, 0);
}

#[test]
fn a_commit_from_a_sparse_clone_keeps_the_rest_of_the_tree() {
    let (client, root) = imported();
    let dest = scratch("sparse-commit");
    let path = RepoPath::new("docs").unwrap();
    clone(&client, "main", &dest, Some(&path)).unwrap();
    fs::write(dest.join("docs/guide.md"), b"better guide\n").unwrap();
    commit(&Link::direct(), &dest, "agent", "improve the guide").unwrap();

    let full = scratch("sparse-commit-check");
    clone(&client, "main", &full, None).unwrap();
    let mut expected = contents(&root);
    expected.insert("docs/guide.md".to_owned(), b"better guide\n".to_vec());
    assert_eq!(contents(&full), expected);
}

#[test]
fn import_and_clone_refuse_an_occupied_directory() {
    let (client, root) = imported();
    assert!(matches!(
        import(&client, &root, "main", "t", "m"),
        Err(Error::AlreadyExists(_))
    ));
    assert!(matches!(
        clone(&client, "main", &root, None),
        Err(Error::AlreadyExists(_))
    ));
}

#[test]
fn commit_outside_a_working_copy_fails() {
    let root = scratch("not-a-copy");
    assert!(matches!(
        commit(&Link::direct(), &root, "t", "m"),
        Err(Error::NotAWorkingCopy(_))
    ));
}

#[test]
fn cloning_a_missing_ref_reports_the_server_error() {
    let client = ServerClient::new(real_server());
    let dest = scratch("no-ref");
    let error = clone(&client, "main", &dest, None).unwrap_err();
    assert!(matches!(error, Error::Server { status: 404, .. }));
}

#[test]
fn fetched_objects_are_verified() {
    let id = object_id(ObjectKind::Blob, b"good");
    let mut frames = FrameWriter::new();
    frames.push(id, b"evil");
    let bytes = frames.finish();
    let error = super::clone::verified(&bytes, ObjectKind::Blob, &[id]).unwrap_err();
    assert!(matches!(
        error,
        Error::Engine(graftwood_core::Error::CorruptObject { .. })
    ));

    let missing = ObjectId::from_bytes([9; 32]);
    let error = super::clone::verified(&[], ObjectKind::Blob, &[missing]).unwrap_err();
    assert!(matches!(
        error,
        Error::Engine(graftwood_core::Error::NotFound(id)) if id == missing
    ));
}

#[test]
fn uploads_are_split_into_batches() {
    let client = ServerClient::new(real_server());
    let blobs: Vec<_> = [b"aaaa", b"bbbb", b"cccc"]
        .iter()
        .map(|bytes| (object_id(ObjectKind::Blob, *bytes), bytes.to_vec()))
        .collect();
    // Each frame is 40 bytes of header plus 4 of body: two fit in 100 bytes.
    assert_eq!(super::upload_in_batches(&client, &blobs, 100).unwrap(), 2);
    assert_eq!(super::upload_in_batches(&client, &[], 100).unwrap(), 0);
    let ids: Vec<_> = blobs.iter().map(|(id, _)| *id).collect();
    assert_ne!(client.fetch_objects(ids).unwrap().len(), 0);
}

fn queried() -> (ServerClient, History) {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    (client, h)
}

/// Runs `log` and returns the ids it reported.
fn logged(client: &ServerClient, request: graftwood_core::LogRequest) -> Vec<ObjectId> {
    let mut seen = Vec::new();
    let count = log(client, request, |summary| {
        seen.push(summary.id);
        Ok(())
    })
    .unwrap();
    assert_eq!(count, seen.len());
    seen
}

#[test]
fn log_follows_every_page() {
    let (client, h) = queried();
    let mut request = graftwood_core::LogRequest::new(h.merge);
    request.limit = Some(1);
    assert_eq!(
        logged(&client, request.clone()),
        [h.merge, h.second, h.root]
    );
    request.until = Some(h.root);
    assert_eq!(logged(&client, request), [h.merge, h.second]);
}

#[test]
fn log_with_a_path_follows_pages_to_the_end() {
    let (client, h) = queried();
    let mut request = graftwood_core::LogRequest::new(h.merge);
    request.limit = Some(1);
    request.path = Some(RepoPath::new("src").unwrap());
    assert_eq!(logged(&client, request.clone()), [h.second, h.root]);
    request.path = Some(RepoPath::new("side.txt").unwrap());
    assert_eq!(logged(&client, request), []);
}

#[test]
fn diff_follows_every_page() {
    let (client, h) = queried();
    let mut request = graftwood_core::DiffRequest::new(h.side, h.second);
    request.limit = Some(1);
    let mut seen = Vec::new();
    let count = diff(&client, request, |change| {
        seen.push(change.path().as_str().to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (count, seen),
        (2, vec!["side.txt".to_owned(), "src/lib.rs".to_owned()])
    );
}

#[test]
fn a_callback_error_stops_the_walk() {
    let (client, h) = queried();
    let mut calls = 0;
    let result = log(&client, graftwood_core::LogRequest::new(h.merge), |_| {
        calls += 1;
        Err(Error::NothingToCommit)
    });
    assert!(matches!(result, Err(Error::NothingToCommit)));
    assert_eq!(calls, 1);
    let result = diff(
        &client,
        graftwood_core::DiffRequest::new(h.root, h.merge),
        |_| Err(Error::NothingToCommit),
    );
    assert!(matches!(result, Err(Error::NothingToCommit)));
}

#[test]
fn resolve_takes_a_changeset_id_or_a_ref_name() {
    let (client, h) = queried();
    assert_eq!(resolve(&client, "main").unwrap(), h.merge);
    assert_eq!(resolve(&client, &h.side.to_string()).unwrap(), h.side);
    assert!(matches!(
        resolve(&client, "nope"),
        Err(Error::Server { status: 404, .. })
    ));
}

#[test]
fn a_durable_server_keeps_a_repository_driven_through_the_client_across_a_restart() {
    let data = scratch("durable-data").join("data");
    let source = scratch("durable-source");
    seed(&source);

    // Import, then two clones commit and race, one is landed by hand, and one
    // change is reverted.
    let first = durable_server(&data);
    let client = ServerClient::new(&first.base);
    import(&client, &source, "main", "test", "import").unwrap();
    let one = scratch("durable-one").join("copy");
    let two = scratch("durable-two").join("copy");
    clone(&client, "main", &one, None).unwrap();
    clone(&client, "main", &two, None).unwrap();
    fs::write(one.join("a.txt"), b"from one").unwrap();
    fs::write(two.join("b.txt"), b"from two").unwrap();
    let won = commit(&Link::direct(), &one, "one", "add a").unwrap();
    let rebased = commit(&Link::direct(), &two, "two", "add b").unwrap();
    assert_ne!(
        rebased.landed, rebased.changeset,
        "the second commit lost the race"
    );
    let reverted = revert(&client, &won.changeset.to_string(), "main", "bot", None)
        .unwrap()
        .unwrap();
    assert!(reverted.1.moved);
    land(&client, "main", "release").unwrap_err();

    let tip = client.get_ref("main").unwrap();
    let mut history_before = Vec::new();
    log(
        &client,
        graftwood_core::LogRequest::new(tip.target),
        |summary| {
            history_before.push((summary.id, summary.message.clone()));
            Ok(())
        },
    )
    .unwrap();
    let before = scratch("durable-before").join("copy");
    clone(&client, "main", &before, None).unwrap();
    let contents_before = contents(&before);
    assert!(contents_before.contains_key("b.txt"));
    assert!(
        !contents_before.contains_key("a.txt"),
        "the revert removed a.txt"
    );
    let address = first.address().to_owned();
    first.stop();

    // A new server on the same directory and address serves exactly the same
    // repository.
    let second = durable_server_at(&data, &address);
    let client = ServerClient::new(&second.base);
    assert_eq!(client.get_ref("main").unwrap(), tip);
    let mut history_after = Vec::new();
    log(
        &client,
        graftwood_core::LogRequest::new(tip.target),
        |summary| {
            history_after.push((summary.id, summary.message.clone()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(history_after, history_before);
    let after = scratch("durable-after").join("copy");
    clone(&client, "main", &after, None).unwrap();
    assert_eq!(contents(&after), contents_before);
    // The working copies made before the restart still commit against it.
    fs::write(two.join("c.txt"), b"after the restart").unwrap();
    let again = commit(&Link::direct(), &two, "two", "add c").unwrap();
    assert_eq!(client.get_ref("main").unwrap().target, again.landed);
    second.stop();
}

/// Publishes a root changeset of `files` (path, kind, bytes) on `main`.
fn publish(client: &ServerClient, files: &[(&str, graftwood_core::EntryKind, &[u8])]) {
    use graftwood_core::{Change, CreateChangeset, UpdateRef};
    let mut frames = FrameWriter::new();
    let mut changes = Vec::new();
    for &(path, kind, bytes) in files {
        let blob = object_id(ObjectKind::Blob, bytes);
        frames.push(blob, bytes);
        changes.push(Change::Upsert {
            path: RepoPath::new(path).unwrap(),
            kind,
            blob,
        });
    }
    client.upload_blobs(&frames.finish()).unwrap();
    let info = client
        .create_changeset(&CreateChangeset::new(vec![], changes, "t", "m"))
        .unwrap();
    client
        .update_ref("main", UpdateRef::new(None, info.id))
        .unwrap();
}

#[cfg(unix)]
#[test]
fn a_clone_never_writes_outside_the_working_copy() {
    use graftwood_core::EntryKind;
    let client = ServerClient::new(real_server());
    let outside = scratch("clone-escape-outside");
    let target = outside.to_str().unwrap().as_bytes().to_vec();
    let names: Vec<String> = (0..20).map(|n| format!("filler{n:02}")).collect();
    let mut files: Vec<(&str, EntryKind, &[u8])> = vec![
        ("A", EntryKind::Symlink, &target),
        ("a/pwned", EntryKind::File, b"from the tree"),
    ];
    files.extend(
        names
            .iter()
            .map(|name| (name.as_str(), EntryKind::File, &b""[..])),
    );
    publish(&client, &files);
    let dest = scratch("clone-escape").join("copy");
    // A case-insensitive filesystem cannot hold both, and the clone fails; a
    // case-sensitive one holds both. Either way nothing lands outside.
    let _ = clone(&client, "main", &dest, None);
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_clone_of_a_tree_with_a_state_directory_is_refused() {
    use graftwood_core::EntryKind;
    let client = ServerClient::new(real_server());
    publish(
        &client,
        &[
            (".gw/state", EntryKind::File, b"not a state file"),
            ("a.txt", EntryKind::File, b"a"),
        ],
    );
    let dest = scratch("clone-reserved").join("copy");
    let error = clone(&client, "main", &dest, None).unwrap_err();
    assert!(
        matches!(&error, Error::UnsafePath { path, .. } if path == ".gw/state"),
        "{error:?}"
    );
    assert!(!dest.join("a.txt").exists(), "nothing was written");
}
