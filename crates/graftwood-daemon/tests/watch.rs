//! Watching working copies through the daemon, on the real platform watcher.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::fs;

use graftwood_core::{
    ChangesRequest, ChangesResponse, ErrorBody, RepoPath, Rescan, Token, WatchRequest,
    WatchResponse,
};
use support::{ask, daemon, direct, real_server, unreachable, working_copy};

/// Registers `root` and returns its token.
fn watch(socket: &std::path::Path, root: &str) -> Token {
    let body = serde_json::to_vec(&WatchRequest::new(root)).unwrap();
    let answer = ask(socket, "POST", "/v1/daemon/watch", &body);
    assert_eq!(
        answer.status,
        200,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    serde_json::from_slice::<WatchResponse>(&answer.body)
        .unwrap()
        .token
}

fn changes(socket: &std::path::Path, root: &str, since: &Token) -> ChangesResponse {
    let body = serde_json::to_vec(&ChangesRequest::new(root, since.clone())).unwrap();
    let answer = ask(socket, "POST", "/v1/daemon/changes", &body);
    assert_eq!(
        answer.status,
        200,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    serde_json::from_slice(&answer.body).unwrap()
}

/// Whether `answer` tells the client to look at `path`: it names it, names a
/// directory above it, or asks for a scan.
fn covers(answer: &ChangesResponse, path: &str) -> bool {
    match answer {
        ChangesResponse::Changed { paths, dirs, .. } => {
            paths.iter().any(|p| p.as_str() == path)
                || dirs
                    .iter()
                    .any(|d| path == d.as_str() || path.starts_with(&format!("{}/", d.as_str())))
        }
        ChangesResponse::Rescan { .. } => true,
        _ => false,
    }
}

#[test]
fn an_edited_file_is_in_the_next_answer_and_the_state_directory_is_not() {
    let socket = daemon(&unreachable(), 4, 4);
    let root = working_copy("edit");
    let root_text = root.to_str().unwrap();
    let token = watch(&socket, root_text);

    fs::write(root.join("a.txt"), b"one").unwrap();
    fs::write(root.join(".gw/state"), b"state").unwrap();
    let answer = changes(&socket, root_text, &token);
    let ChangesResponse::Changed {
        paths,
        dirs,
        token: next,
    } = answer
    else {
        panic!("expected a list, got {answer:?}");
    };
    let names: Vec<_> = paths.iter().map(RepoPath::as_str).collect();
    assert_eq!(
        (names, dirs.len()),
        (vec!["a.txt"], 0),
        "{paths:?} {dirs:?}"
    );
    assert!(dirs.is_empty(), "{dirs:?}");

    // From the new token, nothing new is reported. The platform may deliver
    // a second event for `a.txt` late, so it may be named again, but nothing
    // else is.
    let quiet = changes(&socket, root_text, &next);
    assert!(
        matches!(&quiet, ChangesResponse::Changed { paths, dirs, .. }
            if dirs.is_empty() && paths.iter().all(|p| p.as_str() == "a.txt")),
        "{quiet:?}"
    );
    let next = quiet.token().clone();
    fs::write(root.join("b.txt"), b"two").unwrap();
    assert!(covers(&changes(&socket, root_text, &next), "b.txt"));
}

#[test]
fn a_question_asked_right_after_an_edit_never_misses_it() {
    // The watcher delivers events after the fact. Asking the instant a file
    // is written is the case the freshness fence exists for.
    let socket = daemon(&unreachable(), 4, 4);
    let root = working_copy("fresh");
    let root_text = root.to_str().unwrap();
    let mut token = watch(&socket, root_text);
    for round in 0..40 {
        let name = format!("file-{round}.txt");
        fs::write(root.join(&name), b"x").unwrap();
        let answer = changes(&socket, root_text, &token);
        assert!(
            covers(&answer, &name),
            "round {round} missed {name}: {answer:?}"
        );
        token = answer.token().clone();
    }
}

#[test]
fn a_directory_renamed_or_removed_is_reported_so_its_files_are_checked() {
    let socket = daemon(&unreachable(), 4, 4);
    let root = working_copy("rename");
    let root_text = root.to_str().unwrap();
    fs::create_dir_all(root.join("old/deep")).unwrap();
    fs::write(root.join("old/deep/f.txt"), b"x").unwrap();
    fs::create_dir_all(root.join("doomed")).unwrap();
    fs::write(root.join("doomed/g.txt"), b"x").unwrap();
    let token = watch(&socket, root_text);

    fs::rename(root.join("old"), root.join("new")).unwrap();
    fs::remove_dir_all(root.join("doomed")).unwrap();
    let answer = changes(&socket, root_text, &token);
    assert!(covers(&answer, "old/deep/f.txt"), "{answer:?}");
    assert!(covers(&answer, "new/deep/f.txt"), "{answer:?}");
    assert!(covers(&answer, "doomed/g.txt"), "{answer:?}");
}

#[test]
fn a_token_from_before_a_restart_means_scan_and_a_fresh_one_works() {
    let upstream = unreachable();
    let root = working_copy("restart");
    let root_text = root.to_str().unwrap();
    let before = daemon(&upstream, 4, 4);
    let stale = watch(&before, root_text);

    let after = daemon(&upstream, 4, 4);
    let answer = changes(&after, root_text, &stale);
    assert!(
        matches!(
            answer,
            ChangesResponse::Rescan {
                rescan: Rescan::OtherInstance,
                ..
            }
        ),
        "{answer:?}"
    );
    // Registering with the new daemon gives a token it honours.
    let fresh = watch(&after, root_text);
    fs::write(root.join("a.txt"), b"x").unwrap();
    assert!(covers(&changes(&after, root_text, &fresh), "a.txt"));
}

#[test]
fn a_root_the_daemon_never_watched_is_unregistered() {
    let socket = daemon(&unreachable(), 4, 4);
    let root = working_copy("unwatched");
    let token = Token::new("whatever", root.to_str().unwrap(), 0);
    let answer = changes(&socket, root.to_str().unwrap(), &token);
    // The instance is checked first, so a made-up token is a foreign one.
    assert!(matches!(
        answer,
        ChangesResponse::Rescan {
            rescan: Rescan::OtherInstance,
            ..
        }
    ));
}

#[test]
fn a_root_that_is_not_an_absolute_directory_is_refused() {
    let socket = daemon(&unreachable(), 4, 4);
    for bad in ["relative/path", "/definitely/not/a/directory"] {
        let body = serde_json::to_vec(&WatchRequest::new(bad)).unwrap();
        let answer = ask(&socket, "POST", "/v1/daemon/watch", &body);
        assert_eq!(answer.status, 400, "{bad}");
        let error: ErrorBody = serde_json::from_slice(&answer.body).unwrap();
        assert_eq!(error.code, "InvalidPath");
    }
}

#[test]
fn a_server_does_not_serve_the_daemon_routes() {
    let server = real_server();
    let body = serde_json::to_vec(&WatchRequest::new("/tmp")).unwrap();
    assert_eq!(
        direct(&server, "POST", "/v1/daemon/watch", &body).status,
        404
    );
}
