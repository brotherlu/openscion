//! Unit tests for the repository: validity rules, root-tree derivation, the
//! log, and compare-and-swap refs.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_proto::{
    Change, ChangesetInfo, CreateChangeset, EntryKind, ObjectId, ObjectKind, RepoPath, UpdateRef,
};

use super::{MAX_CHANGES, MAX_FETCH_OBJECTS, MAX_TEXT, Repository};
use crate::{Error, FixedClock, encode_tree, object_id};

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn upsert(repo: &mut Repository, at: &str, contents: &[u8]) -> Change {
    Change::Upsert {
        path: path(at),
        kind: EntryKind::File,
        blob: repo.put_blob(contents).unwrap(),
    }
}

fn delete(at: &str) -> Change {
    Change::Delete { path: path(at) }
}

fn commit(
    repo: &mut Repository,
    parents: &[ChangesetInfo],
    changes: Vec<Change>,
) -> crate::Result<ChangesetInfo> {
    repo.create_changeset(CreateChangeset::new(
        parents.iter().map(|info| info.id).collect(),
        changes,
        "test",
        "message",
    ))
}

/// Every file in a snapshot as `(path, kind, blob)`, in path order.
fn files(repo: &Repository, tree: ObjectId) -> Vec<(String, EntryKind, ObjectId)> {
    let mut out = Vec::new();
    walk(repo, tree, "", &mut out);
    out
}

fn walk(
    repo: &Repository,
    tree: ObjectId,
    prefix: &str,
    out: &mut Vec<(String, EntryKind, ObjectId)>,
) {
    for entry in repo.tree(tree).unwrap() {
        let full = format!("{prefix}{}", entry.name);
        if entry.kind == EntryKind::Tree {
            walk(repo, entry.id, &format!("{full}/"), out);
        } else {
            out.push((full, entry.kind, entry.id));
        }
    }
}

fn names(repo: &Repository, tree: ObjectId) -> Vec<String> {
    files(repo, tree)
        .into_iter()
        .map(|(name, ..)| name)
        .collect()
}

fn rule(result: crate::Result<ChangesetInfo>) -> &'static str {
    match result.unwrap_err() {
        Error::InvalidChange { rule, .. } => rule,
        other => panic!("unexpected error {other:?}"),
    }
}

fn seeded() -> (Repository, ChangesetInfo) {
    let mut repo = Repository::with_clock(FixedClock(1));
    let changes = vec![
        upsert(&mut repo, "a/x.txt", b"x"),
        upsert(&mut repo, "a/y.txt", b"y"),
        upsert(&mut repo, "b/deep/z.txt", b"z"),
        upsert(&mut repo, "top.txt", b"top"),
    ];
    let root = commit(&mut repo, &[], changes).unwrap();
    (repo, root)
}

#[test]
fn the_first_changeset_builds_a_nested_snapshot() {
    let (repo, root) = seeded();
    assert_eq!(root.lsn, 1);
    assert_eq!(
        names(&repo, root.root_tree),
        ["a/x.txt", "a/y.txt", "b/deep/z.txt", "top.txt"]
    );
    assert_eq!(repo.log_len(), 1);
}

#[test]
fn untouched_subtrees_keep_their_ids() {
    let (mut repo, root) = seeded();
    let before = repo.tree(root.root_tree).unwrap();
    let change = upsert(&mut repo, "a/x.txt", b"x2");
    let next = commit(&mut repo, &[root], vec![change]).unwrap();
    let after = repo.tree(next.root_tree).unwrap();
    assert_eq!(next.lsn, 2);
    assert_ne!(before[0].id, after[0].id, "a/ was rewritten");
    assert_eq!(before[1].id, after[1].id, "b/ is shared");
    assert_eq!(before[2].id, after[2].id, "top.txt is shared");
}

#[test]
fn deleting_the_last_file_removes_its_directories() {
    let (mut repo, root) = seeded();
    let next = commit(&mut repo, &[root], vec![delete("b/deep/z.txt")]).unwrap();
    assert_eq!(
        names(&repo, next.root_tree),
        ["a/x.txt", "a/y.txt", "top.txt"]
    );
}

#[test]
fn deleting_everything_leaves_the_empty_tree() {
    let mut repo = Repository::new();
    let change = upsert(&mut repo, "only.txt", b"1");
    let root = commit(&mut repo, &[], vec![change]).unwrap();
    let next = commit(&mut repo, &[root], vec![delete("only.txt")]).unwrap();
    assert_eq!(next.root_tree, object_id(ObjectKind::Tree, b""));
    assert_eq!(repo.tree(next.root_tree).unwrap().len(), 0);
}

#[test]
fn a_file_can_become_a_directory_in_one_changeset() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt/inner", b"i");
    let next = commit(&mut repo, &[root], vec![delete("top.txt"), change]).unwrap();
    assert!(names(&repo, next.root_tree).contains(&"top.txt/inner".to_owned()));
}

#[test]
fn a_directory_can_become_a_file_in_one_changeset() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "b", b"now a file");
    let next = commit(&mut repo, &[root], vec![change, delete("b/deep/z.txt")]).unwrap();
    assert_eq!(
        names(&repo, next.root_tree),
        ["a/x.txt", "a/y.txt", "b", "top.txt"]
    );
}

#[test]
fn kinds_are_recorded_and_can_change() {
    let (mut repo, root) = seeded();
    let blob = repo.put_blob(b"top").unwrap();
    let change = Change::Upsert {
        path: path("top.txt"),
        kind: EntryKind::Executable,
        blob,
    };
    let next = commit(&mut repo, &[root], vec![change]).unwrap();
    let top = files(&repo, next.root_tree).pop().unwrap();
    assert_eq!(top, ("top.txt".to_owned(), EntryKind::Executable, blob));
}

#[test]
fn rejects_a_second_parentless_changeset() {
    let (mut repo, _) = seeded();
    let change = upsert(&mut repo, "n", b"n");
    assert_eq!(
        rule(commit(&mut repo, &[], vec![change])),
        "only the first changeset may have no parents"
    );
}

#[test]
fn rejects_a_missing_parent() {
    let mut repo = Repository::new();
    let change = upsert(&mut repo, "n", b"n");
    let ghost = ObjectId::from_bytes([7; 32]);
    let result = repo.create_changeset(CreateChangeset::new(vec![ghost], vec![change], "t", "m"));
    assert_eq!(result.unwrap_err(), Error::NotFound(ghost));
}

#[test]
fn rejects_an_empty_non_merge() {
    let (mut repo, root) = seeded();
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![])),
        "only a merge may have no changes"
    );
}

#[test]
fn accepts_an_empty_merge() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "side", b"s");
    let side = commit(&mut repo, &[root], vec![change]).unwrap();
    let merge = commit(&mut repo, &[root, side], vec![]).unwrap();
    assert_eq!(merge.root_tree, root.root_tree);
}

#[test]
fn rejects_too_many_changes() {
    let (mut repo, root) = seeded();
    let changes = (0..=MAX_CHANGES)
        .map(|i| delete(&format!("f{i}")))
        .collect();
    assert_eq!(
        rule(commit(&mut repo, &[root], changes)),
        "too many changes"
    );
}

#[test]
fn rejects_oversized_text() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt", b"new");
    let mut request = CreateChangeset::new(vec![root.id], vec![change], "t", "m");
    request.message = "m".repeat(MAX_TEXT + 1);
    assert_eq!(
        rule(repo.create_changeset(request)),
        "text or metadata too large"
    );
}

#[test]
fn rejects_a_path_changed_twice() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt", b"new");
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![change, delete("top.txt")])),
        "path changed twice"
    );
}

#[test]
fn rejects_an_upsert_of_a_tree_kind() {
    let (mut repo, root) = seeded();
    let blob = repo.put_blob(b"t").unwrap();
    let change = Change::Upsert {
        path: path("t"),
        kind: EntryKind::Tree,
        blob,
    };
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![change])),
        "upsert of a tree"
    );
}

#[test]
fn rejects_an_upsert_of_a_missing_blob() {
    let (mut repo, root) = seeded();
    let ghost = ObjectId::from_bytes([8; 32]);
    let change = Change::Upsert {
        path: path("t"),
        kind: EntryKind::File,
        blob: ghost,
    };
    assert_eq!(
        commit(&mut repo, &[root], vec![change]).unwrap_err(),
        Error::NotFound(ghost)
    );
}

#[test]
fn rejects_deleting_a_missing_file() {
    let (mut repo, root) = seeded();
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![delete("nope")])),
        "deletes a missing file"
    );
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![delete("nope/deeper")])),
        "deletes a missing file"
    );
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![delete("top.txt/under")])),
        "deletes a missing file"
    );
}

#[test]
fn rejects_deleting_a_directory() {
    let (mut repo, root) = seeded();
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![delete("a")])),
        "deletes a directory"
    );
}

#[test]
fn rejects_a_no_op_upsert() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt", b"top");
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![change])),
        "upsert does not change the file"
    );
}

#[test]
fn rejects_a_file_under_a_file() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt/inner", b"i");
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![change])),
        "a parent is a file"
    );
}

#[test]
fn rejects_a_file_over_a_directory() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "a", b"file");
    assert_eq!(
        rule(commit(&mut repo, &[root], vec![change])),
        "path is a directory"
    );
}

#[test]
fn a_corrupt_base_tree_is_reported() {
    // The API never writes a tree that points at a blob as a directory, so
    // build one by hand and derive from it directly.
    let mut repo = Repository::new();
    let blob = repo.put_blob(b"not a tree").unwrap();
    assert!(matches!(repo.tree(blob), Err(Error::Malformed { .. })));
    let entry = graftwood_proto::TreeEntry::new("d", EntryKind::Tree, blob);
    let payload = encode_tree(&[entry]);
    let bogus = crate::object_id(ObjectKind::Tree, &payload);
    repo.objects
        .put_all(&[crate::NewObject::new(bogus, ObjectKind::Tree, &payload)])
        .unwrap();
    let error =
        super::derive::derive_root_tree(&*repo.objects, Some(bogus), &[delete("d/f")]).unwrap_err();
    assert!(matches!(error, Error::Malformed { .. }));
}

#[test]
fn an_identical_request_returns_the_existing_changeset() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt", b"v2");
    let first = commit(&mut repo, &[root], vec![change.clone()]).unwrap();
    let again = commit(&mut repo, &[root], vec![change]).unwrap();
    assert_eq!(first, again);
    assert_eq!(repo.log_len(), 2);
}

#[test]
fn changesets_read_back_with_sorted_changes() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "a/new", b"n");
    let next = commit(&mut repo, &[root], vec![delete("top.txt"), change]).unwrap();
    let record = repo.changeset(next.id).unwrap();
    assert_eq!(record.info, next);
    assert_eq!(record.changeset.created_at, 1);
    let paths: Vec<_> = record
        .changeset
        .changes
        .iter()
        .map(|c| c.path().as_str())
        .collect();
    assert_eq!(paths, ["a/new", "top.txt"]);
    let ghost = ObjectId::from_bytes([9; 32]);
    assert_eq!(repo.changeset(ghost).unwrap_err(), Error::NotFound(ghost));
}

#[test]
fn objects_are_readable_and_countable_by_id() {
    let (repo, root) = seeded();
    assert!(repo.object(root.root_tree).is_ok());
    assert!(repo.contains_object(root.root_tree).unwrap());
    assert!(
        !Repository::default()
            .contains_object(root.root_tree)
            .unwrap()
    );
}

#[test]
fn blobs_uploaded_with_an_id_are_verified() {
    let mut repo = Repository::new();
    let id = object_id(ObjectKind::Blob, b"data");
    repo.put_blob_verified(id, b"data").unwrap();
    assert!(matches!(
        repo.put_blob_verified(id, b"other"),
        Err(Error::CorruptObject { .. })
    ));
}

#[test]
fn refs_move_only_by_compare_and_swap() {
    let (mut repo, root) = seeded();
    let change = upsert(&mut repo, "top.txt", b"v2");
    let next = commit(&mut repo, &[root], vec![change]).unwrap();

    assert_eq!(
        repo.get_ref("main").unwrap_err(),
        Error::NoSuchRef("main".to_owned())
    );
    let created = repo
        .update_ref("main", UpdateRef::new(None, root.id))
        .unwrap();
    assert_eq!((created.target, created.version), (root.id, 1));

    let stale = repo
        .update_ref("main", UpdateRef::new(None, next.id))
        .unwrap_err();
    assert_eq!(
        stale,
        Error::RefConflict {
            name: "main".to_owned(),
            current: Some(root.id)
        }
    );
    let moved = repo
        .update_ref("main", UpdateRef::new(Some(root.id), next.id))
        .unwrap();
    assert_eq!((moved.target, moved.version), (next.id, 2));
    assert_eq!(repo.get_ref("main").unwrap(), moved);
}

#[test]
fn refs_reject_bad_names_and_unknown_targets() {
    let (mut repo, root) = seeded();
    assert!(matches!(
        repo.get_ref("../main"),
        Err(Error::InvalidPath(_))
    ));
    assert!(matches!(
        repo.update_ref("", UpdateRef::new(None, root.id)),
        Err(Error::InvalidPath(_))
    ));
    let ghost = ObjectId::from_bytes([6; 32]);
    assert_eq!(
        repo.update_ref("main", UpdateRef::new(None, ghost))
            .unwrap_err(),
        Error::NotFound(ghost)
    );
    let missing = repo
        .update_ref("main", UpdateRef::new(Some(root.id), root.id))
        .unwrap_err();
    assert_eq!(
        missing,
        Error::RefConflict {
            name: "main".to_owned(),
            current: None
        }
    );
}

// Opening, durability order, and failing safe.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use graftwood_proto::RefValue;

use crate::store::{LogRecord, MetadataStore, Replayed};
use crate::testing::{
    FaultMode, Faults, FaultyMetadataStore, FaultyObjectStore, assert_equivalent, build_history,
};
use crate::{MemoryMetadataStore, MemoryObjectStore, Result};

/// A pair of memory stores that outlive any repository built over them, the
/// way a data directory outlives a process.
struct Shared {
    objects: Arc<MemoryObjectStore>,
    metadata: Arc<MemoryMetadataStore>,
}

impl Shared {
    fn new() -> Self {
        Self {
            objects: Arc::new(MemoryObjectStore::new()),
            metadata: Arc::new(MemoryMetadataStore::new()),
        }
    }

    /// Opens a repository over the stores, as a restart would.
    fn open(&self) -> Result<Repository> {
        Repository::open(
            Box::new(Arc::clone(&self.objects)),
            Box::new(Arc::clone(&self.metadata)),
            FixedClock(0),
        )
    }

    /// A repository whose durable operations follow `faults`.
    fn faulty(&self, faults: &Faults) -> Repository {
        Repository::open(
            Box::new(FaultyObjectStore::new(
                Arc::clone(&self.objects),
                faults.clone(),
            )),
            Box::new(FaultyMetadataStore::new(
                Arc::clone(&self.metadata),
                faults.clone(),
            )),
            FixedClock(0),
        )
        .unwrap()
    }
}

#[test]
fn opening_empty_stores_gives_an_empty_repository() {
    let repo = Shared::new().open().unwrap();
    assert_eq!(repo.log_len(), 0);
    assert!(matches!(repo.get_ref("main"), Err(Error::NoSuchRef(_))));
}

#[test]
fn a_reopened_repository_answers_like_the_one_that_wrote() {
    for seed in [1, 2, 3] {
        let shared = Shared::new();
        let mut written = shared.open().unwrap();
        let ids = build_history(&mut written, seed);
        let reopened = shared.open().unwrap();
        assert_equivalent(&written, &reopened, &ids);
    }
}

#[test]
fn a_reopened_repository_keeps_appending_and_moving_refs() {
    let shared = Shared::new();
    let mut written = shared.open().unwrap();
    let ids = build_history(&mut written, 7);
    let mut reopened = shared.open().unwrap();
    let tip = *ids.last().unwrap();
    let change = upsert(&mut reopened, "after.txt", b"after reopening");
    let info = reopened
        .create_changeset(CreateChangeset::new(vec![tip], vec![change], "t", "after"))
        .unwrap();
    assert_eq!(
        reopened.generation(info.id).unwrap(),
        reopened.generation(tip).unwrap() + 1
    );
    assert_eq!(info.lsn, ids.len() as u64 + 1);
    let main = reopened
        .update_ref("main", UpdateRef::new(Some(tip), info.id))
        .unwrap();
    assert_eq!(main.version, 2);
    // And a third open sees all of it.
    let again = shared.open().unwrap();
    assert_eq!(again.get_ref("main").unwrap(), main);
    assert_eq!(again.log_len(), ids.len() + 1);
}

/// Everything a metadata store replays, in order.
fn replayed(metadata: &impl MetadataStore) -> Vec<Replayed> {
    let mut items = Vec::new();
    metadata
        .replay(&mut |item| {
            items.push(item);
            Ok(())
        })
        .unwrap();
    items
}

/// A metadata store that replays whatever it was given, however wrong.
#[derive(Debug)]
struct Scripted(Vec<Replayed>);

impl MetadataStore for Scripted {
    fn replay(&self, each: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
        for item in &self.0 {
            each(item.clone())?;
        }
        Ok(())
    }

    fn append(&self, _: &LogRecord) -> Result<()> {
        unreachable!("a scripted store is only replayed")
    }

    fn swap_ref(&self, _: &str, _: Option<ObjectId>, _: ObjectId) -> Result<RefValue> {
        unreachable!("a scripted store is only replayed")
    }
}

/// A small valid history, as the stores hold it.
fn valid_store() -> (Arc<MemoryObjectStore>, Vec<Replayed>) {
    let shared = Shared::new();
    let mut repo = shared.open().unwrap();
    let ids = build_history(&mut repo, 11);
    assert!(ids.len() > 5);
    (Arc::clone(&shared.objects), replayed(&*shared.metadata))
}

fn open_scripted(objects: Arc<MemoryObjectStore>, items: Vec<Replayed>) -> Result<Repository> {
    Repository::open(Box::new(objects), Box::new(Scripted(items)), FixedClock(0))
}

fn corrupt_reason(result: Result<Repository>) -> String {
    match result.unwrap_err() {
        Error::CorruptStore { reason } => reason,
        other => panic!("expected a corrupt store, got {other:?}"),
    }
}

#[test]
fn a_valid_script_opens() {
    let (objects, items) = valid_store();
    assert!(open_scripted(objects, items).is_ok());
}

#[test]
fn a_missing_root_tree_fails_the_open() {
    let (_, items) = valid_store();
    let reason = corrupt_reason(open_scripted(Arc::new(MemoryObjectStore::new()), items));
    assert!(reason.starts_with("log record 1: root tree "), "{reason}");
    assert!(
        reason.ends_with("is missing from the object store"),
        "{reason}"
    );
}

#[test]
fn a_gap_or_a_repeat_in_the_log_fails_the_open() {
    let (objects, items) = valid_store();
    let mut gap = items.clone();
    gap.remove(1);
    let reason = corrupt_reason(open_scripted(Arc::clone(&objects), gap));
    assert!(
        reason.starts_with("log record 3 follows record 1"),
        "{reason}"
    );

    let mut repeat = items;
    repeat.insert(1, repeat[0].clone());
    let reason = corrupt_reason(open_scripted(objects, repeat));
    assert!(
        reason.starts_with("log record 1 follows record 1"),
        "{reason}"
    );
}

#[test]
fn a_changeset_that_does_not_hash_to_its_id_fails_the_open() {
    let (objects, mut items) = valid_store();
    let Replayed::Record(record) = &mut items[0] else {
        panic!("the log replays first");
    };
    let expected = record.info.id;
    record.changeset.author.push_str(" (edited)");
    let error = open_scripted(objects, items).unwrap_err();
    assert!(
        matches!(error, Error::CorruptObject { expected: e, .. } if e == expected),
        "{error:?}"
    );
}

#[test]
fn a_parent_that_is_not_earlier_in_the_log_fails_the_open() {
    let (objects, items) = valid_store();
    // The first record whose changeset has a parent, renumbered to come first.
    let Some(Replayed::Record(orphan)) = items
        .iter()
        .find(|item| matches!(item, Replayed::Record(r) if !r.changeset.parents.is_empty()))
    else {
        panic!("the history has a changeset with a parent");
    };
    let mut renumbered = orphan.clone();
    renumbered.info = ChangesetInfo::new(renumbered.info.id, 1, renumbered.info.root_tree);
    let reason = corrupt_reason(open_scripted(objects, vec![Replayed::Record(renumbered)]));
    assert!(
        reason.contains("which is not earlier in the log"),
        "{reason}"
    );
}

#[test]
fn a_changeset_that_appears_twice_fails_the_open() {
    let (objects, items) = valid_store();
    let Replayed::Record(first) = &items[0] else {
        panic!("the log replays first");
    };
    let mut twice = items[..1].to_vec();
    let mut again = first.clone();
    again.info = ChangesetInfo::new(first.info.id, 2, first.info.root_tree);
    twice.push(Replayed::Record(again));
    let reason = corrupt_reason(open_scripted(objects, twice));
    assert!(
        reason.starts_with("log record 2 repeats changeset "),
        "{reason}"
    );
}

#[test]
fn a_ref_to_an_unknown_changeset_fails_the_open() {
    let (objects, mut items) = valid_store();
    let ghost = ObjectId::from_bytes([9; 32]);
    items.push(Replayed::Ref(RefValue::new("main", ghost, 1)));
    let reason = corrupt_reason(open_scripted(objects, items));
    assert!(reason.contains("which is not in the log"), "{reason}");
}

#[test]
fn a_store_that_fails_while_replaying_fails_the_open() {
    #[derive(Debug)]
    struct Broken;
    impl MetadataStore for Broken {
        fn replay(&self, _: &mut dyn FnMut(Replayed) -> Result<()>) -> Result<()> {
            Err(Error::Storage {
                operation: "replay",
                message: "unreadable".to_owned(),
            })
        }
        fn append(&self, _: &LogRecord) -> Result<()> {
            Ok(())
        }
        fn swap_ref(&self, _: &str, _: Option<ObjectId>, _: ObjectId) -> Result<RefValue> {
            Err(Error::NoSuchRef(String::new()))
        }
    }
    let result = Repository::open(
        Box::new(MemoryObjectStore::new()),
        Box::new(Broken),
        FixedClock(0),
    );
    assert!(matches!(
        result,
        Err(Error::Storage {
            operation: "replay",
            ..
        })
    ));
}

#[test]
fn writes_reach_the_stores_in_the_order_the_spec_gives() {
    let shared = Shared::new();
    let faults = Faults::never();
    let mut repo = shared.faulty(&faults);
    let blob = repo.put_blob(b"a").unwrap();
    assert_eq!(faults.trace(), ["put_all"]);
    let change = Change::Upsert {
        path: path("a.txt"),
        kind: EntryKind::File,
        blob,
    };
    let info = repo
        .create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
        .unwrap();
    // The trees are durable before the record that names them.
    assert_eq!(faults.trace(), ["put_all", "put_all", "append"]);
    repo.update_ref("main", UpdateRef::new(None, info.id))
        .unwrap();
    assert_eq!(faults.trace(), ["put_all", "put_all", "append", "swap_ref"]);
    // A resubmission and a lost swap touch nothing durable.
    let change = Change::Upsert {
        path: path("a.txt"),
        kind: EntryKind::File,
        blob,
    };
    repo.create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
        .unwrap_err();
    repo.update_ref("main", UpdateRef::new(None, info.id))
        .unwrap_err();
    assert_eq!(faults.operations(), 4);
}

#[test]
fn a_storage_failure_makes_the_repository_read_only() {
    let shared = Shared::new();
    // Operations: put_blob is 1, the changeset's trees 2, its record 3.
    let faults = Faults::at(3, FaultMode::BeforeWrite);
    let mut repo = shared.faulty(&faults);
    let blob = repo.put_blob(b"kept").unwrap();
    let change = Change::Upsert {
        path: path("a.txt"),
        kind: EntryKind::File,
        blob,
    };
    let error = repo
        .create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
        .unwrap_err();
    assert_eq!(
        error,
        Error::Storage {
            operation: "append",
            message: "injected fault".to_owned(),
        }
    );
    // Every later write is refused, and says why.
    let read_only = |error: Error| match error {
        Error::Storage {
            operation: "write",
            message,
        } => {
            assert!(message.contains("read-only"), "{message}");
            assert!(message.contains("append: injected fault"), "{message}");
        }
        other => panic!("expected a read-only error, got {other:?}"),
    };
    read_only(repo.put_blob(b"more").unwrap_err());
    read_only(repo.put_blob_verified(blob, b"kept").unwrap_err());
    let change = upsert(&mut Repository::default(), "b.txt", b"b");
    read_only(
        repo.create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
            .unwrap_err(),
    );
    read_only(
        repo.update_ref("main", UpdateRef::new(None, blob))
            .unwrap_err(),
    );
    // Reads still answer.
    assert_eq!(&*repo.object(blob).unwrap(), b"kept");
    assert_eq!(repo.log_len(), 0);
    assert!(matches!(repo.get_ref("main"), Err(Error::NoSuchRef(_))));
    // Reopening over the stores is a fresh repository that writes again.
    let mut again = shared.open().unwrap();
    assert!(again.put_blob(b"after").is_ok());
}

#[test]
fn errors_that_are_not_storage_failures_do_not_stop_writes() {
    let mut repo = Repository::default();
    let wrong = ObjectId::from_bytes([0; 32]);
    assert!(matches!(
        repo.put_blob_verified(wrong, b"bytes"),
        Err(Error::CorruptObject { .. })
    ));
    let first = upsert(&mut repo, "a.txt", b"a");
    let root = commit(&mut repo, &[], vec![first]).unwrap();
    repo.update_ref("main", UpdateRef::new(None, root.id))
        .unwrap();
    assert!(matches!(
        repo.update_ref("main", UpdateRef::new(None, root.id)),
        Err(Error::RefConflict { .. })
    ));
    // Still writable.
    assert!(repo.put_blob(b"still works").is_ok());
}

#[test]
fn a_failed_record_is_wholly_absent_or_wholly_present_after_a_restart() {
    for (mode, present) in [(FaultMode::BeforeWrite, 0), (FaultMode::AfterWrite, 1)] {
        let shared = Shared::new();
        let faults = Faults::at(2, mode);
        let mut repo = shared.faulty(&faults);
        let blob = repo.put_blob(b"x").unwrap();
        let change = Change::Upsert {
            path: path("a.txt"),
            kind: EntryKind::File,
            blob,
        };
        // Operation 2 stores the trees; operation 3 would append the record.
        repo.create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
            .unwrap_err();
        // The trees were stored or not, but no record names them.
        assert_eq!(shared.open().unwrap().log_len(), 0, "{mode:?}");
        // A fault at the append itself:
        let shared = Shared::new();
        let faults = Faults::at(3, mode);
        let mut repo = shared.faulty(&faults);
        let blob = repo.put_blob(b"x").unwrap();
        let change = Change::Upsert {
            path: path("a.txt"),
            kind: EntryKind::File,
            blob,
        };
        repo.create_changeset(CreateChangeset::new(vec![], vec![change], "t", "m"))
            .unwrap_err();
        assert_eq!(repo.log_len(), 0, "memory is updated only after the append");
        assert_eq!(shared.open().unwrap().log_len(), present, "{mode:?}");
    }
}

/// What a workload was told succeeded.
#[derive(Debug, Default)]
struct Acknowledged {
    changesets: Vec<ObjectId>,
    main: Option<RefValue>,
}

/// Uploads, commits, moves a ref, branches, rebases, and moves the ref again,
/// stopping at the first error.
fn workload(repo: &mut Repository, acked: &mut Acknowledged) -> Result<()> {
    let one = repo.put_blob(b"one")?;
    let two = repo.put_blob(b"two")?;
    let file = |name: &str, blob| Change::Upsert {
        path: path(name),
        kind: EntryKind::File,
        blob,
    };
    let root = repo
        .create_changeset(CreateChangeset::new(
            vec![],
            vec![file("a.txt", one)],
            "t",
            "root",
        ))?
        .id;
    acked.changesets.push(root);
    acked.main = Some(repo.update_ref("main", UpdateRef::new(None, root))?);
    let left = repo
        .create_changeset(CreateChangeset::new(
            vec![root],
            vec![file("b/left.txt", two)],
            "t",
            "left",
        ))?
        .id;
    acked.changesets.push(left);
    let right = repo
        .create_changeset(CreateChangeset::new(
            vec![root],
            vec![file("c/right.txt", one)],
            "t",
            "right",
        ))?
        .id;
    acked.changesets.push(right);
    acked.main = Some(repo.update_ref("main", UpdateRef::new(Some(root), left))?);
    let rebased = repo.rebase(right, left)?;
    if rebased.created {
        acked.changesets.push(rebased.id);
    }
    acked.main = Some(repo.update_ref("main", UpdateRef::new(Some(left), rebased.id))?);
    Ok(())
}

#[test]
fn a_failure_at_every_durable_step_leaves_a_store_that_reopens_consistently() {
    let counting = Faults::never();
    let mut full = Acknowledged::default();
    workload(&mut Shared::new().faulty(&counting), &mut full).unwrap();
    let total = counting.operations();
    assert!(total >= 10, "{total}");

    for n in 1..=total {
        for mode in [FaultMode::BeforeWrite, FaultMode::AfterWrite] {
            let shared = Shared::new();
            let mut acked = Acknowledged::default();
            let mut repo = shared.faulty(&Faults::at(n, mode));
            workload(&mut repo, &mut acked).unwrap_err();
            drop(repo);

            let context = format!("failing operation {n} of {total}, {mode:?}");
            let reopened = shared
                .open()
                .unwrap_or_else(|error| panic!("{context}: {error}"));
            // Everything acknowledged is there, and at most one more
            // changeset: the one whose answer was lost.
            let held = reopened.log_len();
            assert!(
                held >= acked.changesets.len() && held <= acked.changesets.len() + 1,
                "{context}: {held} changesets for {} acknowledged",
                acked.changesets.len()
            );
            for id in &acked.changesets {
                assert!(
                    reopened.changeset(*id).is_ok(),
                    "{context}: {id} is missing"
                );
            }
            if let Some(main) = &acked.main {
                let now = reopened.get_ref("main").unwrap();
                assert!(
                    now.version >= main.version,
                    "{context}: main went backwards"
                );
            }
        }
    }
}

// Landing is one durable step.

use crate::RebasePlan;
use crate::rebase::Attempt;

/// A root, a first sibling on `main`, and a second sibling still to land.
struct Siblings {
    left: ObjectId,
    right: ObjectId,
}

fn siblings(repo: &mut Repository) -> Siblings {
    let a = upsert(repo, "a.txt", b"a");
    let root = commit(repo, &[], vec![a]).unwrap();
    let b = upsert(repo, "b.txt", b"b");
    let left = commit(repo, &[root], vec![b]).unwrap();
    let c = upsert(repo, "c.txt", b"c");
    let right = commit(repo, &[root], vec![c]).unwrap();
    repo.update_ref("main", UpdateRef::new(None, left.id))
        .unwrap();
    Siblings {
        left: left.id,
        right: right.id,
    }
}

#[test]
fn a_landing_appends_and_moves_the_ref_in_one_durable_step() {
    let shared = Shared::new();
    let faults = Faults::never();
    let mut repo = shared.faulty(&faults);
    let Siblings { left, right } = siblings(&mut repo);

    // A rebased landing: the trees, then the record and the ref together.
    let before = faults.trace().len();
    let plan = repo.plan_rebase(right, left).unwrap();
    let Attempt::Won {
        landed,
        ref_version,
    } = repo.commit_if_tip("main", left, plan).unwrap()
    else {
        panic!("the landing lost");
    };
    assert_eq!(&faults.trace()[before..], ["put_all", "append_and_swap"]);
    assert_eq!(ref_version, 2);
    assert_eq!(repo.get_ref("main").unwrap().target, landed);
    assert_eq!(repo.changeset(landed).unwrap().changeset.parents, [left]);

    // A landing of a changeset already in the log only moves the ref.
    let before = faults.trace().len();
    let Attempt::Won { ref_version, .. } = repo
        .commit_if_tip("main", landed, RebasePlan::Unchanged(landed))
        .unwrap_or_else(|error| panic!("{error}"))
    else {
        panic!("the landing lost");
    };
    assert_eq!(&faults.trace()[before..], ["swap_ref"]);
    assert_eq!(ref_version, 3);
}

#[test]
fn a_landing_that_finds_its_changeset_already_in_the_log_adopts_it() {
    // Under a fixed clock the same rebase builds the same changeset.
    let shared = Shared::new();
    let faults = Faults::never();
    let mut repo = shared.faulty(&faults);
    let Siblings { left, right } = siblings(&mut repo);
    let rebased = repo.rebase(right, left).unwrap().id;
    let len = repo.log_len();

    let before = faults.trace().len();
    let plan = repo.plan_rebase(right, left).unwrap();
    let Attempt::Won { landed, .. } = repo.commit_if_tip("main", left, plan).unwrap() else {
        panic!("the landing lost");
    };
    assert_eq!(landed, rebased);
    assert_eq!(repo.log_len(), len, "nothing was appended twice");
    assert_eq!(&faults.trace()[before..], ["swap_ref"]);
}

#[test]
fn a_failed_landing_leaves_nothing_or_everything_and_never_a_record_without_its_ref() {
    for (mode, landed) in [
        (FaultMode::BeforeWrite, false),
        (FaultMode::AfterWrite, true),
    ] {
        // Find which durable operation is the landing's.
        let counting = Faults::never();
        let shared = Shared::new();
        let mut repo = shared.faulty(&counting);
        let Siblings { left, right } = siblings(&mut repo);
        let before = counting.operations();
        let plan = repo.plan_rebase(right, left).unwrap();
        repo.commit_if_tip("main", left, plan).unwrap();
        let landing = before + 2;
        assert_eq!(counting.trace()[landing - 1], "append_and_swap");

        let shared = Shared::new();
        let mut repo = shared.faulty(&Faults::at(landing, mode));
        let Siblings { left, right } = siblings(&mut repo);
        let held = repo.log_len();
        let plan = repo.plan_rebase(right, left).unwrap();
        let error = repo.commit_if_tip("main", left, plan).unwrap_err();
        assert!(matches!(
            error,
            Error::Storage {
                operation: "append_and_swap",
                ..
            }
        ));
        // Memory is untouched either way: it is updated only after the step.
        assert_eq!(repo.log_len(), held, "{mode:?}");
        assert_eq!(repo.get_ref("main").unwrap().target, left, "{mode:?}");
        drop(repo);

        // After a restart the record and the ref are both there or both not.
        let reopened = shared.open().unwrap();
        let main = reopened.get_ref("main").unwrap();
        assert_eq!(reopened.log_len(), held + usize::from(landed), "{mode:?}");
        assert_eq!(main.target != left, landed, "{mode:?}");
        assert_eq!(main.version, if landed { 2 } else { 1 }, "{mode:?}");
    }
}

// Groups.

#[test]
fn a_group_flushes_objects_before_metadata_and_returns_what_the_work_did() {
    let shared = Shared::new();
    let faults = Faults::never();
    let mut repo = shared.faulty(&faults);
    let before = faults.trace().len();
    let made = repo
        .group(|repo| {
            let a = repo.put_blob(b"a").unwrap();
            let b = repo.put_blob(b"b").unwrap();
            (a, b)
        })
        .unwrap();
    assert_ne!(made.0, made.1);
    assert_eq!(
        &faults.trace()[before..],
        [
            "begin_group",
            "metadata_begin_group",
            "put_all",
            "put_all",
            "end_group",
            "metadata_end_group"
        ]
    );
    assert!(repo.contains_object(made.0).unwrap());
}

#[test]
fn a_group_that_cannot_flush_is_an_error_and_stops_writes() {
    // Which operation of a one-write group fails, and what must not happen after.
    let cases = [
        (1, FaultMode::BeforeWrite, "begin_group", false),
        (2, FaultMode::BeforeWrite, "metadata_begin_group", false),
        (4, FaultMode::BeforeWrite, "end_group", false),
        (4, FaultMode::AfterWrite, "end_group", false),
        (5, FaultMode::BeforeWrite, "metadata_end_group", true),
    ];
    for (position, mode, operation, metadata_flushed_or_attempted) in cases {
        let shared = Shared::new();
        let faults = Faults::at(position, mode);
        let mut repo = shared.faulty(&faults);
        let error = repo.group(|repo| repo.put_blob(b"x")).unwrap_err();
        assert!(
            matches!(&error, Error::Storage { operation: got, .. } if *got == operation),
            "{operation}: {error:?}"
        );
        // Every later write is refused, naming the failure.
        let refused = repo.put_blob(b"y").unwrap_err();
        assert!(
            refused.to_string().contains("read-only"),
            "{operation}: {refused}"
        );
        let attempted = faults.trace().contains(&"metadata_end_group");
        assert_eq!(attempted, metadata_flushed_or_attempted, "{operation}");
    }
}

#[test]
fn a_group_on_a_failed_repository_is_refused_without_touching_the_stores() {
    let shared = Shared::new();
    let faults = Faults::at(1, FaultMode::BeforeWrite);
    let mut repo = shared.faulty(&faults);
    repo.put_blob(b"x").unwrap_err();
    let before = faults.trace().len();
    let error = repo.group(|_| ()).unwrap_err();
    assert!(error.to_string().contains("read-only"), "{error}");
    assert_eq!(faults.trace().len(), before);
}

#[test]
fn a_group_whose_work_panics_is_abandoned_and_the_repository_stays_writable() {
    let shared = Shared::new();
    let faults = Faults::never();
    let mut repo = shared.faulty(&faults);
    let ids = build_history(&mut repo, 1);
    let before = faults.trace().len();
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        repo.group(|repo| {
            repo.put_blob(b"inside").unwrap();
            panic!("a write that panics");
        })
    }));
    assert!(panicked.is_err(), "the panic reaches the caller");
    // The metadata is undone first: it is what names the objects.
    assert_eq!(
        &faults.trace()[before..],
        [
            "begin_group",
            "metadata_begin_group",
            "put_all",
            "metadata_abort_group",
            "abort_group"
        ]
    );
    repo.put_blob(b"after").unwrap();
    repo.group(|repo| repo.put_blob(b"grouped"))
        .unwrap()
        .unwrap();
    // What the repository holds in memory is what the stores hold.
    assert_equivalent(&repo, &shared.open().unwrap(), &ids);
}

#[test]
fn a_group_that_cannot_be_abandoned_stops_writes() {
    for (position, operation) in [(3, "metadata_abort_group"), (4, "abort_group")] {
        let shared = Shared::new();
        let faults = Faults::at(position, FaultMode::BeforeWrite);
        let mut repo = shared.faulty(&faults);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            repo.group(|_| panic!("a write that panics"))
        }));
        assert!(panicked.is_err(), "{operation}");
        let refused = repo.put_blob(b"y").unwrap_err().to_string();
        assert!(refused.contains("read-only"), "{operation}: {refused}");
        assert!(refused.contains(operation), "{operation}: {refused}");
    }
}

// Fetching objects.

#[test]
fn a_fetch_answers_in_request_order() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let a = repo.put_blob(b"a").unwrap();
    let b = repo.put_blob(b"bb").unwrap();
    let frames = repo.fetch_frames(&[b, a]).unwrap();
    assert_eq!(
        crate::decode_frames(&frames).unwrap(),
        [(b, &b"bb"[..]), (a, &b"a"[..])]
    );
    assert_eq!(repo.fetch_frames(&[]).unwrap(), Vec::<u8>::new());
    let missing = object_id(ObjectKind::Blob, b"never stored");
    assert!(matches!(
        repo.fetch_frames(&[a, missing]),
        Err(Error::NotFound(id)) if id == missing
    ));
}

#[test]
fn a_fetch_is_refused_past_its_object_or_byte_limit() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let small = repo.put_blob(&[1; 10]).unwrap();
    let other = repo.put_blob(&[2; 10]).unwrap();
    let large = repo.put_blob(&[3; 100]).unwrap();
    let refused = |result: Result<Vec<u8>>, limit: u64| {
        assert!(
            matches!(result, Err(Error::LimitExceeded { limit: got }) if got == limit),
            "expected a limit of {limit}"
        );
    };
    // Too many ids.
    refused(repo.fetch_frames_within(&[small, other, small], 2, 1000), 2);
    // Too many bytes: each frame is 40 bytes of header and 10 of payload.
    refused(repo.fetch_frames_within(&[small, other], 10, 60), 60);
    assert_eq!(
        repo.fetch_frames_within(&[small, other], 10, 100)
            .unwrap()
            .len(),
        100
    );
    // An id named again counts again: repeating one is no way past the limit.
    refused(repo.fetch_frames_within(&[small; 5], 10, 200), 200);
    // One object is always answered, however large: there is no smaller
    // request to split it into.
    assert_eq!(
        repo.fetch_frames_within(&[large], 10, 60).unwrap().len(),
        140
    );
    // The real limits apply to the public call.
    refused(
        repo.fetch_frames(&vec![small; MAX_FETCH_OBJECTS + 1]),
        MAX_FETCH_OBJECTS as u64,
    );
}
