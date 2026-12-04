//! Unit tests for rebase planning: each rule on small histories, every
//! conflict at once, the cases that create nothing, merges, a seeded random
//! check against a whole-snapshot model, and the read cost.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use graftwood_proto::{
    Change, Changeset, CreateChangeset, EntryKind, ListTreeRequest, ObjectId, RepoPath, TreeEntry,
};

use super::{RebasePlan, Source};
use crate::query::{History, Snapshots};
use crate::{Error, FixedClock, Repository, Result};

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn new_repo() -> Repository {
    Repository::with_clock(FixedClock(0))
}

fn upsert(repo: &mut Repository, at: &str, bytes: &str) -> Change {
    Change::Upsert {
        path: path(at),
        kind: EntryKind::File,
        blob: repo.put_blob(bytes.as_bytes()).unwrap(),
    }
}

fn delete(at: &str) -> Change {
    Change::Delete { path: path(at) }
}

/// Appends a changeset; the message keeps it distinct from any other with
/// the same content.
fn commit(
    repo: &mut Repository,
    parents: &[ObjectId],
    changes: Vec<Change>,
    message: &str,
) -> ObjectId {
    repo.create_changeset(CreateChangeset::new(
        parents.to_vec(),
        changes,
        "agent",
        message,
    ))
    .unwrap()
    .id
}

/// A root changeset holding `files`, each containing its own path.
fn root(repo: &mut Repository, files: &[&str]) -> ObjectId {
    let changes = files.iter().map(|&at| upsert(repo, at, at)).collect();
    commit(repo, &[], changes, "root")
}

fn conflicts(error: &Error) -> Vec<&str> {
    match error {
        Error::MergeConflict { paths } => paths.iter().map(RepoPath::as_str).collect(),
        other => panic!("expected a conflict, got {other:?}"),
    }
}

fn create(plan: RebasePlan) -> CreateChangeset {
    match plan {
        RebasePlan::Create(request) => request,
        other => panic!("expected a created changeset, got {other:?}"),
    }
}

#[test]
fn changes_to_untouched_paths_are_kept() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let edit = upsert(&mut repo, "a.txt", "mine");
    let theirs = upsert(&mut repo, "b.txt", "theirs");
    let c = commit(&mut repo, &[base], vec![edit.clone()], "edit a");
    let o = commit(&mut repo, &[base], vec![theirs], "edit b");
    let request = create(repo.plan_rebase(c, o).unwrap());
    assert_eq!(request.parents, [o]);
    assert_eq!(request.changes, [edit]);
    assert_eq!(request.author, "agent");
    assert_eq!(request.message, "edit a");
    assert_eq!(request.metadata["rebased-from"], c.to_string());
}

#[test]
fn a_change_the_target_already_made_is_dropped() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let same = upsert(&mut repo, "a.txt", "same");
    let extra = upsert(&mut repo, "c.txt", "mine");
    let both = vec![same.clone(), extra.clone()];
    let c = commit(&mut repo, &[base], both, "both");
    let o = commit(&mut repo, &[base], vec![same], "just a");
    let request = create(repo.plan_rebase(c, o).unwrap());
    assert_eq!(request.changes, [extra]);
}

#[test]
fn a_target_that_holds_every_change_leaves_nothing_to_create() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let same = upsert(&mut repo, "a.txt", "same");
    let changes = vec![same, delete("b.txt")];
    let c = commit(&mut repo, &[base], changes.clone(), "both");
    let o = commit(&mut repo, &[base], changes, "the same");
    assert_eq!(repo.plan_rebase(c, o).unwrap(), RebasePlan::Unchanged(o));
}

#[test]
fn two_edits_of_one_file_conflict() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let mine = upsert(&mut repo, "a.txt", "mine");
    let theirs = upsert(&mut repo, "a.txt", "theirs");
    let c = commit(&mut repo, &[base], vec![mine], "mine");
    let o = commit(&mut repo, &[base], vec![theirs], "theirs");
    assert_eq!(conflicts(&repo.plan_rebase(c, o).unwrap_err()), ["a.txt"]);
}

#[test]
fn a_delete_conflicts_with_an_edit_and_an_edit_with_a_delete() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let mine = vec![delete("a.txt"), upsert(&mut repo, "b.txt", "b2")];
    let theirs = vec![upsert(&mut repo, "a.txt", "edited"), delete("b.txt")];
    let c = commit(&mut repo, &[base], mine, "mix");
    let o = commit(&mut repo, &[base], theirs, "other mix");
    assert_eq!(
        conflicts(&repo.plan_rebase(c, o).unwrap_err()),
        ["a.txt", "b.txt"]
    );
}

#[test]
fn every_conflict_is_reported_at_once_in_path_order() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "m/x", "z.txt"]);
    let mine = vec![
        upsert(&mut repo, "z.txt", "mine"),
        upsert(&mut repo, "a.txt", "mine"),
        upsert(&mut repo, "m/x", "mine"),
        upsert(&mut repo, "fine.txt", "mine"),
    ];
    let theirs = vec![
        upsert(&mut repo, "a.txt", "theirs"),
        upsert(&mut repo, "m/x", "theirs"),
        upsert(&mut repo, "z.txt", "theirs"),
    ];
    let c = commit(&mut repo, &[base], mine, "mine");
    let o = commit(&mut repo, &[base], theirs, "theirs");
    assert_eq!(
        conflicts(&repo.plan_rebase(c, o).unwrap_err()),
        ["a.txt", "m/x", "z.txt"]
    );
}

#[test]
fn a_file_added_where_the_target_made_a_file_of_the_directory_conflicts() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a/x", "keep"]);
    let added = upsert(&mut repo, "a/y", "y");
    let c = commit(&mut repo, &[base], vec![added], "add a/y");
    let file = upsert(&mut repo, "a", "now a file");
    let theirs = vec![delete("a/x"), file];
    let o = commit(&mut repo, &[base], theirs, "a becomes a file");
    assert_eq!(conflicts(&repo.plan_rebase(c, o).unwrap_err()), ["a/y"]);
}

#[test]
fn a_file_replaced_by_a_directory_is_clean_when_the_target_left_it_alone() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["f", "other"]);
    let changes = vec![delete("f"), upsert(&mut repo, "f/x", "x")];
    let c = commit(&mut repo, &[base], changes.clone(), "f becomes a directory");
    let edit = upsert(&mut repo, "other", "edited");
    let o = commit(&mut repo, &[base], vec![edit], "edit other");
    assert_eq!(create(repo.plan_rebase(c, o).unwrap()).changes, changes);
}

#[test]
fn a_file_replaced_by_a_directory_conflicts_when_the_target_edited_the_file() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["f"]);
    let changes = vec![delete("f"), upsert(&mut repo, "f/x", "x")];
    let c = commit(&mut repo, &[base], changes, "dir");
    let edit = upsert(&mut repo, "f", "edited");
    let o = commit(&mut repo, &[base], vec![edit], "edit f");
    assert_eq!(
        conflicts(&repo.plan_rebase(c, o).unwrap_err()),
        ["f", "f/x"]
    );
}

#[test]
fn a_directory_replaced_by_a_file_conflicts_when_the_target_changed_the_directory() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["d/x"]);
    // Changes are stored sorted by path, and `d` sorts before `d/x`.
    let replace = vec![upsert(&mut repo, "d", "file"), delete("d/x")];
    let c = commit(&mut repo, &[base], replace.clone(), "d becomes a file");
    let added = upsert(&mut repo, "d/y", "y");
    let o = commit(&mut repo, &[base], vec![added], "add d/y");
    assert_eq!(conflicts(&repo.plan_rebase(c, o).unwrap_err()), ["d"]);
    let elsewhere = upsert(&mut repo, "e", "e");
    let quiet = commit(&mut repo, &[base], vec![elsewhere], "elsewhere");
    assert_eq!(create(repo.plan_rebase(c, quiet).unwrap()).changes, replace);
}

#[test]
fn a_changeset_already_on_the_target_is_unchanged() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edit");
    let c = commit(&mut repo, &[base], vec![edit], "edit");
    assert_eq!(repo.plan_rebase(c, base).unwrap(), RebasePlan::Unchanged(c));
}

#[test]
fn a_target_that_already_includes_the_changeset_leaves_nothing_to_create() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edit");
    let c = commit(&mut repo, &[base], vec![edit], "edit");
    let later = upsert(&mut repo, "b.txt", "b");
    let o = commit(&mut repo, &[c], vec![later], "later");
    assert_eq!(repo.plan_rebase(c, o).unwrap(), RebasePlan::Unchanged(o));
}

#[test]
fn a_merge_keeps_its_other_parents_and_replaces_an_earlier_rebased_from() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let side_edit = upsert(&mut repo, "b.txt", "side");
    let side = commit(&mut repo, &[base], vec![side_edit], "side");
    let merged = upsert(&mut repo, "a.txt", "merged");
    let mut request = CreateChangeset::new(vec![base, side], vec![merged], "agent", "merge");
    request
        .metadata
        .insert("rebased-from".to_owned(), "old".to_owned());
    request
        .metadata
        .insert("review".to_owned(), "r/1".to_owned());
    let c = repo.create_changeset(request).unwrap().id;
    let other = upsert(&mut repo, "c.txt", "c");
    let o = commit(&mut repo, &[base], vec![other], "other");
    let rebased = create(repo.plan_rebase(c, o).unwrap());
    assert_eq!(rebased.parents, [o, side]);
    assert_eq!(rebased.metadata["rebased-from"], c.to_string());
    assert_eq!(rebased.metadata["review"], "r/1");
    let id = repo.create_changeset(rebased).unwrap().id;
    assert!(repo.is_ancestor(side, id).unwrap());
    // A parent that is the target is not listed twice.
    let onto_side = create(repo.plan_rebase(c, side).unwrap());
    assert_eq!(onto_side.parents, [side]);
}

#[test]
fn a_root_changeset_replays_against_the_empty_snapshot() {
    let mut repo = new_repo();
    let c = root(&mut repo, &["a.txt", "b.txt"]);
    // The target removed `a.txt` and rewrote `b.txt`: the empty base agrees
    // with the first, and disagrees with the second.
    let theirs = vec![delete("a.txt"), upsert(&mut repo, "b.txt", "rewritten")];
    let o = commit(&mut repo, &[c], theirs, "later");
    assert_eq!(conflicts(&repo.plan_rebase(c, o).unwrap_err()), ["b.txt"]);
    let only_delete = commit(&mut repo, &[c], vec![delete("a.txt")], "just the delete");
    let request = create(repo.plan_rebase(c, only_delete).unwrap());
    assert_eq!(request.parents, [only_delete]);
    assert_eq!(request.changes.len(), 1);
    assert_eq!(request.changes[0].path().as_str(), "a.txt");
}

#[test]
fn unknown_changesets_are_not_found() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let missing = ObjectId::from_bytes([9; 32]);
    assert_eq!(
        repo.plan_rebase(missing, base).unwrap_err(),
        Error::NotFound(missing)
    );
    assert_eq!(
        repo.plan_rebase(base, missing).unwrap_err(),
        Error::NotFound(missing)
    );
}

/// A [`Source`] that counts the trees and changesets planning reads.
struct Counting<'a> {
    inner: &'a Repository,
    trees: Cell<usize>,
    changesets: Cell<usize>,
}

impl<'a> Counting<'a> {
    fn new(inner: &'a Repository) -> Self {
        Self {
            inner,
            trees: Cell::new(0),
            changesets: Cell::new(0),
        }
    }

    fn read_changeset(&self) {
        self.changesets.set(self.changesets.get() + 1);
    }
}

impl History for Counting<'_> {
    fn parents(&self, changeset: ObjectId) -> Result<&[ObjectId]> {
        self.read_changeset();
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
        self.read_changeset();
        History::changes(self.inner, changeset)
    }
}

impl Snapshots for Counting<'_> {
    fn root_tree(&self, changeset: ObjectId) -> Result<ObjectId> {
        Snapshots::root_tree(self.inner, changeset)
    }

    fn tree(&self, id: ObjectId) -> Result<Vec<TreeEntry>> {
        self.trees.set(self.trees.get() + 1);
        Snapshots::tree(self.inner, id)
    }

    fn blob(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        Snapshots::blob(self.inner, id)
    }
}

impl Source for Counting<'_> {
    fn stored(&self, changeset: ObjectId) -> Result<&Changeset> {
        self.read_changeset();
        Source::stored(self.inner, changeset)
    }
}

#[test]
fn planning_costs_the_same_however_far_the_target_is() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["src/a/x.rs", "noise"]);
    let new = upsert(&mut repo, "src/a/new.rs", "new");
    let c = commit(&mut repo, &[base], vec![new], "add a file");
    let mut tips = Vec::new();
    let mut tip = base;
    for index in 0..10_000 {
        let noise = upsert(&mut repo, "noise", &format!("noise {index}"));
        tip = commit(&mut repo, &[tip], vec![noise], &format!("noise {index}"));
        tips.push(tip);
    }
    let reads = |onto: ObjectId| {
        let counting = Counting::new(&repo);
        let plan = super::plan_rebase(&counting, c, onto).unwrap();
        assert_eq!(create(plan).changes.len(), 1);
        (counting.trees.get(), counting.changesets.get())
    };
    let near = reads(tips[9]);
    let far = reads(tips[9_999]);
    assert_eq!(near, far);
    // One tree per component of `src/a/new.rs`, on each side.
    assert_eq!(far.0, 6);
    assert_eq!(far.1, 1);
}

/// The fixed seed every randomized run derives its histories from.
const SEED: u64 = 0x6772_6166_7477_6f6f;

/// How many random histories one run checks.
const HISTORIES: u64 = 300;

/// Paths that nest in each other, so random changes clash.
const PATHS: [&str; 9] = ["a", "a/x", "a/y", "b", "b/z", "c", "c/d", "c/d/e", "c/d/f"];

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

/// A snapshot as a map from file path to kind and blob.
type Files = BTreeMap<String, (EntryKind, ObjectId)>;

/// What a model snapshot holds at one path.
#[derive(Debug, PartialEq)]
enum Held {
    Nothing,
    File(EntryKind, ObjectId),
    /// A directory, by its files relative to it: two directories hold equal
    /// trees exactly when these maps are equal.
    Dir(Files),
}

fn held(files: &Files, at: &str) -> Held {
    if let Some(&(kind, blob)) = files.get(at) {
        return Held::File(kind, blob);
    }
    let prefix = format!("{at}/");
    if files.keys().any(|file| at.starts_with(&format!("{file}/"))) {
        return Held::Nothing;
    }
    let under: Files = files
        .iter()
        .filter_map(|(file, &entry)| Some((file.strip_prefix(&prefix)?.to_owned(), entry)))
        .collect();
    if under.is_empty() {
        Held::Nothing
    } else {
        Held::Dir(under)
    }
}

/// Valid random changes on top of `base`, and the snapshot they produce.
/// Paths nest in each other, so changes turn files into directories and
/// back, and contents come from a small pool so two changesets often make
/// the same change.
fn random_changes(
    rng: &mut SplitMix64,
    repo: &mut Repository,
    base: &Files,
) -> (Vec<Change>, Files) {
    let mut files = base.clone();
    let mut touched = BTreeSet::new();
    let mut changes = Vec::new();
    for _ in 0..=rng.below(3) {
        let at = PATHS[rng.below(PATHS.len())];
        let in_the_way: Vec<String> = files
            .keys()
            .filter(|file| {
                *file != at
                    && (at.starts_with(&format!("{file}/")) || file.starts_with(&format!("{at}/")))
            })
            .cloned()
            .collect();
        let delete_only = files.contains_key(at) && rng.below(3) == 0;
        let removed: Vec<&str> = if delete_only {
            vec![at]
        } else {
            in_the_way.iter().map(String::as_str).collect()
        };
        if touched.contains(at) || removed.iter().any(|file| touched.contains(*file)) {
            continue;
        }
        let kind = if rng.below(4) == 0 {
            EntryKind::Executable
        } else {
            EntryKind::File
        };
        let blob = repo
            .put_blob(format!("v{}", rng.below(3)).as_bytes())
            .unwrap();
        if !delete_only && files.get(at) == Some(&(kind, blob)) {
            continue;
        }
        for file in removed {
            files.remove(file);
            touched.insert(file.to_owned());
            changes.push(delete(file));
        }
        if !delete_only {
            files.insert(at.to_owned(), (kind, blob));
            touched.insert(at.to_owned());
            changes.push(Change::Upsert {
                path: path(at),
                kind,
                blob,
            });
        }
    }
    (changes, files)
}

/// A random history, with each changeset's snapshot as a map.
struct Model {
    repo: Repository,
    ids: Vec<ObjectId>,
    parents: Vec<Vec<usize>>,
    files: Vec<Files>,
}

impl Model {
    fn new(seed: u64) -> Self {
        let mut rng = SplitMix64(seed);
        let mut model = Self {
            repo: new_repo(),
            ids: Vec::new(),
            parents: Vec::new(),
            files: Vec::new(),
        };
        for index in 0..2 + rng.below(10) {
            let mut parents = Vec::new();
            if index > 0 {
                parents.push(rng.below(index));
                let second = rng.below(index);
                if rng.below(4) == 0 && second != parents[0] {
                    parents.push(second);
                }
            }
            let base = parents
                .first()
                .map_or_else(Files::new, |&parent| model.files[parent].clone());
            let (mut changes, mut files) = random_changes(&mut rng, &mut model.repo, &base);
            if changes.is_empty() && parents.len() < 2 {
                let blob = model.repo.put_blob(b"fresh").unwrap();
                files.insert(format!("u{index}"), (EntryKind::File, blob));
                changes.push(Change::Upsert {
                    path: path(&format!("u{index}")),
                    kind: EntryKind::File,
                    blob,
                });
            }
            let parent_ids: Vec<_> = parents.iter().map(|&parent| model.ids[parent]).collect();
            let message = format!("changeset {index}");
            let id = commit(&mut model.repo, &parent_ids, changes, &message);
            model.ids.push(id);
            model.parents.push(parents);
            model.files.push(files);
        }
        model
    }

    /// The brute-force answer for replaying `c` onto `o`: the conflicting
    /// paths, or the kept changes.
    fn expected(&self, c: usize, o: usize) -> std::result::Result<Vec<Change>, Vec<String>> {
        let empty = Files::new();
        let base = self.parents[c].first().map_or(&empty, |&p| &self.files[p]);
        let target = &self.files[o];
        let stored = self.repo.changeset(self.ids[c]).unwrap().changeset;
        let mut kept = Vec::new();
        let mut conflicts = BTreeSet::new();
        for change in &stored.changes {
            let at = change.path().as_str();
            let leaves = match change {
                Change::Upsert { kind, blob, .. } => Held::File(*kind, *blob),
                Change::Delete { .. } => Held::Nothing,
            };
            let now = held(target, at);
            if now == held(base, at) {
                kept.push(change.clone());
            } else if now != leaves {
                conflicts.insert(at.to_owned());
            }
        }
        // The kept changes must apply to the target: no upsert may sit
        // under a file, or over files, that the kept deletes leave behind.
        let mut left = target.clone();
        for change in &kept {
            if let Change::Delete { path } = change {
                left.remove(path.as_str());
            }
        }
        for change in &kept {
            let at = change.path().as_str();
            let under_a_file = left.keys().any(|file| at.starts_with(&format!("{file}/")));
            let over_files = left.keys().any(|file| file.starts_with(&format!("{at}/")));
            if matches!(change, Change::Upsert { .. }) && (under_a_file || over_files) {
                conflicts.insert(at.to_owned());
            }
        }
        if conflicts.is_empty() {
            Ok(kept)
        } else {
            Err(conflicts.into_iter().collect())
        }
    }
}

#[test]
fn planning_agrees_with_a_whole_snapshot_model_on_random_histories() {
    for round in 0..HISTORIES {
        let seed = SEED.wrapping_add(round);
        let mut model = Model::new(seed);
        for c in 0..model.ids.len() {
            for o in 0..model.ids.len() {
                let (id_c, id_o) = (model.ids[c], model.ids[o]);
                let plan = model.repo.plan_rebase(id_c, id_o);
                let context = format!("seed {seed:#x}, rebasing {c} onto {o}");
                if model.parents[c].first() == Some(&o) {
                    assert_eq!(plan.unwrap(), RebasePlan::Unchanged(id_c), "{context}");
                    continue;
                }
                match model.expected(c, o) {
                    Err(paths) => {
                        let error = plan.unwrap_err();
                        assert_eq!(conflicts(&error), paths, "{context}");
                    }
                    Ok(kept) if kept.is_empty() => {
                        assert_eq!(plan.unwrap(), RebasePlan::Unchanged(id_o), "{context}");
                    }
                    Ok(kept) => {
                        let request = create(plan.unwrap());
                        assert_eq!(request.changes, kept, "{context}");
                        let others = model.parents[c].iter().skip(1).map(|&p| model.ids[p]);
                        let expected_parents: Vec<_> = std::iter::once(id_o)
                            .chain(others.filter(|&p| p != id_o))
                            .collect();
                        assert_eq!(request.parents, expected_parents, "{context}");
                        assert_eq!(
                            request.metadata["rebased-from"],
                            id_c.to_string(),
                            "{context}"
                        );
                        let mut expected = model.files[o].clone();
                        for change in &kept {
                            match change {
                                Change::Upsert { path, kind, blob } => {
                                    expected.insert(path.as_str().to_owned(), (*kind, *blob));
                                }
                                Change::Delete { path } => {
                                    expected.remove(path.as_str());
                                }
                            }
                        }
                        let info = model
                            .repo
                            .create_changeset(request)
                            .unwrap_or_else(|error| panic!("{context}: {error}"));
                        let mut listing = ListTreeRequest::new(info.id);
                        listing.recursive = true;
                        let page = model.repo.list_tree(&listing).unwrap();
                        let actual: Files = page
                            .entries
                            .iter()
                            .map(|entry| (entry.path.as_str().to_owned(), (entry.kind, entry.id)))
                            .collect();
                        assert_eq!(actual, expected, "{context}");
                    }
                }
            }
        }
    }
}

/// The files in `changeset`'s snapshot, by path.
fn snapshot_of(repo: &Repository, changeset: ObjectId) -> BTreeMap<String, Vec<u8>> {
    let mut listing = ListTreeRequest::new(changeset);
    listing.recursive = true;
    repo.list_tree(&listing)
        .unwrap()
        .entries
        .iter()
        .map(|entry| {
            let bytes = repo.read_file(changeset, &entry.path).unwrap();
            (entry.path.as_str().to_owned(), bytes.to_vec())
        })
        .collect()
}

#[test]
fn a_rebase_appends_one_changeset_holding_both_sides_work() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let mine = upsert(&mut repo, "a.txt", "mine");
    let theirs = upsert(&mut repo, "b.txt", "theirs");
    let c = commit(&mut repo, &[base], vec![mine], "edit a");
    let o = commit(&mut repo, &[base], vec![theirs], "edit b");
    let before = repo.log_len();
    let response = repo.rebase(c, o).unwrap();
    assert!(response.created);
    assert_eq!(repo.log_len(), before + 1);
    let record = repo.changeset(response.id).unwrap();
    assert_eq!(record.changeset.parents, [o]);
    assert_eq!(record.changeset.metadata["rebased-from"], c.to_string());
    assert!(repo.is_ancestor(o, response.id).unwrap());
    let expected: BTreeMap<_, _> = [("a.txt", "mine"), ("b.txt", "theirs")]
        .into_iter()
        .map(|(at, text)| (at.to_owned(), text.as_bytes().to_vec()))
        .collect();
    assert_eq!(snapshot_of(&repo, response.id), expected);
}

#[test]
fn a_rebase_with_nothing_to_apply_appends_nothing() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edit");
    let c = commit(&mut repo, &[base], vec![edit], "edit");
    let later = upsert(&mut repo, "b.txt", "b");
    let o = commit(&mut repo, &[c], vec![later], "later");
    let before = repo.log_len();
    // The target already includes the changeset.
    let response = repo.rebase(c, o).unwrap();
    assert_eq!((response.id, response.created), (o, false));
    // The changeset already sits on its target.
    let response = repo.rebase(c, base).unwrap();
    assert_eq!((response.id, response.created), (c, false));
    assert_eq!(repo.log_len(), before);
}

#[test]
fn a_conflicting_rebase_appends_nothing() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let mine = upsert(&mut repo, "a.txt", "mine");
    let theirs = upsert(&mut repo, "a.txt", "theirs");
    let c = commit(&mut repo, &[base], vec![mine], "mine");
    let o = commit(&mut repo, &[base], vec![theirs], "theirs");
    let before = repo.log_len();
    let error = repo.rebase(c, o).unwrap_err();
    assert_eq!(conflicts(&error), ["a.txt"]);
    assert_eq!(repo.log_len(), before);
}

#[test]
fn repeating_a_rebase_finds_the_changeset_it_already_made() {
    // The clock is fixed, so the same rebase yields the same changeset, which
    // the log deduplicates: nothing is created the second time.
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let mine = upsert(&mut repo, "a.txt", "mine");
    let theirs = upsert(&mut repo, "b.txt", "theirs");
    let c = commit(&mut repo, &[base], vec![mine], "edit a");
    let o = commit(&mut repo, &[base], vec![theirs], "edit b");
    let first = repo.rebase(c, o).unwrap();
    let before = repo.log_len();
    let second = repo.rebase(c, o).unwrap();
    assert_eq!(second.id, first.id);
    assert!(first.created && !second.created);
    assert_eq!(repo.log_len(), before);
}

#[test]
fn rebasing_an_unknown_changeset_is_not_found() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let missing = ObjectId::from_bytes([9; 32]);
    assert_eq!(
        repo.rebase(missing, base).unwrap_err(),
        Error::NotFound(missing)
    );
}

fn revert_request(changeset: ObjectId, onto: ObjectId) -> graftwood_proto::RevertRequest {
    graftwood_proto::RevertRequest::new(changeset, onto, "reverter", "Revert it")
}

#[test]
fn a_revert_restores_what_the_changeset_changed_and_leaves_other_work() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edited");
    let c = commit(
        &mut repo,
        &[base],
        vec![edit, delete("b.txt")],
        "edit a, drop b",
    );
    let later = upsert(&mut repo, "c.txt", "later");
    let o = commit(&mut repo, &[c], vec![later], "later");
    let before = repo.log_len();
    let response = repo.revert(&revert_request(c, o)).unwrap();
    assert!(response.created);
    assert_eq!(repo.log_len(), before + 1);
    let record = repo.changeset(response.id).unwrap().changeset;
    assert_eq!(record.parents, [o]);
    assert_eq!(record.author, "reverter");
    assert_eq!(record.message, "Revert it");
    assert_eq!(
        record.metadata,
        BTreeMap::from([("reverts".to_owned(), c.to_string())])
    );
    let expected: BTreeMap<_, _> = [("a.txt", "a.txt"), ("b.txt", "b.txt"), ("c.txt", "later")]
        .into_iter()
        .map(|(at, text)| (at.to_owned(), text.as_bytes().to_vec()))
        .collect();
    assert_eq!(snapshot_of(&repo, response.id), expected);
}

#[test]
fn reverting_the_root_changeset_deletes_every_file_it_added() {
    let mut repo = new_repo();
    let c = root(&mut repo, &["a.txt", "dir/b.txt"]);
    let response = repo.revert(&revert_request(c, c)).unwrap();
    assert!(response.created);
    assert_eq!(snapshot_of(&repo, response.id), BTreeMap::new());
}

#[test]
fn a_revert_conflicts_with_a_later_edit_of_the_same_file() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt", "b.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edited");
    let c = commit(
        &mut repo,
        &[base],
        vec![edit, delete("b.txt")],
        "edit a, drop b",
    );
    let later = upsert(&mut repo, "a.txt", "edited again");
    let o = commit(&mut repo, &[c], vec![later], "edit a again");
    let before = repo.log_len();
    let error = repo.revert(&revert_request(c, o)).unwrap_err();
    assert_eq!(conflicts(&error), ["a.txt"]);
    assert_eq!(repo.log_len(), before);
}

#[test]
fn a_revert_whose_effect_is_already_on_the_target_appends_nothing() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let edit = upsert(&mut repo, "a.txt", "edited");
    let c = commit(&mut repo, &[base], vec![edit], "edit");
    let back = upsert(&mut repo, "a.txt", "a.txt");
    let o = commit(&mut repo, &[c], vec![back], "put it back");
    let before = repo.log_len();
    let response = repo.revert(&revert_request(c, o)).unwrap();
    assert_eq!((response.id, response.created), (o, false));
    assert_eq!(repo.log_len(), before);
}

#[test]
fn a_changeset_with_no_changes_has_nothing_to_revert() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let side_edit = upsert(&mut repo, "b.txt", "b");
    let side = commit(&mut repo, &[base], vec![side_edit], "side");
    let merge = commit(
        &mut repo,
        &[base, side],
        vec![],
        "merge that takes the first parent",
    );
    let response = repo.revert(&revert_request(merge, merge)).unwrap();
    assert_eq!((response.id, response.created), (merge, false));
}

#[test]
fn reverting_a_file_that_became_a_directory_and_back() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["f", "d/x"]);
    let to_dir = vec![delete("f"), upsert(&mut repo, "f/y", "y")];
    let to_file = vec![delete("d/x"), upsert(&mut repo, "d", "now a file")];
    let c = commit(&mut repo, &[base], to_dir, "f becomes a directory");
    let c2 = commit(&mut repo, &[c], to_file, "d becomes a file");
    for (changeset, expected_base) in [(c, base), (c2, c)] {
        let response = repo.revert(&revert_request(changeset, changeset)).unwrap();
        assert_eq!(
            snapshot_of(&repo, response.id),
            snapshot_of(&repo, expected_base)
        );
    }
}

#[test]
fn reverting_an_unknown_changeset_is_not_found() {
    let mut repo = new_repo();
    let base = root(&mut repo, &["a.txt"]);
    let missing = ObjectId::from_bytes([9; 32]);
    assert_eq!(
        repo.revert(&revert_request(missing, base)).unwrap_err(),
        Error::NotFound(missing)
    );
    assert_eq!(
        repo.plan_revert(&revert_request(base, missing))
            .unwrap_err(),
        Error::NotFound(missing)
    );
}

#[test]
fn reverting_onto_the_changeset_restores_its_bases_snapshot_on_random_histories() {
    for round in 0..HISTORIES {
        let seed = SEED.wrapping_add(round);
        let mut model = Model::new(seed);
        for c in 0..model.ids.len() {
            let id = model.ids[c];
            let context = format!("seed {seed:#x}, reverting {c}");
            let expected: BTreeMap<_, _> = model.parents[c]
                .first()
                .map_or_else(Files::new, |&parent| model.files[parent].clone())
                .into_iter()
                .map(|(at, (_, blob))| (at, model.repo.object(blob).unwrap().to_vec()))
                .collect();
            let response = model
                .repo
                .revert(&revert_request(id, id))
                .unwrap_or_else(|e| panic!("{context}: {e}"));
            if !response.created {
                assert_eq!(response.id, id, "{context}");
            }
            assert_eq!(snapshot_of(&model.repo, response.id), expected, "{context}");
        }
    }
}

use std::sync::RwLock;

use graftwood_proto::{LandRequest, LandResponse, RefValue, UpdateRef};

use super::land::{Landing, land_with};
use super::{Attempt, land};

/// A repository with `main` at a root holding `files`.
fn with_main(files: &[&str]) -> (RwLock<Repository>, ObjectId) {
    let mut repo = new_repo();
    let base = root(&mut repo, files);
    repo.update_ref("main", UpdateRef::new(None, base)).unwrap();
    (RwLock::new(repo), base)
}

/// Appends a changeset adding `file` on `parent`, under the lock.
fn add(shared: &RwLock<Repository>, parent: ObjectId, file: &str, text: &str) -> ObjectId {
    let mut repo = shared.write().unwrap();
    let change = upsert(&mut repo, file, text);
    commit(
        &mut repo,
        &[parent],
        vec![change],
        &format!("{file} {text}"),
    )
}

fn main_of(shared: &RwLock<Repository>) -> RefValue {
    shared.read().unwrap().get_ref("main").unwrap()
}

fn land_on_main(shared: &RwLock<Repository>, changeset: ObjectId) -> Result<LandResponse> {
    land(shared, &LandRequest::new(changeset, "main"))
}

#[test]
fn a_changeset_on_the_tip_lands_itself() {
    let (shared, base) = with_main(&["a.txt"]);
    let c = add(&shared, base, "b.txt", "b");
    let before = shared.read().unwrap().log_len();
    let response = land_on_main(&shared, c).unwrap();
    assert_eq!(response.landed, c);
    assert!(response.moved);
    assert_eq!((response.ref_version, response.attempts), (2, 1));
    assert_eq!(shared.read().unwrap().log_len(), before);
    assert_eq!(main_of(&shared).target, c);
}

#[test]
fn a_changeset_that_lost_the_race_is_rebased_onto_the_new_tip() {
    let (shared, base) = with_main(&["a.txt"]);
    let mine = add(&shared, base, "b.txt", "mine");
    let theirs = add(&shared, base, "c.txt", "theirs");
    land_on_main(&shared, theirs).unwrap();
    let before = shared.read().unwrap().log_len();
    let response = land_on_main(&shared, mine).unwrap();
    assert!(response.moved);
    assert_ne!(response.landed, mine);
    let repo = shared.read().unwrap();
    assert_eq!(repo.log_len(), before + 1);
    assert_eq!(main_of(&shared).target, response.landed);
    assert_eq!(response.ref_version, 3);
    let record = repo.changeset(response.landed).unwrap().changeset;
    assert_eq!(record.parents, [theirs]);
    assert_eq!(record.metadata["rebased-from"], mine.to_string());
    assert!(repo.is_ancestor(theirs, response.landed).unwrap());
    for file in ["a.txt", "b.txt", "c.txt"] {
        assert!(repo.stat(response.landed, &path(file)).is_ok(), "{file}");
    }
}

#[test]
fn a_changeset_already_on_the_ref_is_not_landed_again() {
    let (shared, base) = with_main(&["a.txt"]);
    let c = add(&shared, base, "b.txt", "b");
    let later = add(&shared, c, "c.txt", "c");
    land_on_main(&shared, c).unwrap();
    land_on_main(&shared, later).unwrap();
    let before = (shared.read().unwrap().log_len(), main_of(&shared));
    let response = land_on_main(&shared, c).unwrap();
    assert_eq!((response.landed, response.moved), (c, false));
    assert_eq!(response.ref_version, before.1.version);
    assert_eq!((shared.read().unwrap().log_len(), main_of(&shared)), before);
}

#[test]
fn a_changeset_whose_content_is_already_on_the_ref_is_not_landed_again() {
    let (shared, base) = with_main(&["a.txt"]);
    let mine = add(&shared, base, "b.txt", "same");
    // The same change under another message is a different changeset.
    let twin = {
        let mut repo = shared.write().unwrap();
        let change = upsert(&mut repo, "b.txt", "same");
        commit(&mut repo, &[base], vec![change], "twin")
    };
    land_on_main(&shared, twin).unwrap();
    let before = (shared.read().unwrap().log_len(), main_of(&shared));
    let response = land_on_main(&shared, mine).unwrap();
    assert_eq!((response.landed, response.moved), (twin, false));
    assert_eq!((shared.read().unwrap().log_len(), main_of(&shared)), before);
}

#[test]
fn landing_on_a_missing_ref_is_not_found() {
    let (shared, base) = with_main(&["a.txt"]);
    let request = LandRequest::new(base, "release/1.0");
    assert_eq!(
        land(&shared, &request).unwrap_err(),
        Error::NoSuchRef("release/1.0".to_owned())
    );
}

#[test]
fn landing_an_unknown_changeset_is_not_found() {
    let (shared, _) = with_main(&["a.txt"]);
    let missing = ObjectId::from_bytes([9; 32]);
    assert_eq!(
        land_on_main(&shared, missing).unwrap_err(),
        Error::NotFound(missing)
    );
}

#[test]
fn the_attempt_budget_must_be_between_one_and_a_hundred() {
    let (shared, base) = with_main(&["a.txt"]);
    for bad in [0, 101] {
        let mut request = LandRequest::new(base, "main");
        request.max_attempts = Some(bad);
        assert_eq!(
            land(&shared, &request).unwrap_err(),
            Error::LimitExceeded { limit: 100 },
            "{bad}"
        );
    }
    for good in [1, 100] {
        let mut request = LandRequest::new(base, "main");
        request.max_attempts = Some(good);
        assert!(land(&shared, &request).is_ok(), "{good}");
    }
}

#[test]
fn a_conflict_ends_the_landing_at_once() {
    let (shared, base) = with_main(&["a.txt"]);
    let mine = add(&shared, base, "a.txt", "mine");
    let theirs = add(&shared, base, "a.txt", "theirs");
    land_on_main(&shared, theirs).unwrap();
    let before = (shared.read().unwrap().log_len(), main_of(&shared));
    let error = land_on_main(&shared, mine).unwrap_err();
    assert_eq!(conflicts(&error), ["a.txt"]);
    assert_eq!((shared.read().unwrap().log_len(), main_of(&shared)), before);
}

/// A [`Landing`] that lets another writer win a set number of races: just
/// before each of the first `lose` swaps it moves the ref on, as a concurrent
/// writer would, so the swap finds the ref moved.
struct Contended {
    shared: RwLock<Repository>,
    lose: usize,
    interference: Cell<usize>,
    plans: Cell<usize>,
}

impl Contended {
    fn new(shared: RwLock<Repository>, lose: usize) -> Self {
        Self {
            shared,
            lose,
            interference: Cell::new(0),
            plans: Cell::new(0),
        }
    }
}

impl Landing for Contended {
    fn tip(&self, name: &str) -> Result<RefValue> {
        Landing::tip(&self.shared, name)
    }

    fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        Landing::is_ancestor(&self.shared, ancestor, descendant)
    }

    fn plan(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan> {
        self.plans.set(self.plans.get() + 1);
        Landing::plan(&self.shared, changeset, onto)
    }

    fn commit_if_tip(&self, name: &str, tip: ObjectId, plan: RebasePlan) -> Result<Attempt> {
        if self.interference.get() < self.lose {
            let n = self.interference.get();
            self.interference.set(n + 1);
            let other = add(&self.shared, tip, &format!("other{n}.txt"), "x");
            let mut repo = self.shared.write().unwrap();
            repo.update_ref(name, UpdateRef::new(Some(tip), other))
                .unwrap();
        }
        Landing::commit_if_tip(&self.shared, name, tip, plan)
    }
}

#[test]
fn a_landing_that_loses_every_race_fails_after_exactly_its_budget() {
    let (shared, base) = with_main(&["a.txt"]);
    let mine = add(&shared, base, "mine.txt", "mine");
    let before = shared.read().unwrap().log_len();
    let contended = Contended::new(shared, usize::MAX);
    let mut request = LandRequest::new(mine, "main");
    request.max_attempts = Some(4);
    let error = land_with(&contended, &request).unwrap_err();
    let tip = main_of(&contended.shared).target;
    assert_eq!(
        error,
        Error::RefConflict {
            name: "main".to_owned(),
            current: Some(tip),
        }
    );
    assert_eq!(contended.plans.get(), 4);
    // Only the other writer appended: four changesets, none of them ours.
    assert_eq!(contended.shared.read().unwrap().log_len(), before + 4);
    assert_ne!(
        contended
            .shared
            .read()
            .unwrap()
            .changeset(tip)
            .unwrap()
            .changeset
            .metadata
            .get("rebased-from"),
        Some(&mine.to_string())
    );
}

#[test]
fn a_landing_that_loses_twice_then_wins_names_the_original_in_rebased_from() {
    let (shared, base) = with_main(&["a.txt"]);
    let mine = add(&shared, base, "mine.txt", "mine");
    let contended = Contended::new(shared, 2);
    let response = land_with(&contended, &LandRequest::new(mine, "main")).unwrap();
    assert_eq!((response.moved, response.attempts), (true, 3));
    let repo = contended.shared.read().unwrap();
    let record = repo.changeset(response.landed).unwrap().changeset;
    assert_eq!(record.metadata["rebased-from"], mine.to_string());
    let tip_before = record.parents[0];
    assert!(repo.is_ancestor(tip_before, response.landed).unwrap());
    // The rebased copy sits on the other writer's second changeset.
    assert_eq!(
        repo.changeset(tip_before).unwrap().changeset.message,
        "other1.txt x"
    );
    for file in ["a.txt", "mine.txt", "other0.txt", "other1.txt"] {
        assert!(repo.stat(response.landed, &path(file)).is_ok(), "{file}");
    }
}

#[test]
fn eight_threads_landing_disjoint_files_all_succeed() {
    let (shared, base) = with_main(&["a.txt"]);
    let changesets: Vec<_> = (0..8)
        .map(|n| add(&shared, base, &format!("t{n}.txt"), "x"))
        .collect();
    let before = shared.read().unwrap().log_len();
    let shared = &shared;
    let responses: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = changesets
            .iter()
            .map(|&c| scope.spawn(move || land(shared, &LandRequest::new(c, "main"))))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert!(responses.iter().all(|r| r.as_ref().is_ok_and(|r| r.moved)));
    let repo = shared.read().unwrap();
    // One changeset sat on the tip and landed itself; the other seven each
    // landed one rebased copy, and no attempt left an orphan behind.
    assert_eq!(repo.log_len(), before + 7);
    let tip = main_of(shared).target;
    assert_eq!(main_of(shared).version, 9);
    for n in 0..8 {
        assert!(repo.stat(tip, &path(&format!("t{n}.txt"))).is_ok(), "t{n}");
    }
}

#[test]
fn two_landings_of_one_file_let_exactly_one_win() {
    let (shared, base) = with_main(&["a.txt"]);
    let first = add(&shared, base, "same.txt", "one");
    let second = add(&shared, base, "same.txt", "two");
    let shared = &shared;
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = [first, second]
            .iter()
            .map(|&c| scope.spawn(move || land(shared, &LandRequest::new(c, "main"))))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let wins = outcomes.iter().filter(|o| o.is_ok()).count();
    assert_eq!(wins, 1);
    let loser = outcomes.iter().find_map(|o| o.as_ref().err()).unwrap();
    assert_eq!(conflicts(loser), ["same.txt"]);
}

#[test]
fn a_poisoned_lock_does_not_stop_a_landing() {
    // A writer that panics while holding the lock poisons it. Every engine
    // write validates before it mutates, so the data behind it is consistent
    // and landing must recover the lock rather than fail.
    let (shared, base) = with_main(&["a.txt"]);
    let c = add(&shared, base, "b.txt", "b");
    let poisoner = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _guard = shared.write().unwrap();
                panic!("a writer died holding the lock");
            })
            .join()
    });
    assert!(poisoner.is_err());
    assert!(shared.is_poisoned());

    let response = land_on_main(&shared, c).unwrap();
    assert_eq!((response.landed, response.moved), (c, true));
    let tip = shared
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_ref("main")
        .unwrap();
    assert_eq!(tip.target, c);
}

/// A [`Landing`] whose commit step fails, as a failing store would.
struct FailingCommit(RwLock<Repository>);

impl Landing for FailingCommit {
    fn tip(&self, name: &str) -> Result<RefValue> {
        Landing::tip(&self.0, name)
    }

    fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        Landing::is_ancestor(&self.0, ancestor, descendant)
    }

    fn plan(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan> {
        Landing::plan(&self.0, changeset, onto)
    }

    fn commit_if_tip(&self, _: &str, _: ObjectId, _: RebasePlan) -> Result<Attempt> {
        Err(Error::Malformed {
            what: "commit",
            reason: "the store failed",
        })
    }
}

#[test]
fn an_error_from_the_commit_step_ends_the_landing_and_is_returned() {
    let (shared, base) = with_main(&["a.txt"]);
    let c = add(&shared, base, "b.txt", "b");
    let failing = FailingCommit(shared);
    let error = land_with(&failing, &LandRequest::new(c, "main")).unwrap_err();
    assert_eq!(
        error,
        Error::Malformed {
            what: "commit",
            reason: "the store failed",
        }
    );
    // Nothing moved.
    assert_eq!(main_of(&failing.0).target, base);
}

#[test]
fn landing_on_an_exclusively_held_repository_never_loses_a_race() {
    // Three children of one base land one after another on a repository the
    // caller holds: each rebases onto the tip the one before left, and none
    // takes a second attempt, which is what makes a group of landings cheap.
    let (shared, base) = with_main(&["a.txt"]);
    let children: Vec<_> = ["x", "y", "z"]
        .iter()
        .map(|name| add(&shared, base, &format!("{name}.txt"), name))
        .collect();
    let mut repo = shared.write().unwrap();
    let landed: Vec<_> = children
        .iter()
        .map(|&child| repo.land(&LandRequest::new(child, "main")).unwrap())
        .collect();
    assert!(landed.iter().all(|response| response.attempts == 1));
    assert!(landed.iter().all(|response| response.moved));
    let tip = repo.get_ref("main").unwrap().target;
    assert_eq!(tip, landed[2].landed);
    for name in ["x", "y", "z"] {
        assert!(
            repo.read_file(tip, &path(&format!("{name}.txt"))).is_ok(),
            "{name}"
        );
    }
    // Landing what is already on the tip moves nothing; a missing ref fails.
    assert!(
        !repo
            .land(&LandRequest::new(children[0], "main"))
            .unwrap()
            .moved
    );
    assert!(matches!(
        repo.land(&LandRequest::new(children[0], "missing")),
        Err(Error::NoSuchRef(_))
    ));
}
