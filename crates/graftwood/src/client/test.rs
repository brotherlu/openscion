//! Unit tests for the server client, against real and canned servers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{
    DiffRequest, EntryKind, ListTreeRequest, LogPage, LogRequest, ObjectId, ObjectKind,
    PROTOCOL_VERSION, RepoPath, object_id,
};

use super::ServerClient;
use crate::Error;
use crate::test_support::{ODD_PATH, canned_server, history, real_server, unreachable_server};

#[test]
fn trailing_slashes_are_dropped_from_the_base_url() {
    assert_eq!(ServerClient::new("http://h:1///").base(), "http://h:1");
}

#[test]
fn info_reads_a_real_server() {
    let info = ServerClient::new(real_server()).info().unwrap();
    assert_eq!(info.protocol_version, PROTOCOL_VERSION);
    assert_eq!(info.server_version, env!("CARGO_PKG_VERSION"));
}

#[test]
fn an_unreachable_server_is_a_request_error() {
    let base = unreachable_server();
    let error = ServerClient::new(&base).info().unwrap_err();
    assert!(matches!(error, Error::Request { url, .. } if url == format!("{base}/v1/version")));
}

#[test]
fn an_error_status_is_a_request_error() {
    let error = ServerClient::new(canned_server(500, "{}"))
        .info()
        .unwrap_err();
    assert!(matches!(error, Error::Request { .. }));
}

#[test]
fn a_body_that_is_not_server_info_is_a_decode_error() {
    let error = ServerClient::new(canned_server(200, r#"{"hello":1}"#))
        .info()
        .unwrap_err();
    assert!(matches!(error, Error::Decode { .. }));
}

#[test]
fn a_server_on_another_major_protocol_is_rejected() {
    let base = canned_server(
        200,
        r#"{"server_version":"9.0.0","protocol_version":[99,0]}"#,
    );
    let error = ServerClient::new(base).info().unwrap_err();
    assert!(matches!(
        error,
        Error::IncompatibleProtocol { server: (99, 0) }
    ));
    assert_eq!(
        error.to_string(),
        format!(
            "server speaks protocol 99.0, which this client ({}.{}) cannot use",
            PROTOCOL_VERSION.0, PROTOCOL_VERSION.1
        )
    );
}

#[test]
fn an_error_body_becomes_a_server_error() {
    let base = canned_server(409, r#"{"code":"RefConflict","message":"lost"}"#);
    let error = ServerClient::new(&base).get_ref("main").unwrap_err();
    assert!(matches!(
        &error,
        Error::Server { status: 409, code, message, .. } if code == "RefConflict" && message == "lost"
    ));
    assert_eq!(
        error.to_string(),
        format!("{base}/v1/refs/main answered 409 RefConflict: lost")
    );
}

#[test]
fn a_fetch_from_an_unreachable_server_is_a_request_error() {
    let client = ServerClient::new(unreachable_server());
    assert!(matches!(
        client.fetch_objects(vec![]),
        Err(Error::Request { .. })
    ));
    assert!(matches!(
        client.upload_blobs(&[]),
        Err(Error::Request { .. })
    ));
}

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn ids(page: &LogPage) -> Vec<ObjectId> {
    page.changesets.iter().map(|summary| summary.id).collect()
}

#[test]
fn log_reads_history_by_range_and_by_path() {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    let all = client.log(&LogRequest::new(h.merge)).unwrap();
    assert_eq!(ids(&all), [h.merge, h.second, h.root]);
    assert_eq!(all.changesets[1].message, "second\n\nbody");

    let mut request = LogRequest::new(h.merge);
    request.until = Some(h.root);
    request.limit = Some(1);
    let first = client.log(&request).unwrap();
    assert_eq!((ids(&first), first.next), (vec![h.merge], Some(h.second)));

    let mut request = LogRequest::new(h.merge);
    request.path = Some(path("src"));
    assert_eq!(ids(&client.log(&request).unwrap()), [h.second, h.root]);
    request.path = Some(path(ODD_PATH));
    assert_eq!(ids(&client.log(&request).unwrap()), [h.root]);
}

#[test]
fn ancestry_reads_a_real_server() {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    assert!(client.is_ancestor(h.side, h.merge).unwrap().is_ancestor);
    assert!(!client.is_ancestor(h.side, h.second).unwrap().is_ancestor);
    assert_eq!(
        client.merge_base(h.second, h.side).unwrap().merge_base,
        h.root
    );
}

#[test]
fn diff_reads_a_real_server() {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    let mut request = DiffRequest::new(h.side, h.second);
    request.limit = Some(1);
    let page = client.diff(&request).unwrap();
    assert_eq!(page.changes.len(), 1);
    assert_eq!(page.next, Some(path("side.txt")));
    request.after = page.next;
    request.paths = vec![path("src")];
    let rest = client.diff(&request).unwrap();
    let paths: Vec<_> = rest.changes.iter().map(|c| c.path().as_str()).collect();
    assert_eq!((paths, rest.next), (vec!["src/lib.rs"], None));
}

#[test]
fn snapshot_reads_survive_reserved_characters_in_the_path() {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    let odd = path(ODD_PATH);
    let entry = client.stat(h.root, &odd).unwrap();
    assert_eq!(entry.kind, EntryKind::File);
    assert_eq!(entry.id, object_id(ObjectKind::Blob, b"odd"));
    assert_eq!(client.read_file(h.root, &odd).unwrap(), b"odd");

    let mut request = ListTreeRequest::new(h.root);
    request.path = Some(path("odd"));
    let listed = client.list_tree(&request).unwrap();
    assert_eq!(listed.entries[0].path, odd);

    let mut request = ListTreeRequest::new(h.root);
    request.recursive = true;
    request.limit = Some(1);
    request.after = Some(odd.clone());
    let page = client.list_tree(&request).unwrap();
    let paths: Vec<_> = page.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!((paths, page.next), (vec!["src/lib.rs"], None));
}

#[test]
fn a_failed_query_is_a_server_error() {
    let client = ServerClient::new(real_server());
    let h = history(&client);
    let error = client.read_file(h.root, &path("src")).unwrap_err();
    assert!(matches!(&error, Error::Server { status: 404, code, .. } if code == "NotFound"));
    let error = client.stat(h.root, &path("nope")).unwrap_err();
    assert!(matches!(&error, Error::Server { status: 404, .. }));
    let error = client
        .merge_base(ObjectId::from_bytes([7; 32]), h.root)
        .unwrap_err();
    assert!(matches!(&error, Error::Server { status: 404, .. }));
}

#[test]
fn a_file_read_from_an_unreachable_server_is_a_request_error() {
    let client = ServerClient::new(unreachable_server());
    let error = client
        .read_file(ObjectId::from_bytes([1; 32]), &path("a b"))
        .unwrap_err();
    assert!(matches!(
        error,
        Error::Request { url, .. } if url.ends_with("/files/a%20b")
    ));
}

#[test]
fn rebase_revert_and_land_reach_a_real_server() {
    use graftwood_core::{LandRequest, RebaseRequest, RevertRequest};

    use crate::test_support::branch;

    let client = ServerClient::new(real_server());
    let h = history(&client);
    let mine = branch(&client, h.merge, "mine.txt", b"mine");
    let theirs = branch(&client, h.merge, "theirs.txt", b"theirs");

    let landed = client.land(&LandRequest::new(theirs, "main")).unwrap();
    assert_eq!(
        (landed.landed, landed.moved, landed.attempts),
        (theirs, true, 1)
    );

    let rebased = client.rebase(&RebaseRequest::new(mine, theirs)).unwrap();
    assert!(rebased.created);
    assert_ne!(rebased.id, mine);

    let request = RevertRequest::new(theirs, theirs, "bot", "Revert \"theirs\"");
    let reverted = client.revert(&request).unwrap();
    assert!(reverted.created);
    let record = client.changeset(reverted.id).unwrap();
    assert_eq!(record.changeset.author, "bot");
}

#[test]
fn a_conflict_from_the_server_is_a_merge_conflict_with_its_paths() {
    use graftwood_core::{LandRequest, RebaseRequest};

    use crate::test_support::branch;

    let base = real_server();
    let client = ServerClient::new(&base);
    let h = history(&client);
    let mine = branch(&client, h.merge, "same.txt", b"mine");
    let theirs = branch(&client, h.merge, "same.txt", b"theirs");
    client.land(&LandRequest::new(theirs, "main")).unwrap();

    let expected_paths = vec![RepoPath::new("same.txt").unwrap()];
    let error = client.land(&LandRequest::new(mine, "main")).unwrap_err();
    assert!(
        matches!(&error, Error::MergeConflict { url, paths }
            if *url == format!("{base}/v1/land") && *paths == expected_paths),
        "{error:?}"
    );
    let error = client
        .rebase(&RebaseRequest::new(mine, theirs))
        .unwrap_err();
    assert!(matches!(error, Error::MergeConflict { .. }), "{error:?}");
}

#[test]
fn a_merge_conflict_names_every_path_when_displayed() {
    let base = canned_server(
        409,
        r#"{"code":"MergeConflict","message":"2 paths conflict","paths":["a.txt","src/lib.rs"]}"#,
    );
    let error = ServerClient::new(&base)
        .land(&graftwood_core::LandRequest::new(
            ObjectId::from_bytes([1; 32]),
            "main",
        ))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("{base}/v1/land answered 409 MergeConflict: 2 paths conflict: a.txt, src/lib.rs")
    );
}

#[test]
fn forwarding_relays_status_content_type_and_body_untouched() {
    let client = ServerClient::new(real_server());
    let version = client.forward_get("/v1/version").unwrap();
    assert_eq!(version.status, 200);
    assert_eq!(version.content_type.as_deref(), Some("application/json"));
    assert!(
        String::from_utf8(version.body)
            .unwrap()
            .contains("protocol_version")
    );

    // An error status is an answer, not a failure.
    let missing = client.forward_get("/v1/refs/nope").unwrap();
    assert_eq!(missing.status, 404);
    assert!(
        String::from_utf8(missing.body)
            .unwrap()
            .contains("NotFound")
    );

    let posted = client
        .forward_post("/v1/changesets", Some("application/json"), b"{not json")
        .unwrap();
    assert!((400..500).contains(&posted.status), "{}", posted.status);
}

#[test]
fn forwarding_to_an_unreachable_server_is_a_request_error() {
    let base = unreachable_server();
    let client = ServerClient::new(&base);
    assert!(matches!(
        client.forward_get("/v1/version"),
        Err(Error::Request { .. })
    ));
    assert!(matches!(
        client.forward_post("/v1/blobs", None, b""),
        Err(Error::Request { .. })
    ));
}
