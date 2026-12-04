//! A deterministic history to build in any repository, and a comparison that
//! shows two repositories answer every question the same way.

use std::collections::BTreeSet;

use graftwood_proto::{
    Change, CreateChangeset, EntryKind, ListTreeRequest, ObjectId, RepoPath, UpdateRef,
};

use crate::Repository;

/// A tiny deterministic generator, so no test needs a dependency.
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
        usize::try_from(self.next() % bound as u64).expect("below a usize bound")
    }
}

const FILES: [&str; 12] = [
    "README.md",
    "src/lib.rs",
    "src/main.rs",
    "src/util/mod.rs",
    "src/util/io.rs",
    "docs/guide.md",
    "docs/api/index.md",
    "docs/api/types.md",
    "tests/a.rs",
    "tests/b.rs",
    "tests/data/one.txt",
    "tests/data/two.txt",
];

/// Builds 30 to 49 changesets in `repo`, with merges, edits, and deletions
/// across nested directories, and points `main` at the last and `release/1` at
/// an earlier one. The same `seed` builds the same history, ids included, on a
/// repository with a fixed clock. Returns the ids in log order.
///
/// # Panics
///
/// Panics if the repository rejects a changeset the generator builds, which
/// would be a bug in the generator or the repository.
pub fn build_history(repo: &mut Repository, seed: u64) -> Vec<ObjectId> {
    let mut rng = SplitMix64(seed);
    let length = 30 + rng.below(20);
    let mut ids: Vec<ObjectId> = Vec::new();
    let mut files: Vec<BTreeSet<&'static str>> = Vec::new();
    for index in 0..length {
        let mut parents = Vec::new();
        if index > 0 {
            parents.push(rng.below(index));
            let second = rng.below(index);
            if index > 1 && rng.below(4) == 0 && second != parents[0] {
                parents.push(second);
            }
        }
        let base = parents
            .first()
            .map_or_else(BTreeSet::new, |&parent| files[parent].clone());
        let mut now = base.clone();
        let mut changes = Vec::new();
        let mut touched = BTreeSet::new();
        for op in 0..=rng.below(3) {
            let path = FILES[rng.below(FILES.len())];
            if !touched.insert(path) {
                continue;
            }
            if base.contains(path) && rng.below(4) == 0 {
                now.remove(path);
                changes.push(Change::Delete {
                    path: RepoPath::new(path).expect("a fixed path is valid"),
                });
            } else {
                now.insert(path);
                let content = format!("{path} at {index}.{op}");
                changes.push(Change::Upsert {
                    path: RepoPath::new(path).expect("a fixed path is valid"),
                    kind: if std::path::Path::new(path)
                        .extension()
                        .is_some_and(|extension| extension == "rs")
                        && rng.below(5) == 0
                    {
                        EntryKind::Executable
                    } else {
                        EntryKind::File
                    },
                    blob: repo.put_blob(content.as_bytes()).expect("a blob is stored"),
                });
            }
        }
        if changes.is_empty() && parents.len() < 2 {
            let blob = repo.put_blob(b"filler").expect("a blob is stored");
            changes.push(Change::Upsert {
                path: RepoPath::new(format!("filler/{index}")).expect("a fixed path is valid"),
                kind: EntryKind::File,
                blob,
            });
        }
        let parent_ids: Vec<_> = parents.iter().map(|&parent| ids[parent]).collect();
        let id = repo
            .create_changeset(CreateChangeset::new(
                parent_ids,
                changes,
                format!("agent {}", index % 3),
                format!("changeset {index}"),
            ))
            .expect("the generator builds valid changesets")
            .id;
        ids.push(id);
        // Fillers are not in the model's file set: they never clash.
        files.push(now);
    }
    let release = ids[ids.len() / 2];
    repo.update_ref("release/1", UpdateRef::new(None, release))
        .expect("a ref is created");
    let tip = ids[ids.len() - 1];
    repo.update_ref("main", UpdateRef::new(None, tip))
        .expect("a ref is created");
    ids
}

/// Asserts that `a` and `b` give the same answer to every question the engine
/// answers about `ids`: the changesets, generations, ancestry and merge bases
/// of every pair, history by range and by path, diffs between neighbors, each
/// snapshot's listing, and the refs.
///
/// # Panics
///
/// Panics, naming the question, when the two differ.
pub fn assert_equivalent(a: &Repository, b: &Repository, ids: &[ObjectId]) {
    assert_eq!(a.log_len(), b.log_len(), "log length");
    for &id in ids {
        assert_eq!(
            a.changeset(id).unwrap(),
            b.changeset(id).unwrap(),
            "changeset {id}"
        );
        assert_eq!(
            a.generation(id).unwrap(),
            b.generation(id).unwrap(),
            "generation of {id}"
        );
        assert_eq!(
            a.log(id, None, None).unwrap(),
            b.log(id, None, None).unwrap(),
            "log from {id}"
        );
        let path = RepoPath::new("src/lib.rs").expect("a fixed path is valid");
        assert_eq!(
            a.log_path(id, None, &path, None).unwrap(),
            b.log_path(id, None, &path, None).unwrap(),
            "path log from {id}"
        );
        let mut listing = ListTreeRequest::new(id);
        listing.recursive = true;
        assert_eq!(
            a.list_tree(&listing).unwrap(),
            b.list_tree(&listing).unwrap(),
            "listing of {id}"
        );
    }
    for &x in ids {
        for &y in ids {
            assert_eq!(
                a.is_ancestor(x, y).unwrap(),
                b.is_ancestor(x, y).unwrap(),
                "is_ancestor({x}, {y})"
            );
            assert_eq!(
                a.merge_base(x, y).unwrap(),
                b.merge_base(x, y).unwrap(),
                "merge_base({x}, {y})"
            );
        }
    }
    for pair in ids.windows(2) {
        let request = graftwood_proto::DiffRequest::new(pair[0], pair[1]);
        assert_eq!(
            a.diff(&request).unwrap(),
            b.diff(&request).unwrap(),
            "diff {pair:?}"
        );
    }
    for name in ["main", "release/1"] {
        assert_eq!(
            a.get_ref(name).unwrap(),
            b.get_ref(name).unwrap(),
            "ref {name}"
        );
    }
}
