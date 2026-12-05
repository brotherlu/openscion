//! Unit tests for snapshots: what an export carries, and what an import takes
//! and refuses.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use graftwood_core::{Error, NewObject, ObjectId, ObjectKind, ObjectStore, object_id};

use super::super::types::{frame, push_record, segment_name};
use super::{Exported, Imported, SegmentObjectStore, export_directory};
use crate::test_support::Scratch;

fn blob(text: &str) -> (ObjectId, Vec<u8>) {
    (
        object_id(ObjectKind::Blob, text.as_bytes()),
        text.as_bytes().to_vec(),
    )
}

/// Stores each text as its own batch, and returns their ids.
fn put_each(store: &SegmentObjectStore, texts: &[&str]) -> Vec<ObjectId> {
    texts
        .iter()
        .map(|text| {
            let (id, payload) = blob(text);
            store
                .put_all(&[NewObject::new(id, ObjectKind::Blob, &payload)])
                .unwrap();
            id
        })
        .collect()
}

fn export(root: &Path) -> (Vec<u8>, Exported) {
    let mut out = Vec::new();
    let done = export_directory(root, &mut out).unwrap();
    (out, done)
}

fn import(store: &SegmentObjectStore, bytes: &[u8]) -> Imported {
    store.import(&mut &bytes[..]).unwrap()
}

fn segment(root: &Path) -> PathBuf {
    root.join("segments").join(segment_name(0))
}

/// One object as a frame, with whatever id and kind byte the caller says.
fn forged(kind: u8, id: ObjectId, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    push_record(&mut body, kind, id, payload);
    frame(1, &body)
}

#[test]
fn a_snapshot_round_trips_blobs_and_trees_into_another_store() {
    let from = Scratch::new("snap-from");
    let store = SegmentObjectStore::open(from.path()).unwrap();
    let ids = put_each(&store, &["one", "two", "three"]);
    let tree = object_id(ObjectKind::Tree, b"a tree");
    store
        .put_all(&[NewObject::new(tree, ObjectKind::Tree, b"a tree")])
        .unwrap();

    let (bytes, exported) = export(from.path());
    assert_eq!(
        exported,
        Exported {
            objects: 4,
            skipped: 0
        }
    );

    let into = Scratch::new("snap-into");
    let fresh = SegmentObjectStore::open(into.path()).unwrap();
    let imported = import(&fresh, &bytes);
    assert_eq!(
        imported,
        Imported {
            stored: 4,
            skipped: 0,
            truncated: false
        }
    );
    for id in ids {
        assert_eq!(fresh.get(id).unwrap(), store.get(id).unwrap());
    }
    assert_eq!(fresh.kind_of(tree), Some(ObjectKind::Tree));
}

#[test]
fn every_object_is_a_frame_of_its_own_and_each_appears_once() {
    let from = Scratch::new("snap-frames");
    let store = SegmentObjectStore::open(from.path()).unwrap();
    // One batch of three, and one of them stored again in a later batch.
    let made: Vec<_> = ["a", "b", "c"].iter().map(|t| blob(t)).collect();
    let batch: Vec<_> = made
        .iter()
        .map(|(id, payload)| NewObject::new(*id, ObjectKind::Blob, payload))
        .collect();
    store.put_all(&batch).unwrap();
    let again = blob("a");
    store
        .put_all(&[NewObject::new(again.0, ObjectKind::Blob, &again.1)])
        .unwrap();

    let (bytes, exported) = export(from.path());
    assert_eq!(exported.objects, 3);
    // Three frames, each the header, one record, and the hash.
    let one = 16 + 37 + 1 + 32;
    assert_eq!(bytes.len(), 3 * one);
}

#[test]
fn exporting_a_store_that_is_being_written_changes_nothing_and_reads_what_is_whole() {
    let from = Scratch::new("snap-live");
    let store = SegmentObjectStore::open(from.path()).unwrap();
    put_each(&store, &["first", "second"]);
    // A writer in the middle of a frame leaves the first part of one at the end.
    let whole = forged(b'b', blob("third").0, b"third");
    let half = whole[..whole.len() - 20].to_vec();
    OpenOptions::new()
        .append(true)
        .open(segment(from.path()))
        .unwrap()
        .write_all(&half)
        .unwrap();
    let before = fs::read(segment(from.path())).unwrap();

    let (_, exported) = export(from.path());
    assert_eq!(
        exported,
        Exported {
            objects: 2,
            skipped: 0
        }
    );
    assert_eq!(fs::read(segment(from.path())).unwrap(), before, "untouched");
    // The store is still usable.
    put_each(&store, &["third"]);
}

#[test]
fn a_damaged_frame_in_a_store_is_left_out_and_counted() {
    let from = Scratch::new("snap-damaged-store");
    {
        let store = SegmentObjectStore::open(from.path()).unwrap();
        put_each(&store, &["alpha", "bravo", "charlie"]);
    }
    let path = segment(from.path());
    let mut bytes = fs::read(&path).unwrap();
    // The first byte of the second frame's payload.
    let one = 16 + 37 + "alpha".len() + 32;
    bytes[one + 16 + 37] ^= 0xFF;
    fs::write(&path, bytes).unwrap();

    let (out, exported) = export(from.path());
    assert_eq!(
        exported,
        Exported {
            objects: 2,
            skipped: 1
        }
    );
    let into = Scratch::new("snap-damaged-into");
    let fresh = SegmentObjectStore::open(into.path()).unwrap();
    assert_eq!(import(&fresh, &out).stored, 2);
    assert!(fresh.contains(blob("alpha").0).unwrap());
    assert!(!fresh.contains(blob("bravo").0).unwrap());
    assert!(fresh.contains(blob("charlie").0).unwrap());
}

#[test]
fn garbage_where_a_frame_should_start_ends_that_segment() {
    let from = Scratch::new("snap-garbage-store");
    {
        let store = SegmentObjectStore::open(from.path()).unwrap();
        put_each(&store, &["kept"]);
    }
    OpenOptions::new()
        .append(true)
        .open(segment(from.path()))
        .unwrap()
        .write_all(&[0xAB; 64])
        .unwrap();
    let (_, exported) = export(from.path());
    assert_eq!(
        exported,
        Exported {
            objects: 1,
            skipped: 1
        }
    );
}

#[test]
fn an_import_refuses_a_frame_that_fails_its_hash_and_takes_the_rest() {
    let (a, b, c) = (blob("a"), blob("b"), blob("c"));
    let mut snapshot = forged(b'b', a.0, &a.1);
    let mut middle = forged(b'b', b.0, &b.1);
    let last = middle.len() - 1;
    middle[last] ^= 0xFF;
    snapshot.extend(middle);
    snapshot.extend(forged(b'b', c.0, &c.1));

    let into = Scratch::new("snap-hash");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    let imported = import(&store, &snapshot);
    assert_eq!(
        imported,
        Imported {
            stored: 2,
            skipped: 1,
            truncated: false
        }
    );
    assert!(!store.contains(b.0).unwrap());
}

#[test]
fn an_import_refuses_an_object_that_is_not_what_its_id_says() {
    let (honest, liar) = (blob("honest"), blob("what the id says"));
    let mut snapshot = forged(b'b', honest.0, &honest.1);
    // A frame whose own hash is right, around bytes that do not hash to the id.
    snapshot.extend(forged(b'b', liar.0, b"something else entirely"));
    // And one whose kind byte is not a kind.
    snapshot.extend(forged(b'z', honest.0, &honest.1));

    let into = Scratch::new("snap-forged");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    let imported = import(&store, &snapshot);
    assert_eq!(
        imported,
        Imported {
            stored: 1,
            skipped: 2,
            truncated: false
        }
    );
    assert!(!store.contains(liar.0).unwrap());
}

#[test]
fn a_frame_that_says_how_many_records_it_has_wrongly_is_damaged() {
    let a = blob("a");
    let mut body = Vec::new();
    push_record(&mut body, b'b', a.0, &a.1);
    let lying = frame(2, &body);
    let into = Scratch::new("snap-count");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    assert_eq!(
        import(&store, &lying),
        Imported {
            stored: 0,
            skipped: 1,
            truncated: false
        }
    );
}

#[test]
fn a_snapshot_cut_short_or_not_a_snapshot_is_used_as_far_as_it_goes() {
    let (a, b) = (blob("a"), blob("b"));
    let mut snapshot = forged(b'b', a.0, &a.1);
    let second = forged(b'b', b.0, &b.1);
    snapshot.extend(&second[..second.len() - 10]);

    let into = Scratch::new("snap-cut");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    assert_eq!(
        import(&store, &snapshot),
        Imported {
            stored: 1,
            skipped: 0,
            truncated: true
        }
    );

    let other = Scratch::new("snap-noise");
    let noisy = SegmentObjectStore::open(other.path()).unwrap();
    assert_eq!(
        import(&noisy, b"this is not a snapshot at all"),
        Imported {
            stored: 0,
            skipped: 0,
            truncated: true
        }
    );
    // A header cut in two.
    assert!(import(&noisy, &snapshot[..10]).truncated);
    // Nothing at all is an empty snapshot.
    assert_eq!(import(&noisy, b""), Imported::default());
}

#[test]
fn a_length_too_large_to_believe_is_not_allocated() {
    let mut header = Vec::new();
    header.extend_from_slice(b"GWB1");
    header.extend_from_slice(&1_u32.to_le_bytes());
    header.extend_from_slice(&u64::MAX.to_le_bytes());
    let into = Scratch::new("snap-huge");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    assert!(import(&store, &header).truncated);
}

#[test]
fn importing_what_the_store_already_holds_stores_it_once() {
    let from = Scratch::new("snap-again");
    let store = SegmentObjectStore::open(from.path()).unwrap();
    put_each(&store, &["held"]);
    let (bytes, _) = export(from.path());
    let size = store.bytes();
    assert_eq!(import(&store, &bytes).stored, 1);
    assert_eq!(store.bytes(), size, "nothing was written twice");
}

#[test]
fn a_directory_that_is_not_a_store_is_a_storage_error() {
    let nowhere = Scratch::new("snap-nowhere");
    let mut out = Vec::new();
    let error = export_directory(&nowhere.path().join("missing"), &mut out).unwrap_err();
    assert!(matches!(error, Error::Storage { .. }), "{error}");
}

/// A writer that fails.
struct Broken;

impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("disk full"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_snapshot_that_cannot_be_written_is_a_storage_error() {
    let from = Scratch::new("snap-broken");
    let store = SegmentObjectStore::open(from.path()).unwrap();
    put_each(&store, &["x"]);
    let error = export_directory(from.path(), &mut Broken).unwrap_err();
    assert!(matches!(error, Error::Storage { .. }), "{error}");
}

/// A reader that fails.
struct Unreadable;

impl io::Read for Unreadable {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("network gone"))
    }
}

#[test]
fn a_snapshot_that_cannot_be_read_is_a_storage_error() {
    let into = Scratch::new("snap-unreadable");
    let store = SegmentObjectStore::open(into.path()).unwrap();
    let error = store.import(&mut Unreadable).unwrap_err();
    assert!(matches!(error, Error::Storage { .. }), "{error}");
}
