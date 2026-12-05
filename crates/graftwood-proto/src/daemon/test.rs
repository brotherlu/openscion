//! Unit tests for the daemon payloads.
//!
//! These pin the serde representation, which is the wire form `gw` and the
//! daemon both decode.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use serde_json::json;

use super::{
    ChangesRequest, ChangesResponse, DaemonInfo, Rescan, Token, WatchRequest, WatchResponse,
};
use crate::RepoPath;

fn token(sequence: u64) -> Token {
    Token::new("instance-1", "/work/repo", sequence)
}

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

#[test]
fn daemon_info_has_its_wire_form() {
    let info = DaemonInfo::new("http://127.0.0.1:7878", "instance-1");
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        json!({ "upstream": "http://127.0.0.1:7878", "instance": "instance-1" })
    );
    let decoded: DaemonInfo = serde_json::from_value(serde_json::to_value(&info).unwrap()).unwrap();
    assert_eq!(decoded, info);
}

#[test]
fn a_token_names_an_instance_a_root_and_a_sequence() {
    assert_eq!(
        serde_json::to_value(token(7)).unwrap(),
        json!({ "instance": "instance-1", "root": "/work/repo", "sequence": 7 })
    );
}

#[test]
fn a_token_missing_a_field_is_rejected() {
    let decoded = serde_json::from_value::<Token>(json!({ "instance": "a", "root": "/r" }));
    assert!(decoded.is_err());
}

#[test]
fn watch_payloads_have_their_wire_forms() {
    assert_eq!(
        serde_json::to_value(WatchRequest::new("/work/repo")).unwrap(),
        json!({ "root": "/work/repo" })
    );
    assert_eq!(
        serde_json::to_value(WatchResponse::new(token(1))).unwrap(),
        json!({ "token": { "instance": "instance-1", "root": "/work/repo", "sequence": 1 } })
    );
}

#[test]
fn a_changes_request_carries_the_root_and_the_token_to_resume_from() {
    let request = ChangesRequest::new("/work/repo", token(3));
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({
            "root": "/work/repo",
            "since": { "instance": "instance-1", "root": "/work/repo", "sequence": 3 }
        })
    );
}

#[test]
fn a_changes_answer_lists_paths_and_directories() {
    let response = ChangesResponse::changed(vec![path("a/b.txt")], vec![path("moved")], token(9));
    let encoded = serde_json::to_value(&response).unwrap();
    assert_eq!(
        encoded,
        json!({
            "paths": ["a/b.txt"],
            "dirs": ["moved"],
            "token": { "instance": "instance-1", "root": "/work/repo", "sequence": 9 }
        })
    );
    assert_eq!(
        serde_json::from_value::<ChangesResponse>(encoded).unwrap(),
        response
    );
}

#[test]
fn a_changes_answer_can_ask_for_a_rescan() {
    let response = ChangesResponse::rescan(Rescan::Overflow, token(9));
    let encoded = serde_json::to_value(&response).unwrap();
    assert_eq!(
        encoded,
        json!({
            "rescan": "overflow",
            "token": { "instance": "instance-1", "root": "/work/repo", "sequence": 9 }
        })
    );
    assert_eq!(
        serde_json::from_value::<ChangesResponse>(encoded).unwrap(),
        response
    );
}

#[test]
fn every_rescan_reason_has_its_wire_name() {
    let names = [
        (Rescan::OtherInstance, "other_instance"),
        (Rescan::Unregistered, "unregistered"),
        (Rescan::Overflow, "overflow"),
        (Rescan::PlatformRescan, "platform_rescan"),
        (Rescan::WatchLimit, "watch_limit"),
        (Rescan::JournalBound, "journal_bound"),
        (Rescan::Unconfirmed, "unconfirmed"),
    ];
    for (reason, name) in names {
        assert_eq!(serde_json::to_value(reason).unwrap(), json!(name));
        assert_eq!(
            serde_json::from_value::<Rescan>(json!(name)).unwrap(),
            reason
        );
    }
}

#[test]
fn an_unknown_rescan_reason_is_rejected() {
    assert!(serde_json::from_value::<Rescan>(json!("cosmic_rays")).is_err());
}

#[test]
fn a_changes_answer_with_an_invalid_path_is_rejected() {
    let decoded = serde_json::from_value::<ChangesResponse>(json!({
        "paths": ["../escape"],
        "dirs": [],
        "token": { "instance": "i", "root": "/r", "sequence": 0 }
    }));
    assert!(decoded.is_err());
}

#[test]
fn a_changes_answer_with_neither_paths_nor_a_reason_is_rejected() {
    let decoded = serde_json::from_value::<ChangesResponse>(json!({
        "token": { "instance": "i", "root": "/r", "sequence": 0 }
    }));
    assert!(decoded.is_err());
}

#[test]
fn the_token_of_either_answer_is_reachable() {
    let changed = ChangesResponse::changed(Vec::new(), Vec::new(), token(4));
    let rescan = ChangesResponse::rescan(Rescan::WatchLimit, token(5));
    assert_eq!(changed.token().sequence, 4);
    assert_eq!(rescan.token().sequence, 5);
}
