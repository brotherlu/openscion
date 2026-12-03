//! Unit tests for the queries: ancestry and merge bases against brute force
//! on seeded random histories, and snapshot reads with their paging.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::Arc;

use graftwood_proto::{
    Change, ChangesetInfo, CreateChangeset, EntryKind, ListTreeRequest, ListedEntry, ObjectId,
    ObjectKind, RepoPath, StatEntry, TreeEntry, TreePage,
};

use super::{
    History, LIST_TREE_DEFAULT, LIST_TREE_MAX, Snapshots, is_ancestor, list_tree, merge_base,
    page_size, read_file, stat,
};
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
    let blob = repo.put_blob(name.as_bytes());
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
            blob: repo.put_blob(bytes),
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
        let blob = repo.put_blob(b"x");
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
    let blob = repo.put_blob(b"x");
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
