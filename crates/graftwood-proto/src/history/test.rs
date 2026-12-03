//! Unit tests pinning the history payloads' wire forms.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{
    ChangesetSummary, IsAncestorRequest, IsAncestorResponse, LogPage, LogRequest, MergeBaseRequest,
    MergeBaseResponse,
};
use crate::{ObjectId, RepoPath};

fn id(byte: u8) -> ObjectId {
    ObjectId::from_bytes([byte; 32])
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
fn a_changeset_summary_serializes_to_its_wire_form() {
    let summary = ChangesetSummary::new(id(1), 7, 3, "agent", "fix", 1_700_000_000_000);
    round_trip(
        &summary,
        &serde_json::json!({
            "id": id(1).to_string(),
            "lsn": 7,
            "generation": 3,
            "author": "agent",
            "message": "fix",
            "created_at": 1_700_000_000_000_u64,
        }),
    );
}

#[test]
fn a_minimal_log_request_names_only_where_to_start() {
    let request = LogRequest::new(id(2));
    round_trip(&request, &serde_json::json!({ "from": id(2).to_string() }));
}

#[test]
fn a_full_log_request_carries_every_option() {
    let mut request = LogRequest::new(id(2));
    request.until = Some(id(3));
    request.path = Some(RepoPath::new("src/lib.rs").unwrap());
    request.limit = Some(50);
    round_trip(
        &request,
        &serde_json::json!({
            "from": id(2).to_string(),
            "until": id(3).to_string(),
            "path": "src/lib.rs",
            "limit": 50,
        }),
    );
}

#[test]
fn a_log_page_omits_next_on_the_last_page() {
    let summary = ChangesetSummary::new(id(1), 1, 1, "a", "m", 0);
    let last = LogPage::new(vec![summary.clone()], None);
    round_trip(
        &last,
        &serde_json::json!({ "changesets": [serde_json::to_value(&summary).unwrap()] }),
    );

    let more = LogPage::new(vec![], Some(id(9)));
    round_trip(
        &more,
        &serde_json::json!({ "changesets": [], "next": id(9).to_string() }),
    );
}

#[test]
fn ancestry_payloads_serialize_to_their_wire_forms() {
    round_trip(
        &IsAncestorRequest::new(id(1), id(2)),
        &serde_json::json!({ "ancestor": id(1).to_string(), "descendant": id(2).to_string() }),
    );
    round_trip(
        &IsAncestorResponse::new(true),
        &serde_json::json!({ "is_ancestor": true }),
    );
    round_trip(
        &MergeBaseRequest::new(id(3), id(4)),
        &serde_json::json!({ "a": id(3).to_string(), "b": id(4).to_string() }),
    );
    round_trip(
        &MergeBaseResponse::new(id(5)),
        &serde_json::json!({ "merge_base": id(5).to_string() }),
    );
}

#[test]
fn a_log_request_without_from_is_rejected() {
    assert!(serde_json::from_value::<LogRequest>(serde_json::json!({})).is_err());
}
