//! Integration tests for the public crate surface.
//!
//! These tests link against the crate as a downstream consumer would: they can
//! only use what `src/lib.rs` re-exports. Treat them as the regression suite
//! for the crate's public contract — if a change breaks a test here, it is a
//! breaking change for users.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{
    Change, CreateChangeset, DiffRequest, EntryKind, Error, FixedClock, FrameWriter,
    ListTreeRequest, ObjectKind, RepoPath, Repository, UpdateRef, decode_frames, graftwood_proto,
    object_id,
};

#[test]
fn the_protocol_types_are_the_same_types() {
    let id: graftwood_proto::ObjectId = object_id(ObjectKind::Blob, b"x");
    let _: graftwood_core::ObjectId = id;
}

#[test]
fn the_history_snapshot_and_diff_payloads_are_the_protocol_types() {
    let id = object_id(ObjectKind::Blob, b"x");
    let path = RepoPath::new("a").unwrap();

    let _: graftwood_proto::ChangesetSummary =
        graftwood_core::ChangesetSummary::new(id, 1, 1, "test", "init", 0);
    let _: graftwood_proto::LogRequest = graftwood_core::LogRequest::new(id);
    let _: graftwood_proto::LogPage = graftwood_core::LogPage::new(vec![], None);
    let _: graftwood_proto::IsAncestorRequest = graftwood_core::IsAncestorRequest::new(id, id);
    let _: graftwood_proto::IsAncestorResponse = graftwood_core::IsAncestorResponse::new(true);
    let _: graftwood_proto::MergeBaseRequest = graftwood_core::MergeBaseRequest::new(id, id);
    let _: graftwood_proto::MergeBaseResponse = graftwood_core::MergeBaseResponse::new(id);

    let _: graftwood_proto::DiffRequest = graftwood_core::DiffRequest::new(id, id);
    let _: graftwood_proto::DiffPage = graftwood_core::DiffPage::new(vec![], None);

    let _: graftwood_proto::StatRequest = graftwood_core::StatRequest::new(id, path.clone());
    let _: graftwood_proto::StatEntry = graftwood_core::StatEntry::new(EntryKind::File, id);
    let _: graftwood_proto::ReadFileRequest =
        graftwood_core::ReadFileRequest::new(id, path.clone());
    let _: graftwood_proto::ListTreeRequest = graftwood_core::ListTreeRequest::new(id);
    let _: graftwood_proto::ListedEntry =
        graftwood_core::ListedEntry::new(path, EntryKind::File, id);
    let _: graftwood_proto::TreePage = graftwood_core::TreePage::new(vec![], None);
}

#[test]
fn the_daemon_payloads_are_the_protocol_types() {
    let token: graftwood_proto::Token = graftwood_core::Token::new("i", "/r", 1);
    let _: graftwood_proto::DaemonInfo = graftwood_core::DaemonInfo::new("http://u", "i");
    let _: graftwood_proto::WatchRequest = graftwood_core::WatchRequest::new("/r");
    let _: graftwood_proto::WatchResponse = graftwood_core::WatchResponse::new(token.clone());
    let _: graftwood_proto::ChangesRequest =
        graftwood_core::ChangesRequest::new("/r", token.clone());
    let _: graftwood_proto::ChangesResponse =
        graftwood_core::ChangesResponse::rescan(graftwood_core::Rescan::Overflow, token);
}

#[test]
fn a_consumer_can_commit_and_move_a_ref() {
    let mut repo = Repository::with_clock(FixedClock(5));
    let blob = repo.put_blob(b"hello").unwrap();
    let info = repo
        .create_changeset(CreateChangeset::new(
            vec![],
            vec![Change::Upsert {
                path: RepoPath::new("hello.txt").unwrap(),
                kind: EntryKind::File,
                blob,
            }],
            "test",
            "init",
        ))
        .unwrap();
    let main = repo
        .update_ref("main", UpdateRef::new(None, info.id))
        .unwrap();
    assert_eq!(main.target, info.id);
    assert_eq!(repo.tree(info.root_tree).unwrap()[0].id, blob);
}

#[test]
fn a_consumer_can_read_generations_and_ancestry() {
    let mut repo = Repository::with_clock(FixedClock(5));
    let blob = repo.put_blob(b"hello").unwrap();
    let change = |name: &str| Change::Upsert {
        path: RepoPath::new(name).unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let root = repo
        .create_changeset(CreateChangeset::new(vec![], vec![change("a")], "test", "a"))
        .unwrap();
    let child = repo
        .create_changeset(CreateChangeset::new(
            vec![root.id],
            vec![change("b")],
            "test",
            "b",
        ))
        .unwrap();
    assert_eq!(repo.generation(root.id).unwrap(), 1);
    assert_eq!(repo.generation(child.id).unwrap(), 2);
    assert!(repo.is_first_parent_ancestor(root.id, child.id).unwrap());
    assert!(!repo.is_first_parent_ancestor(child.id, root.id).unwrap());
    assert!(repo.is_ancestor(root.id, child.id).unwrap());
    let history = repo.log(child.id, None, None).unwrap();
    let ids: Vec<_> = history
        .changesets
        .iter()
        .map(|summary| summary.id)
        .collect();
    assert_eq!(ids, [child.id, root.id]);
    let touched_b = repo
        .log_path(child.id, None, &RepoPath::new("b").unwrap(), None)
        .unwrap();
    assert_eq!(touched_b.changesets.len(), 1);
    assert_eq!(touched_b.changesets[0].id, child.id);
    assert_eq!(
        repo.log(root.id, Some(child.id), None).unwrap_err(),
        Error::NotOnFirstParentLine { until: child.id }
    );
    assert_eq!(repo.merge_base(root.id, child.id).unwrap(), Some(root.id));
}

#[test]
fn a_consumer_can_read_and_diff_snapshots_by_path() {
    let mut repo = Repository::with_clock(FixedClock(5));
    let blob = repo.put_blob(b"fn main() {}\n").unwrap();
    let path = RepoPath::new("src/main.rs").unwrap();
    let info = repo
        .create_changeset(CreateChangeset::new(
            vec![],
            vec![Change::Upsert {
                path: path.clone(),
                kind: EntryKind::File,
                blob,
            }],
            "test",
            "init",
        ))
        .unwrap();
    assert_eq!(repo.stat(info.id, &path).unwrap().id, blob);
    assert_eq!(&*repo.read_file(info.id, &path).unwrap(), b"fn main() {}\n");
    let mut request = ListTreeRequest::new(info.id);
    request.recursive = true;
    let page = repo.list_tree(&request).unwrap();
    assert_eq!(page.entries[0].path, path);
    let changes = repo.diff(&DiffRequest::new(info.id, info.id)).unwrap();
    assert_eq!(changes.changes, []);
    let missing = RepoPath::new("src/lib.rs").unwrap();
    assert_eq!(
        repo.stat(info.id, &missing).unwrap_err(),
        Error::NoSuchPath {
            changeset: info.id,
            path: missing,
        }
    );
}

#[test]
fn ids_are_deterministic_under_a_fixed_clock() {
    let build = || {
        let mut repo = Repository::with_clock(FixedClock(5));
        let blob = repo.put_blob(b"same").unwrap();
        repo.create_changeset(CreateChangeset::new(
            vec![],
            vec![Change::Upsert {
                path: RepoPath::new("f").unwrap(),
                kind: EntryKind::File,
                blob,
            }],
            "test",
            "init",
        ))
        .unwrap()
    };
    assert_eq!(build(), build());
}

#[test]
fn errors_are_available_to_consumers() {
    let repo = Repository::new();
    assert_eq!(
        repo.get_ref("main").unwrap_err(),
        Error::NoSuchRef("main".to_owned())
    );
    let mut frames = FrameWriter::new();
    frames.push(object_id(ObjectKind::Blob, b"x"), b"x");
    assert_eq!(decode_frames(&frames.finish()).unwrap().len(), 1);
}

#[test]
fn a_consumer_can_rebase_a_changeset_and_see_a_conflict() {
    let mut repo = Repository::with_clock(FixedClock(5));
    let upsert = |repo: &mut Repository, name: &str, text: &str| Change::Upsert {
        path: RepoPath::new(name).unwrap(),
        kind: EntryKind::File,
        blob: repo.put_blob(text.as_bytes()).unwrap(),
    };
    let first = upsert(&mut repo, "a", "a");
    let root = repo
        .create_changeset(CreateChangeset::new(vec![], vec![first], "test", "root"))
        .unwrap();
    let land = |repo: &mut Repository, name: &str, text: &str| {
        let change = upsert(repo, name, text);
        repo.create_changeset(CreateChangeset::new(
            vec![root.id],
            vec![change],
            "test",
            text,
        ))
        .unwrap()
    };
    let mine = land(&mut repo, "b", "mine");
    let theirs = land(&mut repo, "c", "theirs");
    let rebased = repo.rebase(mine.id, theirs.id).unwrap();
    assert!(rebased.created);
    assert!(repo.is_ancestor(theirs.id, rebased.id).unwrap());
    let file = RepoPath::new("b").unwrap();
    assert_eq!(&*repo.read_file(rebased.id, &file).unwrap(), b"mine");

    let clash = land(&mut repo, "b", "clash");
    let error = repo.rebase(clash.id, rebased.id).unwrap_err();
    assert_eq!(error.code(), "MergeConflict");
    assert_eq!(error, Error::MergeConflict { paths: vec![file] });
    let plan = repo.plan_rebase(mine.id, root.id).unwrap();
    assert_eq!(plan, graftwood_core::RebasePlan::Unchanged(mine.id));
}

#[test]
fn a_consumer_can_revert_a_changeset() {
    let mut repo = Repository::with_clock(FixedClock(5));
    let file = RepoPath::new("a.txt").unwrap();
    let change = |repo: &mut Repository, text: &str| Change::Upsert {
        path: file.clone(),
        kind: EntryKind::File,
        blob: repo.put_blob(text.as_bytes()).unwrap(),
    };
    let first = change(&mut repo, "one");
    let root = repo
        .create_changeset(CreateChangeset::new(vec![], vec![first], "test", "one"))
        .unwrap();
    let second = change(&mut repo, "two");
    let edit = repo
        .create_changeset(CreateChangeset::new(
            vec![root.id],
            vec![second],
            "test",
            "two",
        ))
        .unwrap();
    let request = graftwood_core::RevertRequest::new(edit.id, edit.id, "test", "Revert \"two\"");
    let reverted = repo.revert(&request).unwrap();
    assert!(reverted.created);
    assert_eq!(&*repo.read_file(reverted.id, &file).unwrap(), b"one");
    // Reverting again would restore what is already there.
    let again = graftwood_core::RevertRequest::new(edit.id, reverted.id, "test", "again");
    assert_eq!(
        repo.plan_revert(&again).unwrap(),
        graftwood_core::RebasePlan::Unchanged(reverted.id)
    );
}

#[test]
fn a_consumer_can_land_a_changeset_after_losing_a_race() {
    use std::sync::RwLock;

    let mut repo = Repository::with_clock(FixedClock(5));
    let add = |repo: &mut Repository, parent: Vec<graftwood_core::ObjectId>, name: &str| {
        let blob = repo.put_blob(name.as_bytes()).unwrap();
        let change = Change::Upsert {
            path: RepoPath::new(name).unwrap(),
            kind: EntryKind::File,
            blob,
        };
        repo.create_changeset(CreateChangeset::new(parent, vec![change], "test", name))
            .unwrap()
            .id
    };
    let root = add(&mut repo, vec![], "root");
    let theirs = add(&mut repo, vec![root], "theirs");
    let mine = add(&mut repo, vec![root], "mine");
    repo.update_ref("main", UpdateRef::new(None, theirs))
        .unwrap();
    let shared = RwLock::new(repo);

    let request = graftwood_core::LandRequest::new(mine, "main");
    let response = graftwood_core::land(&shared, &request).unwrap();
    assert!(response.moved);
    assert_eq!(response.attempts, 1);
    assert_ne!(response.landed, mine);
    let repo = shared.read().unwrap();
    assert_eq!(repo.get_ref("main").unwrap().target, response.landed);
    assert!(repo.is_ancestor(theirs, response.landed).unwrap());
    // Landing it again changes nothing.
    let again = graftwood_core::land(
        &shared,
        &graftwood_core::LandRequest::new(response.landed, "main"),
    )
    .unwrap();
    assert!(!again.moved);
}

#[test]
fn a_consumer_can_use_the_storage_ports_and_their_memory_stores() {
    use graftwood_core::{
        LogRecord, MemoryMetadataStore, MemoryObjectStore, MetadataStore, NewObject, ObjectStore,
        Replayed,
    };

    let objects = MemoryObjectStore::new();
    let id = object_id(ObjectKind::Blob, b"payload");
    ObjectStore::put_all(
        &objects,
        &[NewObject::new(id, ObjectKind::Blob, b"payload")],
    )
    .unwrap();
    assert_eq!(&*ObjectStore::get(&objects, id).unwrap(), b"payload");

    let metadata = MemoryMetadataStore::new();
    let main = metadata.swap_ref("main", None, id).unwrap();
    assert_eq!((main.target, main.version), (id, 1));
    let mut refs = 0;
    metadata
        .replay(&mut |item| {
            if let Replayed::Ref(_) = item {
                refs += 1;
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(refs, 1);
    // A record whose number does not follow the log is refused.
    let changeset =
        graftwood_core::Changeset::from_request(CreateChangeset::new(vec![], vec![], "t", "m"), 0);
    let info = graftwood_core::ChangesetInfo::new(id, 9, id);
    assert!(metadata.append(&LogRecord::new(info, changeset)).is_err());
}
