//! Unit tests for the two-generation object store.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use graftwood_core::{Error, NewObject, ObjectId, ObjectKind, ObjectStore, object_id};

use super::Generations;

fn root(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gwg-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// An object of about `size` bytes, different for every `n`.
fn object(n: usize, size: usize) -> (ObjectId, Vec<u8>) {
    let mut payload = format!("object {n} ").into_bytes();
    payload.resize(size, b'.');
    (object_id(ObjectKind::Blob, &payload), payload)
}

fn put(store: &Generations, (id, payload): &(ObjectId, Vec<u8>)) {
    store
        .put_all(&[NewObject::new(*id, ObjectKind::Blob, payload)])
        .unwrap();
}

fn generations(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A bound small enough that a handful of 1 KiB objects rotates it: each
/// generation takes about 2 KiB of frames before it is full.
const BOUND: u64 = 4096;

#[test]
fn a_new_store_starts_with_one_empty_generation() {
    let dir = root("new");
    let store = Generations::open(&dir, BOUND).unwrap();
    assert_eq!(generations(&dir), ["gen-0"]);
    assert_eq!(store.sizes().1, None);
    let missing = object(0, 100).0;
    assert!(!store.contains(missing).unwrap());
    assert!(matches!(store.get(missing), Err(Error::NotFound(_))));
}

/// Writes objects, numbered from `*next`, until the current generation
/// rotates, and returns how many that took.
fn fill_until_it_rotates(store: &Generations, next: &mut usize) -> usize {
    let started = store.current_number();
    let mut written = 0;
    while store.current_number() == started {
        put(store, &object(*next, 1000));
        *next += 1;
        written += 1;
        assert!(written < 20, "it never rotated");
    }
    written
}

#[test]
fn writes_go_to_the_current_generation_and_a_full_one_rotates() {
    let dir = root("rotate");
    let store = Generations::open(&dir, BOUND).unwrap();
    let mut next = 0;
    let written = fill_until_it_rotates(&store, &mut next);
    assert!(written >= 2, "a generation holds more than one object");
    assert_eq!(store.current_number(), 1, "past half the bound, it rotated");
    assert_eq!(generations(&dir), ["gen-0", "gen-1"]);
    let (current, previous) = store.sizes();
    assert_eq!(current, 0, "the new generation starts empty");
    assert!(previous.unwrap() > BOUND / 2);
}

#[test]
fn an_object_read_from_the_previous_generation_is_copied_forward() {
    let dir = root("promote");
    let store = Generations::open(&dir, BOUND).unwrap();
    let used = object(0, 1000);
    put(&store, &used);
    let mut next = 1;
    fill_until_it_rotates(&store, &mut next);
    assert_eq!(store.sizes().0, 0);

    assert_eq!(&store.get(used.0).unwrap()[..], &used.1[..]);
    assert!(store.sizes().0 > 0, "the read moved it into current");
}

#[test]
fn what_is_read_survives_the_rotation_and_what_is_not_goes_after_two() {
    let dir = root("survive");
    let store = Generations::open(&dir, BOUND).unwrap();
    let kept = object(0, 1000);
    let dropped = object(1, 1000);
    put(&store, &kept);
    put(&store, &dropped);
    let mut next = 2;
    if store.current_number() == 0 {
        fill_until_it_rotates(&store, &mut next);
    }
    assert_eq!(store.current_number(), 1);

    // Read `kept`, but not `dropped`, while they are in the previous generation.
    store.get(kept.0).unwrap();
    // Fill the current generation until it rotates too: the old one is deleted.
    fill_until_it_rotates(&store, &mut next);
    assert_eq!(generations(&dir), ["gen-1", "gen-2"]);
    assert!(store.contains(kept.0).unwrap(), "it was in use");
    assert!(!store.contains(dropped.0).unwrap(), "nobody asked for it");
    assert_eq!(&store.get(kept.0).unwrap()[..], &kept.1[..]);
}

#[test]
fn the_store_stays_within_its_bound_under_a_stream_of_writes() {
    let dir = root("bound");
    let store = Generations::open(&dir, BOUND).unwrap();
    for n in 0..200 {
        put(&store, &object(n, 700));
        let (current, previous) = store.sizes();
        let held = current + previous.unwrap_or(0);
        // Each generation stops at half the bound plus the batch that crossed
        // it, and so does the previous one.
        assert!(held <= BOUND + 2 * 800, "{held} bytes after {n} objects");
    }
    assert!(store.current_number() > 10);
    assert_eq!(generations(&dir).len(), 2, "only two generations on disk");
}

#[test]
fn reopening_keeps_both_generations_and_deletes_older_ones() {
    let dir = root("reopen");
    let old = object(0, 1000);
    {
        let store = Generations::open(&dir, BOUND).unwrap();
        put(&store, &old);
        let mut next = 1;
        fill_until_it_rotates(&store, &mut next);
        assert_eq!(store.current_number(), 1);
    }
    // Stray generations, as a crash in the middle of a rotation could leave.
    fs::create_dir_all(dir.join("gen-7")).unwrap();
    fs::create_dir_all(dir.join("gen-8")).unwrap();
    fs::create_dir_all(dir.join("not-a-generation")).unwrap();

    let store = Generations::open(&dir, BOUND).unwrap();
    assert_eq!(store.current_number(), 8, "the highest is current");
    assert_eq!(
        generations(&dir),
        ["gen-7", "gen-8", "not-a-generation"],
        "older generations are gone, and what is not one is left alone"
    );
    assert!(!store.contains(old.0).unwrap());
}

#[test]
fn a_reopened_store_serves_both_generations() {
    let dir = root("serve");
    let (old, new) = (object(0, 1000), object(100, 1000));
    {
        let store = Generations::open(&dir, BOUND).unwrap();
        put(&store, &old);
        let mut next = 1;
        fill_until_it_rotates(&store, &mut next);
        put(&store, &new);
        assert_eq!(store.current_number(), 1);
    }
    let store = Generations::open(&dir, BOUND).unwrap();
    assert_eq!(&store.get(new.0).unwrap()[..], &new.1[..], "in current");
    assert_eq!(&store.get(old.0).unwrap()[..], &old.1[..], "in previous");
}

#[test]
fn a_read_in_progress_is_not_cut_off_by_a_rotation() {
    let dir = root("reading");
    let store = Generations::open(&dir, BOUND).unwrap();
    let held = object(0, 1000);
    put(&store, &held);
    let mut next = 1;
    fill_until_it_rotates(&store, &mut next);
    // Hold the previous generation the way a reader would, then rotate it out.
    let reader = store.pair().previous.unwrap();
    fill_until_it_rotates(&store, &mut next);
    assert!(!store.contains(held.0).unwrap(), "no longer in the store");
    assert_eq!(&reader.store.get(held.0).unwrap()[..], &held.1[..]);
    let directory = reader.directory.clone();
    assert!(directory.exists(), "still on disk while a reader holds it");
    drop(reader);
    assert!(!directory.exists(), "deleted when the last reader is gone");
}

#[test]
fn a_directory_that_cannot_be_made_is_an_error() {
    let dir = root("blocked");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("a-file");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(
        Generations::open(file.join("store"), BOUND),
        Err(Error::Storage { .. })
    ));
}
