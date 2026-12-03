//! Tests for the API routes, over a real socket.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::http::StatusCode;
use graftwood_core::{
    Change, ChangesetInfo, ChangesetRecord, CreateChangeset, DiffPage, DiffRequest, EntryKind,
    ErrorBody, FetchObjects, FrameWriter, IsAncestorResponse, LogPage, MergeBaseResponse, ObjectId,
    ObjectKind, RefValue, RepoPath, StatEntry, StoredObjects, TreePage, UpdateRef, decode_frames,
    decode_tree, object_id,
};
use serde_json::Value;

use super::ApiError;
use crate::{Server, ServerConfig};

/// Starts a server on its own runtime thread and returns its base URL.
fn start() -> String {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let server = Server::bind(&ServerConfig::new("127.0.0.1:0".parse().unwrap()))
                .await
                .unwrap();
            sender.send(server.local_addr()).unwrap();
            server.serve(std::future::pending()).await.unwrap();
        });
    });
    format!("http://{}", receiver.recv().unwrap())
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

fn post_json(url: &str, body: &impl serde::Serialize) -> (u16, Value) {
    let mut response = agent().post(url).send_json(body).unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_json().unwrap(),
    )
}

fn get_json(url: &str) -> (u16, Value) {
    let mut response = agent().get(url).call().unwrap();
    (
        response.status().as_u16(),
        response.body_mut().read_json().unwrap(),
    )
}

fn upload(base: &str, blobs: &[&[u8]]) -> Vec<ObjectId> {
    let mut frames = FrameWriter::new();
    for blob in blobs {
        frames.push(object_id(ObjectKind::Blob, blob), blob);
    }
    let mut response = agent()
        .post(format!("{base}/v1/blobs"))
        .send(&frames.finish()[..])
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    response
        .body_mut()
        .read_json::<StoredObjects>()
        .unwrap()
        .ids
}

fn create(base: &str, request: &CreateChangeset) -> ChangesetInfo {
    let (status, body) = post_json(&format!("{base}/v1/changesets"), request);
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

fn file(path: &str, blob: ObjectId) -> Change {
    Change::Upsert {
        path: RepoPath::new(path).unwrap(),
        kind: EntryKind::File,
        blob,
    }
}

#[test]
fn a_client_can_upload_commit_move_a_ref_and_fetch_the_snapshot() {
    let base = start();
    let ids = upload(&base, &[b"one", b"two"]);
    assert_eq!(ids[0], object_id(ObjectKind::Blob, b"one"));

    let request = CreateChangeset::new(
        vec![],
        vec![file("a/one.txt", ids[0]), file("two.txt", ids[1])],
        "test",
        "init",
    );
    let info = create(&base, &request);

    let (status, body) = post_json(
        &format!("{base}/v1/refs/main"),
        &UpdateRef::new(None, info.id),
    );
    assert_eq!(status, 200);
    let main: RefValue = serde_json::from_value(body).unwrap();
    assert_eq!((main.target, main.version), (info.id, 1));

    let (status, body) = get_json(&format!("{base}/v1/refs/main"));
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_value::<RefValue>(body).unwrap(), main);

    let (status, body) = get_json(&format!("{base}/v1/changesets/{}", info.id));
    assert_eq!(status, 200);
    let record: ChangesetRecord = serde_json::from_value(body).unwrap();
    assert_eq!(record.info, info);

    let mut response = agent()
        .post(format!("{base}/v1/objects"))
        .send_json(FetchObjects::new(vec![info.root_tree, ids[1]]))
        .unwrap();
    assert_eq!(
        response.headers()["content-type"],
        "application/octet-stream"
    );
    let bytes = response.body_mut().read_to_vec().unwrap();
    let frames = decode_frames(&bytes).unwrap();
    assert_eq!(frames.len(), 2);
    let root = decode_tree(frames[0].1).unwrap();
    assert_eq!(root[0].name, "a");
    assert_eq!(frames[1], (ids[1], &b"two"[..]));
}

#[test]
fn refs_with_slashes_in_their_names_are_routed() {
    let base = start();
    let ids = upload(&base, &[b"x"]);
    let info = create(
        &base,
        &CreateChangeset::new(vec![], vec![file("x", ids[0])], "t", "m"),
    );
    let (status, body) = post_json(
        &format!("{base}/v1/refs/release/1.0"),
        &UpdateRef::new(None, info.id),
    );
    assert_eq!(status, 200);
    assert_eq!(body["name"], "release/1.0");
}

fn error(status_and_body: (u16, Value)) -> (u16, String) {
    let (status, body) = status_and_body;
    (
        status,
        serde_json::from_value::<ErrorBody>(body).unwrap().code,
    )
}

#[test]
fn failures_map_to_status_codes_and_error_bodies() {
    let base = start();
    let ghost = ObjectId::from_bytes([7; 32]);

    assert_eq!(
        error(get_json(&format!("{base}/v1/refs/main"))),
        (404, "NotFound".to_owned())
    );
    assert_eq!(
        error(get_json(&format!("{base}/v1/changesets/{ghost}"))),
        (404, "NotFound".to_owned())
    );
    assert_eq!(
        error(get_json(&format!("{base}/v1/changesets/not-an-id"))),
        (400, "InvalidArgument".to_owned())
    );
    assert_eq!(
        error(post_json(
            &format!("{base}/v1/objects"),
            &FetchObjects::new(vec![ghost])
        )),
        (404, "NotFound".to_owned())
    );
    let request = CreateChangeset::new(vec![], vec![file("x", ghost)], "t", "m");
    assert_eq!(
        error(post_json(&format!("{base}/v1/changesets"), &request)),
        (404, "NotFound".to_owned())
    );

    let ids = upload(&base, &[b"x"]);
    let info = create(
        &base,
        &CreateChangeset::new(vec![], vec![file("x", ids[0])], "t", "m"),
    );
    let swap = UpdateRef::new(Some(info.id), info.id);
    assert_eq!(
        error(post_json(&format!("{base}/v1/refs/main"), &swap)),
        (409, "RefConflict".to_owned())
    );
}

#[test]
fn uploads_with_a_wrong_id_or_a_truncated_frame_are_rejected() {
    let base = start();
    let mut frames = FrameWriter::new();
    frames.push(ObjectId::from_bytes([1; 32]), b"lies");
    let mut response = agent()
        .post(format!("{base}/v1/blobs"))
        .send(&frames.finish()[..])
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);
    let body: ErrorBody = response.body_mut().read_json().unwrap();
    assert_eq!(body.code, "CorruptObject");

    let mut response = agent()
        .post(format!("{base}/v1/blobs"))
        .send(&[1u8, 2, 3][..])
        .unwrap();
    assert_eq!(response.status().as_u16(), 400);
    let body: ErrorBody = response.body_mut().read_json().unwrap();
    assert_eq!(body.code, "Malformed");
}

#[test]
fn engine_errors_other_than_lookups_and_conflicts_are_bad_requests() {
    let error = ApiError::from(graftwood_core::Error::InvalidChange {
        path: "a".to_owned(),
        rule: "path changed twice",
    });
    let (status, body) = error.parts();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body.code, "InvalidChange");
}

// History, snapshot, and diff routes.

/// A small history over a real server:
///
/// ```text
/// root ── second ── merge      (merge's parents: second, side)
///    └── side ────────┘
/// ```
///
/// `root` holds `README.md`, `docs/read me.md`, and `src/lib.rs`; `second`
/// rewrites `src/lib.rs`; `side` adds `side.txt`.
struct History {
    base: String,
    root: ChangesetInfo,
    second: ChangesetInfo,
    side: ChangesetInfo,
    merge: ChangesetInfo,
}

fn history() -> History {
    let base = start();
    let ids = upload(&base, &[b"readme", b"notes", b"v1", b"v2", b"side"]);
    let root = create(
        &base,
        &CreateChangeset::new(
            vec![],
            vec![
                file("README.md", ids[0]),
                file("docs/read me.md", ids[1]),
                file("src/lib.rs", ids[2]),
            ],
            "test",
            "root",
        ),
    );
    let second = create(
        &base,
        &CreateChangeset::new(
            vec![root.id],
            vec![file("src/lib.rs", ids[3])],
            "test",
            "second",
        ),
    );
    let side = create(
        &base,
        &CreateChangeset::new(
            vec![root.id],
            vec![file("side.txt", ids[4])],
            "test",
            "side",
        ),
    );
    let merge = create(
        &base,
        &CreateChangeset::new(vec![second.id, side.id], vec![], "test", "merge"),
    );
    History {
        base,
        root,
        second,
        side,
        merge,
    }
}

fn get_bytes(url: &str) -> (u16, String, Vec<u8>) {
    let mut response = agent().get(url).call().unwrap();
    let content_type = response.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_owned();
    (
        response.status().as_u16(),
        content_type,
        response.body_mut().read_to_vec().unwrap(),
    )
}

fn ok<T: serde::de::DeserializeOwned>(status_and_body: (u16, Value)) -> T {
    let (status, body) = status_and_body;
    assert_eq!(status, 200, "{body}");
    serde_json::from_value(body).unwrap()
}

fn ids(page: &LogPage) -> Vec<ObjectId> {
    page.changesets.iter().map(|summary| summary.id).collect()
}

#[test]
fn log_pages_the_first_parent_history() {
    let h = history();
    let page: LogPage = ok(get_json(&format!("{}/v1/log?from={}", h.base, h.merge.id)));
    assert_eq!(ids(&page), [h.merge.id, h.second.id, h.root.id]);
    assert_eq!(page.changesets[1].message, "second");
    assert_eq!(page.changesets[0].generation, 3);

    let first: LogPage = ok(get_json(&format!(
        "{}/v1/log?from={}&limit=1",
        h.base, h.merge.id
    )));
    assert_eq!(ids(&first), [h.merge.id]);
    let next = first.next.unwrap();
    let rest: LogPage = ok(get_json(&format!(
        "{}/v1/log?from={next}&until={}",
        h.base, h.root.id
    )));
    assert_eq!(ids(&rest), [h.second.id]);
    assert_eq!(rest.next, None);
}

#[test]
fn log_with_a_path_returns_the_changesets_that_changed_it() {
    let h = history();
    let page: LogPage = ok(get_json(&format!(
        "{}/v1/log?from={}&path=src",
        h.base, h.merge.id
    )));
    assert_eq!(ids(&page), [h.second.id, h.root.id]);
    let side: LogPage = ok(get_json(&format!(
        "{}/v1/log?from={}&path=side.txt",
        h.base, h.merge.id
    )));
    assert_eq!(
        ids(&side),
        [],
        "the side branch is not on the first-parent line"
    );
}

#[test]
fn ancestry_routes_answer_is_ancestor_and_merge_base() {
    let h = history();
    let yes: IsAncestorResponse = ok(get_json(&format!(
        "{}/v1/ancestry/is-ancestor?ancestor={}&descendant={}",
        h.base, h.side.id, h.merge.id
    )));
    assert!(yes.is_ancestor);
    let no: IsAncestorResponse = ok(get_json(&format!(
        "{}/v1/ancestry/is-ancestor?ancestor={}&descendant={}",
        h.base, h.side.id, h.second.id
    )));
    assert!(!no.is_ancestor);
    let base: MergeBaseResponse = ok(get_json(&format!(
        "{}/v1/ancestry/merge-base?a={}&b={}",
        h.base, h.second.id, h.side.id
    )));
    assert_eq!(base.merge_base, h.root.id);
}

#[test]
fn diff_returns_the_changes_between_two_snapshots() {
    let h = history();
    let page: DiffPage = ok(post_json(
        &format!("{}/v1/diff", h.base),
        &DiffRequest::new(h.root.id, h.merge.id),
    ));
    let paths: Vec<_> = page.changes.iter().map(|c| c.path().as_str()).collect();
    assert_eq!(paths, ["src/lib.rs"], "the merge's first parent is second");

    let mut request = DiffRequest::new(h.side.id, h.second.id);
    request.limit = Some(1);
    let page: DiffPage = ok(post_json(&format!("{}/v1/diff", h.base), &request));
    assert_eq!(page.changes.len(), 1);
    assert_eq!(page.next.unwrap().as_str(), "side.txt");
}

#[test]
fn stat_and_files_read_a_snapshot_by_path() {
    let h = history();
    let entry: StatEntry = ok(get_json(&format!(
        "{}/v1/changesets/{}/stat/src/lib.rs",
        h.base, h.second.id
    )));
    assert_eq!(entry.kind, EntryKind::File);
    assert_eq!(entry.id, object_id(ObjectKind::Blob, b"v2"));
    let dir: StatEntry = ok(get_json(&format!(
        "{}/v1/changesets/{}/stat/docs",
        h.base, h.root.id
    )));
    assert_eq!(dir.kind, EntryKind::Tree);

    let (status, content_type, bytes) = get_bytes(&format!(
        "{}/v1/changesets/{}/files/docs/read%20me.md",
        h.base, h.root.id
    ));
    assert_eq!(status, 200);
    assert_eq!(content_type, "application/octet-stream");
    assert_eq!(bytes, b"notes");
}

#[test]
fn tree_lists_a_directory_and_pages_a_recursive_listing() {
    let h = history();
    let root: TreePage = ok(get_json(&format!(
        "{}/v1/changesets/{}/tree",
        h.base, h.root.id
    )));
    let names: Vec<_> = root.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["README.md", "docs", "src"]);

    let first: TreePage = ok(get_json(&format!(
        "{}/v1/changesets/{}/tree?recursive=true&limit=2",
        h.base, h.root.id
    )));
    let names: Vec<_> = first.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["README.md", "docs/read me.md"]);
    let after = first.next.unwrap();
    let rest: TreePage = ok(get_json(&format!(
        "{}/v1/changesets/{}/tree?recursive=true&limit=2&after={}",
        h.base,
        h.root.id,
        after.as_str().replace(' ', "%20")
    )));
    let names: Vec<_> = rest.entries.iter().map(|e| e.path.as_str()).collect();
    assert_eq!(names, ["src/lib.rs"]);
    assert_eq!(rest.next, None);

    let src: TreePage = ok(get_json(&format!(
        "{}/v1/changesets/{}/tree/src",
        h.base, h.second.id
    )));
    assert_eq!(src.entries[0].path.as_str(), "src/lib.rs");
}

#[test]
fn query_failures_map_to_status_codes_and_error_bodies() {
    let h = history();
    let at = |route: &str| format!("{}/v1/changesets/{}/{route}", h.base, h.root.id);
    let not_found = (404, "NotFound".to_owned());
    assert_eq!(error(get_json(&at("stat/nope"))), not_found);
    assert_eq!(error(get_json(&at("files/docs"))), not_found, "a directory");
    assert_eq!(error(get_json(&at("tree/README.md"))), not_found, "a file");
    assert_eq!(
        error(get_json(&at("stat/src/"))),
        (400, "InvalidPath".to_owned())
    );
    assert_eq!(
        error(get_json(&format!(
            "{}/v1/changesets/not-an-id/stat/x",
            h.base
        ))),
        (400, "InvalidArgument".to_owned())
    );
    assert_eq!(
        error(get_json(&format!(
            "{}/v1/log?from={}&until={}",
            h.base, h.merge.id, h.side.id
        ))),
        (400, "NotOnFirstParentLine".to_owned())
    );
    assert_eq!(
        error(get_json(&format!(
            "{}/v1/log?from={}&limit=0",
            h.base, h.merge.id
        ))),
        (400, "LimitExceeded".to_owned())
    );
    let ghost = ObjectId::from_bytes([7; 32]);
    assert_eq!(
        error(get_json(&format!(
            "{}/v1/ancestry/merge-base?a={ghost}&b={}",
            h.base, h.root.id
        ))),
        not_found
    );
    assert_eq!(
        error(post_json(
            &format!("{}/v1/diff", h.base),
            &DiffRequest::new(ghost, h.root.id)
        )),
        not_found
    );
}

#[test]
fn query_errors_have_deliberate_statuses() {
    let cases = [
        (
            ApiError::from(graftwood_core::Error::LimitExceeded { limit: 10_000 }),
            StatusCode::BAD_REQUEST,
            "LimitExceeded",
        ),
        (
            ApiError::from(graftwood_core::Error::NotOnFirstParentLine {
                until: ObjectId::from_bytes([1; 32]),
            }),
            StatusCode::BAD_REQUEST,
            "NotOnFirstParentLine",
        ),
        (
            ApiError::from(graftwood_core::Error::NoSuchPath {
                changeset: ObjectId::from_bytes([1; 32]),
                path: RepoPath::new("a").unwrap(),
            }),
            StatusCode::NOT_FOUND,
            "NotFound",
        ),
        (
            ApiError::NoCommonAncestor,
            StatusCode::NOT_FOUND,
            "NotFound",
        ),
    ];
    for (error, status, code) in cases {
        let (actual, body) = error.parts();
        assert_eq!((actual, body.code.as_str()), (status, code), "{error:?}");
    }
}
