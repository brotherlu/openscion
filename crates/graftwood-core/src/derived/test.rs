//! Unit tests for derived data: the store, the kind contract, and generation
//! numbers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_proto::{
    Change, Changeset, ChangesetInfo, ChangesetRecord, CreateChangeset, EntryKind, ObjectKind,
    RepoPath,
};

use super::{DerivedKey, DerivedKind, DerivedStore, Generation};
use crate::{Error, FixedClock, Repository, object_id};

fn commit(repo: &mut Repository, parents: &[ChangesetInfo], name: &str) -> ChangesetInfo {
    let blob = repo.put_blob(name.as_bytes());
    repo.create_changeset(CreateChangeset::new(
        parents.iter().map(|info| info.id).collect(),
        vec![Change::Upsert {
            path: RepoPath::new(name).unwrap(),
            kind: EntryKind::File,
            blob,
        }],
        "test",
        name,
    ))
    .unwrap()
}

fn merge(repo: &mut Repository, parents: &[ChangesetInfo]) -> ChangesetInfo {
    repo.create_changeset(CreateChangeset::new(
        parents.iter().map(|info| info.id).collect(),
        vec![],
        "test",
        "merge",
    ))
    .unwrap()
}

/// A history with a merge whose second parent is the deeper one:
///
/// ```text
/// root ── a ── b ──┐
///    └──── c ──────┴── m   (parents: c, b)
/// ```
fn history() -> (Repository, Vec<ChangesetInfo>) {
    let mut repo = Repository::with_clock(FixedClock(1));
    let root = commit(&mut repo, &[], "root");
    let a = commit(&mut repo, &[root], "a");
    let b = commit(&mut repo, &[a], "b");
    let c = commit(&mut repo, &[root], "c");
    let m = merge(&mut repo, &[c, b]);
    (repo, vec![root, a, b, c, m])
}

/// Every changeset record, to show that deriving changes none of them.
fn records(repo: &Repository, infos: &[ChangesetInfo]) -> Vec<ChangesetRecord> {
    infos
        .iter()
        .map(|info| repo.changeset(info.id).unwrap())
        .collect()
}

/// Recomputes a kind over `infos`, which are in log order.
fn rebuild<K: DerivedKind>(repo: &Repository, infos: &[ChangesetInfo]) -> DerivedStore<K> {
    let mut store = DerivedStore::new();
    for info in infos {
        let changeset = repo.changeset(info.id).unwrap().changeset;
        let value = store.derive(&changeset).unwrap();
        store.insert(info.id, value);
    }
    store
}

/// Generation numbers again, under a bumped version with a different rule:
/// the number of changesets on the longest path back to the root, counting
/// merges twice. Only its version and its values differ from [`Generation`].
struct GenerationV2;

impl DerivedKind for GenerationV2 {
    const NAME: &'static str = Generation::NAME;
    const VERSION: u32 = Generation::VERSION + 1;
    type Value = u64;

    fn derive(changeset: &Changeset, parents: &[&u64]) -> u64 {
        let step = if changeset.parents.len() > 1 { 2 } else { 1 };
        parents.iter().map(|value| **value).max().unwrap_or(0) + step
    }
}

#[test]
fn the_root_has_generation_one() {
    let (repo, infos) = history();
    assert_eq!(repo.generation(infos[0].id).unwrap(), 1);
}

#[test]
fn generation_counts_up_a_first_parent_line() {
    let (repo, infos) = history();
    let [root, a, b, c, _] = infos[..] else {
        panic!("history has five changesets")
    };
    let generations = [root, a, b, c].map(|info| repo.generation(info.id).unwrap());
    assert_eq!(generations, [1, 2, 3, 2]);
}

#[test]
fn a_merge_takes_the_maximum_over_all_parents() {
    let (repo, infos) = history();
    // The first parent, c, has generation 2; the second, b, has 3.
    assert_eq!(repo.generation(infos[4].id).unwrap(), 4);
}

#[test]
fn recomputing_from_the_log_yields_identical_values() {
    let (repo, infos) = history();
    let rebuilt = rebuild::<Generation>(&repo, &infos);
    for info in &infos {
        assert_eq!(
            rebuilt.get(info.id).copied(),
            Some(repo.generation(info.id).unwrap()),
            "generation of lsn {}",
            info.lsn
        );
    }
}

#[test]
fn bumping_a_kinds_version_recomputes_without_touching_changesets() {
    let (repo, infos) = history();
    let before = records(&repo, &infos);

    let v1 = rebuild::<Generation>(&repo, &infos);
    let v2 = rebuild::<GenerationV2>(&repo, &infos);

    let merge = infos[4].id;
    assert_eq!(
        DerivedStore::<Generation>::key(merge),
        DerivedKey::new("generation", 1, merge)
    );
    assert_eq!(
        DerivedStore::<GenerationV2>::key(merge),
        DerivedKey::new("generation", 2, merge)
    );
    assert_eq!(v1.get(merge), Some(&4));
    assert_eq!(v2.get(merge), Some(&5));
    assert_eq!(records(&repo, &infos), before);
}

#[test]
fn a_value_needs_its_parents_values() {
    let parent = object_id(ObjectKind::Changeset, b"absent");
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![parent], vec![], "test", "orphan"),
        0,
    );
    let store = DerivedStore::<Generation>::new();
    assert_eq!(store.derive(&changeset), Err(Error::NotFound(parent)));
}

#[test]
fn an_unknown_changeset_has_no_generation() {
    let (repo, _) = history();
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(repo.generation(unknown), Err(Error::NotFound(unknown)));
}

#[test]
fn resubmitting_a_changeset_keeps_its_generation() {
    let (mut repo, infos) = history();
    let again = merge(&mut repo, &[infos[3], infos[2]]);
    assert_eq!(again, infos[4]);
    assert_eq!(repo.generation(again.id).unwrap(), 4);
}
