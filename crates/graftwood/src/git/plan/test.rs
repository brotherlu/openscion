//! Tests for planning one commit: no repository, no server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{Change, EntryKind, MAX_CHANGES, ObjectId, RepoPath};

use super::{Options, plan};
use crate::Error;
use crate::git::authors::AuthorMap;
use crate::git::commit::{GitCommit, Ident};
use crate::git::tree::{Diff, Entry, Reason, Skip};

const ID: &str = "1111111111111111111111111111111111111111";

fn ident(name: &str) -> Ident {
    Ident {
        raw: format!("{name} <{}@x> 1700000000 +0000", name.to_lowercase()),
        name: name.to_owned(),
        email: format!("{}@x", name.to_lowercase()),
    }
}

fn commit() -> GitCommit {
    GitCommit {
        tree: "2".repeat(40),
        parents: vec!["3".repeat(40)],
        author: ident("Ada"),
        committer: ident("Cy"),
        encoding: None,
        message: "subject\n\nbody\n".to_owned(),
        lossy: false,
    }
}

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn upsert(text: &str, blob: &str) -> Entry {
    Entry::Upsert {
        path: path(text),
        kind: EntryKind::File,
        blob: blob.to_owned(),
    }
}

fn delete(text: &str) -> Entry {
    Entry::Delete { path: path(text) }
}

fn skip(text: &str, reason: Reason) -> Skip {
    Skip {
        path: text.to_owned(),
        reason,
    }
}

/// The Graftwood id the tests give a git blob: its first byte repeated.
fn id_of(git: &str) -> ObjectId {
    ObjectId::from_bytes([git.as_bytes()[0]; 32])
}

fn planned(diff: Diff, options: &Options) -> super::Planned {
    plan(ID, &commit(), diff, options, &mut |git| {
        Ok(Some(id_of(git)))
    })
    .unwrap()
}

#[test]
fn a_commit_becomes_changes_an_author_a_message_and_provenance() {
    let diff = Diff {
        entries: vec![upsert("a.txt", "b1"), delete("gone.txt")],
        skips: vec![],
    };
    let got = planned(diff, &Options::default());
    assert_eq!(
        got.changes,
        vec![
            Change::Upsert {
                path: path("a.txt"),
                kind: EntryKind::File,
                blob: id_of("b1"),
            },
            Change::Delete {
                path: path("gone.txt"),
            },
        ]
    );
    assert_eq!(got.author, "Ada <ada@x>");
    assert_eq!(got.message, "subject\n\nbody\n");
    let keys: Vec<(&str, &str)> = got
        .metadata
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("git.author", "Ada <ada@x> 1700000000 +0000"),
            ("git.commit", ID),
            ("git.committer", "Cy <cy@x> 1700000000 +0000"),
        ],
        "no encoding, merged-parents, or skipped key when there is nothing to say"
    );
    assert_eq!(got.skips, vec![]);
}

#[test]
fn the_author_map_is_applied() {
    let options = Options {
        authors: AuthorMap::parse("ada@x = Ada Lovelace <ada@example.com>").unwrap(),
        prefix: None,
    };
    let got = planned(Diff::default(), &options);
    assert_eq!(got.author, "Ada Lovelace <ada@example.com>");
    assert!(
        got.metadata["git.author"].starts_with("Ada <ada@x>"),
        "the raw ident is kept as git wrote it"
    );
}

#[test]
fn a_merge_keeps_its_other_parents_and_an_encoding_is_kept() {
    let mut merge = commit();
    merge.parents = vec!["3".repeat(40), "4".repeat(40), "5".repeat(40)];
    merge.encoding = Some("ISO-8859-1".to_owned());
    let got = plan(
        ID,
        &merge,
        Diff::default(),
        &Options::default(),
        &mut |_| Ok(None),
    )
    .unwrap();
    assert_eq!(
        got.metadata["git.merged-parents"],
        format!("{},{}", "4".repeat(40), "5".repeat(40))
    );
    assert_eq!(got.metadata["git.encoding"], "ISO-8859-1");
}

#[test]
fn a_replaced_directory_passes_through_as_deletes_and_upserts() {
    let diff = Diff {
        entries: vec![upsert("x", "b1"), delete("x/f"), delete("x/n/g")],
        skips: vec![],
    };
    assert_eq!(planned(diff, &Options::default()).changes.len(), 3);
}

#[test]
fn skips_are_counted_listed_and_recorded_in_the_metadata() {
    let diff = Diff {
        entries: vec![upsert("a", "b1")],
        skips: vec![
            skip("vendor/lib", Reason::Submodule),
            skip("bad\u{fffd}", Reason::InvalidPath),
        ],
    };
    let got = planned(diff, &Options::default());
    assert_eq!(got.skips.len(), 2);
    assert_eq!(
        got.metadata["git.skipped"],
        "2 skipped: submodule: vendor/lib; invalid path: bad\u{fffd}"
    );
}

#[test]
fn a_long_list_of_skips_says_how_many_more() {
    let skips: Vec<Skip> = (0..13)
        .map(|n| skip(&format!("m{n}"), Reason::Submodule))
        .collect();
    let got = planned(
        Diff {
            entries: vec![],
            skips,
        },
        &Options::default(),
    );
    let text = &got.metadata["git.skipped"];
    assert!(text.starts_with("13 skipped: submodule: m0; "), "{text}");
    assert!(text.contains("submodule: m9"), "{text}");
    assert!(!text.contains("m10"), "{text}");
    assert!(text.ends_with("; and 3 more"), "{text}");
}

#[test]
fn text_that_was_not_utf8_is_reported_as_a_skip() {
    let mut lossy = commit();
    lossy.lossy = true;
    let got = plan(
        ID,
        &lossy,
        Diff::default(),
        &Options::default(),
        &mut |_| Ok(None),
    )
    .unwrap();
    assert_eq!(got.skips[0].reason, Reason::NotUtf8);
    assert!(got.metadata["git.skipped"].contains("text not UTF-8"));
}

#[test]
fn a_blob_the_server_cannot_take_is_skipped_as_too_large() {
    let diff = Diff {
        entries: vec![upsert("big.bin", "bb"), upsert("small", "b1")],
        skips: vec![],
    };
    let got = plan(ID, &commit(), diff, &Options::default(), &mut |git| {
        Ok((git != "bb").then(|| id_of(git)))
    })
    .unwrap();
    assert_eq!(got.changes.len(), 1);
    assert_eq!(got.skips, vec![skip("big.bin", Reason::TooLarge)]);
}

#[test]
fn a_prefix_keeps_only_changes_at_or_under_it_and_never_reads_the_rest() {
    let diff = Diff {
        entries: vec![
            upsert("src", "b0"),
            upsert("src/a.rs", "b1"),
            upsert("src2/b.rs", "b2"),
            delete("src/old.rs"),
            upsert("docs/x.md", "b3"),
        ],
        skips: vec![
            skip("src/vendor", Reason::Submodule),
            skip("other/vendor", Reason::Submodule),
        ],
    };
    for prefix in ["src", "src/"] {
        let mut read = Vec::new();
        let options = Options {
            authors: AuthorMap::default(),
            prefix: Some(prefix.to_owned()),
        };
        let diff = Diff {
            entries: diff.entries.clone(),
            skips: diff.skips.clone(),
        };
        let got = plan(ID, &commit(), diff, &options, &mut |git| {
            read.push(git.to_owned());
            Ok(Some(id_of(git)))
        })
        .unwrap();
        let paths: Vec<&str> = got.changes.iter().map(|c| c.path().as_str()).collect();
        assert_eq!(paths, ["src", "src/a.rs", "src/old.rs"], "{prefix}");
        assert_eq!(read, ["b0", "b1"], "blobs outside the prefix are not read");
        assert_eq!(got.skips, vec![skip("src/vendor", Reason::Submodule)]);
    }
}

#[test]
fn an_empty_prefix_keeps_everything() {
    let options = Options {
        authors: AuthorMap::default(),
        prefix: Some("/".to_owned()),
    };
    let diff = Diff {
        entries: vec![upsert("a", "b1")],
        skips: vec![],
    };
    assert_eq!(planned(diff, &options).changes.len(), 1);
}

#[test]
fn a_commit_with_nothing_to_carry_creates_no_changeset() {
    let only_skips = Diff {
        entries: vec![],
        skips: vec![skip("m", Reason::Submodule)],
    };
    let got = planned(only_skips, &Options::default());
    assert_eq!(got.skips.len(), 1);
    assert!(got.request(vec![id_of("p")]).is_none());
}

#[test]
fn a_planned_commit_becomes_a_request_on_top_of_its_parents() {
    let diff = Diff {
        entries: vec![upsert("a", "b1")],
        skips: vec![],
    };
    let got = planned(diff, &Options::default());
    let request = got.request(vec![id_of("p")]).unwrap();
    assert_eq!(request.parents, vec![id_of("p")]);
    assert_eq!(request.author, "Ada <ada@x>");
    assert_eq!(request.message, "subject\n\nbody\n");
    assert_eq!(request.metadata["git.commit"], ID);
    assert_eq!(request.changes.len(), 1);
}

#[test]
fn more_changes_than_a_changeset_holds_is_an_error_naming_the_commit() {
    let entries = (0..=MAX_CHANGES)
        .map(|n| upsert(&format!("d/f{n}"), "b1"))
        .collect();
    let error = plan(
        ID,
        &commit(),
        Diff {
            entries,
            skips: vec![],
        },
        &Options::default(),
        &mut |git| Ok(Some(id_of(git))),
    )
    .unwrap_err();
    assert!(
        matches!(&error, Error::TooManyChanges { commit, count, limit }
            if commit == ID && *count == MAX_CHANGES + 1 && *limit == MAX_CHANGES),
        "{error}"
    );
}

#[test]
fn an_error_reading_a_blob_is_passed_on() {
    let diff = Diff {
        entries: vec![upsert("a", "b1")],
        skips: vec![],
    };
    let error = plan(ID, &commit(), diff, &Options::default(), &mut |_| {
        Err(Error::NothingToCommit)
    })
    .unwrap_err();
    assert!(matches!(error, Error::NothingToCommit));
}
