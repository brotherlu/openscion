//! Tests for `gw git import`'s own decisions: names, strictness, the author
//! map, and the report. The importer itself is tested in `git::ingest`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;

use graftwood_core::ObjectId;

use super::{GitImport, git_import, plural, report};
use crate::git::fixture::Fixture;
use crate::git::{Reason, Skip, Summary};
use crate::test_support::{real_server, scratch};
use crate::{Error, ServerClient};

fn repo() -> Fixture {
    let mut repo = Fixture::new("gitimport");
    repo.write("src/a.rs", b"a\n");
    repo.write("docs/readme", b"r\n");
    repo.commit("one");
    repo.tick();
    repo.write("src/b.rs", b"b\n");
    repo.commit("two");
    repo
}

fn args(repo: &Fixture) -> GitImport<'_> {
    GitImport {
        repo: repo.dir(),
        branch: None,
        ref_name: None,
        dry_run: false,
        strict: false,
        paths: None,
        author_map: None,
    }
}

#[test]
fn the_branch_and_ref_default_from_head() {
    let repo = repo();
    let client = ServerClient::new(real_server());
    let (name, summary) = git_import(&client, &args(&repo)).unwrap();
    assert_eq!(name, "git/main");
    assert_eq!(summary.created, 2);
    assert!(client.get_ref("git/main").is_ok());
}

#[test]
fn a_named_branch_and_ref_are_used() {
    let repo = repo();
    repo.git(&["branch", "release"]);
    let client = ServerClient::new(real_server());
    let given = GitImport {
        branch: Some("release"),
        ref_name: Some("mirror"),
        ..args(&repo)
    };
    let (name, _) = git_import(&client, &given).unwrap();
    assert_eq!(name, "mirror");
    assert!(client.get_ref("mirror").is_ok());
    let by_branch = GitImport {
        branch: Some("release"),
        ..args(&repo)
    };
    let other = ServerClient::new(real_server());
    assert_eq!(git_import(&other, &by_branch).unwrap().0, "git/release");
}

#[test]
fn a_detached_head_needs_a_branch() {
    let repo = repo();
    repo.git(&["checkout", "-q", "--detach"]);
    let client = ServerClient::new(real_server());
    let error = git_import(&client, &args(&repo)).unwrap_err();
    assert!(
        matches!(&error, Error::GitFailed { message, .. } if message.contains("--branch")),
        "{error}"
    );
}

#[test]
fn paths_limits_the_import_and_a_bad_one_is_an_error() {
    let repo = repo();
    let client = ServerClient::new(real_server());
    let only_docs = GitImport {
        paths: Some("/docs/"),
        ..args(&repo)
    };
    let (_, summary) = git_import(&client, &only_docs).unwrap();
    assert_eq!(summary.created, 1, "only the first commit touches docs");
    let bad = GitImport {
        paths: Some("a//b"),
        ..args(&repo)
    };
    assert!(matches!(
        git_import(&client, &bad).unwrap_err(),
        Error::Engine(_)
    ));
}

fn with_a_submodule() -> Fixture {
    let mut repo = Fixture::new("gitimport-strict");
    repo.stage("100644", b"ok.txt", b"ok\n", None);
    repo.stage("160000", b"vendor/lib", b"", Some(&"1".repeat(40)));
    repo.commit_index("with a submodule");
    repo
}

#[test]
fn strict_refuses_before_writing_anything() {
    let repo = with_a_submodule();
    let client = ServerClient::new(real_server());
    let strict = GitImport {
        strict: true,
        ..args(&repo)
    };
    let error = git_import(&client, &strict).unwrap_err();
    assert!(matches!(error, Error::SkipsRefused { count: 1 }), "{error}");
    assert!(client.get_ref("git/main").is_err(), "nothing was written");
    let (_, summary) = git_import(&client, &args(&repo)).unwrap();
    assert_eq!(summary.skipped_total(), 1, "without --strict it imports");
}

#[test]
fn strict_dry_run_reports_the_refusal_too() {
    let repo = with_a_submodule();
    let client = ServerClient::new(real_server());
    let strict = GitImport {
        strict: true,
        dry_run: true,
        ..args(&repo)
    };
    assert!(matches!(
        git_import(&client, &strict).unwrap_err(),
        Error::SkipsRefused { .. }
    ));
}

#[test]
fn strict_passes_when_nothing_is_left_out() {
    let repo = repo();
    let client = ServerClient::new(real_server());
    let strict = GitImport {
        strict: true,
        ..args(&repo)
    };
    assert_eq!(git_import(&client, &strict).unwrap().1.created, 2);
}

#[test]
fn an_author_map_file_is_read_and_a_bad_one_fails_before_any_work() {
    let repo = repo();
    let dir = scratch("gitimport-authors");
    let good = dir.join("good");
    std::fs::write(&good, "ada@example.com = Ada Lovelace\n").unwrap();
    let client = ServerClient::new(real_server());
    let mapped = GitImport {
        author_map: Some(&good),
        ..args(&repo)
    };
    let (_, summary) = git_import(&client, &mapped).unwrap();
    let record = client.changeset(summary.tip.unwrap()).unwrap();
    assert_eq!(record.changeset.author, "Ada Lovelace");

    let bad = dir.join("bad");
    std::fs::write(&bad, "no equals sign\n").unwrap();
    let other = ServerClient::new(real_server());
    let broken = GitImport {
        author_map: Some(&bad),
        ..args(&repo)
    };
    assert!(matches!(
        git_import(&other, &broken).unwrap_err(),
        Error::BadAuthorMap { line: 1, .. }
    ));
    assert!(other.get_ref("git/main").is_err());
    let missing = dir.join("missing");
    let absent = GitImport {
        author_map: Some(&missing),
        ..args(&repo)
    };
    assert!(matches!(
        git_import(&other, &absent).unwrap_err(),
        Error::Io { .. }
    ));
}

fn summary() -> Summary {
    Summary {
        commits: 6,
        created: 5,
        without_changeset: 1,
        skipped: BTreeMap::new(),
        orphaned: 0,
        tip: Some(ObjectId::from_bytes([7; 32])),
    }
}

#[test]
fn the_report_says_what_was_imported() {
    let text = report(&summary(), "git/main", false);
    let tip = ObjectId::from_bytes([7; 32]);
    assert_eq!(
        text,
        format!(
            "imported 5 changesets from 6 commits into git/main, now at {tip}\n\
             1 commit changed nothing this import carries\n"
        )
    );
}

#[test]
fn the_report_for_a_dry_run_says_would() {
    let text = report(&summary(), "git/main", true);
    assert!(text.starts_with("would import 5 changesets from 6 commits into git/main\n"));
}

#[test]
fn the_report_for_nothing_new_says_up_to_date() {
    let nothing = Summary {
        tip: summary().tip,
        ..Summary::default()
    };
    let tip = ObjectId::from_bytes([7; 32]);
    assert_eq!(
        report(&nothing, "git/main", false),
        format!("git/main is up to date at {tip}\n")
    );
    let empty = Summary::default();
    assert_eq!(
        report(&empty, "git/main", false),
        "git/main is up to date\n"
    );
}

#[test]
fn the_report_lists_skips_by_reason_and_orphans() {
    let mut full = summary();
    full.skip(&[
        Skip {
            path: "vendor/lib".to_owned(),
            reason: Reason::Submodule,
        },
        Skip {
            path: "a".to_owned(),
            reason: Reason::Submodule,
        },
    ]);
    full.orphaned = 3;
    full.created = 1;
    full.commits = 1;
    full.without_changeset = 0;
    let text = report(&full, "r", false);
    assert!(
        text.starts_with("imported 1 changeset from 1 commit into r, now at "),
        "{text}"
    );
    assert!(
        text.contains("skipped 2 entries:\n  submodule: 2 (vendor/lib, a)\n"),
        "{text}"
    );
    assert!(
        text.ends_with("3 changesets created and not recorded after losing a race for the ref\n"),
        "{text}"
    );
    for n in 0..8 {
        full.skip(&[Skip {
            path: format!("p{n}"),
            reason: Reason::Submodule,
        }]);
    }
    assert!(report(&full, "r", false).contains(", and more)"));
    let one = Summary {
        skipped: BTreeMap::new(),
        ..Summary::default()
    };
    assert_eq!(plural(1, "entry"), "1 entry");
    assert_eq!(plural(0, "commit"), "0 commits");
    assert_eq!(report(&one, "r", false), "r is up to date\n");
}
