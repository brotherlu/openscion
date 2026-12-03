//! Unit tests pinning the diff payloads' wire forms.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{DiffPage, DiffRequest};
use crate::{Change, EntryKind, ObjectId, RepoPath};

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
}

#[test]
fn a_minimal_diff_request_names_two_changesets() {
    let request = DiffRequest::new(id(1), id(2));
    let encoded = serde_json::to_value(&request).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({ "from": id(1).to_string(), "to": id(2).to_string() })
    );
    assert_eq!(
        serde_json::from_value::<DiffRequest>(encoded).unwrap(),
        request
    );
}

#[test]
fn a_full_diff_request_carries_prefixes_and_a_page() {
    let mut request = DiffRequest::new(id(1), id(2));
    request.paths = vec![
        RepoPath::new("src").unwrap(),
        RepoPath::new("docs").unwrap(),
    ];
    request.limit = Some(100);
    request.after = Some(RepoPath::new("src/a.rs").unwrap());
    let encoded = serde_json::to_value(&request).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({
            "from": id(1).to_string(),
            "to": id(2).to_string(),
            "paths": ["src", "docs"],
            "limit": 100,
            "after": "src/a.rs",
        })
    );
    assert_eq!(
        serde_json::from_value::<DiffRequest>(encoded).unwrap(),
        request
    );
}

#[test]
fn a_diff_page_carries_changes_and_the_next_path() {
    let change = Change::Upsert {
        path: RepoPath::new("a.txt").unwrap(),
        kind: EntryKind::File,
        blob: id(7),
    };
    let page = DiffPage::new(vec![change.clone()], Some(RepoPath::new("a.txt").unwrap()));
    let encoded = serde_json::to_value(&page).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({
            "changes": [serde_json::to_value(&change).unwrap()],
            "next": "a.txt",
        })
    );
    assert_eq!(serde_json::from_value::<DiffPage>(encoded).unwrap(), page);

    let last = DiffPage::new(vec![], None);
    assert_eq!(
        serde_json::to_value(&last).unwrap(),
        serde_json::json!({ "changes": [] })
    );
}
