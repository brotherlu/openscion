//! Unit tests for the queries: ancestry and merge bases against brute force
//! on seeded random histories, snapshot reads with their paging, diffs
//! against brute force on random snapshots, and `Log` by range and by path.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use graftwood_proto::{
    Change, ChangesetInfo, CreateChangeset, DiffRequest, EntryKind, ListTreeRequest, ListedEntry,
    ObjectId, ObjectKind, RepoPath, StatEntry, TreeEntry, TreePage,
};

use super::{
    DIFF_MAX, History, LIST_TREE_DEFAULT, LIST_TREE_MAX, LOG_MAX, Snapshots, diff, is_ancestor,
    list_tree, log, log_path, merge_base, page_size, read_file, stat,
};
use crate::derived::PathHistory;
use crate::{Error, FixedClock, Repository, Result, object_id};

/// The fixed seed every randomized run derives its histories from.
const SEED: u64 = 0x6772_6166_7477_6f6f;

/// How many random histories one run checks.
const HISTORIES: u64 = 500;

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

fn commit(repo: &mut Repository, parents: &[ObjectId], name: &str) -> ChangesetInfo {
    let blob = repo.put_blob(name.as_bytes()).unwrap();
    let changes = vec![Change::Upsert {
        path: RepoPath::new(name).unwrap(),
        kind: EntryKind::File,
        blob,
    }];
    repo.create_changeset(CreateChangeset::new(
        parents.to_vec(),
        changes,
        "test",
        name,
    ))
    .unwrap()
}

/// A merge. The message keeps it distinct: an identical request would return
/// the existing changeset instead of appending a new one.
fn merge(repo: &mut Repository, parents: &[ObjectId], message: &str) -> ChangesetInfo {
    repo.create_changeset(CreateChangeset::new(
        parents.to_vec(),
        vec![],
        "test",
        message,
    ))
    .unwrap()
}

/// A random repository history and the brute-force answers for it.
struct Random {
    repo: Repository,
    /// Changeset ids in log order.
    ids: Vec<ObjectId>,
    /// Every changeset's ancestors, itself included, by log index.
    ancestors: Vec<BTreeSet<usize>>,
    /// The longest path back to the root, counted in changesets.
    generations: Vec<u64>,
}

impl Random {
    /// A history of 1 to 40 changesets: each one's first parent is any
    /// earlier changeset, and about a third are merges with a second.
    fn new(seed: u64) -> Self {
        let mut rng = SplitMix64(seed);
        let length = 1 + rng.below(40);
        let mut repo = Repository::with_clock(FixedClock(0));
        let mut ids = Vec::new();
        let mut parents_of: Vec<Vec<usize>> = Vec::new();
        for index in 0..length {
            let mut parents = Vec::new();
            if index > 0 {
                parents.push(rng.below(index));
                let second = rng.below(index);
                if rng.below(3) == 0 && second != parents[0] {
                    parents.push(second);
                }
            }
            let parent_ids: Vec<_> = parents.iter().map(|&parent| ids[parent]).collect();
            let info = if parents.len() > 1 {
                merge(&mut repo, &parent_ids, &format!("m{index}"))
            } else {
                commit(&mut repo, &parent_ids, &format!("f{index}"))
            };
            assert_eq!(
                usize::try_from(info.lsn).unwrap(),
                index + 1,
                "seed {seed:#x}: changeset {index} must be new, not a resubmission"
            );
            ids.push(info.id);
            parents_of.push(parents);
        }
        let mut ancestors: Vec<BTreeSet<usize>> = Vec::new();
        let mut generations = Vec::new();
        for (index, parents) in parents_of.iter().enumerate() {
            let mut set = BTreeSet::from([index]);
            for &parent in parents {
                set.extend(&ancestors[parent]);
            }
            ancestors.push(set);
            generations.push(1 + parents.iter().map(|&p| generations[p]).max().unwrap_or(0));
        }
        Self {
            repo,
            ids,
            ancestors,
            generations,
        }
    }

    /// The brute-force merge base: of every common ancestor, the highest
    /// generation, then the lowest log position.
    fn expected_merge_base(&self, a: usize, b: usize) -> ObjectId {
        let best = self.ancestors[a]
            .intersection(&self.ancestors[b])
            .max_by_key(|&&index| (self.generations[index], std::cmp::Reverse(index)))
            .expect("one repository shares its root");
        self.ids[*best]
    }
}

/// A [`History`] that counts the changesets a query reads.
struct Counting<'a> {
    inner: &'a Repository,
    reads: Cell<usize>,
}

impl History for Counting<'_> {
    fn parents(&self, changeset: ObjectId) -> Result<&[ObjectId]> {
        self.reads.set(self.reads.get() + 1);
        History::parents(self.inner, changeset)
    }

    fn generation(&self, changeset: ObjectId) -> Result<u64> {
        History::generation(self.inner, changeset)
    }

    fn lsn(&self, changeset: ObjectId) -> Result<u64> {
        History::lsn(self.inner, changeset)
    }

    fn is_first_parent_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        History::is_first_parent_ancestor(self.inner, ancestor, descendant)
    }

    fn changes(&self, changeset: ObjectId) -> Result<&[Change]> {
        self.reads.set(self.reads.get() + 1);
        History::changes(self.inner, changeset)
    }
}

/// A history no repository can hold: two roots, so two changesets with no
/// common ancestor.
struct TwoRoots {
    roots: [ObjectId; 2],
}

impl TwoRoots {
    fn new() -> Self {
        Self {
            roots: [
                object_id(ObjectKind::Changeset, b"left"),
                object_id(ObjectKind::Changeset, b"right"),
            ],
        }
    }

    fn position(&self, changeset: ObjectId) -> Result<u64> {
        let index = self
            .roots
            .iter()
            .position(|&root| root == changeset)
            .ok_or(Error::NotFound(changeset))?;
        Ok(u64::try_from(index).unwrap() + 1)
    }
}

impl History for TwoRoots {
    fn parents(&self, changeset: ObjectId) -> Result<&[ObjectId]> {
        self.position(changeset).map(|_| &[][..])
    }

    fn generation(&self, changeset: ObjectId) -> Result<u64> {
        self.position(changeset).map(|_| 1)
    }

    fn lsn(&self, changeset: ObjectId) -> Result<u64> {
        self.position(changeset)
    }

    fn is_first_parent_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        self.position(ancestor)?;
        self.position(descendant)?;
        Ok(ancestor == descendant)
    }

    fn changes(&self, changeset: ObjectId) -> Result<&[Change]> {
        self.position(changeset).map(|_| &[][..])
    }
}

#[test]
fn is_ancestor_agrees_with_brute_force_on_random_histories() {
    for offset in 0..HISTORIES {
        let seed = SEED.wrapping_add(offset);
        let history = Random::new(seed);
        let count = history.ids.len();
        for descendant in 0..count {
            for ancestor in 0..count {
                assert_eq!(
                    is_ancestor(
                        &history.repo,
                        history.ids[ancestor],
                        history.ids[descendant]
                    )
                    .unwrap(),
                    history.ancestors[descendant].contains(&ancestor),
                    "seed {seed:#x}: is {ancestor} an ancestor of {descendant}?"
                );
            }
        }
    }
}

#[test]
fn merge_base_agrees_with_brute_force_on_random_histories() {
    for offset in 0..HISTORIES {
        let seed = SEED.wrapping_add(offset);
        let history = Random::new(seed);
        let count = history.ids.len();
        for a in 0..count {
            for b in 0..count {
                assert_eq!(
                    merge_base(&history.repo, history.ids[a], history.ids[b]).unwrap(),
                    Some(history.expected_merge_base(a, b)),
                    "seed {seed:#x}: merge base of {a} and {b}"
                );
            }
        }
    }
}

#[test]
fn a_changeset_is_its_own_ancestor_and_merge_base() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "root").id;
    assert!(is_ancestor(&repo, root, root).unwrap());
    assert_eq!(merge_base(&repo, root, root).unwrap(), Some(root));
}

#[test]
fn is_ancestor_follows_a_merges_second_parent() {
    // root ── a ── m   (m's parents: a, side)
    //    └── side ─┘
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "root").id;
    let a = commit(&mut repo, &[root], "a").id;
    let side = commit(&mut repo, &[root], "side").id;
    let m = merge(&mut repo, &[a, side], "m").id;
    assert!(!repo.is_first_parent_ancestor(side, m).unwrap());
    assert!(is_ancestor(&repo, side, m).unwrap());
    assert!(!is_ancestor(&repo, m, side).unwrap());
    assert!(!is_ancestor(&repo, a, side).unwrap());
}

#[test]
fn a_criss_cross_merge_picks_the_lowest_log_position() {
    // x and y are both best common ancestors of m1 and m2, with equal
    // generations; x was appended first.
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "root").id;
    let x = commit(&mut repo, &[root], "x").id;
    let y = commit(&mut repo, &[root], "y").id;
    let m1 = merge(&mut repo, &[x, y], "m1").id;
    let m2 = merge(&mut repo, &[y, x], "m2").id;
    assert_eq!(merge_base(&repo, m1, m2).unwrap(), Some(x));
    assert_eq!(merge_base(&repo, m2, m1).unwrap(), Some(x));
}

#[test]
fn merge_base_never_reads_below_the_merge_base() {
    // A thousand changesets of shared history, then two short branches.
    let mut repo = Repository::with_clock(FixedClock(0));
    let mut tip = commit(&mut repo, &[], "root").id;
    for index in 0..1_000 {
        tip = commit(&mut repo, &[tip], &format!("shared{index}")).id;
    }
    let base = tip;
    let mut left = base;
    let mut right = base;
    for index in 0..3 {
        left = commit(&mut repo, &[left], &format!("left{index}")).id;
        right = commit(&mut repo, &[right], &format!("right{index}")).id;
    }
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    assert_eq!(merge_base(&counting, left, right).unwrap(), Some(base));
    // Three changesets on each branch; the base itself is never expanded.
    assert_eq!(counting.reads.get(), 6);
}

#[test]
fn is_ancestor_prunes_below_the_ancestors_generation() {
    // A long shared history under a merge: asking about a recent changeset
    // reads only what lies above it.
    let mut repo = Repository::with_clock(FixedClock(0));
    let mut tip = commit(&mut repo, &[], "root").id;
    for index in 0..1_000 {
        tip = commit(&mut repo, &[tip], &format!("shared{index}")).id;
    }
    let side = commit(&mut repo, &[tip], "side").id;
    let main = commit(&mut repo, &[tip], "main").id;
    let m = merge(&mut repo, &[main, side], "m").id;
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    assert!(is_ancestor(&counting, side, m).unwrap());
    assert!(counting.reads.get() <= 3, "{} reads", counting.reads.get());
}

#[test]
fn unrelated_roots_have_no_merge_base() {
    let history = TwoRoots::new();
    let [left, right] = history.roots;
    assert_eq!(merge_base(&history, left, right).unwrap(), None);
    assert!(!is_ancestor(&history, left, right).unwrap());
    let memo = PathHistory::new();
    let (ids, next) = log_path(&history, &memo, left, None, &path("a"), None).unwrap();
    assert_eq!((ids, next), (vec![], None));
}

#[test]
fn ancestry_reports_unknown_changesets() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "root").id;
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(
        is_ancestor(&repo, unknown, root),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        is_ancestor(&repo, root, unknown),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        merge_base(&repo, unknown, root),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        merge_base(&repo, root, unknown),
        Err(Error::NotFound(unknown))
    );
}

#[test]
fn a_repository_answers_ancestry() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "root").id;
    let left = commit(&mut repo, &[root], "left").id;
    let right = commit(&mut repo, &[root], "right").id;
    assert!(repo.is_ancestor(root, left).unwrap());
    assert!(!repo.is_ancestor(left, right).unwrap());
    assert_eq!(repo.merge_base(left, right).unwrap(), Some(root));
}

// Snapshot reads.

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

/// A snapshot with nesting, every entry kind, and a file and a directory
/// whose names sort on either side of `/` (`query.rs` before `query/`).
fn snapshot() -> (Repository, ObjectId) {
    let mut repo = Repository::with_clock(FixedClock(0));
    let files: [(&str, EntryKind, &[u8]); 7] = [
        ("README.md", EntryKind::File, b"readme"),
        ("bin/run", EntryKind::Executable, b"#!/bin/sh"),
        ("link", EntryKind::Symlink, b"src/lib.rs"),
        ("src/lib.rs", EntryKind::File, b"lib"),
        ("src/query-old/x.rs", EntryKind::File, b"old"),
        ("src/query.rs", EntryKind::File, b"query"),
        ("src/query/mod.rs", EntryKind::File, b"mod"),
    ];
    let changes = files
        .iter()
        .map(|&(at, kind, bytes)| Change::Upsert {
            path: path(at),
            kind,
            blob: repo.put_blob(bytes).unwrap(),
        })
        .collect();
    let root = repo
        .create_changeset(CreateChangeset::new(vec![], changes, "test", "snapshot"))
        .unwrap();
    (repo, root.id)
}

/// A [`Snapshots`] that counts the trees a query reads.
struct CountingTrees<'a> {
    inner: &'a Repository,
    reads: Cell<usize>,
}

impl<'a> CountingTrees<'a> {
    fn new(inner: &'a Repository) -> Self {
        Self {
            inner,
            reads: Cell::new(0),
        }
    }
}

impl Snapshots for CountingTrees<'_> {
    fn root_tree(&self, changeset: ObjectId) -> Result<ObjectId> {
        Snapshots::root_tree(self.inner, changeset)
    }

    fn tree(&self, id: ObjectId) -> Result<Vec<TreeEntry>> {
        self.reads.set(self.reads.get() + 1);
        Snapshots::tree(self.inner, id)
    }

    fn blob(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        Snapshots::blob(self.inner, id)
    }
}

fn listing(changeset: ObjectId, at: Option<&str>, recursive: bool) -> ListTreeRequest {
    let mut request = ListTreeRequest::new(changeset);
    request.path = at.map(path);
    request.recursive = recursive;
    request
}

fn paths(page: &TreePage) -> Vec<&str> {
    page.entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect()
}

/// Every entry of a listing, page by page, checking each page's size and
/// that every cursor moves forward, so a broken cursor fails instead of
/// looping forever.
fn all_pages(
    snapshots: &impl Snapshots,
    mut request: ListTreeRequest,
    limit: u32,
) -> Vec<ListedEntry> {
    request.limit = Some(limit);
    let mut entries = Vec::new();
    loop {
        let page = list_tree(snapshots, &request).unwrap();
        assert!(page.entries.len() <= limit as usize);
        entries.extend(page.entries);
        match page.next {
            Some(next) => {
                assert!(
                    request.after.as_ref().is_none_or(|after| next > *after),
                    "the cursor did not advance past {:?}",
                    request.after
                );
                request.after = Some(next);
            }
            None => return entries,
        }
    }
}

fn no_such_path(changeset: ObjectId, at: &str) -> Error {
    Error::NoSuchPath {
        changeset,
        path: path(at),
    }
}

#[test]
fn stat_resolves_nested_paths() {
    let (repo, changeset) = snapshot();
    let blob = object_id(ObjectKind::Blob, b"mod");
    assert_eq!(
        stat(&repo, changeset, &path("src/query/mod.rs")).unwrap(),
        StatEntry::new(EntryKind::File, blob)
    );
    assert_eq!(
        stat(&repo, changeset, &path("bin/run")).unwrap().kind,
        EntryKind::Executable
    );
    let src = stat(&repo, changeset, &path("src")).unwrap();
    assert_eq!(src.kind, EntryKind::Tree);
    assert_eq!(repo.tree(src.id).unwrap().len(), 4);
}

#[test]
fn stat_reads_one_tree_per_path_component() {
    let (repo, changeset) = snapshot();
    for (at, components) in [("README.md", 1), ("src/lib.rs", 2), ("src/query/mod.rs", 3)] {
        let counting = CountingTrees::new(&repo);
        stat(&counting, changeset, &path(at)).unwrap();
        assert_eq!(counting.reads.get(), components, "{at}");
    }
}

#[test]
fn missing_paths_are_not_found() {
    let (repo, changeset) = snapshot();
    for at in ["nope", "src/nope.rs", "src/query/deeper/nope.rs"] {
        assert_eq!(
            stat(&repo, changeset, &path(at)),
            Err(no_such_path(changeset, at))
        );
        assert_eq!(
            read_file(&repo, changeset, &path(at)),
            Err(no_such_path(changeset, at))
        );
    }
}

#[test]
fn a_file_where_a_directory_is_expected_is_not_found() {
    let (repo, changeset) = snapshot();
    let through_a_file = "README.md/inside";
    assert_eq!(
        stat(&repo, changeset, &path(through_a_file)),
        Err(no_such_path(changeset, through_a_file))
    );
    assert_eq!(
        list_tree(&repo, &listing(changeset, Some("README.md"), false)),
        Err(no_such_path(changeset, "README.md"))
    );
    assert_eq!(
        read_file(&repo, changeset, &path("src")),
        Err(no_such_path(changeset, "src"))
    );
}

#[test]
fn read_file_returns_the_blob() {
    let (repo, changeset) = snapshot();
    assert_eq!(
        &*read_file(&repo, changeset, &path("src/query.rs")).unwrap(),
        b"query"
    );
    assert_eq!(
        &*read_file(&repo, changeset, &path("link")).unwrap(),
        b"src/lib.rs",
        "a symlink reads as its target"
    );
}

#[test]
fn an_unknown_changeset_is_not_found() {
    let (repo, _) = snapshot();
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(
        stat(&repo, unknown, &path("README.md")),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        list_tree(&repo, &ListTreeRequest::new(unknown)),
        Err(Error::NotFound(unknown))
    );
}

#[test]
fn a_listing_holds_a_directorys_children_including_subdirectories() {
    let (repo, changeset) = snapshot();
    let root = list_tree(&repo, &ListTreeRequest::new(changeset)).unwrap();
    assert_eq!(paths(&root), ["README.md", "bin", "link", "src"]);
    assert_eq!(root.entries[1].kind, EntryKind::Tree);
    assert_eq!(root.next, None);

    let src = list_tree(&repo, &listing(changeset, Some("src"), false)).unwrap();
    assert_eq!(
        paths(&src),
        ["src/lib.rs", "src/query", "src/query-old", "src/query.rs"]
    );
}

#[test]
fn a_recursive_listing_holds_files_in_path_order() {
    let (repo, changeset) = snapshot();
    let all = list_tree(&repo, &listing(changeset, None, true)).unwrap();
    assert_eq!(
        paths(&all),
        [
            "README.md",
            "bin/run",
            "link",
            "src/lib.rs",
            "src/query-old/x.rs",
            "src/query.rs",
            "src/query/mod.rs",
        ]
    );
    assert!(
        all.entries
            .iter()
            .all(|entry| entry.kind != EntryKind::Tree)
    );

    let under = list_tree(&repo, &listing(changeset, Some("src/query"), true)).unwrap();
    assert_eq!(paths(&under), ["src/query/mod.rs"]);
}

#[test]
fn listings_resume_through_the_cursor() {
    let (repo, changeset) = snapshot();
    for recursive in [false, true] {
        let whole = list_tree(&repo, &listing(changeset, None, recursive)).unwrap();
        for limit in 1..=8 {
            assert_eq!(
                all_pages(&repo, listing(changeset, None, recursive), limit),
                whole.entries,
                "recursive {recursive}, limit {limit}"
            );
        }
    }
    let mut first = listing(changeset, None, true);
    first.limit = Some(3);
    let page = list_tree(&repo, &first).unwrap();
    assert_eq!(paths(&page), ["README.md", "bin/run", "link"]);
    assert_eq!(page.next, Some(path("link")));
}

#[test]
fn recursive_listings_page_in_path_order_on_random_trees() {
    // Names that sort on either side of `/`, at up to three levels.
    const NAMES: [&str; 4] = ["a", "a-b", "a.b", "b"];
    for offset in 0..200 {
        let seed = SEED.wrapping_add(offset);
        let mut rng = SplitMix64(seed);
        let mut repo = Repository::with_clock(FixedClock(0));
        let blob = repo.put_blob(b"x").unwrap();
        let mut files = BTreeSet::new();
        for _ in 0..=rng.below(12) {
            let depth = 1 + rng.below(3);
            let at: Vec<_> = (0..depth).map(|_| NAMES[rng.below(NAMES.len())]).collect();
            files.insert(at.join("/"));
        }
        // A file cannot also be a directory: keep the shorter path only.
        let files: Vec<String> = files
            .iter()
            .filter(|at| {
                !files
                    .iter()
                    .any(|other| at.starts_with(&format!("{other}/")))
            })
            .cloned()
            .collect();
        let changes = files
            .iter()
            .map(|at| Change::Upsert {
                path: path(at),
                kind: EntryKind::File,
                blob,
            })
            .collect();
        let changeset = repo
            .create_changeset(CreateChangeset::new(vec![], changes, "test", "random"))
            .unwrap()
            .id;
        // `files` came out of a BTreeSet, so it is already in byte order.
        for limit in [1, 2, 5, 1_000] {
            let listed: Vec<String> = all_pages(&repo, listing(changeset, None, true), limit)
                .into_iter()
                .map(|entry| entry.path.as_str().to_owned())
                .collect();
            assert_eq!(listed, files, "seed {seed:#x}, limit {limit}");
        }
    }
}

#[test]
fn a_page_reads_only_the_trees_it_lists() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let blob = repo.put_blob(b"x").unwrap();
    let changes = (0..50)
        .map(|index| Change::Upsert {
            path: path(&format!("d{index:02}/f")),
            kind: EntryKind::File,
            blob,
        })
        .collect();
    let changeset = repo
        .create_changeset(CreateChangeset::new(vec![], changes, "test", "wide"))
        .unwrap()
        .id;

    let counting = CountingTrees::new(&repo);
    let mut request = listing(changeset, None, true);
    request.limit = Some(2);
    let page = list_tree(&counting, &request).unwrap();
    assert_eq!(paths(&page), ["d00/f", "d01/f"]);
    // The root, the two listed directories, and one more to learn that a
    // next page exists.
    assert_eq!(counting.reads.get(), 4);

    let counting = CountingTrees::new(&repo);
    request.after = Some(path("d10/f"));
    let page = list_tree(&counting, &request).unwrap();
    assert_eq!(paths(&page), ["d11/f", "d12/f"]);
    // The root and d10 to find the cursor, then d11, d12, and d13; d00 to d09
    // are skipped unread.
    assert_eq!(counting.reads.get(), 5);
}

#[test]
fn page_sizes_must_be_positive_and_at_most_the_maximum() {
    assert_eq!(page_size(None, LIST_TREE_DEFAULT, LIST_TREE_MAX), Ok(1_000));
    assert_eq!(
        page_size(Some(LIST_TREE_MAX), LIST_TREE_DEFAULT, LIST_TREE_MAX),
        Ok(10_000)
    );
    for limit in [0, LIST_TREE_MAX + 1] {
        assert_eq!(
            page_size(Some(limit), LIST_TREE_DEFAULT, LIST_TREE_MAX),
            Err(Error::LimitExceeded { limit: 10_000 }),
            "limit {limit}"
        );
    }
    let (repo, changeset) = snapshot();
    let mut request = ListTreeRequest::new(changeset);
    request.limit = Some(0);
    assert_eq!(
        list_tree(&repo, &request),
        Err(Error::LimitExceeded { limit: 10_000 })
    );
}

#[test]
fn a_repository_reads_snapshots() {
    let (repo, changeset) = snapshot();
    assert_eq!(
        repo.stat(changeset, &path("src/lib.rs")).unwrap().kind,
        EntryKind::File
    );
    assert_eq!(
        &*repo.read_file(changeset, &path("README.md")).unwrap(),
        b"readme"
    );
    let page = repo
        .list_tree(&listing(changeset, Some("bin"), false))
        .unwrap();
    assert_eq!(paths(&page), ["bin/run"]);
}

// Diff.

/// A snapshot as a test sees it: every file's path, kind, and contents.
type Files = BTreeMap<String, (EntryKind, &'static [u8])>;

/// The changes that turn `from` into `to`, by brute force over whole
/// snapshots: path order, a delete for each vanished path, an upsert for
/// each new or different one.
fn brute_diff(from: &Files, to: &Files) -> Vec<Change> {
    let paths: BTreeSet<&String> = from.keys().chain(to.keys()).collect();
    paths
        .into_iter()
        .filter_map(|at| match (from.get(at), to.get(at)) {
            (Some(_), None) => Some(Change::Delete { path: path(at) }),
            (old, Some(&(kind, bytes))) if old != Some(&(kind, bytes)) => Some(Change::Upsert {
                path: path(at),
                kind,
                blob: object_id(ObjectKind::Blob, bytes),
            }),
            _ => None,
        })
        .collect()
}

/// Appends a changeset that turns `parent`'s snapshot, `from`, into `to`.
fn commit_files(
    repo: &mut Repository,
    parent: Option<ObjectId>,
    from: &Files,
    to: &Files,
) -> ObjectId {
    for &(_, bytes) in to.values() {
        repo.put_blob(bytes).unwrap();
    }
    let changes = brute_diff(from, to);
    let message = format!("{} files", to.len());
    repo.create_changeset(CreateChangeset::new(
        parent.into_iter().collect(),
        changes,
        "test",
        message,
    ))
    .unwrap()
    .id
}

fn files(entries: &[(&str, EntryKind, &'static [u8])]) -> Files {
    entries
        .iter()
        .map(|&(at, kind, bytes)| (at.to_owned(), (kind, bytes)))
        .collect()
}

/// A random snapshot over names that sort on either side of `/`, at up to
/// three levels, with two kinds and two contents.
fn random_files(rng: &mut SplitMix64) -> Files {
    const NAMES: [&str; 4] = ["a", "a-b", "a.b", "b"];
    let mut chosen = BTreeMap::new();
    for _ in 0..=rng.below(10) {
        let depth = 1 + rng.below(3);
        let at: Vec<_> = (0..depth).map(|_| NAMES[rng.below(NAMES.len())]).collect();
        let kind = [EntryKind::File, EntryKind::Executable][rng.below(2)];
        let bytes: &'static [u8] = [b"x".as_slice(), b"y".as_slice()][rng.below(2)];
        chosen.insert(at.join("/"), (kind, bytes));
    }
    // A file cannot also be a directory: keep the shorter path only.
    let paths: Vec<String> = chosen.keys().cloned().collect();
    chosen.retain(|at, _| {
        !paths
            .iter()
            .any(|other| at.starts_with(&format!("{other}/")))
    });
    chosen
}

fn diff_request(from: ObjectId, to: ObjectId) -> DiffRequest {
    DiffRequest::new(from, to)
}

/// Every change of a diff, page by page, checking that each cursor advances.
fn all_changes(snapshots: &impl Snapshots, mut request: DiffRequest, limit: u32) -> Vec<Change> {
    request.limit = Some(limit);
    let mut changes = Vec::new();
    loop {
        let page = diff(snapshots, &request).unwrap();
        assert!(page.changes.len() <= limit as usize);
        changes.extend(page.changes);
        match page.next {
            Some(next) => {
                assert!(
                    request.after.as_ref().is_none_or(|after| next > *after),
                    "the cursor did not advance past {:?}",
                    request.after
                );
                request.after = Some(next);
            }
            None => return changes,
        }
    }
}

/// Keeps the changes under any of `prefixes`, by whole components.
fn under(changes: &[Change], prefixes: &[&str]) -> Vec<Change> {
    changes
        .iter()
        .filter(|change| {
            let at = change.path().as_str();
            prefixes
                .iter()
                .any(|prefix| at == *prefix || at.starts_with(&format!("{prefix}/")))
        })
        .cloned()
        .collect()
}

#[test]
fn identical_snapshots_differ_by_nothing_and_read_no_trees() {
    let (repo, changeset) = snapshot();
    let counting = CountingTrees::new(&repo);
    let page = diff(&counting, &diff_request(changeset, changeset)).unwrap();
    assert_eq!(page.changes, []);
    assert_eq!(page.next, None);
    assert_eq!(counting.reads.get(), 0);
}

#[test]
fn one_change_in_a_large_tree_reads_only_the_trees_on_its_path() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let wide: Files = (0..20)
        .flat_map(|dir| (0..20).map(move |file| format!("d{dir:02}/f{file:02}")))
        .map(|at| (at, (EntryKind::File, b"x".as_slice())))
        .collect();
    let before = commit_files(&mut repo, None, &Files::new(), &wide);
    let mut changed = wide.clone();
    changed.insert("d07/f03".to_owned(), (EntryKind::File, b"y"));
    let after = commit_files(&mut repo, Some(before), &wide, &changed);

    let counting = CountingTrees::new(&repo);
    let page = diff(&counting, &diff_request(before, after)).unwrap();
    assert_eq!(page.changes, brute_diff(&wide, &changed));
    assert_eq!(page.changes.len(), 1);
    // Both root trees and both versions of d07; the other 19 directories
    // keep their ids and are never read.
    assert_eq!(counting.reads.get(), 4);
}

#[test]
fn a_file_can_become_a_directory_and_back() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let as_file = files(&[
        ("foo", EntryKind::File, b"x"),
        ("foo.rs", EntryKind::File, b"x"),
    ]);
    let as_dir = files(&[
        ("foo.rs", EntryKind::File, b"x"),
        ("foo/a", EntryKind::File, b"x"),
        ("foo/b/c", EntryKind::File, b"y"),
    ]);
    let file = commit_files(&mut repo, None, &Files::new(), &as_file);
    let dir = commit_files(&mut repo, Some(file), &as_file, &as_dir);

    let forward = diff(&repo, &diff_request(file, dir)).unwrap().changes;
    assert_eq!(
        forward,
        [
            Change::Delete { path: path("foo") },
            Change::Upsert {
                path: path("foo/a"),
                kind: EntryKind::File,
                blob: object_id(ObjectKind::Blob, b"x"),
            },
            Change::Upsert {
                path: path("foo/b/c"),
                kind: EntryKind::File,
                blob: object_id(ObjectKind::Blob, b"y"),
            },
        ]
    );
    let backward = diff(&repo, &diff_request(dir, file)).unwrap().changes;
    assert_eq!(backward, brute_diff(&as_dir, &as_file));
    assert_eq!(backward.len(), 3, "one upsert, two deletes");
}

#[test]
fn a_change_of_kind_alone_is_an_upsert() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let plain = files(&[("run", EntryKind::File, b"x")]);
    let executable = files(&[("run", EntryKind::Executable, b"x")]);
    let before = commit_files(&mut repo, None, &Files::new(), &plain);
    let after = commit_files(&mut repo, Some(before), &plain, &executable);
    assert_eq!(
        diff(&repo, &diff_request(before, after)).unwrap().changes,
        [Change::Upsert {
            path: path("run"),
            kind: EntryKind::Executable,
            blob: object_id(ObjectKind::Blob, b"x"),
        }]
    );
}

#[test]
fn prefixes_match_whole_components() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let before = files(&[
        ("src", EntryKind::File, b"x"),
        ("src2/a", EntryKind::File, b"x"),
        ("docs/a", EntryKind::File, b"x"),
    ]);
    let after = files(&[
        ("src/a", EntryKind::File, b"y"),
        ("src/b/c", EntryKind::File, b"y"),
        ("src2/a", EntryKind::File, b"y"),
        ("docs/a", EntryKind::File, b"y"),
    ]);
    let from = commit_files(&mut repo, None, &Files::new(), &before);
    let to = commit_files(&mut repo, Some(from), &before, &after);
    let everything = brute_diff(&before, &after);
    for prefixes in [
        vec!["src"],
        vec!["src/b"],
        vec!["src/b/c"],
        vec!["src2", "docs"],
        vec!["nope"],
    ] {
        let mut request = diff_request(from, to);
        request.paths = prefixes.iter().map(|prefix| path(prefix)).collect();
        assert_eq!(
            diff(&repo, &request).unwrap().changes,
            under(&everything, &prefixes),
            "prefixes {prefixes:?}"
        );
    }
}

#[test]
fn diffs_agree_with_brute_force_and_reproduce_the_target_on_random_histories() {
    for offset in 0..100 {
        let seed = SEED.wrapping_add(offset);
        let mut rng = SplitMix64(seed);
        let mut repo = Repository::with_clock(FixedClock(0));
        let mut snapshots: Vec<(ObjectId, Files)> = Vec::new();
        for _ in 0..6 {
            let next = random_files(&mut rng);
            let (parent, previous) = match snapshots.last() {
                Some((_, files)) if *files == next => continue,
                Some((id, files)) => (Some(*id), files.clone()),
                None => (None, Files::new()),
            };
            let id = commit_files(&mut repo, parent, &previous, &next);
            snapshots.push((id, next));
        }
        for (from, from_files) in &snapshots {
            for (to, to_files) in &snapshots {
                let expected = brute_diff(from_files, to_files);
                let page = diff(&repo, &diff_request(*from, *to)).unwrap();
                assert_eq!(page.changes, expected, "seed {seed:#x}");
                for limit in [1, 3] {
                    assert_eq!(
                        all_changes(&repo, diff_request(*from, *to), limit),
                        expected,
                        "seed {seed:#x}, limit {limit}"
                    );
                }
                let mut request = diff_request(*from, *to);
                request.paths = vec![path("a"), path("a.b/b")];
                assert_eq!(
                    diff(&repo, &request).unwrap().changes,
                    under(&expected, &["a", "a.b/b"]),
                    "seed {seed:#x}, filtered"
                );
                if from != to && !expected.is_empty() {
                    let applied = repo
                        .create_changeset(CreateChangeset::new(
                            vec![*from],
                            expected,
                            "test",
                            format!("apply {seed:#x}"),
                        ))
                        .unwrap();
                    assert_eq!(
                        applied.root_tree,
                        Snapshots::root_tree(&repo, *to).unwrap(),
                        "seed {seed:#x}: the diff reproduces the target"
                    );
                }
            }
        }
    }
}

#[test]
fn a_diff_page_must_be_positive_and_at_most_the_maximum() {
    let (repo, changeset) = snapshot();
    for limit in [0, DIFF_MAX + 1] {
        let mut request = diff_request(changeset, changeset);
        request.limit = Some(limit);
        assert_eq!(
            diff(&repo, &request),
            Err(Error::LimitExceeded { limit: 100_000 }),
            "limit {limit}"
        );
    }
}

#[test]
fn a_diff_of_an_unknown_changeset_is_not_found() {
    let (repo, changeset) = snapshot();
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(
        diff(&repo, &diff_request(unknown, changeset)),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        diff(&repo, &diff_request(changeset, unknown)),
        Err(Error::NotFound(unknown))
    );
}

#[test]
fn a_repository_diffs_snapshots() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let before = files(&[("a", EntryKind::File, b"x")]);
    let after = files(&[("b", EntryKind::File, b"x")]);
    let from = commit_files(&mut repo, None, &Files::new(), &before);
    let to = commit_files(&mut repo, Some(from), &before, &after);
    let page = repo.diff(&diff_request(from, to)).unwrap();
    assert_eq!(page.changes, brute_diff(&before, &after));
}

// Log, range form.

/// A first-parent line of `length` changesets, oldest first, with a side
/// branch merged into its tip:
///
/// ```text
/// line[0] ── line[1] ── … ── line[length-1] ── merge
///       └── side ────────────────────────────────┘
/// ```
///
/// The merge is the last element; `side` is its second parent.
fn line_with_merge(length: usize) -> (Repository, Vec<ObjectId>, ObjectId) {
    let mut repo = Repository::with_clock(FixedClock(7));
    let mut line = vec![commit(&mut repo, &[], "line0").id];
    for index in 1..length {
        let parent = line[index - 1];
        line.push(commit(&mut repo, &[parent], &format!("line{index}")).id);
    }
    let side = commit(&mut repo, &[line[0]], "side").id;
    let tip = *line.last().unwrap();
    line.push(merge(&mut repo, &[tip, side], "merge").id);
    (repo, line, side)
}

/// Every id of a range, page by page, checking each page's size and that
/// every cursor moves to an older changeset.
fn all_log(
    history: &impl History,
    from: ObjectId,
    until: Option<ObjectId>,
    limit: u32,
) -> Vec<ObjectId> {
    let mut ids = Vec::new();
    let mut from = from;
    loop {
        let (page, next) = log(history, from, until, Some(limit)).unwrap();
        assert!(page.len() <= limit as usize);
        ids.extend(page);
        match next {
            Some(next) => {
                assert!(
                    history.generation(next).unwrap() < history.generation(from).unwrap(),
                    "the cursor did not move to an older changeset"
                );
                from = next;
            }
            None => return ids,
        }
    }
}

#[test]
fn log_walks_the_first_parent_line_newest_first() {
    let (repo, line, side) = line_with_merge(5);
    let (ids, next) = log(&repo, line[5], None, None).unwrap();
    let newest_first: Vec<_> = line.iter().rev().copied().collect();
    assert_eq!(ids, newest_first);
    assert!(
        !ids.contains(&side),
        "a merge's second parent is not on the line"
    );
    assert_eq!(next, None);
}

#[test]
fn log_stops_before_until() {
    let (repo, line, _) = line_with_merge(5);
    let (ids, next) = log(&repo, line[5], Some(line[2]), None).unwrap();
    assert_eq!(ids, [line[5], line[4], line[3]]);
    assert_eq!(next, None);
    let (empty, next) = log(&repo, line[3], Some(line[3]), None).unwrap();
    assert_eq!(empty, []);
    assert_eq!(next, None);
}

#[test]
fn log_pages_resume_exactly_where_they_ended() {
    let (repo, line, _) = line_with_merge(9);
    let whole = log(&repo, line[9], None, None).unwrap().0;
    let ranged = log(&repo, line[9], Some(line[1]), None).unwrap().0;
    for limit in 1..=11 {
        assert_eq!(all_log(&repo, line[9], None, limit), whole, "limit {limit}");
        assert_eq!(
            all_log(&repo, line[9], Some(line[1]), limit),
            ranged,
            "until, limit {limit}"
        );
    }
    let (first, next) = log(&repo, line[9], None, Some(3)).unwrap();
    assert_eq!(first, [line[9], line[8], line[7]]);
    assert_eq!(
        next,
        Some(line[6]),
        "next is the first changeset not returned"
    );
}

#[test]
fn log_reads_only_the_page_it_returns() {
    let (repo, line, _) = line_with_merge(1_000);
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    let (ids, next) = log(&counting, line[1_000], Some(line[0]), Some(5)).unwrap();
    assert_eq!(ids.len(), 5);
    assert_eq!(next, Some(line[995]));
    // One parent read per changeset returned; the until check goes through
    // the skip list, not the walk.
    assert_eq!(counting.reads.get(), 5);
}

#[test]
fn until_off_the_first_parent_line_is_rejected() {
    let (repo, line, side) = line_with_merge(5);
    // On the merge's second-parent side: an ancestor, but not on the line.
    assert_eq!(
        log(&repo, line[5], Some(side), None),
        Err(Error::NotOnFirstParentLine { until: side })
    );
    // Newer than `from`.
    assert_eq!(
        log(&repo, line[2], Some(line[4]), None),
        Err(Error::NotOnFirstParentLine { until: line[4] })
    );
}

#[test]
fn a_log_page_must_be_positive_and_at_most_the_maximum() {
    let (repo, line, _) = line_with_merge(2);
    for limit in [0, LOG_MAX + 1] {
        assert_eq!(
            log(&repo, line[2], None, Some(limit)),
            Err(Error::LimitExceeded { limit: 10_000 }),
            "limit {limit}"
        );
    }
    assert!(log(&repo, line[2], None, Some(LOG_MAX)).is_ok());
}

#[test]
fn a_log_of_an_unknown_changeset_is_not_found() {
    let (repo, line, _) = line_with_merge(2);
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(
        log(&repo, unknown, None, None),
        Err(Error::NotFound(unknown))
    );
    assert_eq!(
        log(&repo, line[2], Some(unknown), None),
        Err(Error::NotFound(unknown))
    );
}

#[test]
fn a_repository_logs_changeset_summaries() {
    let (repo, line, _) = line_with_merge(2);
    let page = repo.log(line[2], Some(line[0]), None).unwrap();
    let summaries: Vec<_> = page
        .changesets
        .iter()
        .map(|summary| {
            (
                summary.id,
                summary.lsn,
                summary.generation,
                summary.author.as_str(),
                summary.message.as_str(),
                summary.created_at,
            )
        })
        .collect();
    // The merge was appended after `side`, so it is fourth in the log.
    assert_eq!(
        summaries,
        [
            (line[2], 4, 3, "test", "merge", 7),
            (line[1], 2, 2, "test", "line1", 7),
        ]
    );
    assert_eq!(page.next, None);
    let paged = repo.log(line[2], None, Some(1)).unwrap();
    assert_eq!(paged.next, Some(line[1]));
}

// Log with a path.

/// Every id of a path's history, page by page, checking each page's size and
/// that every cursor moves to an older changeset. Pages may be empty.
fn all_log_path(
    history: &impl History,
    memo: &PathHistory,
    from: ObjectId,
    until: Option<ObjectId>,
    at: &RepoPath,
    limit: u32,
) -> Vec<ObjectId> {
    let mut ids = Vec::new();
    let mut from = from;
    loop {
        let (page, next) = log_path(history, memo, from, until, at, Some(limit)).unwrap();
        assert!(page.len() <= limit as usize);
        ids.extend(page);
        match next {
            Some(next) => {
                assert!(
                    history.generation(next).unwrap() < history.generation(from).unwrap(),
                    "the cursor did not move to an older changeset"
                );
                from = next;
            }
            None => return ids,
        }
    }
}

/// Whether a changeset's changes touch `at` or anything beneath it.
fn touches(changes: &[Change], at: &str) -> bool {
    changes.iter().any(|change| {
        let target = change.path().as_str();
        target == at || target.starts_with(&format!("{at}/"))
    })
}

/// A line where `p` changes once, `noise` unrelated changesets before that
/// and 10 after; returns the repository, the tip, and the changeset that
/// changed `p`. The unrelated changesets all rewrite one file, `other`, so
/// the snapshot stays small however long the history grows.
fn rarely_changed(noise: usize) -> (Repository, ObjectId, ObjectId) {
    let mut repo = Repository::with_clock(FixedClock(0));
    let rewrite = |repo: &mut Repository, parent: Option<ObjectId>, version: usize| {
        let blob = repo.put_blob(version.to_string().as_bytes()).unwrap();
        let change = Change::Upsert {
            path: path("other"),
            kind: EntryKind::File,
            blob,
        };
        let message = format!("other v{version}");
        repo.create_changeset(CreateChangeset::new(
            parent.into_iter().collect(),
            vec![change],
            "test",
            message,
        ))
        .unwrap()
        .id
    };
    let mut tip = rewrite(&mut repo, None, 0);
    for version in 1..=noise {
        tip = rewrite(&mut repo, Some(tip), version);
    }
    let touch = commit(&mut repo, &[tip], "p").id;
    tip = touch;
    for version in noise + 1..=noise + 10 {
        tip = rewrite(&mut repo, Some(tip), version);
    }
    (repo, tip, touch)
}

#[test]
fn log_with_a_path_agrees_with_brute_force_on_random_histories() {
    // Every path a random snapshot can hold, and the directories above them.
    let mut paths = BTreeSet::new();
    for first in ["a", "a-b", "a.b", "b"] {
        paths.insert(first.to_owned());
        for second in ["a", "a-b", "a.b", "b"] {
            paths.insert(format!("{first}/{second}"));
        }
    }
    for offset in 0..100 {
        let seed = SEED.wrapping_add(offset);
        let mut rng = SplitMix64(seed);
        let mut repo = Repository::with_clock(FixedClock(0));
        let mut line: Vec<(ObjectId, Files)> = Vec::new();
        for step in 0..12 {
            let next = random_files(&mut rng);
            let (parent, previous) = match line.last() {
                Some((_, files)) if *files == next => continue,
                Some((id, files)) => (Some(*id), files.clone()),
                None => (None, Files::new()),
            };
            let mut id = commit_files(&mut repo, parent, &previous, &next);
            // Now and then, merge in a side branch that changes a path: the
            // merge itself changes nothing relative to its first parent.
            if step % 4 == 3 {
                let side = commit(&mut repo, &[line[0].0], &format!("side{step}")).id;
                id = merge(&mut repo, &[id, side], &format!("merge{step}")).id;
            }
            line.push((id, next));
        }
        let tip = line.last().unwrap().0;
        let walk = log(&repo, tip, None, Some(LOG_MAX)).unwrap().0;
        let memo = PathHistory::new();
        for at in &paths {
            let expected: Vec<ObjectId> = walk
                .iter()
                .copied()
                .filter(|&id| touches(History::changes(&repo, id).unwrap(), at))
                .collect();
            for limit in [1, 2, 1_000] {
                assert_eq!(
                    all_log_path(&repo, &memo, tip, None, &path(at), limit),
                    expected,
                    "seed {seed:#x}, path {at}, limit {limit}"
                );
            }
            // Everything newer than `until` on the line, then the changes.
            let until = line[line.len() / 2].0;
            let bounded: Vec<ObjectId> = walk
                .iter()
                .copied()
                .take_while(|&id| id != until)
                .filter(|id| expected.contains(id))
                .collect();
            assert_eq!(
                all_log_path(&repo, &memo, tip, Some(until), &path(at), 2),
                bounded,
                "seed {seed:#x}, path {at}, until"
            );
        }
    }
}

#[test]
fn a_path_touched_recently_costs_the_same_however_long_the_history_before() {
    let mut costs = Vec::new();
    for noise in [10, 10_000] {
        let (repo, tip, touch) = rarely_changed(noise);
        let counting = Counting {
            inner: &repo,
            reads: Cell::new(0),
        };
        let memo = PathHistory::new();
        let (ids, next) = log_path(&counting, &memo, tip, None, &path("p"), Some(1)).unwrap();
        assert_eq!(ids, [touch]);
        assert!(next.is_some(), "the page is full, so it offers a next");
        costs.push(counting.reads.get());
    }
    assert_eq!(
        costs[0], costs[1],
        "reads with 10 and 10,000 changesets before"
    );
    // The ten unrelated changesets read their changes and their parents (20),
    // the touch reads its changes (1), and `next` reads its parent (1).
    assert_eq!(costs[0], 22);
}

#[test]
fn a_second_call_is_served_from_the_memo() {
    let (repo, tip, touch) = rarely_changed(100);
    let memo = PathHistory::new();
    let first = log_path(&repo, &memo, tip, None, &path("p"), Some(1)).unwrap();
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    let second = log_path(&counting, &memo, tip, None, &path("p"), Some(1)).unwrap();
    assert_eq!(second, first);
    assert_eq!(second.0, [touch]);
    // The memo answers for the tip at once; only `next` reads a parent.
    assert_eq!(counting.reads.get(), 1);
}

#[test]
fn a_finished_walk_is_remembered_to_the_root() {
    let (repo, tip, touch) = rarely_changed(100);
    let memo = PathHistory::new();
    let touch_parent = History::parents(&repo, touch).unwrap()[0];
    let older = all_log_path(&repo, &memo, touch_parent, None, &path("p"), 5);
    assert_eq!(older, [], "nothing before the touch changed p");
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    let again = log_path(&counting, &memo, touch_parent, None, &path("p"), Some(5)).unwrap();
    assert_eq!(again, (vec![], None));
    assert_eq!(counting.reads.get(), 0, "the memo knows there is nothing");
    let from_tip = all_log_path(&repo, &memo, tip, None, &path("p"), 5);
    assert_eq!(from_tip, [touch]);
}

#[test]
fn until_bounds_a_path_walk_and_is_never_returned() {
    let (repo, tip, touch) = rarely_changed(10);
    let memo = PathHistory::new();
    // Stopping at the touch excludes it; the walk stops there too.
    let counting = Counting {
        inner: &repo,
        reads: Cell::new(0),
    };
    let (ids, next) = log_path(&counting, &memo, tip, Some(touch), &path("p"), None).unwrap();
    assert_eq!((ids, next), (vec![], None));
    assert_eq!(counting.reads.get(), 20, "ten changesets, two reads each");
    // A memo filled without `until` still respects it.
    let all = all_log_path(&repo, &memo, tip, None, &path("p"), 5);
    assert_eq!(all, [touch]);
    let (ids, _) = log_path(&repo, &memo, tip, Some(touch), &path("p"), None).unwrap();
    assert_eq!(ids, []);
}

#[test]
fn a_directory_path_matches_changes_beneath_it_by_whole_components() {
    let mut repo = Repository::with_clock(FixedClock(0));
    let root = commit(&mut repo, &[], "src.rs").id;
    let inside = commit(&mut repo, &[root], "src/lib.rs").id;
    let sibling = commit(&mut repo, &[inside], "src2/lib.rs").id;
    let memo = PathHistory::new();
    let (ids, _) = log_path(&repo, &memo, sibling, None, &path("src"), None).unwrap();
    assert_eq!(ids, [inside]);
    let (ids, _) = log_path(&repo, &memo, sibling, None, &path("src.rs"), None).unwrap();
    assert_eq!(ids, [root]);
}

#[test]
fn log_with_a_path_checks_its_arguments() {
    let (repo, line, side) = line_with_merge(3);
    let memo = PathHistory::new();
    let at = path("side");
    assert_eq!(
        log_path(&repo, &memo, line[3], Some(side), &at, None),
        Err(Error::NotOnFirstParentLine { until: side })
    );
    for limit in [0, LOG_MAX + 1] {
        assert_eq!(
            log_path(&repo, &memo, line[3], None, &at, Some(limit)),
            Err(Error::LimitExceeded { limit: 10_000 })
        );
    }
    let unknown = object_id(ObjectKind::Changeset, b"unknown");
    assert_eq!(
        log_path(&repo, &memo, unknown, None, &at, None),
        Err(Error::NotFound(unknown))
    );
    // The side branch's change is not on the merge's first-parent line.
    assert_eq!(
        log_path(&repo, &memo, line[3], None, &at, None).unwrap().0,
        []
    );
}

#[test]
fn a_repository_logs_a_path() {
    let (repo, tip, touch) = rarely_changed(3);
    let page = repo.log_path(tip, None, &path("p"), Some(1)).unwrap();
    assert_eq!(page.changesets.len(), 1);
    assert_eq!(page.changesets[0].id, touch);
    assert_eq!(page.changesets[0].message, "p");
    let rest = repo
        .log_path(page.next.unwrap(), None, &path("p"), Some(1))
        .unwrap();
    assert_eq!(rest.changesets, []);
    assert_eq!(rest.next, None);
}
