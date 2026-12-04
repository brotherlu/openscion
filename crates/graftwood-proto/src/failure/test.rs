//! Unit tests pinning the error body wire form.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::ErrorBody;
use crate::RepoPath;

#[test]
fn error_body_serializes_to_its_wire_form() {
    let body = ErrorBody::new("NotFound", "no such object");
    let encoded = serde_json::to_value(&body).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({ "code": "NotFound", "message": "no such object" })
    );
    assert_eq!(serde_json::from_value::<ErrorBody>(encoded).unwrap(), body);
}

#[test]
fn a_body_written_before_paths_existed_still_decodes() {
    let body: ErrorBody =
        serde_json::from_value(serde_json::json!({ "code": "NotFound", "message": "gone" }))
            .unwrap();
    assert_eq!(body, ErrorBody::new("NotFound", "gone"));
    assert_eq!(body.paths, []);
}

#[test]
fn a_merge_conflict_body_lists_its_paths() {
    let paths = vec![
        RepoPath::new("a.txt").unwrap(),
        RepoPath::new("src/lib.rs").unwrap(),
    ];
    let body = ErrorBody::new("MergeConflict", "2 paths conflict").with_paths(paths);
    let encoded = serde_json::to_value(&body).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({
            "code": "MergeConflict",
            "message": "2 paths conflict",
            "paths": ["a.txt", "src/lib.rs"],
        })
    );
    assert_eq!(serde_json::from_value::<ErrorBody>(encoded).unwrap(), body);
}
