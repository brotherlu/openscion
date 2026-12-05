//! Unit tests for the data directory: its layout and what it refuses, the
//! exclusive hold, a repository that answers the same after a restart, and a
//! crash at every durable step of a workload on the real stores.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, RwLock};

use graftwood_core::testing::{
    FaultMode, Faults, FaultyMetadataStore, FaultyObjectStore, assert_equivalent, build_history,
};
use graftwood_core::{
    Change, CreateChangeset, EntryKind, Error, FixedClock, LandRequest, MetadataStore, ObjectId,
    Replayed, RepoPath, Repository, UpdateRef, land,
};

use super::{DataDir, open_repository};
use crate::test_support::{Scratch, assert_no_dangling};

fn reopen(path: &Path) -> Repository {
    DataDir::open(path)
        .unwrap()
        .repository(FixedClock(0))
        .unwrap()
}

/// Opens the directory as a repository, and also returns the id of every
/// changeset its log holds, read from the store itself, so a check can cover
/// the ones nothing acknowledged.
fn reopen_with_every_id(path: &Path) -> (Repository, Vec<ObjectId>) {
    let (objects, metadata) = DataDir::open(path).unwrap().into_parts();
    let (objects, metadata) = (Arc::new(objects), Arc::new(metadata));
    let mut ids = Vec::new();
    metadata
        .replay(&mut |item| {
            if let Replayed::Record(record) = item {
                ids.push(record.info.id);
            }
            Ok(())
        })
        .unwrap();
    let repo = Repository::open(Box::new(objects), Box::new(metadata), FixedClock(0)).unwrap();
    (repo, ids)
}

#[test]
fn a_new_directory_gets_its_layout() {
    let scratch = Scratch::new("layout");
    let root = scratch.path().join("data");
    let dir = DataDir::open(&root).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("FORMAT")).unwrap(),
        "graftwood-store 2\n"
    );
    assert!(root.join("segments").is_dir());
    assert!(
        !root.join("objects").exists(),
        "a new directory has no object files"
    );
    assert!(root.join("metadata.sqlite3").is_file());
    assert!(!root.join("FORMAT.tmp").exists());
    drop(dir);
    // And an empty directory that already exists is initialized in place.
    let empty = scratch.path().join("empty");
    fs::create_dir(&empty).unwrap();
    DataDir::open(&empty).unwrap();
    assert!(empty.join("FORMAT").is_file());
}

fn refusal(result: graftwood_core::Result<DataDir>) -> String {
    match result.unwrap_err() {
        Error::Storage { operation, message } => {
            assert_eq!(operation, "open");
            message
        }
        other => panic!("expected a storage error, got {other:?}"),
    }
}

#[test]
fn a_directory_that_is_not_ours_is_refused_and_left_alone() {
    let scratch = Scratch::new("refused");
    let foreign = scratch.path().join("foreign");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("notes.txt"), b"mine").unwrap();
    let message = refusal(DataDir::open(&foreign));
    assert!(
        message.contains("it is not empty and has no FORMAT file"),
        "{message}"
    );
    assert!(
        !foreign.join("FORMAT").exists(),
        "a foreign directory was claimed"
    );
    assert!(!foreign.join("objects").exists());
    assert_eq!(fs::read(foreign.join("notes.txt")).unwrap(), b"mine");

    let future = scratch.path().join("future");
    fs::create_dir(&future).unwrap();
    fs::write(future.join("FORMAT"), "graftwood-store 3\n").unwrap();
    let message = refusal(DataDir::open(&future));
    assert!(message.contains("\"graftwood-store 3\""), "{message}");
    assert!(!future.join("objects").exists());
    assert!(!future.join("segments").exists());

    // The marker must match exactly, not approximately.
    fs::write(future.join("FORMAT"), "graftwood-store 1").unwrap();
    assert!(refusal(DataDir::open(&future)).contains("this build reads"));
}

#[test]
fn a_path_that_cannot_be_a_directory_is_a_storage_error() {
    let scratch = Scratch::new("not-a-dir");
    let file = scratch.path().join("file");
    fs::write(&file, b"x").unwrap();
    let message = refusal(DataDir::open(&file));
    assert!(message.contains(&file.display().to_string()), "{message}");
    // A FORMAT that is a directory cannot be read as one.
    let odd = scratch.path().join("odd");
    fs::create_dir_all(odd.join("FORMAT")).unwrap();
    let message = refusal(DataDir::open(&odd));
    assert!(message.contains("FORMAT"), "{message}");
}

#[test]
fn a_marker_half_written_by_a_crash_does_not_wedge_the_directory() {
    let scratch = Scratch::new("half-marker");
    let root = scratch.path().join("data");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("FORMAT.tmp"), "graftw").unwrap();
    DataDir::open(&root).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("FORMAT")).unwrap(),
        "graftwood-store 2\n"
    );
    assert!(!root.join("FORMAT.tmp").exists());
}

#[test]
fn a_second_open_fails_without_disturbing_the_first() {
    let scratch = Scratch::new("exclusive");
    let root = scratch.path().join("data");
    // The object file layout is the one with temporary files to protect.
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("FORMAT"), "graftwood-store 1\n").unwrap();
    let first = DataDir::open(&root).unwrap();
    // A write in flight in the first process.
    let in_flight = root.join("objects/tmp/in-flight");
    fs::write(&in_flight, b"half a write").unwrap();

    let message = refusal(DataDir::open(&root));
    assert!(message.contains("locked"), "{message}");
    assert_eq!(
        fs::read(&in_flight).unwrap(),
        b"half a write",
        "a refused open must not clean up another process's temporary files"
    );
    drop(first);
    DataDir::open(&root).unwrap();
    assert!(
        !in_flight.exists(),
        "the next owner clears what a crash left"
    );
}

#[test]
fn open_repository_opens_a_directory_on_the_system_clock() {
    let scratch = Scratch::new("convenience");
    let root = scratch.path().join("data");
    {
        let mut repo = open_repository(&root).unwrap();
        assert_eq!(repo.log_len(), 0);
        repo.put_blob(b"kept").unwrap();
    }
    let repo = open_repository(&root).unwrap();
    assert_eq!(repo.log_len(), 0);
}

#[test]
fn a_repository_reopened_from_disk_answers_like_an_in_memory_one() {
    for seed in [1, 2, 3] {
        let scratch = Scratch::new("equivalence");
        let root = scratch.path().join("data");
        let mut written = reopen(&root);
        let ids = build_history(&mut written, seed);
        drop(written);

        let reopened = reopen(&root);
        let mut twin = Repository::with_clock(FixedClock(0));
        assert_eq!(build_history(&mut twin, seed), ids);
        assert_equivalent(&twin, &reopened, &ids);
        assert_no_dangling(&reopened, &ids);
    }
}

#[test]
fn a_reopened_repository_keeps_working_on_disk() {
    let scratch = Scratch::new("continue");
    let root = scratch.path().join("data");
    let mut first = reopen(&root);
    let ids = build_history(&mut first, 9);
    drop(first);

    let mut second = reopen(&root);
    let blob = second.put_blob(b"after the restart").unwrap();
    let tip = *ids.last().unwrap();
    let info = second
        .create_changeset(CreateChangeset::new(
            vec![tip],
            vec![Change::Upsert {
                path: RepoPath::new("after.txt").unwrap(),
                kind: EntryKind::File,
                blob,
            }],
            "t",
            "after",
        ))
        .unwrap();
    second
        .update_ref("main", UpdateRef::new(Some(tip), info.id))
        .unwrap();
    drop(second);

    let third = reopen(&root);
    assert_eq!(third.get_ref("main").unwrap().target, info.id);
    assert_eq!(third.log_len(), ids.len() + 1);
    assert_eq!(&*third.object(blob).unwrap(), b"after the restart");
}

/// What a workload was told succeeded.
#[derive(Debug, Default)]
struct Acknowledged {
    changesets: Vec<ObjectId>,
    main_version: u64,
    /// The changeset that is landed last, which a crash may interrupt.
    last_landed: Option<ObjectId>,
}

/// Uploads, commits, moves a ref, and lands three sibling changesets, one of
/// them from the tip and two that lose and are rebased, stopping at the first
/// error.
fn workload(shared: &RwLock<Repository>, acked: &mut Acknowledged) -> graftwood_core::Result<()> {
    let file = |name: &str, blob| Change::Upsert {
        path: RepoPath::new(name).unwrap(),
        kind: EntryKind::File,
        blob,
    };
    let (root, left, right, other) = {
        let mut repo = shared.write().unwrap();
        let one = repo.put_blob(b"one")?;
        let two = repo.put_blob(b"two")?;
        let three = repo.put_blob(b"three")?;
        let root = repo
            .create_changeset(CreateChangeset::new(
                vec![],
                vec![file("a.txt", one)],
                "t",
                "root",
            ))?
            .id;
        acked.changesets.push(root);
        acked.main_version = repo.update_ref("main", UpdateRef::new(None, root))?.version;
        let mut sibling = |name: &str, blob, message: &str| -> graftwood_core::Result<ObjectId> {
            let id = repo
                .create_changeset(CreateChangeset::new(
                    vec![root],
                    vec![file(name, blob)],
                    "t",
                    message,
                ))?
                .id;
            acked.changesets.push(id);
            Ok(id)
        };
        let left = sibling("b/left.txt", two, "left")?;
        let right = sibling("c/right.txt", three, "right")?;
        let other = sibling("d/other.txt", one, "other")?;
        (root, left, right, other)
    };
    let _ = root;
    for id in [left, right, other] {
        acked.last_landed = Some(id);
        let landed = land(shared, &LandRequest::new(id, "main"))?;
        if landed.landed != id {
            acked.changesets.push(landed.landed);
        }
        acked.main_version = landed.ref_version;
    }
    Ok(())
}

fn faulty(root: &Path, faults: &Faults) -> RwLock<Repository> {
    let (objects, metadata) = DataDir::open(root).unwrap().into_parts();
    RwLock::new(
        Repository::open(
            Box::new(FaultyObjectStore::new(objects, faults.clone())),
            Box::new(FaultyMetadataStore::new(metadata, faults.clone())),
            FixedClock(0),
        )
        .unwrap(),
    )
}

#[test]
fn a_failure_at_every_durable_step_leaves_a_directory_that_reopens_consistently() {
    let counting = Faults::never();
    let total = {
        let scratch = Scratch::new("crash-count");
        let shared = faulty(&scratch.path().join("data"), &counting);
        workload(&shared, &mut Acknowledged::default()).unwrap();
        counting.operations()
    };
    assert!(
        total >= 15,
        "the workload made only {total} durable operations"
    );

    for n in 1..=total {
        for mode in [FaultMode::BeforeWrite, FaultMode::AfterWrite] {
            let scratch = Scratch::new("crash");
            let root = scratch.path().join("data");
            let mut acked = Acknowledged::default();
            let shared = faulty(&root, &Faults::at(n, mode));
            workload(&shared, &mut acked).unwrap_err();
            // A crash: nothing is closed cleanly, every handle is dropped.
            drop(shared);

            let context = format!("failing operation {n} of {total}, {mode:?}");
            let (reopened, every_id) = reopen_with_every_id(&root);
            // Everything acknowledged is there, and at most one more changeset:
            // the one whose answer was lost, or a land's unreferenced copy.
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
            if acked.main_version > 0 {
                let main = reopened.get_ref("main").unwrap();
                assert!(
                    main.version >= acked.main_version,
                    "{context}: main went backwards"
                );
            }
            // No dangling references: every tree and blob a record needs.
            assert_eq!(every_id.len(), held, "{context}");
            assert_no_dangling(&reopened, &every_id);
        }
    }
}

#[test]
fn an_interrupted_land_leaves_nothing_or_all_of_itself() {
    // Find the last land's single durable step in a clean run: a land that
    // rebases appends its changeset and moves the ref in one transaction.
    let counting = Faults::never();
    {
        let scratch = Scratch::new("land-count");
        let shared = faulty(&scratch.path().join("data"), &counting);
        workload(&shared, &mut Acknowledged::default()).unwrap();
    }
    let trace = counting.trace();
    let landing = trace
        .iter()
        .rposition(|op| *op == "append_and_swap")
        .unwrap()
        + 1;
    assert_eq!(trace[landing - 2], "put_all", "its trees come first");

    for (mode, completed) in [
        (FaultMode::BeforeWrite, false),
        (FaultMode::AfterWrite, true),
    ] {
        let scratch = Scratch::new("land-interrupted");
        let root = scratch.path().join("data");
        let mut acked = Acknowledged::default();
        let shared = faulty(&root, &Faults::at(landing, mode));
        workload(&shared, &mut acked).unwrap_err();
        drop(shared);

        let loser = acked.last_landed.unwrap();
        let reopened = RwLock::new(reopen(&root));
        let (held, tip) = {
            let repo = reopened.read().unwrap();
            (repo.log_len(), repo.get_ref("main").unwrap())
        };
        // The record and the ref moved together or not at all: there is never
        // a changeset in the log that no ref reaches.
        assert_eq!(
            held,
            acked.changesets.len() + usize::from(completed),
            "{mode:?}"
        );
        assert_eq!(
            tip.version,
            acked.main_version + u64::from(completed),
            "{mode:?}"
        );

        // Landing it again either does the whole job, or finds it done.
        let landed = land(&reopened, &LandRequest::new(loser, "main")).unwrap();
        let repo = reopened.read().unwrap();
        assert_eq!(landed.moved, !completed, "{mode:?}");
        if completed {
            assert_eq!(repo.log_len(), held, "nothing was appended twice");
            assert_eq!(landed.landed, tip.target, "the tip already held it");
        } else {
            assert_eq!(repo.log_len(), held + 1);
            assert!(repo.is_ancestor(tip.target, landed.landed).unwrap());
        }
    }
}

#[test]
fn a_directory_in_the_object_file_layout_is_still_opened_that_way() {
    let scratch = Scratch::new("legacy-layout");
    let root = scratch.path().join("data");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("FORMAT"), "graftwood-store 1\n").unwrap();
    let mut repo = DataDir::open(&root)
        .unwrap()
        .repository(FixedClock(0))
        .unwrap();
    let stored = repo.put_blob(b"legacy").unwrap();
    drop(repo);
    assert!(root.join("objects/tmp").is_dir());
    assert!(!root.join("segments").exists());
    let reopened = reopen(&root);
    assert_eq!(&*reopened.object(stored).unwrap(), b"legacy");
}

#[test]
fn a_group_whose_work_panics_is_rolled_back_and_the_repository_stays_writable() {
    // A panic inside a group used to leave SQLite's transaction open, so the
    // next group could not begin and the repository turned read-only.
    let scratch = Scratch::new("group-panic");
    let root = scratch.path().join("data");
    let mut repo = reopen(&root);
    let ids = build_history(&mut repo, 3);
    let main = repo.get_ref("main").unwrap();
    let tip = main.target;
    let file = |name: &str, blob| {
        vec![Change::Upsert {
            path: RepoPath::new(name).unwrap(),
            kind: EntryKind::File,
            blob,
        }]
    };
    let mut lost = None;
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        repo.group(|repo| {
            let blob = repo.put_blob(b"never acknowledged").unwrap();
            let info = repo
                .create_changeset(CreateChangeset::new(
                    vec![tip],
                    file("lost.txt", blob),
                    "t",
                    "lost",
                ))
                .unwrap();
            repo.update_ref("main", UpdateRef::new(Some(tip), info.id))
                .unwrap();
            lost = Some((blob, info.id));
            panic!("a write that panics");
        })
    }));
    assert!(panicked.is_err(), "the panic reaches the caller");
    let (lost_blob, lost_changeset) = lost.unwrap();
    // Memory is rolled back with the stores.
    assert_eq!(repo.get_ref("main").unwrap(), main);
    assert_eq!(repo.log_len(), ids.len());
    assert!(repo.changeset(lost_changeset).is_err());
    assert!(!repo.contains_object(lost_blob).unwrap());

    // And the next group, and a lone write, go through.
    let info = repo
        .group(|repo| {
            let blob = repo.put_blob(b"after the panic")?;
            let info = repo.create_changeset(CreateChangeset::new(
                vec![tip],
                file("after.txt", blob),
                "t",
                "after",
            ))?;
            repo.update_ref("main", UpdateRef::new(Some(tip), info.id))?;
            Ok::<_, Error>(info)
        })
        .unwrap()
        .unwrap();
    repo.put_blob(b"alone").unwrap();
    drop(repo);

    let reopened = reopen(&root);
    assert_eq!(reopened.get_ref("main").unwrap().target, info.id);
    assert_eq!(reopened.log_len(), ids.len() + 1);
    assert!(!reopened.contains_object(lost_blob).unwrap());
    assert_no_dangling(&reopened, &[info.id]);
}
