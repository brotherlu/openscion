//! The daemon in front of a real server, over its Unix socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::time::{Duration, Instant};

use graftwood_core::{
    Change, ChangesetInfo, CreateChangeset, DaemonInfo, EntryKind, ErrorBody, FrameWriter,
    ObjectKind, RefValue, RepoPath, UpdateRef, object_id,
};
use support::{Stub, ask, daemon, direct, real_server, unreachable};

#[test]
fn requests_through_the_daemon_get_the_servers_answers_errors_included() {
    let server = real_server();
    let socket = daemon(&server, 4, 4);

    let blob = b"hello";
    let mut frames = FrameWriter::new();
    frames.push(object_id(ObjectKind::Blob, blob), blob);
    let frames = frames.finish();

    for (method, target, body) in [
        ("GET", "/v1/version", &b""[..]),
        ("GET", "/v1/refs/nope", &b""[..]),
        ("GET", "/v1/changesets/not-an-id", &b""[..]),
        ("POST", "/v1/changesets", &b"{not json"[..]),
        ("POST", "/v1/blobs", &frames[..]),
        ("GET", "/v1/no-such-route", &b""[..]),
    ] {
        let through = ask(&socket, method, target, body);
        let straight = direct(&server, method, target, body);
        assert_eq!(through, straight, "{method} {target}");
    }
}

#[test]
fn a_ref_written_through_the_daemon_is_read_back_through_it() {
    let server = real_server();
    let socket = daemon(&server, 4, 4);
    let blob = b"payload";
    let id = object_id(ObjectKind::Blob, blob);
    let mut frames = FrameWriter::new();
    frames.push(id, blob);
    assert_eq!(
        ask(&socket, "POST", "/v1/blobs", &frames.finish()).status,
        200
    );

    let change = Change::Upsert {
        path: RepoPath::new("a.txt").unwrap(),
        kind: EntryKind::File,
        blob: id,
    };
    let create = CreateChangeset::new(vec![], vec![change], "t", "m");
    let created = ask(
        &socket,
        "POST",
        "/v1/changesets",
        &serde_json::to_vec(&create).unwrap(),
    );
    assert_eq!(
        created.status,
        200,
        "{}",
        String::from_utf8_lossy(&created.body)
    );
    let info: ChangesetInfo = serde_json::from_slice(&created.body).unwrap();

    let swap = UpdateRef::new(None, info.id);
    let moved = ask(
        &socket,
        "POST",
        "/v1/refs/main",
        &serde_json::to_vec(&swap).unwrap(),
    );
    assert_eq!(moved.status, 200);
    let read = ask(&socket, "GET", "/v1/refs/main", b"");
    let value: RefValue = serde_json::from_slice(&read.body).unwrap();
    assert_eq!(value.target, info.id);
    assert_eq!(read, direct(&server, "GET", "/v1/refs/main", b""));

    // The second swap expects a ref that is not there any more: the server's
    // conflict comes back intact.
    let lost = ask(
        &socket,
        "POST",
        "/v1/refs/main",
        &serde_json::to_vec(&swap).unwrap(),
    );
    let body: ErrorBody = serde_json::from_slice(&lost.body).unwrap();
    assert_eq!((lost.status, body.code.as_str()), (409, "RefConflict"));
}

#[test]
fn the_daemon_says_which_upstream_it_forwards_to_and_who_it_is() {
    let server = real_server();
    let first = daemon(&server, 4, 4);
    let second = daemon(&server, 4, 4);
    let info = |socket| -> DaemonInfo {
        let answer = ask(socket, "GET", "/v1/daemon", b"");
        assert_eq!(answer.status, 200);
        serde_json::from_slice(&answer.body).unwrap()
    };
    let (first, second) = (info(&first), info(&second));
    assert_eq!(first.upstream, server);
    assert_ne!(first.instance, second.instance);
}

#[test]
fn the_daemon_is_alive_when_its_upstream_is_not() {
    let socket = daemon(&unreachable(), 4, 4);
    let answer = ask(&socket, "GET", "/healthz", b"");
    assert_eq!((answer.status, answer.body), (200, b"ok".to_vec()));
}

#[test]
fn an_unreachable_upstream_is_unavailable() {
    let socket = daemon(&unreachable(), 4, 4);
    let answer = ask(&socket, "GET", "/v1/version", b"");
    assert_eq!(answer.status, 503);
    let body: ErrorBody = serde_json::from_slice(&answer.body).unwrap();
    assert_eq!(body.code, "Unavailable");
}

#[test]
fn methods_the_server_does_not_serve_are_refused_without_asking_it() {
    let stub = Stub::start();
    let socket = daemon(&stub.base, 4, 4);
    assert_eq!(ask(&socket, "DELETE", "/v1/refs/main", b"").status, 405);
    assert_eq!(stub.arrived(), 0);
}

#[test]
fn a_daemon_at_its_bound_answers_unavailable_and_recovers() {
    let stub = Stub::start();
    let socket = daemon(&stub.base, 1, 0);

    let held = {
        let socket = socket.clone();
        std::thread::spawn(move || ask(&socket, "GET", "/v1/slow", b""))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while stub.arrived() < 1 {
        assert!(Instant::now() < deadline, "the first request never arrived");
        std::thread::sleep(Duration::from_millis(5));
    }

    let refused = ask(&socket, "GET", "/v1/other", b"");
    assert_eq!(refused.status, 503);
    let body: ErrorBody = serde_json::from_slice(&refused.body).unwrap();
    assert_eq!(body.code, "Unavailable");
    assert_eq!(
        stub.arrived(),
        1,
        "the refused request never reached the upstream"
    );

    stub.open();
    assert_eq!(held.join().unwrap().body, b"slow");
    assert_eq!(ask(&socket, "GET", "/v1/other", b"").status, 200);
}
