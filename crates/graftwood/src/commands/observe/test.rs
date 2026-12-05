//! Unit tests for looking at a working copy through a daemon that may fail,
//! refuse, or ask for a scan.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;

use graftwood_core::{ChangesResponse, ErrorBody, ObjectId, Rescan, Token, WatchResponse};

use super::{Basis, observe, remember, why};
use crate::ServerClient;
use crate::test_support::{Fake, scratch};
use crate::workcopy::{self, State};

fn state(token: Option<Token>) -> State {
    State {
        server: "http://upstream:1".to_owned(),
        ref_name: "main".to_owned(),
        base: ObjectId::from_bytes([1; 32]),
        sparse: None,
        written_at: u64::MAX,
        token,
        files: BTreeMap::new(),
    }
}

fn token(sequence: u64) -> Token {
    Token::new("fake", "/anywhere", sequence)
}

fn json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

/// A client through a fake daemon whose `watch` and `changes` answers are the
/// ones given, and a working copy for it to look at.
fn through(
    watch: (u16, Vec<u8>),
    changes: (u16, Vec<u8>),
) -> (ServerClient, std::path::PathBuf, Fake) {
    let fake = Fake::start("http://upstream:1", move |request, _| {
        if request.target == "/v1/daemon/watch" {
            watch.clone()
        } else {
            changes.clone()
        }
    });
    let client = fake.link().client("http://upstream:1");
    assert!(client.is_through_daemon());
    let root = scratch("observe");
    fs::write(root.join("a.txt"), b"a").unwrap();
    (client, root, fake)
}

#[test]
fn a_basis_says_how_the_tree_was_examined() {
    assert_eq!(
        Basis::Scan("no daemon".to_owned()).to_string(),
        "scanned the whole tree: no daemon"
    );
    assert_eq!(
        Basis::Journal { paths: 2, dirs: 1 }.to_string(),
        "used the daemon's journal: 2 paths and 1 directories named"
    );
}

#[test]
fn every_rescan_reason_is_named_as_it_is_on_the_wire() {
    for (reason, name) in [
        (Rescan::OtherInstance, "other_instance"),
        (Rescan::Unregistered, "unregistered"),
        (Rescan::Overflow, "overflow"),
        (Rescan::PlatformRescan, "platform_rescan"),
        (Rescan::WatchLimit, "watch_limit"),
        (Rescan::JournalBound, "journal_bound"),
        (Rescan::Unconfirmed, "unconfirmed"),
    ] {
        assert_eq!(why(&ChangesResponse::rescan(reason, token(1))), name);
    }
}

#[test]
fn a_daemon_that_asks_for_a_scan_gets_one_and_its_token_is_kept_for_storing() {
    let rescan = ChangesResponse::rescan(Rescan::Overflow, token(9));
    let (client, root, _fake) = through(
        (200, json(&WatchResponse::new(token(7)))),
        (200, json(&rescan)),
    );
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert_eq!(
        observed.basis,
        Basis::Scan("the daemon asked for it (overflow)".to_owned())
    );
    assert_eq!(observed.started, Some(token(7)));
    assert_eq!(observed.changes.found.len(), 1, "a.txt is new to the state");
    assert_eq!(observed.changes.examined, 1);
}

#[test]
fn a_daemon_that_cannot_watch_means_a_scan_and_no_token_to_store() {
    let failure = ErrorBody::new("WatchFailed", "no");
    let (client, root, _fake) = through((500, json(&failure)), (500, json(&failure)));
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert!(
        matches!(&observed.basis, Basis::Scan(reason) if reason.contains("could not watch")),
        "{:?}",
        observed.basis
    );
    assert_eq!(observed.started, None);
}

#[test]
fn a_daemon_that_fails_to_answer_changes_means_a_scan() {
    let failure = ErrorBody::new("WatchFailed", "no");
    let (client, root, _fake) = through(
        (200, json(&WatchResponse::new(token(7)))),
        (500, json(&failure)),
    );
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert!(
        matches!(&observed.basis, Basis::Scan(reason) if reason.contains("could not say what changed")),
        "{:?}",
        observed.basis
    );
    assert_eq!(observed.started, Some(token(7)));
}

#[test]
fn a_journal_answer_limits_the_look_to_what_it_names() {
    let (client, root, fake) = through(
        (200, json(&WatchResponse::new(token(7)))),
        (
            200,
            json(&ChangesResponse::changed(vec![], vec![], token(8))),
        ),
    );
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert_eq!(observed.basis, Basis::Journal { paths: 0, dirs: 0 });
    assert!(
        observed.changes.is_empty(),
        "a.txt was not named, so not looked at"
    );
    assert_eq!(observed.changes.examined, 0);
    let asked = fake.requests();
    assert_eq!(asked[1].target, "/v1/daemon/changes");
    let sent = String::from_utf8_lossy(&asked[1].body).into_owned();
    assert!(sent.contains(&root.canonicalize().unwrap().to_string_lossy().into_owned()));
}

#[test]
fn with_no_token_stored_yet_the_whole_tree_is_scanned() {
    let (client, root, _fake) = through(
        (200, json(&WatchResponse::new(token(7)))),
        (500, Vec::new()),
    );
    let mut state = state(None);
    let observed = observe(&client, &root, &mut state).unwrap();
    assert_eq!(
        observed.basis,
        Basis::Scan("no token stored yet".to_owned())
    );
    assert_eq!(observed.started, Some(token(7)));
}

#[test]
fn a_direct_client_scans_and_has_nothing_to_remember() {
    let root = scratch("observe-direct");
    fs::write(root.join("a.txt"), b"a").unwrap();
    let mut state = state(None);
    let observed = observe(&ServerClient::new("http://upstream:1"), &root, &mut state).unwrap();
    assert_eq!(observed.basis, Basis::Scan("no daemon".to_owned()));
    assert_eq!(observed.started, None);
    let _ = workcopy::canonical(&root).unwrap();
}

#[test]
fn remembering_stores_a_token_and_remembering_nothing_keeps_the_old_one() {
    let mut state = state(Some(token(1)));
    remember(&mut state, None);
    assert_eq!(state.token, Some(token(1)));
    remember(&mut state, Some(token(5)));
    assert_eq!(state.token, Some(token(5)));
}

#[test]
fn a_small_tree_is_scanned_without_asking_the_journal_and_its_token_is_kept() {
    let rescan = ChangesResponse::rescan(Rescan::Overflow, token(9));
    let fake = Fake::start("http://upstream:1", move |request, _| {
        if request.target == "/v1/daemon/watch" {
            (200, json(&WatchResponse::new(token(7))))
        } else {
            (200, json(&rescan))
        }
    });
    let client = fake
        .link()
        .with_journal_floor(Some(2))
        .client("http://upstream:1");
    let root = scratch("observe-small");
    fs::write(root.join("a.txt"), b"a").unwrap();
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert!(
        matches!(&observed.basis, Basis::Scan(reason) if reason.starts_with("fewer than 2 tracked files")),
        "{:?}",
        observed.basis
    );
    assert_eq!(observed.started, Some(token(7)), "the token is still taken");
    assert!(
        fake.requests()
            .iter()
            .all(|seen| seen.target != "/v1/daemon/changes"),
        "the journal was not asked"
    );
}

#[test]
fn a_tree_at_the_floor_asks_the_journal() {
    let answer = ChangesResponse::changed(vec![], vec![], token(8));
    let fake = Fake::start("http://upstream:1", move |request, _| {
        if request.target == "/v1/daemon/watch" {
            (200, json(&WatchResponse::new(token(7))))
        } else {
            (200, json(&answer))
        }
    });
    let client = fake
        .link()
        .with_journal_floor(Some(0))
        .client("http://upstream:1");
    let root = scratch("observe-floor");
    let mut state = state(Some(token(3)));
    let observed = observe(&client, &root, &mut state).unwrap();
    assert!(
        matches!(observed.basis, Basis::Journal { .. }),
        "{:?}",
        observed.basis
    );
}
