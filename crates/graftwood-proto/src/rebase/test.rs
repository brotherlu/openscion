//! Unit tests pinning the rebase, revert, and land payloads' wire forms.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::{LandRequest, LandResponse, RebaseRequest, RebaseResponse, RevertRequest};
use crate::ObjectId;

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
fn a_rebase_request_names_the_changeset_and_its_target() {
    round_trip(
        &RebaseRequest::new(id(1), id(2)),
        &serde_json::json!({ "changeset": id(1).to_string(), "onto": id(2).to_string() }),
    );
}

#[test]
fn a_revert_request_carries_the_new_changesets_author_and_message() {
    round_trip(
        &RevertRequest::new(id(1), id(2), "agent", "Revert \"fix\""),
        &serde_json::json!({
            "changeset": id(1).to_string(),
            "onto": id(2).to_string(),
            "author": "agent",
            "message": "Revert \"fix\"",
        }),
    );
}

#[test]
fn a_rebase_response_says_whether_it_created_a_changeset() {
    round_trip(
        &RebaseResponse::new(id(3), true),
        &serde_json::json!({ "id": id(3).to_string(), "created": true }),
    );
    round_trip(
        &RebaseResponse::new(id(2), false),
        &serde_json::json!({ "id": id(2).to_string(), "created": false }),
    );
}

#[test]
fn a_minimal_land_request_names_the_ref_as_ref() {
    let request = LandRequest::new(id(1), "main");
    assert_eq!(request.max_attempts, None);
    round_trip(
        &request,
        &serde_json::json!({ "changeset": id(1).to_string(), "ref": "main" }),
    );
}

#[test]
fn a_full_land_request_carries_its_attempt_budget() {
    let mut request = LandRequest::new(id(1), "release/1.0");
    request.max_attempts = Some(3);
    round_trip(
        &request,
        &serde_json::json!({
            "changeset": id(1).to_string(),
            "ref": "release/1.0",
            "max_attempts": 3,
        }),
    );
}

#[test]
fn a_land_response_serializes_to_its_wire_form() {
    round_trip(
        &LandResponse::new(id(4), 7, true, 2),
        &serde_json::json!({
            "landed": id(4).to_string(),
            "ref_version": 7,
            "moved": true,
            "attempts": 2,
        }),
    );
}
