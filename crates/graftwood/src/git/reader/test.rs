//! Tests for reading a repository through the `git` binary, against
//! repositories the fixture builds with the real `git`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{id_width, read_object};
use crate::Error;
use crate::git::fixture::Fixture;
use crate::git::{Fetched, Kind, Reader};
use crate::test_support::scratch;

/// one, two, then a side branch merged back, then an empty commit.
fn history() -> (Fixture, Vec<String>) {
    let mut repo = Fixture::new("reader-history");
    repo.write("a", b"a\n");
    repo.executable("b", b"b\n");
    repo.symlink("dir/l", "../a");
    repo.write("gone/x", b"x");
    repo.write("gone-too", b"y");
    let one = repo.commit("one");
    repo.tick();
    repo.write("a", b"a2\n");
    repo.remove("gone");
    repo.remove("gone-too");
    let two = repo.commit("two");
    repo.branch("side");
    repo.write("s", b"s\n");
    repo.tick();
    repo.commit("side");
    repo.checkout("main");
    repo.tick();
    let merge = repo.merge("side", "merge");
    repo.tick();
    let empty = repo.commit("empty");
    (repo, vec![one, two, merge, empty])
}

#[test]
fn rev_list_follows_first_parents_oldest_first() {
    let (repo, ids) = history();
    let reader = Reader::open(repo.dir()).unwrap();
    let tip = reader.resolve(None).unwrap();
    assert_eq!(tip, ids[3]);
    assert_eq!(reader.first_parents(&tip, None).unwrap(), ids);
    assert_eq!(
        reader.first_parents(&tip, Some(&ids[1])).unwrap(),
        ids[2..],
        "after a commit, only what follows it on the chain"
    );
}

#[test]
fn a_branch_name_resolves_to_its_tip() {
    let (repo, ids) = history();
    let reader = Reader::open(repo.dir()).unwrap();
    assert_eq!(reader.resolve(Some("main")).unwrap(), ids[3]);
    assert_ne!(reader.resolve(Some("side")).unwrap(), ids[3]);
}

#[test]
fn cat_file_returns_a_commits_raw_bytes() {
    let (repo, ids) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    let commit = reader.object(&ids[2]).unwrap().unwrap();
    assert_eq!(commit.kind, Kind::Commit);
    let text = String::from_utf8(commit.bytes).unwrap();
    assert!(text.starts_with("tree "), "{text}");
    assert_eq!(text.matches("\nparent ").count(), 2, "{text}");
    assert!(text.ends_with("\n\nmerge\n"), "{text}");
}

#[test]
fn cat_file_returns_trees_and_blobs_by_id() {
    let (repo, _) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    let blob = repo.git(&["rev-parse", "HEAD:a"]);
    let object = reader.object(&blob).unwrap().unwrap();
    assert_eq!(
        (object.kind, object.bytes.as_slice()),
        (Kind::Blob, &b"a2\n"[..])
    );
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let object = reader.object(&tree).unwrap().unwrap();
    assert_eq!(object.kind, Kind::Tree);
    assert!(object.bytes.windows(2).any(|pair| pair == b"a\0"));
}

#[test]
fn a_missing_object_is_reported_not_fatal() {
    let (repo, ids) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    assert!(reader.object(&"0".repeat(40)).unwrap().is_none());
    assert!(
        reader.object(&ids[0]).unwrap().is_some(),
        "the reader still answers after a miss"
    );
}

#[test]
fn a_tag_is_reported_as_a_tag() {
    let (repo, _) = history();
    repo.git(&["tag", "-a", "-m", "release", "v1"]);
    let tag = repo.git(&["rev-parse", "v1"]);
    let mut reader = Reader::open(repo.dir()).unwrap();
    assert_eq!(reader.object(&tag).unwrap().unwrap().kind, Kind::Tag);
    assert_eq!(
        reader.resolve(Some("v1")).unwrap(),
        repo.git(&["rev-parse", "HEAD"]),
        "a tag resolves to the commit it names"
    );
}

#[test]
fn id_width_follows_the_repositorys_object_format() {
    let (repo, _) = history();
    assert_eq!(Reader::open(repo.dir()).unwrap().id_width(), 20);
    let mut wide = Fixture::init("reader-sha256", &["--object-format=sha256"]);
    wide.write("a", b"a");
    let id = wide.commit("one");
    let mut reader = Reader::open(wide.dir()).unwrap();
    assert_eq!(reader.id_width(), 32);
    assert_eq!(id.len(), 64);
    assert_eq!(reader.first_parents(&id, None).unwrap(), vec![id.clone()]);
    assert_eq!(reader.object(&id).unwrap().unwrap().kind, Kind::Commit);
}

#[test]
fn a_missing_branch_is_a_git_failed_error() {
    let (repo, _) = history();
    let reader = Reader::open(repo.dir()).unwrap();
    let error = reader.resolve(Some("nope")).unwrap_err();
    assert!(
        matches!(&error, Error::GitFailed { command, .. } if command.starts_with("rev-parse")),
        "{error}"
    );
}

#[test]
fn an_unknown_range_is_a_git_failed_error() {
    let (repo, ids) = history();
    let reader = Reader::open(repo.dir()).unwrap();
    let error = reader
        .first_parents(&"1".repeat(40), Some(&ids[0]))
        .unwrap_err();
    assert!(matches!(error, Error::GitFailed { .. }), "{error}");
}

#[test]
fn a_directory_that_is_not_a_repository_is_a_git_failed_error() {
    let error = Reader::open(&scratch("reader-not-a-repo")).unwrap_err();
    assert!(
        matches!(&error, Error::GitFailed { message, .. } if message.contains("not a git repository")),
        "{error}"
    );
}

#[test]
fn a_path_that_does_not_exist_is_a_git_failed_error() {
    let missing = scratch("reader-missing").join("gone");
    assert!(matches!(
        Reader::open(&missing).unwrap_err(),
        Error::GitFailed { .. }
    ));
}

#[test]
fn a_reader_that_lost_its_child_reports_it() {
    let (repo, ids) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    reader.child.kill().unwrap();
    reader.child.wait().unwrap();
    let error = reader.object(&ids[0]).unwrap_err();
    assert!(matches!(error, Error::GitFailed { .. }), "{error}");
}

#[test]
fn a_closed_reader_reports_it() {
    let (repo, ids) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    reader.stdin = None;
    let error = reader.object(&ids[0]).unwrap_err();
    assert!(matches!(&error, Error::GitFailed { message, .. } if message == "already closed"));
}

fn answer(bytes: &[u8]) -> crate::Result<Option<super::Object>> {
    Ok(
        match read_object(&mut std::io::BufReader::new(bytes), usize::MAX)? {
            Fetched::Found(object) => Some(object),
            Fetched::Missing | Fetched::TooLarge(_) => None,
        },
    )
}

#[test]
fn an_answer_is_a_header_the_bytes_and_a_newline() {
    let object = answer(b"abc blob 3\nxyz\n").unwrap().unwrap();
    assert_eq!(
        (object.kind, object.bytes.as_slice()),
        (Kind::Blob, &b"xyz"[..])
    );
    assert!(answer(b"abc missing\n").unwrap().is_none());
}

#[test]
fn a_malformed_answer_is_a_git_failed_error() {
    for bad in [
        &b""[..],
        b"just-one-word\n",
        b"abc widget 3\nxyz\n",
        b"abc blob three\nxyz\n",
        b"abc blob 9\nxyz\n",
        b"abc blob 3\nxyz",
    ] {
        let error = answer(bad).unwrap_err();
        assert!(
            matches!(error, Error::GitFailed { .. }),
            "{:?}: {error}",
            String::from_utf8_lossy(bad)
        );
    }
}

#[test]
fn a_missing_git_binary_is_a_git_failed_error() {
    let (repo, _) = history();
    let error = Reader::open_with("graftwood-no-such-git", repo.dir()).unwrap_err();
    assert!(
        matches!(&error, Error::GitFailed { message, .. } if message.starts_with("cannot run git")),
        "{error}"
    );
}

#[test]
fn only_sha1_and_sha256_are_object_formats() {
    assert_eq!(id_width("sha1").unwrap(), 20);
    assert_eq!(id_width("sha256").unwrap(), 32);
    assert!(matches!(id_width("md5"), Err(Error::GitFailed { .. })));
}

#[test]
fn ancestry_is_asked_of_git() {
    let (repo, ids) = history();
    let reader = Reader::open(repo.dir()).unwrap();
    assert!(reader.is_ancestor(&ids[0], &ids[3]).unwrap());
    assert!(
        reader.is_ancestor(&ids[3], &ids[3]).unwrap(),
        "a commit is its own ancestor"
    );
    assert!(!reader.is_ancestor(&ids[3], &ids[0]).unwrap());
    let error = reader.is_ancestor(&"7".repeat(40), &ids[0]).unwrap_err();
    assert!(matches!(error, Error::GitFailed { .. }), "{error}");
}

#[test]
fn an_object_over_the_limit_is_read_past_and_not_kept() {
    let (repo, ids) = history();
    let mut reader = Reader::open(repo.dir()).unwrap();
    let blob = repo.git(&["rev-parse", "HEAD:a"]);
    assert!(matches!(
        reader.fetch(&blob, 2).unwrap(),
        Fetched::TooLarge(3)
    ));
    assert!(
        matches!(
            reader.fetch(&ids[0], usize::MAX).unwrap(),
            Fetched::Found(_)
        ),
        "the next answer is still read correctly"
    );
    assert!(
        matches!(reader.fetch(&blob, 3).unwrap(), Fetched::Found(_)),
        "at the limit is fine"
    );
    assert!(matches!(
        reader.fetch(&"0".repeat(40), 2).unwrap(),
        Fetched::Missing
    ));
}

#[test]
fn a_body_cut_short_over_the_limit_is_a_git_failed_error() {
    let mut from = std::io::BufReader::new(&b"abc blob 10\nxyz"[..]);
    let error = read_object(&mut from, 2).unwrap_err();
    assert!(matches!(error, Error::GitFailed { .. }), "{error}");
}
