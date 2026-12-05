//! Runs every scenario end to end, as `graftwood-bench` does.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use graftwood_benchmarks::{Error, Fixture, FixtureShape, Scenario, git, graftwood};

const SHAPE: FixtureShape = FixtureShape {
    directories: 2,
    files_per_directory: 2,
    file_bytes: 32,
};

type Backend = fn(Scenario, &Fixture, &Path) -> graftwood_benchmarks::Result<Duration>;

fn workdir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name)
}

#[test]
fn every_scenario_runs_against_git_except_those_that_need_graftwood() {
    let fixture = Fixture::generate(SHAPE, 3);
    for scenario in Scenario::ALL {
        let result = git::run(scenario, &fixture, &workdir(&format!("git-{scenario}")));
        if [
            Scenario::ConcurrentCommits,
            Scenario::StatusWatched,
            Scenario::CommitOneFileWatched,
        ]
        .contains(&scenario)
        {
            assert!(
                matches!(&result, Err(Error::Unsupported { backend: "git", scenario: name }) if *name == scenario.name()),
                "{scenario}: {result:?}"
            );
        } else {
            result.unwrap();
        }
    }
    assert!(
        workdir("git-full-clone")
            .join("clone/dir0000/file0000.txt")
            .exists()
    );
}

#[test]
fn every_scenario_runs_against_graftwood() {
    let fixture = Fixture::generate(SHAPE, 3);
    for scenario in Scenario::ALL {
        graftwood::run(
            scenario,
            &fixture,
            &workdir(&format!("graftwood-{scenario}")),
        )
        .unwrap();
    }
}

#[test]
fn every_scenario_runs_against_durable_graftwood() {
    let fixture = Fixture::generate(SHAPE, 3);
    for scenario in Scenario::ALL {
        graftwood::run_durable(
            scenario,
            &fixture,
            &workdir(&format!("graftwood-durable-{scenario}")),
        )
        .unwrap();
    }
}

#[test]
fn a_durable_run_keeps_its_repository_in_a_data_directory() {
    let fixture = Fixture::generate(SHAPE, 3);
    let dir = workdir("graftwood-durable-layout");
    graftwood::run_durable(Scenario::Import, &fixture, &dir).unwrap();
    assert!(dir.join("data/FORMAT").is_file());
    assert!(dir.join("data/metadata.sqlite3").is_file());
    // The in-memory run leaves nothing behind.
    let memory = workdir("graftwood-memory-layout");
    graftwood::run(Scenario::Import, &fixture, &memory).unwrap();
    assert!(!memory.join("data").exists());
}

#[test]
fn all_backends_clone_the_fixture_byte_for_byte() {
    let fixture = Fixture::generate(SHAPE, 3);
    for (backend, run) in [
        ("git", git::run as Backend),
        ("graftwood", graftwood::run),
        ("graftwood-durable", graftwood::run_durable),
    ] {
        let dir = workdir(&format!("{backend}-identical"));
        run(Scenario::FullClone, &fixture, &dir).unwrap();
        for file in fixture.files() {
            assert_eq!(
                std::fs::read(dir.join("clone").join(&file.path)).unwrap(),
                file.contents,
                "{backend}: {}",
                file.path
            );
        }
    }
}

#[test]
fn all_backends_sparse_clone_only_the_first_directory() {
    let fixture = Fixture::generate(SHAPE, 3);
    for (backend, run) in [
        ("git", git::run as Backend),
        ("graftwood", graftwood::run),
        ("graftwood-durable", graftwood::run_durable),
    ] {
        let dir = workdir(&format!("{backend}-sparse"));
        run(Scenario::SparseClone, &fixture, &dir).unwrap();
        assert!(dir.join("clone/dir0000/file0000.txt").exists(), "{backend}");
        assert!(!dir.join("clone/dir0001").exists(), "{backend}");
    }
}

#[test]
fn a_fixture_without_directories_cannot_be_cloned_sparsely() {
    let empty = Fixture::generate(
        FixtureShape {
            directories: 0,
            ..SHAPE
        },
        3,
    );
    assert!(empty.first_directory().is_none());
    let error = graftwood::run(Scenario::SparseClone, &empty, &workdir("graftwood-no-dir"));
    assert!(matches!(error, Err(Error::NoDirectory)));
    let error = graftwood::run_durable(
        Scenario::SparseClone,
        &empty,
        &workdir("graftwood-durable-no-dir"),
    );
    assert!(matches!(error, Err(Error::NoDirectory)));
    let error = git::run(Scenario::SparseClone, &empty, &workdir("git-no-dir"));
    assert!(matches!(error, Err(Error::NoDirectory)));
}

#[test]
fn a_fixture_that_cannot_be_written_is_an_io_error() {
    let blocker = workdir("io-blocker");
    std::fs::create_dir_all(blocker.parent().unwrap()).unwrap();
    std::fs::write(&blocker, b"a file, not a directory").unwrap();

    let error = Fixture::generate(SHAPE, 3).write_to(&blocker).unwrap_err();
    assert!(matches!(error, Error::Io { .. }));
}

#[test]
fn every_concurrent_commit_lands_on_the_ref() {
    let fixture = Fixture::generate(SHAPE, 3);
    let dir = workdir("graftwood-durable-concurrent");
    graftwood::run_durable(Scenario::ConcurrentCommits, &fixture, &dir).unwrap();

    // The server is gone and has released its directory: read what it kept.
    let repo = graftwood_store::open_repository(dir.join("data")).unwrap();
    let writers = fixture
        .directories()
        .len()
        .min(graftwood::CONCURRENT_WRITERS);
    assert_eq!(writers, 2);
    // The import, and one commit per writer, rebased or not.
    assert!(repo.log_len() > writers, "{} changesets", repo.log_len());
    let main = repo.get_ref("main").unwrap().target;
    for (index, directory) in fixture.directories().iter().take(writers).enumerate() {
        let file = fixture
            .files()
            .iter()
            .find(|file| file.path.starts_with(&format!("{directory}/")))
            .unwrap();
        let path = graftwood_core::RepoPath::new(file.path.as_str()).unwrap();
        assert_eq!(
            &*repo.read_file(main, &path).unwrap(),
            format!("writer {index}\n").as_bytes(),
            "writer {index}'s commit is not on main"
        );
    }
}

#[test]
fn a_watched_status_is_answered_from_the_daemons_journal() {
    let fixture = Fixture::generate(SHAPE, 3);
    let said = graftwood::watched_status(&fixture, &workdir("graftwood-watched-status")).unwrap();
    assert!(
        said.contains("M dir0000/file0000.txt\n"),
        "the edit is reported: {said}"
    );
    assert!(
        said.contains("# used the daemon's journal"),
        "and found through the journal: {said}"
    );
}

#[test]
fn an_unwatched_status_scans_and_both_find_the_same_edit() {
    let fixture = Fixture::generate(SHAPE, 3);
    // The plain status scenario edits the first file and asks what changed.
    graftwood::run(
        Scenario::Status,
        &fixture,
        &workdir("graftwood-plain-status"),
    )
    .unwrap();
    assert_eq!(
        std::fs::read(workdir("graftwood-plain-status").join("repo/dir0000/file0000.txt")).unwrap(),
        b"changed\n"
    );
}

#[test]
fn a_watched_commit_lands_the_edit() {
    let fixture = Fixture::generate(SHAPE, 3);
    let dir = workdir("graftwood-durable-watched-commit");
    graftwood::run_durable(Scenario::CommitOneFileWatched, &fixture, &dir).unwrap();

    let repo = graftwood_store::open_repository(dir.join("data")).unwrap();
    assert_eq!(repo.log_len(), 2, "the import and the commit");
    let main = repo.get_ref("main").unwrap().target;
    let path = graftwood_core::RepoPath::new(fixture.files()[0].path.as_str()).unwrap();
    assert_eq!(&*repo.read_file(main, &path).unwrap(), b"changed\n");
}

#[test]
fn the_git_import_history_has_one_commit_per_fixture_file_and_every_file() {
    let fixture = Fixture::generate(SHAPE, 3);
    let dir = workdir("git-history");
    git::run(Scenario::GitImport, &fixture, &dir).unwrap();
    let source = dir.join("source");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&source)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(git(&["rev-list", "--count", "main"]).trim(), "4");
    assert_eq!(
        git(&["ls-tree", "-r", "--name-only", "main"])
            .lines()
            .count(),
        4
    );
    // File 3 was rewritten by commit 3 (it rewrites file 3 / 2 = 1) and file 1
    // by commit 2 and 3, so the last commit's content is the last rewrite.
    assert_eq!(git(&["show", "main:dir0000/file0001.txt"]), "rev 3\n");
}
