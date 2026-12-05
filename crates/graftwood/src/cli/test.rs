//! Unit tests for command parsing and dispatch.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{self, Write};

use clap::Parser;
use graftwood_core::PROTOCOL_VERSION;

use super::{Cli, Command, DEFAULT_AUTHOR, DEFAULT_REF, DEFAULT_SERVER, run};
use crate::Error;
use crate::ServerClient;
use crate::test_support::{history, real_server, scratch, unreachable_server};

fn output(cli: &Cli) -> String {
    let mut out = Vec::new();
    run(cli, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn the_server_defaults_to_a_local_graftwood_server() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    assert_eq!(cli.server, DEFAULT_SERVER);
    assert_eq!(cli.command, Command::Version);
}

#[test]
fn server_is_accepted_after_the_subcommand() {
    let cli = Cli::try_parse_from(["gw", "server-info", "--server", "http://h:1"]).unwrap();
    assert_eq!(cli.server, "http://h:1");
    assert_eq!(cli.command, Command::ServerInfo);
}

#[test]
fn an_unknown_command_is_rejected() {
    assert!(Cli::try_parse_from(["gw", "frobnicate"]).is_err());
}

#[test]
fn version_prints_the_client_and_protocol_versions() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    let (major, minor) = PROTOCOL_VERSION;
    assert_eq!(
        output(&cli),
        format!(
            "gw {} (protocol {major}.{minor})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn server_info_prints_what_the_server_reports() {
    let base = real_server();
    let cli = Cli::try_parse_from(["gw", "--server", &base, "server-info"]).unwrap();
    let (major, minor) = PROTOCOL_VERSION;
    assert_eq!(
        output(&cli),
        format!(
            "{base}: graftwood-server {} (protocol {major}.{minor})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn server_info_fails_when_the_server_is_unreachable() {
    let cli =
        Cli::try_parse_from(["gw", "--server", &unreachable_server(), "server-info"]).unwrap();
    assert!(matches!(
        run(&cli, &mut Vec::new()),
        Err(Error::Request { .. })
    ));
}

struct BrokenPipe;

impl Write for BrokenPipe {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_failed_write_is_an_output_error() {
    let cli = Cli::try_parse_from(["gw", "version"]).unwrap();
    let error = run(&cli, &mut BrokenPipe).unwrap_err();
    assert!(matches!(error, Error::Output(_)));
    assert!(error.to_string().starts_with("cannot write output: "));

    let cli = Cli::try_parse_from(["gw", "--server", &real_server(), "server-info"]).unwrap();
    assert!(matches!(run(&cli, &mut BrokenPipe), Err(Error::Output(_))));
}

#[test]
fn import_commit_and_clone_run_from_the_command_line() {
    let base = real_server();
    let source = scratch("cli-source");
    std::fs::write(source.join("a.txt"), b"a").unwrap();
    let dir = source.to_str().unwrap();

    let cli = Cli::try_parse_from(["gw", "--server", &base, "import", dir]).unwrap();
    assert!(output(&cli).starts_with("imported 1 files as "));

    std::fs::write(source.join("b.txt"), b"b").unwrap();
    let cli = Cli::try_parse_from(["gw", "commit", "-m", "add b", "--dir", dir]).unwrap();
    assert!(output(&cli).starts_with("committed 1 changes as "));

    let dest = scratch("cli-clone").join("copy");
    let dest = dest.to_str().unwrap();
    let cli =
        Cli::try_parse_from(["gw", "--server", &base, "clone", dest, "--path", "b.txt"]).unwrap();
    assert!(output(&cli).starts_with("cloned 1 files of "));
}

#[test]
fn clone_rejects_an_invalid_path() {
    let cli = Cli::try_parse_from(["gw", "clone", "x", "--path", "../up"]).unwrap();
    assert!(matches!(run(&cli, &mut Vec::new()), Err(Error::Engine(_))));
}

#[test]
fn commands_default_their_ref_and_author() {
    let cli = Cli::try_parse_from(["gw", "import"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Import {
            dir: ".".into(),
            ref_name: DEFAULT_REF.to_owned(),
            message: "import".to_owned(),
            author: std::env::var("GRAFTWOOD_AUTHOR").unwrap_or_else(|_| DEFAULT_AUTHOR.to_owned()),
        }
    );
}

fn gw(args: &[&str]) -> String {
    output(&Cli::try_parse_from(std::iter::once("gw").chain(args.iter().copied())).unwrap())
}

#[test]
fn status_prints_one_line_per_change_and_nothing_when_clean() {
    let base = real_server();
    let dir = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    let source = scratch("status-source");
    std::fs::write(source.join("a.txt"), b"a\n").unwrap();
    std::fs::write(source.join("b.txt"), b"b\n").unwrap();
    gw(&["--server", &base, "import", &dir(&source)]);
    assert_eq!(gw(&["status", "--dir", &dir(&source)]), "");

    std::fs::write(source.join("a.txt"), b"changed\n").unwrap();
    std::fs::remove_file(source.join("b.txt")).unwrap();
    std::fs::write(source.join("c.txt"), b"c\n").unwrap();
    assert_eq!(
        gw(&["status", "--dir", &dir(&source)]),
        "M a.txt\nD b.txt\nA c.txt\n"
    );
}

#[test]
fn status_verbose_says_how_the_tree_was_examined() {
    let base = real_server();
    let dir = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    let source = scratch("verbose-source");
    std::fs::write(source.join("a.txt"), b"a\n").unwrap();
    gw(&["--server", &base, "import", &dir(&source)]);
    std::fs::write(source.join("b.txt"), b"b\n").unwrap();

    let direct = gw(&["--no-daemon", "status", "--verbose", "--dir", &dir(&source)]);
    assert_eq!(direct, "A b.txt\n# scanned the whole tree: no daemon\n");

    let socket = crate::test_support::daemon_for(&base);
    let sock = socket.to_str().unwrap();
    let through = gw(&[
        "--daemon",
        sock,
        "--journal-min-files",
        "0",
        "--server",
        &base,
        "status",
        "--verbose",
        "--dir",
        &dir(&source),
    ]);
    // The first look through a daemon has no token yet.
    assert_eq!(
        through,
        "A b.txt\n# scanned the whole tree: no token stored yet\n"
    );
}

#[test]
fn update_reports_what_it_took_in_and_what_collides() {
    let base = real_server();
    let dir = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    let source = scratch("update-source");
    std::fs::write(source.join("a.txt"), b"a\n").unwrap();
    gw(&["--server", &base, "import", &dir(&source)]);
    let theirs = scratch("update-theirs");
    gw(&["--server", &base, "clone", &dir(&theirs)]);
    std::fs::write(theirs.join("a.txt"), b"theirs\n").unwrap();
    std::fs::write(theirs.join("b.txt"), b"b\n").unwrap();
    gw(&["commit", "-m", "theirs", "--dir", &dir(&theirs)]);

    assert_eq!(
        gw(&["update", "--dir", &dir(&theirs)]),
        "Already up to date\n"
    );
    std::fs::write(source.join("a.txt"), b"mine\n").unwrap();
    let cli = Cli::try_parse_from(["gw", "update", "--dir", &dir(&source)]).unwrap();
    let error = run(&cli, &mut Vec::new()).unwrap_err();
    assert!(matches!(error, Error::UpdateConflict { .. }), "{error:?}");
    assert!(error.to_string().contains("a.txt"), "{error}");

    std::fs::write(source.join("a.txt"), b"a\n").unwrap();
    let out = gw(&["update", "--dir", &dir(&source)]);
    assert!(out.starts_with("updated 2 changes to "), "{out}");
}

#[test]
fn log_prints_one_line_per_changeset() {
    let base = real_server();
    let h = history(&ServerClient::new(&base));
    let (merge, second, root) = (
        h.merge.to_string(),
        h.second.to_string(),
        h.root.to_string(),
    );
    assert_eq!(
        gw(&["--server", &base, "log"]),
        format!("{merge} merge\n{second} second\n{root} root\n")
    );
    assert_eq!(
        gw(&["--server", &base, "log", &second, "--until", &root]),
        format!("{second} second\n")
    );
    assert_eq!(
        gw(&["--server", &base, "log", "--path", "src"]),
        format!("{second} second\n{root} root\n")
    );
}

#[test]
fn diff_prints_one_line_per_change() {
    let base = real_server();
    let h = history(&ServerClient::new(&base));
    let side = h.side.to_string();
    assert_eq!(
        gw(&["--server", &base, "diff", &side, "main"]),
        "D side.txt\nU src/lib.rs\n"
    );
    assert_eq!(
        gw(&[
            "--server", &base, "diff", &side, "main", "--path", "src", "--path", "x"
        ]),
        "U src/lib.rs\n"
    );
}

#[test]
fn log_and_diff_default_and_check_their_arguments() {
    let cli = Cli::try_parse_from(["gw", "log"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Log {
            from: DEFAULT_REF.to_owned(),
            until: None,
            path: None,
        }
    );
    let bad = Cli::try_parse_from(["gw", "log", "--path", "a//b"]).unwrap();
    assert!(matches!(run(&bad, &mut Vec::new()), Err(Error::Engine(_))));
    let bad = Cli::try_parse_from(["gw", "diff", "a", "b", "--path", ".."]).unwrap();
    assert!(matches!(run(&bad, &mut Vec::new()), Err(Error::Engine(_))));
    assert!(Cli::try_parse_from(["gw", "diff", "a"]).is_err());
}

use crate::test_support::branch;

/// The changeset id on the first line of `gw` output.
fn first_id(text: &str) -> graftwood_core::ObjectId {
    text.lines().next().unwrap().parse().unwrap()
}

#[test]
fn land_revert_and_rebase_default_their_arguments() {
    let cli = Cli::try_parse_from(["gw", "land", "abc"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Land {
            changeset: "abc".to_owned(),
            ref_name: DEFAULT_REF.to_owned(),
        }
    );
    let cli = Cli::try_parse_from(["gw", "revert", "abc"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Revert {
            changeset: "abc".to_owned(),
            ref_name: DEFAULT_REF.to_owned(),
            message: None,
            author: std::env::var("GRAFTWOOD_AUTHOR").unwrap_or_else(|_| DEFAULT_AUTHOR.to_owned()),
        }
    );
    let cli =
        Cli::try_parse_from(["gw", "revert", "abc", "--ref", "release/1", "-m", "undo"]).unwrap();
    assert!(matches!(
        cli.command,
        Command::Revert { ref ref_name, message: Some(ref m), .. }
            if ref_name == "release/1" && m == "undo"
    ));
    let cli = Cli::try_parse_from(["gw", "rebase", "abc", "main"]).unwrap();
    assert_eq!(
        cli.command,
        Command::Rebase {
            changeset: "abc".to_owned(),
            onto: "main".to_owned(),
        }
    );
    assert!(Cli::try_parse_from(["gw", "rebase", "abc"]).is_err());
    assert!(Cli::try_parse_from(["gw", "land"]).is_err());
}

#[test]
fn rebase_prints_the_rebased_id() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let mine = branch(&client, h.merge, "mine.txt", b"mine");
    let theirs = branch(&client, h.merge, "theirs.txt", b"theirs");

    let printed = gw(&[
        "--server",
        &base,
        "rebase",
        &mine.to_string(),
        &theirs.to_string(),
    ]);
    let rebased = first_id(&printed);
    assert_eq!(printed, format!("{rebased}\n"));
    assert_ne!(rebased, mine);
    assert_eq!(
        client.changeset(rebased).unwrap().changeset.parents,
        [theirs]
    );

    // A changeset already on its target prints itself; a ref name works.
    let printed = gw(&[
        "--server",
        &base,
        "rebase",
        &mine.to_string(),
        &h.merge.to_string(),
    ]);
    assert_eq!(printed, format!("{mine}\n"));
    let printed = gw(&["--server", &base, "rebase", &theirs.to_string(), "main"]);
    assert_eq!(printed, format!("{theirs}\n"));
}

#[test]
fn land_moves_the_ref_and_says_when_nothing_moved() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let mine = branch(&client, h.merge, "mine.txt", b"mine");
    let theirs = branch(&client, h.merge, "theirs.txt", b"theirs");

    assert_eq!(
        gw(&["--server", &base, "land", &theirs.to_string()]),
        format!("landed {theirs} on main at version 2\n")
    );
    // `mine` lost the race, so a rebased copy lands.
    let printed = gw(&["--server", &base, "land", &mine.to_string()]);
    let tip = client.get_ref("main").unwrap();
    assert_eq!(tip.version, 3);
    assert_eq!(
        printed,
        format!("landed {} on main at version 3\n", tip.target)
    );
    assert_ne!(tip.target, mine);
    // Its content is there now.
    assert_eq!(
        gw(&["--server", &base, "land", &mine.to_string()]),
        format!("main already holds {}\n", tip.target)
    );
    // Another ref lands independently.
    client
        .update_ref("release", graftwood_core::UpdateRef::new(None, h.merge))
        .unwrap();
    let printed = gw(&[
        "--server",
        &base,
        "land",
        &theirs.to_string(),
        "--ref",
        "release",
    ]);
    assert_eq!(
        printed,
        format!("landed {theirs} on release at version 2\n")
    );
}

#[test]
fn a_conflicting_land_fails_with_the_paths() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let mine = branch(&client, h.merge, "same.txt", b"mine");
    let theirs = branch(&client, h.merge, "same.txt", b"theirs");
    gw(&["--server", &base, "land", &theirs.to_string()]);
    let before = client.get_ref("main").unwrap();

    let cli = Cli::try_parse_from(["gw", "--server", &base, "land", &mine.to_string()]).unwrap();
    let error = run(&cli, &mut Vec::new()).unwrap_err();
    assert!(
        matches!(&error, Error::MergeConflict { paths, .. } if paths.len() == 1),
        "{error:?}"
    );
    assert!(error.to_string().ends_with("1 path conflicts: same.txt"));
    assert_eq!(client.get_ref("main").unwrap(), before);
}

#[test]
fn revert_undoes_a_changeset_on_the_ref_and_lands_it() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let id = h.second.to_string();

    let printed = gw(&["--server", &base, "revert", &id, "--author", "bot"]);
    let tip = client.get_ref("main").unwrap();
    assert_eq!(
        printed,
        format!("reverted {id} as {} on main\n", tip.target)
    );
    let record = client.changeset(tip.target).unwrap();
    assert_eq!(record.changeset.author, "bot");
    // The default message quotes the subject, the first line only.
    assert_eq!(record.changeset.message, "Revert \"second\"");
    assert_eq!(record.changeset.metadata["reverts"], id);
    assert_eq!(
        client
            .read_file(
                tip.target,
                &graftwood_core::RepoPath::new("src/lib.rs").unwrap()
            )
            .unwrap(),
        b"v1"
    );

    // Done already: nothing to revert.
    assert_eq!(
        gw(&["--server", &base, "revert", &id]),
        format!("main already undoes {id}\n")
    );
}

#[test]
fn revert_takes_a_message_and_conflicts_with_later_edits() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let edited = branch(&client, h.merge, "src/lib.rs", b"v3");
    gw(&["--server", &base, "land", &edited.to_string()]);
    let id = edited.to_string();
    gw(&["--server", &base, "revert", &id, "-m", "back out v3"]);
    let tip = client.get_ref("main").unwrap();
    assert_eq!(
        client.changeset(tip.target).unwrap().changeset.message,
        "back out v3"
    );

    // Edit the file again; reverting the first edit now conflicts.
    let again = branch(&client, tip.target, "src/lib.rs", b"v4");
    gw(&["--server", &base, "land", &again.to_string()]);
    let cli = Cli::try_parse_from(["gw", "--server", &base, "revert", &id]).unwrap();
    let error = run(&cli, &mut Vec::new()).unwrap_err();
    assert!(matches!(error, Error::MergeConflict { .. }), "{error:?}");
}

#[test]
fn revert_of_a_missing_ref_fails() {
    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let cli = Cli::try_parse_from([
        "gw",
        "--server",
        &base,
        "revert",
        &h.second.to_string(),
        "--ref",
        "nope",
    ])
    .unwrap();
    assert!(matches!(
        run(&cli, &mut Vec::new()),
        Err(Error::Server { status: 404, .. })
    ));
}

#[test]
fn commit_says_when_it_landed_rebased_and_what_it_took_in() {
    let base = real_server();
    let source = scratch("cli-race-source");
    std::fs::write(source.join("a.txt"), b"a").unwrap();
    let dir = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    gw(&["--server", &base, "import", &dir(&source)]);
    let one = scratch("cli-race-one").join("copy");
    let two = scratch("cli-race-two").join("copy");
    for dest in [&one, &two] {
        gw(&["--server", &base, "clone", &dir(dest)]);
    }
    std::fs::write(one.join("one.txt"), b"1").unwrap();
    std::fs::write(two.join("two.txt"), b"2").unwrap();

    let first = gw(&["commit", "-m", "one", "--dir", &dir(&one)]);
    assert!(first.starts_with("committed 1 changes as "), "{first}");
    assert!(!first.contains("landed as"), "{first}");

    let second = gw(&["commit", "-m", "two", "--dir", &dir(&two)]);
    assert!(second.starts_with("committed 1 changes as "), "{second}");
    assert!(
        second.trim_end().ends_with("with 1 changes from others"),
        "{second}"
    );
    assert!(second.contains(", landed as "), "{second}");
    assert_eq!(std::fs::read(two.join("one.txt")).unwrap(), b"1");
}

#[test]
fn a_conflicting_commit_fails_with_the_paths_and_the_changeset() {
    let base = real_server();
    let source = scratch("cli-conflict-source");
    std::fs::write(source.join("a.txt"), b"a").unwrap();
    let dir = |path: &std::path::Path| path.to_str().unwrap().to_owned();
    gw(&["--server", &base, "import", &dir(&source)]);
    let one = scratch("cli-conflict-one").join("copy");
    let two = scratch("cli-conflict-two").join("copy");
    for dest in [&one, &two] {
        gw(&["--server", &base, "clone", &dir(dest)]);
    }
    std::fs::write(one.join("a.txt"), b"one").unwrap();
    std::fs::write(two.join("a.txt"), b"two").unwrap();
    gw(&["commit", "-m", "one", "--dir", &dir(&one)]);

    let cli = Cli::try_parse_from(["gw", "commit", "-m", "two", "--dir", &dir(&two)]).unwrap();
    let error = run(&cli, &mut Vec::new()).unwrap_err();
    assert!(matches!(error, Error::CommitConflict { .. }), "{error:?}");
    assert!(
        error.to_string().contains("1 path conflicts: a.txt"),
        "{error}"
    );
    // The working copy keeps the committer's own edit.
    assert_eq!(std::fs::read(two.join("a.txt")).unwrap(), b"two");
}

#[test]
fn git_import_takes_a_repository_and_its_options() {
    let cli = Cli::try_parse_from([
        "gw",
        "git",
        "import",
        "/some/repo",
        "--branch",
        "release",
        "--ref",
        "mirror",
        "--dry-run",
        "--strict",
        "--paths",
        "src",
        "--author-map",
        "authors.txt",
    ])
    .unwrap();
    assert_eq!(
        cli.command,
        Command::Git {
            command: super::GitCommand::Import {
                repo: "/some/repo".into(),
                branch: Some("release".to_owned()),
                ref_name: Some("mirror".to_owned()),
                dry_run: true,
                strict: true,
                paths: Some("src".to_owned()),
                author_map: Some("authors.txt".into()),
            }
        }
    );
    let plain = Cli::try_parse_from(["gw", "git", "import", "r"]).unwrap();
    assert_eq!(
        plain.command,
        Command::Git {
            command: super::GitCommand::Import {
                repo: "r".into(),
                branch: None,
                ref_name: None,
                dry_run: false,
                strict: false,
                paths: None,
                author_map: None,
            }
        }
    );
}
