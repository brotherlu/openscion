//! Tests for importing history: real repositories built with the real `git`,
//! imported into a real server, and every snapshot compared with git's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use graftwood_core::{
    Change, CreateChangeset, EntryKind, FrameWriter, ListTreeRequest, LogRequest, ObjectId,
    ObjectKind, UpdateRef, object_id,
};

use super::{Blobs, Run, Settings, Summary, Trees, import};
use crate::git::authors::AuthorMap;
use crate::git::fixture::Fixture;
use crate::git::plan::Options;
use crate::git::tree::Reason;
use crate::git::{Fetched, Reader};
use crate::test_support::{real_server, scratch};
use crate::{Error, ServerClient};

const REF: &str = "git/main";

/// A history with a rename-like move, deletions, an executable, a symlink,
/// a file that becomes a directory and back, an empty commit, and a merge.
fn rich() -> (Fixture, Vec<String>, String) {
    let mut repo = Fixture::new("ingest-rich");
    repo.write("README", b"hello\n");
    repo.executable("bin/run", b"#!/bin/sh\n");
    repo.write("src/lib.rs", b"fn a() {}\n");
    repo.write("src/deep/er/x.txt", b"x\n");
    repo.symlink("link", "README");
    repo.commit("initial");
    repo.tick();
    repo.write("src/lib.rs", b"fn a() { 1 }\n");
    repo.remove("src/deep");
    repo.commit("edit and remove a directory");
    repo.tick();
    repo.remove("README");
    repo.write("README/inside", b"now a directory\n");
    repo.commit("file becomes a directory");
    repo.tick();
    repo.commit("empty commit");
    repo.tick();
    repo.branch("side");
    repo.write("side.txt", b"side\n");
    repo.tick();
    let side = repo.commit("on the side");
    repo.checkout("main");
    repo.tick();
    repo.merge("side", "merge the side");
    repo.tick();
    repo.remove("README");
    repo.write("README", b"a file again\n");
    repo.commit("directory becomes a file");
    let reader = Reader::open(repo.dir()).unwrap();
    let tip = reader.resolve(None).unwrap();
    let chain = reader.first_parents(&tip, None).unwrap();
    (repo, chain, side)
}

fn client() -> ServerClient {
    ServerClient::new(real_server())
}

fn run(client: &ServerClient, repo: &Fixture) -> Summary {
    import(client, repo.dir(), None, REF, &Settings::default()).unwrap()
}

/// The changesets on `ref_name`, oldest first, with their `git.commit`.
fn imported(client: &ServerClient, ref_name: &str) -> Vec<(ObjectId, String)> {
    let Ok(tip) = client.get_ref(ref_name) else {
        return Vec::new();
    };
    let mut from = Some(tip.target);
    let mut ids = Vec::new();
    while let Some(next) = from {
        let page = client.log(&LogRequest::new(next)).unwrap();
        ids.extend(page.changesets.iter().map(|summary| summary.id));
        from = page.next;
    }
    ids.reverse();
    ids.into_iter()
        .map(|id| {
            let record = client.changeset(id).unwrap();
            let commit = record.changeset.metadata["git.commit"].clone();
            (id, commit)
        })
        .collect()
}

/// A snapshot as path, kind, and contents.
fn snapshot(client: &ServerClient, changeset: ObjectId) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut after = None;
    loop {
        let mut request = ListTreeRequest::new(changeset);
        request.recursive = true;
        request.after = after;
        let page = client.list_tree(&request).unwrap();
        for entry in page.entries.iter().filter(|e| e.kind != EntryKind::Tree) {
            let bytes = client.read_file(changeset, &entry.path).unwrap();
            found.insert(entry.path.as_str().to_owned(), (entry.kind, bytes));
        }
        after = page.next;
        if after.is_none() {
            return found;
        }
    }
}

/// What git says the commit's tree holds, restricted to what is carried.
fn git_snapshot(repo: &Fixture, commit: &str) -> BTreeMap<String, (EntryKind, Vec<u8>)> {
    let listing = repo.git_bytes(&["ls-tree", "-r", "-z", commit]);
    let mut found = BTreeMap::new();
    for line in listing
        .split(|&byte| byte == 0)
        .filter(|line| !line.is_empty())
    {
        let tab = line.iter().position(|&byte| byte == b'\t').unwrap();
        let head = std::str::from_utf8(&line[..tab]).unwrap();
        let mut fields = head.split(' ');
        let (mode, kind, id) = (
            fields.next().unwrap(),
            fields.next().unwrap(),
            fields.next().unwrap(),
        );
        let Ok(path) = std::str::from_utf8(&line[tab + 1..]) else {
            continue;
        };
        if kind != "blob" {
            continue;
        }
        let kind = match mode {
            "120000" => EntryKind::Symlink,
            "100755" => EntryKind::Executable,
            _ => EntryKind::File,
        };
        found.insert(
            path.to_owned(),
            (kind, repo.git_bytes(&["cat-file", "blob", id])),
        );
    }
    found
}

/// Every changeset's snapshot equals git's for its commit.
fn assert_matches_git(client: &ServerClient, repo: &Fixture, ref_name: &str) {
    for (changeset, commit) in imported(client, ref_name) {
        assert_eq!(
            snapshot(client, changeset),
            git_snapshot(repo, &commit),
            "commit {commit}"
        );
    }
}

fn commits(client: &ServerClient) -> Vec<String> {
    imported(client, REF).into_iter().map(|(_, c)| c).collect()
}

#[test]
fn every_snapshot_equals_the_git_commits_tree() {
    let (repo, chain, _) = rich();
    let client = client();
    let summary = run(&client, &repo);
    assert_eq!(summary.commits, 6);
    assert_eq!(summary.created, 5);
    assert_eq!(summary.without_changeset, 1, "the empty commit");
    assert_eq!(summary.skipped_total(), 0);
    assert_eq!(summary.orphaned, 0);
    let expected: Vec<String> = chain
        .iter()
        .filter(|commit| repo.git(&["log", "-1", "--format=%s", commit]) != "empty commit")
        .cloned()
        .collect();
    assert_eq!(commits(&client), expected, "first-parent order");
    assert_matches_git(&client, &repo, REF);
    assert_eq!(
        summary.tip,
        Some(client.get_ref(REF).unwrap().target),
        "the summary names where the ref ended"
    );
}

#[test]
fn changesets_carry_the_message_author_and_provenance() {
    let (repo, chain, _) = rich();
    let client = client();
    let options = Options {
        authors: AuthorMap::parse("ada@example.com = Ada Lovelace <ada@lovelace.example>").unwrap(),
        prefix: None,
    };
    let settings = Settings {
        plan: options,
        ..Settings::default()
    };
    import(&client, repo.dir(), None, REF, &settings).unwrap();
    let (first, commit) = imported(&client, REF).remove(0);
    assert_eq!(commit, chain[0]);
    let record = client.changeset(first).unwrap();
    assert!(
        record.changeset.parents.is_empty(),
        "the first commit is the root"
    );
    assert_eq!(record.changeset.message, "initial\n", "byte for byte");
    assert_eq!(
        record.changeset.author,
        "Ada Lovelace <ada@lovelace.example>"
    );
    let metadata = &record.changeset.metadata;
    assert_eq!(
        metadata["git.author"],
        "Ada Author <ada@example.com> 1700000000 +0000"
    );
    assert_eq!(
        metadata["git.committer"],
        "Cy Committer <cy@example.com> 1700000000 +0000"
    );
    assert!(!metadata.contains_key("git.merged-parents"));
    assert!(!metadata.contains_key("git.skipped"));
}

#[test]
fn a_merge_is_one_changeset_with_the_first_parent_diff_and_its_other_parent() {
    let (repo, _, side) = rich();
    let client = client();
    run(&client, &repo);
    let merged: Vec<_> = imported(&client, REF)
        .into_iter()
        .filter(|(id, _)| {
            client
                .changeset(*id)
                .unwrap()
                .changeset
                .metadata
                .contains_key("git.merged-parents")
        })
        .collect();
    assert_eq!(merged.len(), 1);
    let record = client.changeset(merged[0].0).unwrap();
    assert_eq!(record.changeset.parents.len(), 1, "never a merge changeset");
    assert_eq!(record.changeset.metadata["git.merged-parents"], side);
    assert_eq!(
        record.changeset.changes.len(),
        1,
        "side.txt, from the first-parent diff"
    );
}

#[test]
fn importing_again_creates_nothing_and_new_commits_import_alone() {
    let (mut repo, _, _) = rich();
    let client = client();
    run(&client, &repo);
    let before = imported(&client, REF);
    let tip = client.get_ref(REF).unwrap();

    let again = run(&client, &repo);
    assert_eq!((again.commits, again.created, again.orphaned), (0, 0, 0));
    assert_eq!(client.get_ref(REF).unwrap(), tip, "the ref did not move");

    repo.tick();
    repo.write("new1.txt", b"1\n");
    repo.commit("new 1");
    repo.tick();
    repo.write("new2.txt", b"2\n");
    repo.commit("new 2");
    let more = run(&client, &repo);
    assert_eq!((more.commits, more.created), (2, 2));
    let after = imported(&client, REF);
    assert_eq!(
        after[..before.len()],
        before[..],
        "history before is untouched"
    );
    assert_eq!(after.len(), before.len() + 2);
    let first_new = client.changeset(after[before.len()].0).unwrap();
    assert_eq!(first_new.changeset.parents, vec![before.last().unwrap().0]);
    assert_matches_git(&client, &repo, REF);
}

#[test]
fn small_windows_give_the_same_history() {
    let (repo, _, _) = rich();
    let client = client();
    let settings = Settings {
        window: 2,
        ..Settings::default()
    };
    let summary = import(&client, repo.dir(), None, REF, &settings).unwrap();
    assert_eq!(summary.created, 5);
    assert_matches_git(&client, &repo, REF);
}

#[test]
fn an_import_of_an_older_tip_is_continued_by_the_next() {
    let (repo, chain, _) = rich();
    let client = client();
    import(
        &client,
        repo.dir(),
        Some(&chain[2]),
        REF,
        &Settings::default(),
    )
    .unwrap();
    assert_eq!(commits(&client), chain[..3]);
    let rest = run(&client, &repo);
    assert_eq!(rest.commits, chain.len() - 3);
    assert_matches_git(&client, &repo, REF);
}

#[test]
fn a_dry_run_writes_neither_to_the_server_nor_to_the_repository() {
    let (repo, _, _) = rich();
    let client = client();
    let before = tree_state(&repo.dir().join(".git"));
    let settings = Settings {
        dry_run: true,
        ..Settings::default()
    };
    let summary = import(&client, repo.dir(), None, REF, &settings).unwrap();
    assert_eq!(
        (summary.commits, summary.created, summary.without_changeset),
        (6, 5, 1)
    );
    assert!(client.get_ref(REF).is_err(), "no ref was made");
    assert_eq!(
        tree_state(&repo.dir().join(".git")),
        before,
        "git is untouched"
    );
}

fn tree_state(dir: &Path) -> BTreeMap<String, (u64, std::time::SystemTime)> {
    let mut state = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let entry = entry.unwrap();
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                state.insert(
                    entry.path().display().to_string(),
                    (meta.len(), meta.modified().unwrap()),
                );
            }
        }
    }
    state
}

#[test]
fn what_cannot_be_represented_is_reported_and_recorded() {
    let mut repo = Fixture::new("ingest-skips");
    repo.stage("100644", b"ok.txt", b"ok\n", None);
    repo.stage("160000", b"vendor/lib", b"", Some(&"1".repeat(40)));
    repo.stage("100644", b"bad\xffname", b"x", None);
    repo.commit_index("with things git can hold and we cannot");
    repo.tick();
    repo.stage("100644", b"ok2.txt", b"ok\n", None);
    repo.commit_index("a clean one");
    let client = client();
    let summary = run(&client, &repo);
    assert_eq!(summary.created, 2);
    assert_eq!(summary.skipped[&Reason::Submodule].count, 1);
    assert_eq!(summary.skipped[&Reason::Submodule].examples, ["vendor/lib"]);
    assert_eq!(summary.skipped[&Reason::InvalidPath].count, 1);
    assert_eq!(summary.skipped_total(), 2);
    let (first, _) = imported(&client, REF).remove(0);
    let record = client.changeset(first).unwrap();
    let note = &record.changeset.metadata["git.skipped"];
    assert!(note.starts_with("2 skipped: "), "{note}");
    assert!(note.contains("submodule: vendor/lib"), "{note}");
    let files = snapshot(&client, first);
    assert_eq!(files.keys().collect::<Vec<_>>(), ["ok.txt"]);
}

#[test]
fn a_prefix_imports_only_what_is_under_it() {
    let (repo, _, _) = rich();
    let client = client();
    let settings = Settings {
        plan: Options {
            authors: AuthorMap::default(),
            prefix: Some("src".to_owned()),
        },
        ..Settings::default()
    };
    let summary = import(&client, repo.dir(), None, REF, &settings).unwrap();
    assert_eq!(summary.created, 2, "only the first two commits touch src");
    let all = imported(&client, REF);
    let (first, _) = &all[0];
    assert_eq!(client.changeset(*first).unwrap().changeset.parents, vec![]);
    let last = snapshot(&client, all.last().unwrap().0);
    assert_eq!(last.keys().collect::<Vec<_>>(), ["src/lib.rs"]);
}

#[test]
fn a_ref_with_a_native_tip_is_refused_and_nothing_is_written() {
    let (repo, _, _) = rich();
    let client = client();
    run(&client, &repo);
    let tip = client.get_ref(REF).unwrap().target;
    let blob = object_id(ObjectKind::Blob, b"native");
    let mut frames = FrameWriter::new();
    frames.push(blob, b"native");
    client.upload_blobs(&frames.finish()).unwrap();
    let native = client
        .create_changeset(&CreateChangeset::new(
            vec![tip],
            vec![Change::Upsert {
                path: graftwood_core::RepoPath::new("native.txt").unwrap(),
                kind: EntryKind::File,
                blob,
            }],
            "someone",
            "native work",
        ))
        .unwrap()
        .id;
    client
        .update_ref(REF, UpdateRef::new(Some(tip), native))
        .unwrap();
    let error = import(&client, repo.dir(), None, REF, &Settings::default()).unwrap_err();
    assert!(matches!(error, Error::NotAnImportRef { .. }), "{error}");
    assert_eq!(client.get_ref(REF).unwrap().target, native);
}

#[test]
fn a_rewritten_branch_is_refused_and_nothing_is_written() {
    let (mut repo, chain, _) = rich();
    let client = client();
    run(&client, &repo);
    let tip = client.get_ref(REF).unwrap();
    repo.git(&["reset", "-q", "--hard", &chain[1]]);
    repo.tick();
    repo.write("rewritten.txt", b"new history\n");
    repo.commit("rewritten");
    let error = import(&client, repo.dir(), None, REF, &Settings::default()).unwrap_err();
    assert!(matches!(error, Error::Diverged { .. }), "{error}");
    assert_eq!(client.get_ref(REF).unwrap(), tip);
}

#[test]
fn a_branch_that_does_not_exist_is_a_git_error() {
    let (repo, _, _) = rich();
    let error = import(
        &client(),
        repo.dir(),
        Some("nope"),
        REF,
        &Settings::default(),
    )
    .unwrap_err();
    assert!(matches!(error, Error::GitFailed { .. }), "{error}");
}

#[test]
fn two_imports_at_once_leave_one_correct_history() {
    let (mut repo, _, _) = rich();
    for n in 0..12 {
        repo.tick();
        repo.write(&format!("many/{n}.txt"), format!("{n}\n").as_bytes());
        repo.commit(&format!("many {n}"));
    }
    let url = real_server();
    let settings = Settings {
        window: 3,
        ..Settings::default()
    };
    let results: Vec<Summary> = std::thread::scope(|scope| {
        let work = || {
            scope.spawn(|| {
                import(&ServerClient::new(&url), repo.dir(), None, REF, &settings).unwrap()
            })
        };
        let (a, b) = (work(), work());
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    let client = ServerClient::new(&url);
    let log = commits(&client);
    let reader = Reader::open(repo.dir()).unwrap();
    let all = reader
        .first_parents(&reader.resolve(None).unwrap(), None)
        .unwrap();
    assert_eq!(
        log.len(),
        all.len() - 1,
        "every commit once, bar the empty one"
    );
    let unique: std::collections::HashSet<_> = log.iter().collect();
    assert_eq!(unique.len(), log.len(), "no commit twice: {results:?}");
    assert_matches_git(&client, &repo, REF);
}

#[test]
fn a_blob_in_many_commits_is_read_and_queued_once() {
    let mut repo = Fixture::new("ingest-blobs");
    repo.write("a", b"same\n");
    repo.write("b", b"same\n");
    repo.commit("two files, one blob");
    let git = repo.git(&["rev-parse", "HEAD:a"]);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let mut blobs = Blobs::new();
    let first = blobs.fetch(&mut reader, &git, true).unwrap().unwrap();
    let second = blobs.fetch(&mut reader, &git, true).unwrap().unwrap();
    assert_eq!(first, second);
    assert_eq!(blobs.queue.len(), 1);
    assert_eq!(blobs.queued, 5);
    assert_eq!(blobs.take().len(), 1);
    assert_eq!(blobs.queued, 0);
    assert_eq!(blobs.take().len(), 0);
}

#[test]
fn a_blob_over_the_limit_is_none_and_a_non_blob_is_an_error() {
    let mut repo = Fixture::new("ingest-limit");
    repo.write("big", b"0123456789");
    repo.commit("big");
    let git = repo.git(&["rev-parse", "HEAD:big"]);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let mut blobs = Blobs::new();
    blobs.limit = 4;
    assert_eq!(blobs.fetch(&mut reader, &git, true).unwrap(), None);
    assert_eq!(blobs.queue.len(), 0);
    blobs.limit = 1000;
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    assert!(matches!(
        blobs.fetch(&mut reader, &tree, true).unwrap_err(),
        Error::BadGitObject { .. }
    ));
    assert!(matches!(
        blobs.fetch(&mut reader, &"0".repeat(40), true).unwrap_err(),
        Error::BadGitObject { .. }
    ));
    assert!(matches!(
        reader.fetch(&git, 4).unwrap(),
        Fetched::TooLarge(10)
    ));
}

#[test]
fn a_dry_run_hashes_blobs_without_keeping_them() {
    let mut repo = Fixture::new("ingest-dry-blobs");
    repo.write("a", b"x\n");
    repo.commit("a");
    let git = repo.git(&["rev-parse", "HEAD:a"]);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let mut blobs = Blobs::new();
    assert!(blobs.fetch(&mut reader, &git, false).unwrap().is_some());
    assert_eq!(blobs.queue.len(), 0);
}

#[test]
fn summaries_add_up_and_keep_a_few_examples() {
    use crate::git::tree::Skip;
    let skip = |path: &str| Skip {
        path: path.to_owned(),
        reason: Reason::Submodule,
    };
    let mut one = Summary::default();
    one.skip(&(0..7).map(|n| skip(&format!("m{n}"))).collect::<Vec<_>>());
    assert_eq!(one.skipped[&Reason::Submodule].count, 7);
    assert_eq!(one.skipped[&Reason::Submodule].examples.len(), 5);
    let mut two = Summary {
        commits: 2,
        created: 1,
        without_changeset: 1,
        ..Summary::default()
    };
    two.skip(&[skip("late")]);
    one.absorb(two);
    assert_eq!((one.commits, one.created, one.without_changeset), (2, 1, 1));
    assert_eq!(one.skipped[&Reason::Submodule].count, 8);
    assert_eq!(
        one.skipped[&Reason::Submodule].examples.len(),
        5,
        "no more than five kept"
    );
}

#[test]
fn a_repository_that_already_has_a_root_cannot_take_a_git_import() {
    let (repo, _, _) = rich();
    let client = client();
    crate::test_support::history(&client);
    let error = import(&client, repo.dir(), None, REF, &Settings::default()).unwrap_err();
    assert!(matches!(error, Error::RepositoryNotEmpty), "{error}");
    assert!(client.get_ref(REF).is_err(), "nothing was recorded");
}

/// Runs `body` with an importer for `repo` that has not started, so a test can
/// put it in a state and call one step.
fn with_run<R>(client: &ServerClient, repo: &Fixture, body: impl FnOnce(&mut Run<'_>) -> R) -> R {
    let mut reader = Reader::open(repo.dir()).unwrap();
    let settings = Settings::default();
    let mut run = Run {
        client,
        reader: &mut reader,
        ref_name: REF,
        settings: &settings,
        trees: Trees::new(),
        blobs: Blobs::new(),
        previous_tree: None,
        parent: None,
        recorded: None,
    };
    body(&mut run)
}

fn first_commit(repo: &Fixture) -> String {
    let reader = Reader::open(repo.dir()).unwrap();
    let tip = reader.resolve(None).unwrap();
    reader.first_parents(&tip, None).unwrap().remove(0)
}

fn one_commit_tally() -> Summary {
    Summary {
        commits: 1,
        ..Summary::default()
    }
}

#[test]
fn losing_the_swap_after_creating_changesets_counts_them_as_orphans() {
    let (repo, _, _) = rich();
    let client = client();
    let h = crate::test_support::history(&client);
    // The ref is at the root, while this importer believes it is at `side`.
    client
        .update_ref(REF, UpdateRef::new(None, h.root))
        .unwrap();
    let first = first_commit(&repo);
    let mut summary = Summary::default();
    let kept = with_run(&client, &repo, |run| {
        run.parent = Some(h.second);
        run.recorded = Some(h.side);
        let planned = run.stage(&first).unwrap();
        run.publish(vec![planned], one_commit_tally(), &mut summary)
            .unwrap()
    });
    assert!(!kept, "the swap was lost, so the attempt must start over");
    assert_eq!(summary.orphaned, 1);
    assert_eq!(summary.created, 0, "nothing is counted as imported");
    assert_eq!(
        client.get_ref(REF).unwrap().target,
        h.root,
        "the ref was not moved"
    );
}

#[test]
fn a_refused_root_is_a_lost_race_when_the_ref_exists() {
    let (repo, _, _) = rich();
    let client = client();
    let h = crate::test_support::history(&client);
    client
        .update_ref(REF, UpdateRef::new(None, h.root))
        .unwrap();
    let first = first_commit(&repo);
    let mut summary = Summary::default();
    let kept = with_run(&client, &repo, |run| {
        let planned = run.stage(&first).unwrap();
        run.publish(vec![planned], one_commit_tally(), &mut summary)
            .unwrap()
    });
    assert!(!kept);
    assert_eq!(summary.created, 0);
}

#[test]
fn a_changeset_the_server_rejects_is_an_error() {
    let mut repo = Fixture::new("ingest-rejected");
    repo.write("a", b"a\n");
    repo.commit("fine");
    repo.tick();
    repo.write("b", b"b\n");
    repo.git(&["add", "-A"]);
    let message = scratch("ingest-message").join("message");
    fs::write(&message, "x".repeat((1 << 20) + 1)).unwrap();
    repo.git(&["commit", "-q", "-F", message.to_str().unwrap()]);
    let client = client();
    let error = import(&client, repo.dir(), None, REF, &Settings::default()).unwrap_err();
    assert!(
        matches!(&error, Error::Server { code, .. } if code == "InvalidChange"),
        "{error}"
    );
}

#[test]
fn a_ref_update_the_server_refuses_for_another_reason_is_an_error() {
    let (repo, _, _) = rich();
    let client = client();
    let error = with_run(&client, &repo, |run| {
        run.record(ObjectId::from_bytes([9; 32])).unwrap_err()
    });
    assert!(matches!(error, Error::Server { .. }), "{error}");
}

#[test]
fn something_that_is_not_a_commit_or_a_tree_is_a_bad_object() {
    let (repo, _, _) = rich();
    let client = client();
    let blob = repo.git(&["rev-parse", "HEAD:link"]);
    with_run(&client, &repo, |run| {
        assert!(matches!(
            run.commit(&blob).unwrap_err(),
            Error::BadGitObject { .. }
        ));
        assert!(matches!(
            run.commit(&"0".repeat(40)).unwrap_err(),
            Error::BadGitObject { .. }
        ));
        assert!(matches!(
            run.trees.load(run.reader, &blob).unwrap_err(),
            Error::BadGitObject { .. }
        ));
    });
}

#[test]
fn the_tree_cache_is_emptied_when_it_is_full() {
    let (repo, _, _) = rich();
    let mut reader = Reader::open(repo.dir()).unwrap();
    let root = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let dir = repo.git(&["rev-parse", "HEAD:bin"]);
    let mut trees = Trees::new();
    trees.limit = 1;
    trees.load(&mut reader, &root).unwrap();
    assert_eq!(trees.cache.len(), 1);
    trees.load(&mut reader, &dir).unwrap();
    assert_eq!(trees.cache.len(), 1, "the first was dropped to make room");
    assert!(trees.cache.contains_key(&dir));
    trees.load(&mut reader, &dir).unwrap();
}
