//! Unit tests for derived data: the store, the kind contract, generation
//! numbers, and first-parent skip lists.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_proto::{
    Change, Changeset, ChangesetInfo, ChangesetRecord, CreateChangeset, EntryKind, ObjectKind,
    RepoPath,
};

use std::cell::Cell;

use graftwood_proto::ObjectId;

use super::{
    DerivedKey, DerivedKind, DerivedStore, Generation, Parents, SkipList, Values,
    is_first_parent_ancestor,
};
use crate::{Error, FixedClock, Repository, Result, encode_changeset, object_id};

fn commit(repo: &mut Repository, parents: &[ChangesetInfo], name: &str) -> ChangesetInfo {
    let blob = repo.put_blob(name.as_bytes()).unwrap();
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
    const PARENTS: Parents = Parents::All;
    type Value = u64;

    fn derive(changeset: &Changeset, parents: &[&u64], _: &impl Values<u64>) -> Result<u64> {
        let step = if changeset.parents.len() > 1 { 2 } else { 1 };
        Ok(parents.iter().map(|value| **value).max().unwrap_or(0) + step)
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

/// A synthetic history, derived directly through the stores: changesets
/// carry no changes, so histories of thousands are cheap to build.
struct Dag {
    ids: Vec<ObjectId>,
    first_parents: Vec<Option<usize>>,
    generations: DerivedStore<Generation>,
    skips: DerivedStore<SkipList>,
}

impl Dag {
    fn new() -> Self {
        Self {
            ids: Vec::new(),
            first_parents: Vec::new(),
            generations: DerivedStore::new(),
            skips: DerivedStore::new(),
        }
    }

    /// Appends a changeset with these parents, by index, first parent first.
    fn append(&mut self, parents: &[usize]) -> usize {
        let index = self.ids.len();
        let changeset = Changeset::from_request(
            CreateChangeset::new(
                parents.iter().map(|&parent| self.ids[parent]).collect(),
                vec![],
                "test",
                index.to_string(),
            ),
            0,
        );
        let id = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
        let generation = self.generations.derive(&changeset).unwrap();
        let skip = self.skips.derive(&changeset).unwrap();
        self.generations.insert(id, generation);
        self.skips.insert(id, skip);
        self.ids.push(id);
        self.first_parents.push(parents.first().copied());
        index
    }

    /// A first-parent line of `length` changesets.
    fn line(length: usize) -> Self {
        let mut dag = Self::new();
        for index in 0..length {
            dag.append(&index.checked_sub(1).into_iter().collect::<Vec<_>>());
        }
        dag
    }

    /// A seeded random history: each changeset's first parent is any earlier
    /// one, and about a third are merges with a second earlier parent.
    fn random(length: usize, seed: u64) -> Self {
        let mut rng = SplitMix64(seed);
        let mut dag = Self::new();
        dag.append(&[]);
        for index in 1..length {
            let mut parents = vec![rng.below(index)];
            if rng.below(3) == 0 {
                let second = rng.below(index);
                if second != parents[0] {
                    parents.push(second);
                }
            }
            dag.append(&parents);
        }
        dag
    }

    /// The first-parent ancestor `distance` steps back, by brute force.
    fn walk(&self, mut index: usize, distance: usize) -> Option<usize> {
        for _ in 0..distance {
            index = self.first_parents[index]?;
        }
        Some(index)
    }

    /// Whether `ancestor` is on `descendant`'s first-parent line, by brute
    /// force.
    fn on_line(&self, ancestor: usize, descendant: usize) -> bool {
        let mut index = Some(descendant);
        while let Some(current) = index {
            if current == ancestor {
                return true;
            }
            index = self.first_parents[current];
        }
        false
    }

    /// The skip list a brute-force walk expects for `index`.
    fn expected_skip(&self, index: usize) -> Vec<ObjectId> {
        (0..64)
            .map_while(|level| self.walk(index, 1 << level))
            .map(|ancestor| self.ids[ancestor])
            .collect()
    }

    fn lift(&self, ancestor: usize, descendant: usize) -> bool {
        is_first_parent_ancestor(
            &self.generations,
            &self.skips,
            self.ids[ancestor],
            self.ids[descendant],
        )
        .unwrap()
    }
}

/// A tiny deterministic generator, so randomized tests need no dependency.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        let bound = u64::try_from(bound).expect("a test bound fits in u64");
        usize::try_from(self.next() % bound).expect("below a usize bound")
    }
}

/// Counts every value a derivation reads.
struct Counting<'a, V> {
    values: &'a dyn Values<V>,
    reads: Cell<usize>,
}

impl<V> Values<V> for Counting<'_, V> {
    fn value(&self, changeset: ObjectId) -> Option<&V> {
        self.reads.set(self.reads.get() + 1);
        self.values.value(changeset)
    }
}

/// How many skip lists appending one changeset to a line of `length` reads.
fn reads_to_extend(length: usize) -> usize {
    let dag = Dag::line(length);
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![dag.ids[length - 1]], vec![], "test", "next"),
        0,
    );
    let counting = Counting {
        values: &dag.skips,
        reads: Cell::new(0),
    };
    let parent = dag.skips.value(dag.ids[length - 1]).unwrap();
    SkipList::derive(&changeset, &[parent], &counting).unwrap();
    counting.reads.get()
}

#[test]
fn the_root_has_an_empty_skip_list() {
    let dag = Dag::line(1);
    assert_eq!(dag.skips.get(dag.ids[0]), Some(&vec![]));
}

#[test]
fn skip_lists_match_a_brute_force_walk_on_lines_up_to_200() {
    let dag = Dag::line(200);
    for index in 0..200 {
        assert_eq!(
            dag.skips.get(dag.ids[index]),
            Some(&dag.expected_skip(index)),
            "line position {index}"
        );
    }
}

#[test]
fn skip_lists_follow_first_parents_through_merges() {
    for seed in 0..20 {
        let dag = Dag::random(200, seed);
        for index in 0..200 {
            assert_eq!(
                dag.skips.get(dag.ids[index]),
                Some(&dag.expected_skip(index)),
                "seed {seed}, changeset {index}"
            );
        }
    }
}

#[test]
fn an_append_reads_one_skip_list_per_level() {
    // Extending a line of n changesets stores floor(log2 n) + 1 entries and
    // reads one list per entry: 4 at 10, 14 at 10,000.
    assert_eq!(reads_to_extend(10), 4);
    assert_eq!(reads_to_extend(10_000), 14);
}

#[test]
fn a_skip_list_needs_only_the_first_parent() {
    let dag = Dag::line(2);
    let elsewhere = object_id(ObjectKind::Changeset, b"not derived");
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![dag.ids[1], elsewhere], vec![], "test", "merge"),
        0,
    );
    assert_eq!(SkipList::PARENTS, Parents::First);
    assert_eq!(
        dag.skips.derive(&changeset),
        Ok(vec![dag.ids[1], dag.ids[0]])
    );
    assert_eq!(
        dag.generations.derive(&changeset),
        Err(Error::NotFound(elsewhere))
    );
}

#[test]
fn a_skip_list_needs_its_ancestors_lists() {
    let ghost = object_id(ObjectKind::Changeset, b"ghost");
    let parent = object_id(ObjectKind::Changeset, b"parent");
    let mut store = DerivedStore::<SkipList>::new();
    store.insert(parent, vec![ghost]);
    let changeset = Changeset::from_request(
        CreateChangeset::new(vec![parent], vec![], "test", "child"),
        0,
    );
    assert_eq!(store.derive(&changeset), Err(Error::NotFound(ghost)));
}

#[test]
fn the_lift_agrees_with_a_brute_force_walk() {
    for seed in 0..5 {
        let dag = Dag::random(120, seed);
        for descendant in 0..120 {
            for ancestor in 0..120 {
                assert_eq!(
                    dag.lift(ancestor, descendant),
                    dag.on_line(ancestor, descendant),
                    "seed {seed}, ancestor {ancestor}, descendant {descendant}"
                );
            }
        }
    }
}

#[test]
fn the_lift_reads_logarithmically_many_lists() {
    let dag = Dag::line(10_000);
    let counting = Counting {
        values: &dag.skips,
        reads: Cell::new(0),
    };
    let found =
        is_first_parent_ancestor(&dag.generations, &counting, dag.ids[1], dag.ids[9_999]).unwrap();
    assert!(found);
    assert!(
        counting.reads.get() <= 2 * 14,
        "{} reads",
        counting.reads.get()
    );
}

#[test]
fn the_lift_reports_unknown_changesets() {
    let dag = Dag::line(3);
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    let lift = |ancestor, descendant| {
        is_first_parent_ancestor(&dag.generations, &dag.skips, ancestor, descendant)
    };
    assert_eq!(lift(unknown, dag.ids[2]), Err(Error::NotFound(unknown)));
    assert_eq!(lift(dag.ids[0], unknown), Err(Error::NotFound(unknown)));
}

#[test]
fn a_repository_answers_first_parent_ancestry() {
    let (repo, infos) = history();
    let [root, a, b, c, m] = infos[..] else {
        panic!("history has five changesets")
    };
    let on_line = |ancestor: ChangesetInfo, descendant: ChangesetInfo| {
        repo.is_first_parent_ancestor(ancestor.id, descendant.id)
            .unwrap()
    };
    assert!(on_line(m, m));
    assert!(on_line(c, m));
    assert!(on_line(root, m));
    assert!(!on_line(b, m), "b is the merge's second parent");
    assert!(!on_line(a, m));
    assert!(on_line(a, b));
    assert!(!on_line(b, a));
}
