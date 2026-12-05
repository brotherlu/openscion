//! Unit tests for the node object store: who fetches what, what is checked,
//! and who is told.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};

use graftwood::Forwarded;
use graftwood_core::{FrameWriter, ObjectId, ObjectKind, object_id};
use graftwood_store::{Durability, SegmentObjectStore};

use super::{Failure, Objects, Outcome, wait_for};

fn objects(name: &str) -> Arc<Objects> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gwo-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let store = SegmentObjectStore::open_with(&dir, Durability::Cache).unwrap();
    Arc::new(Objects::new(store))
}

fn blob(text: &str) -> (ObjectId, Vec<u8>) {
    (
        object_id(ObjectKind::Blob, text.as_bytes()),
        text.as_bytes().to_vec(),
    )
}

/// The server's answer for these objects.
fn answer(objects: &[(ObjectId, Vec<u8>)]) -> Forwarded {
    let mut frames = FrameWriter::new();
    for (id, payload) in objects {
        frames.push(*id, payload);
    }
    Forwarded {
        status: 200,
        content_type: Some("application/octet-stream".to_owned()),
        body: frames.finish(),
    }
}

fn ok(outcome: &Outcome) -> &[u8] {
    outcome.as_ref().unwrap()
}

fn failure(outcome: &Outcome) -> &Failure {
    outcome.as_ref().unwrap_err()
}

#[test]
fn an_empty_store_leads_every_object_once_and_then_holds_them() {
    let node = objects("lead");
    let (a, b) = (blob("alpha"), blob("beta"));
    let wanted = [a.0, b.0, a.0];
    let plan = node.lookup(&wanted);
    assert!(plan.found.is_empty() && plan.follow.is_empty());
    let lead = plan.lead.unwrap();
    assert_eq!(lead.ids(), vec![a.0, b.0], "each once, in the order asked");

    let outcomes = lead.fill(Ok(answer(&[a.clone(), b.clone()])));
    assert_eq!(ok(&outcomes[&a.0]), a.1);
    assert_eq!(ok(&outcomes[&b.0]), b.1);

    let again = node.lookup(&wanted);
    assert!(again.lead.is_none() && again.follow.is_empty());
    assert_eq!(&again.found[&a.0][..], &a.1[..]);
}

#[test]
fn a_tree_is_checked_as_a_tree_and_stored_with_its_kind() {
    let node = objects("tree");
    let payload = b"not really a tree, but it hashes as one".to_vec();
    let id = object_id(ObjectKind::Tree, &payload);
    let lead = node.lookup(&[id]).lead.unwrap();
    let outcomes = lead.fill(Ok(answer(&[(id, payload.clone())])));
    assert_eq!(ok(&outcomes[&id]), payload);
    assert_eq!(&node.lookup(&[id]).found[&id][..], &payload[..]);
}

#[test]
fn bytes_that_do_not_hash_to_their_id_are_refused_and_stored_nowhere() {
    let node = objects("forged");
    let (id, _) = blob("what was asked for");
    let lead = node.lookup(&[id]).lead.unwrap();
    let outcomes = lead.fill(Ok(answer(&[(id, b"something else".to_vec())])));
    assert_eq!(failure(&outcomes[&id]), &Failure::Forged(id));
    let again = node.lookup(&[id]);
    assert!(again.found.is_empty(), "nothing was kept");
    assert!(again.lead.is_some(), "so it is fetched again");
}

#[test]
fn a_request_for_what_another_is_fetching_waits_for_it() {
    let node = objects("follow");
    let (id, payload) = blob("shared");
    let first = node.lookup(&[id]);
    let second = node.lookup(&[id]);
    assert!(second.lead.is_none(), "the second request does not fetch");
    assert_eq!(second.follow.len(), 1);

    first
        .lead
        .unwrap()
        .fill(Ok(answer(&[(id, payload.clone())])));
    let followed = wait_for(&second.follow);
    assert_eq!(ok(&followed[&id]), payload);
}

#[test]
fn followers_hear_a_failure_and_a_later_request_tries_again() {
    let node = objects("follower-fails");
    let (id, _) = blob("never arrives");
    let leader = node.lookup(&[id]);
    let follower = node.lookup(&[id]);
    let refusal = Forwarded {
        status: 404,
        content_type: Some("application/json".to_owned()),
        body: b"{\"code\":\"NotFound\"}".to_vec(),
    };
    leader.lead.unwrap().fill(Ok(refusal.clone()));
    let heard = wait_for(&follower.follow);
    assert_eq!(failure(&heard[&id]), &Failure::Upstream(refusal));
    assert!(node.lookup(&[id]).lead.is_some());
}

#[test]
fn a_lead_dropped_without_an_answer_frees_its_followers() {
    let node = objects("abandoned");
    let (id, _) = blob("abandoned");
    let leader = node.lookup(&[id]);
    let follower = node.lookup(&[id]);
    drop(leader);
    let heard = wait_for(&follower.follow);
    assert_eq!(failure(&heard[&id]), &Failure::Abandoned);
    assert!(node.lookup(&[id]).lead.is_some(), "the next request leads");
}

#[test]
fn every_kind_of_failure_reaches_every_object_owed() {
    let node = objects("failures");
    let ids: Vec<_> = ["a", "b"].map(|t| blob(t).0).to_vec();
    for fetched in [
        Err(Failure::Unreachable("down".to_owned())),
        Err(Failure::Busy),
        Ok(Forwarded {
            status: 500,
            content_type: None,
            body: Vec::new(),
        }),
    ] {
        let lead = node.lookup(&ids).lead.unwrap();
        let outcomes = lead.fill(fetched);
        assert!(ids.iter().all(|id| outcomes[id].is_err()));
        assert!(node.lookup(&ids).found.is_empty());
    }
}

#[test]
fn an_answer_that_leaves_an_object_out_or_is_not_frames_fails_it() {
    let node = objects("missing");
    let (a, b) = (blob("present"), blob("absent"));
    let lead = node.lookup(&[a.0, b.0]).lead.unwrap();
    let outcomes = lead.fill(Ok(answer(std::slice::from_ref(&a))));
    assert!(outcomes[&a.0].is_ok());
    assert_eq!(failure(&outcomes[&b.0]), &Failure::Missing(b.0));

    let (c, _) = blob("garbled");
    let lead = node.lookup(&[c]).lead.unwrap();
    let garbage = Forwarded {
        status: 200,
        content_type: None,
        body: b"not a frame stream".to_vec(),
    };
    assert_eq!(failure(&lead.fill(Ok(garbage))[&c]), &Failure::Forged(c));
}

#[test]
fn objects_nobody_asked_for_are_not_kept() {
    let node = objects("extra");
    let (wanted, extra) = (blob("wanted"), blob("unasked"));
    let lead = node.lookup(&[wanted.0]).lead.unwrap();
    lead.fill(Ok(answer(&[wanted.clone(), extra.clone()])));
    assert!(node.lookup(&[extra.0]).found.is_empty());
}

#[test]
fn blobs_the_server_accepted_are_remembered_and_nothing_else() {
    let node = objects("remember");
    let (good, liar) = (blob("kept"), blob("claims to be this"));
    let mut frames = FrameWriter::new();
    frames.push(good.0, &good.1);
    frames.push(liar.0, b"but is not");
    node.remember_blobs(&frames.finish());
    assert_eq!(&node.lookup(&[good.0]).found[&good.0][..], &good.1[..]);
    assert!(node.lookup(&[liar.0]).found.is_empty());
    // Bytes that are not a frame stream are ignored.
    node.remember_blobs(b"garbage");
}

#[test]
fn threads_asking_for_the_same_objects_fetch_each_once() {
    let node = objects("race");
    let made: Vec<_> = (0..50).map(|n| blob(&format!("object {n}"))).collect();
    let ids: Vec<ObjectId> = made.iter().map(|(id, _)| *id).collect();
    let fetches: Mutex<HashMap<ObjectId, usize>> = Mutex::new(HashMap::new());
    let start = Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                start.wait();
                let super::Plan {
                    found,
                    lead,
                    follow,
                } = node.lookup(&ids);
                let mut got: HashMap<ObjectId, Outcome> = found
                    .iter()
                    .map(|(id, bytes)| (*id, Ok(Arc::clone(bytes))))
                    .collect();
                if let Some(lead) = lead {
                    let mut counts = fetches.lock().unwrap();
                    for id in lead.ids() {
                        *counts.entry(id).or_default() += 1;
                    }
                    drop(counts);
                    let owed: Vec<_> = made
                        .iter()
                        .filter(|(id, _)| lead.ids().contains(id))
                        .cloned()
                        .collect();
                    got.extend(lead.fill(Ok(answer(&owed))));
                }
                got.extend(wait_for(&follow));
                assert_eq!(got.len(), ids.len());
                assert!(got.values().all(Result::is_ok));
            });
        }
    });
    let counts = fetches.lock().unwrap();
    assert_eq!(counts.len(), ids.len(), "every object was fetched");
    assert!(
        counts.values().all(|&n| n == 1),
        "and none was fetched twice"
    );
}
