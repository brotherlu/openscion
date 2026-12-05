//! Tests for deciding where an import continues, against a real server and
//! repositories built with the real `git`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{
    Change, CreateChangeset, EntryKind, FrameWriter, ObjectId, ObjectKind, RepoPath, UpdateRef,
    object_id,
};

use super::{Resume, resume};
use crate::git::Reader;
use crate::git::fixture::Fixture;
use crate::git::plan::COMMIT_KEY;
use crate::test_support::{real_server, unreachable_server};
use crate::{Error, ServerClient};

/// one, two, a side branch merged back, an empty commit.
fn history() -> (Fixture, Vec<String>, String) {
    let mut repo = Fixture::new("resume-history");
    repo.write("a", b"a\n");
    let one = repo.commit("one");
    repo.tick();
    repo.write("a", b"a2\n");
    let two = repo.commit("two");
    repo.branch("side");
    repo.write("s", b"s\n");
    repo.tick();
    let side = repo.commit("side");
    repo.checkout("main");
    repo.tick();
    let merge = repo.merge("side", "merge");
    repo.tick();
    let empty = repo.commit("empty");
    (repo, vec![one, two, merge, empty], side)
}

/// Creates a changeset on the server as an import would, recording `commit`
/// in `git.commit` unless it is `None`.
fn changeset(
    client: &ServerClient,
    parent: Option<ObjectId>,
    commit: Option<&str>,
    content: &str,
) -> ObjectId {
    let bytes = content.as_bytes();
    let blob = object_id(ObjectKind::Blob, bytes);
    let mut frames = FrameWriter::new();
    frames.push(blob, bytes);
    client.upload_blobs(&frames.finish()).unwrap();
    let change = Change::Upsert {
        path: RepoPath::new("f").unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let mut request =
        CreateChangeset::new(parent.into_iter().collect(), vec![change], "test", content);
    if let Some(commit) = commit {
        request
            .metadata
            .insert(COMMIT_KEY.to_owned(), commit.to_owned());
    }
    client.create_changeset(&request).unwrap().id
}

fn point(client: &ServerClient, name: &str, target: ObjectId) {
    client
        .update_ref(name, UpdateRef::new(None, target))
        .unwrap();
}

#[test]
fn a_ref_that_does_not_exist_starts_at_the_root() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let mut reader = Reader::open(repo.dir()).unwrap();
    let found = resume(&client, &mut reader, "git/main", &ids[3]).unwrap();
    assert_eq!(
        found,
        Resume {
            expected: None,
            after: None,
            pending: ids,
        }
    );
}

#[test]
fn an_imported_tip_continues_with_the_commits_after_it() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let tip = changeset(&client, None, Some(&ids[0]), "one");
    point(&client, "git/main", tip);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let found = resume(&client, &mut reader, "git/main", &ids[3]).unwrap();
    assert_eq!(found.expected, Some(tip));
    assert_eq!(found.after.as_deref(), Some(ids[0].as_str()));
    assert_eq!(
        found.pending,
        ids[1..],
        "the side commit is not on the line"
    );
}

#[test]
fn a_ref_already_at_the_branch_tip_has_nothing_pending() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let tip = changeset(&client, None, Some(&ids[3]), "tip");
    point(&client, "git/main", tip);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let found = resume(&client, &mut reader, "git/main", &ids[3]).unwrap();
    assert_eq!(found.pending, Vec::<String>::new());
    assert_eq!(found.expected, Some(tip));
}

#[test]
fn a_ref_with_a_native_tip_is_not_an_import_ref() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let imported = changeset(&client, None, Some(&ids[0]), "one");
    let native = changeset(&client, Some(imported), None, "native work");
    point(&client, "git/main", native);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let error = resume(&client, &mut reader, "git/main", &ids[3]).unwrap_err();
    assert!(
        matches!(&error, Error::NotAnImportRef { ref_name, tip }
            if ref_name == "git/main" && *tip == native),
        "{error}"
    );
}

#[test]
fn a_rewritten_branch_is_diverged() {
    let (mut repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let tip = changeset(&client, None, Some(&ids[3]), "tip");
    point(&client, "git/main", tip);
    repo.git(&["reset", "-q", "--hard", &ids[1]]);
    repo.tick();
    repo.write("other", b"rewritten\n");
    let rewritten = repo.commit("rewritten");
    let mut reader = Reader::open(repo.dir()).unwrap();
    let error = resume(&client, &mut reader, "git/main", &rewritten).unwrap_err();
    assert!(
        matches!(&error, Error::Diverged { recorded, tip }
            if *recorded == ids[3] && *tip == rewritten),
        "{error}"
    );
}

#[test]
fn a_recorded_commit_the_repository_does_not_have_is_diverged() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(real_server());
    let tip = changeset(&client, None, Some(&"9".repeat(40)), "elsewhere");
    point(&client, "git/main", tip);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let error = resume(&client, &mut reader, "git/main", &ids[3]).unwrap_err();
    assert!(matches!(error, Error::Diverged { .. }), "{error}");
}

#[test]
fn a_recorded_commit_on_a_merged_side_branch_is_diverged() {
    let (repo, ids, side) = history();
    let client = ServerClient::new(real_server());
    let tip = changeset(&client, None, Some(&side), "side");
    point(&client, "git/main", tip);
    let mut reader = Reader::open(repo.dir()).unwrap();
    let error = resume(&client, &mut reader, "git/main", &ids[3]).unwrap_err();
    assert!(
        matches!(&error, Error::Diverged { recorded, .. } if *recorded == side),
        "{error}"
    );
}

#[test]
fn a_server_that_cannot_be_reached_is_an_error_not_a_fresh_start() {
    let (repo, ids, _) = history();
    let client = ServerClient::new(unreachable_server());
    let mut reader = Reader::open(repo.dir()).unwrap();
    let error = resume(&client, &mut reader, "git/main", &ids[3]).unwrap_err();
    assert!(matches!(error, Error::Request { .. }), "{error}");
}
