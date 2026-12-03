//! Unit tests pinning the snapshot read payloads' wire forms.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{ListTreeRequest, ListedEntry, ReadFileRequest, StatEntry, StatRequest, TreePage};
use crate::{EntryKind, ObjectId, RepoPath};

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
}

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn round_trip<T>(value: &T, expected: &serde_json::Value)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(&serde_json::to_value(value).unwrap(), expected);
    assert_eq!(
        &serde_json::from_value::<T>(expected.clone()).unwrap(),
        value
    );
}

#[test]
fn stat_and_read_requests_name_a_path_at_a_changeset() {
    let expected = serde_json::json!({ "changeset": id(1).to_string(), "path": "src/lib.rs" });
    round_trip(&StatRequest::new(id(1), path("src/lib.rs")), &expected);
    round_trip(&ReadFileRequest::new(id(1), path("src/lib.rs")), &expected);
}

#[test]
fn a_stat_entry_names_the_kind_and_object() {
    round_trip(
        &StatEntry::new(EntryKind::Executable, id(2)),
        &serde_json::json!({ "kind": "executable", "id": id(2).to_string() }),
    );
}

#[test]
fn a_minimal_list_tree_request_lists_the_root_one_level_deep() {
    let request = ListTreeRequest::new(id(3));
    assert!(!request.recursive);
    round_trip(
        &request,
        &serde_json::json!({ "changeset": id(3).to_string(), "recursive": false }),
    );
}

#[test]
fn a_full_list_tree_request_carries_every_option() {
    let mut request = ListTreeRequest::new(id(3));
    request.path = Some(path("src"));
    request.recursive = true;
    request.limit = Some(500);
    request.after = Some(path("src/a.rs"));
    round_trip(
        &request,
        &serde_json::json!({
            "changeset": id(3).to_string(),
            "path": "src",
            "recursive": true,
            "limit": 500,
            "after": "src/a.rs",
        }),
    );
}

#[test]
fn a_list_tree_request_defaults_recursive_to_false() {
    let request: ListTreeRequest =
        serde_json::from_value(serde_json::json!({ "changeset": id(3).to_string() })).unwrap();
    assert!(!request.recursive);
}

#[test]
fn a_tree_page_lists_entries_and_the_next_path() {
    let entry = ListedEntry::new(path("src/lib.rs"), EntryKind::File, id(4));
    round_trip(
        &entry,
        &serde_json::json!({ "path": "src/lib.rs", "kind": "file", "id": id(4).to_string() }),
    );

    let page = TreePage::new(vec![entry.clone()], Some(path("src/lib.rs")));
    round_trip(
        &page,
        &serde_json::json!({
            "entries": [serde_json::to_value(&entry).unwrap()],
            "next": "src/lib.rs",
        }),
    );
    round_trip(
        &TreePage::new(vec![], None),
        &serde_json::json!({ "entries": [] }),
    );
}
