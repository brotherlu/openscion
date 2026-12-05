//! Unit tests for the segment object store: the conformance suite, the format
//! byte for byte, reopening, torn tails, damaged segments, and rollover.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use graftwood_core::testing::object_store_conformance;
use graftwood_core::{Error, NewObject, ObjectId, ObjectKind, ObjectStore, object_id};

use super::types::{frame, segment_name, segment_number};
use super::{Durability, SegmentObjectStore};
use crate::test_support::Scratch;

/// A store and the directory it lives in, dropped together.
#[derive(Debug)]
struct Owned {
    store: SegmentObjectStore,
    _scratch: Scratch,
}

impl ObjectStore for Owned {
    fn put_all(&self, objects: &[NewObject<'_>]) -> graftwood_core::Result<()> {
        self.store.put_all(objects)
    }

    fn get(&self, id: ObjectId) -> graftwood_core::Result<Arc<[u8]>> {
        self.store.get(id)
    }

    fn contains(&self, id: ObjectId) -> graftwood_core::Result<bool> {
        self.store.contains(id)
    }
}

fn blob(payload: &[u8]) -> (ObjectId, Vec<u8>) {
    (object_id(ObjectKind::Blob, payload), payload.to_vec())
}

fn put(store: &SegmentObjectStore, payloads: &[&[u8]]) -> Vec<ObjectId> {
    let made: Vec<_> = payloads.iter().map(|p| blob(p)).collect();
    let batch: Vec<_> = made
        .iter()
        .map(|(id, payload)| NewObject::new(*id, ObjectKind::Blob, payload))
        .collect();
    store.put_all(&batch).unwrap();
    made.into_iter().map(|(id, _)| id).collect()
}

fn segment(root: &std::path::Path, number: u32) -> PathBuf {
    root.join("segments").join(segment_name(number))
}

#[test]
fn passes_the_object_store_conformance_suite() {
    object_store_conformance(|| {
        let scratch = Scratch::new("segment-conformance");
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        Owned {
            store,
            _scratch: scratch,
        }
    });
}

#[test]
fn a_batch_is_one_frame_in_the_documented_layout() {
    let scratch = Scratch::new("segment-layout");
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    let (id, payload) = blob(b"hello");
    store
        .put_all(&[NewObject::new(id, ObjectKind::Blob, &payload)])
        .unwrap();
    let mut body = vec![b'b'];
    body.extend_from_slice(id.as_bytes());
    body.extend_from_slice(&5u32.to_le_bytes());
    body.extend_from_slice(b"hello");
    let expected = frame(1, &body);
    assert_eq!(fs::read(segment(scratch.path(), 0)).unwrap(), expected);
    assert_eq!(&expected[..4], b"GWB1");
}

#[test]
fn objects_survive_a_reopen_and_are_not_stored_twice() {
    let scratch = Scratch::new("segment-reopen");
    let ids = {
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        let ids = put(&store, &[b"one", b"two", b"one"]);
        assert_eq!(ids[0], ids[2]);
        // Storing what is held appends nothing.
        let before = fs::metadata(segment(scratch.path(), 0)).unwrap().len();
        put(&store, &[b"one", b"two"]);
        assert_eq!(
            fs::metadata(segment(scratch.path(), 0)).unwrap().len(),
            before
        );
        ids
    };
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    assert_eq!(&*store.get(ids[0]).unwrap(), b"one");
    assert_eq!(&*store.get(ids[1]).unwrap(), b"two");
    assert!(store.contains(ids[1]).unwrap());
    assert_eq!(
        store.get(object_id(ObjectKind::Blob, b"none")),
        Err(Error::NotFound(object_id(ObjectKind::Blob, b"none")))
    );
    assert!(format!("{store:?}").starts_with("SegmentObjectStore"));
}

#[test]
fn a_torn_tail_is_cut_off_and_what_came_before_it_is_kept() {
    // Every way the last frame can be cut short, or damaged at its end.
    for cut in [1usize, 10, 20, 60] {
        let scratch = Scratch::new("segment-torn");
        let kept = {
            let store = SegmentObjectStore::open(scratch.path()).unwrap();
            let kept = put(&store, &[b"kept"]);
            put(&store, &[b"torn"]);
            kept
        };
        let path = segment(scratch.path(), 0);
        let len = fs::metadata(&path).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len - cut as u64)
            .unwrap();

        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        assert_eq!(&*store.get(kept[0]).unwrap(), b"kept", "cut {cut}");
        assert!(
            !store
                .contains(object_id(ObjectKind::Blob, b"torn"))
                .unwrap(),
            "cut {cut}"
        );
        // The tail is gone from the file too, and new batches follow cleanly.
        let ids = put(&store, &[b"after"]);
        drop(store);
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        assert_eq!(&*store.get(ids[0]).unwrap(), b"after", "cut {cut}");
        assert_eq!(&*store.get(kept[0]).unwrap(), b"kept", "cut {cut}");
    }
}

#[test]
fn a_last_frame_that_fails_its_hash_or_starts_with_garbage_is_a_torn_tail() {
    for damage in [b"garbage that is no frame".to_vec(), {
        let mut whole = frame(1, b"x");
        let end = whole.len() - 1;
        whole[end] ^= 1;
        whole
    }] {
        let scratch = Scratch::new("segment-garbage");
        let kept = {
            let store = SegmentObjectStore::open(scratch.path()).unwrap();
            put(&store, &[b"kept"])
        };
        let mut file = OpenOptions::new()
            .append(true)
            .open(segment(scratch.path(), 0))
            .unwrap();
        file.write_all(&damage).unwrap();
        drop(file);
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        assert_eq!(&*store.get(kept[0]).unwrap(), b"kept");
    }
}

#[test]
fn a_damaged_payload_is_reported_when_it_is_read() {
    let scratch = Scratch::new("segment-corrupt");
    let ids = {
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        put(&store, &[b"payload"])
    };
    let path = segment(scratch.path(), 0);
    let mut bytes = fs::read(&path).unwrap();
    let at = bytes.len() - 32 - 1;
    bytes[at] ^= 1;
    // Keep the frame hash consistent, as a bad disk sector could not.
    let body_end = bytes.len() - 32;
    let hash = blake3::hash(&bytes[16..body_end]);
    bytes[body_end..].copy_from_slice(hash.as_bytes());
    fs::write(&path, bytes).unwrap();
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    assert!(
        matches!(store.get(ids[0]), Err(Error::CorruptObject { expected, .. }) if expected == ids[0])
    );
}

#[test]
fn a_damaged_frame_before_the_last_segment_is_an_error() {
    let scratch = Scratch::new("segment-early");
    {
        let store =
            SegmentObjectStore::open_with_limit(scratch.path(), 1, Durability::Durable).unwrap();
        put(&store, &[b"first"]);
        put(&store, &[b"second"]);
    }
    assert!(segment(scratch.path(), 1).exists());
    let path = segment(scratch.path(), 0);
    let len = fs::metadata(&path).unwrap().len();
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 3)
        .unwrap();
    let error = SegmentObjectStore::open(scratch.path()).unwrap_err();
    assert!(
        matches!(
            error,
            Error::Malformed {
                what: "segment file",
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn frames_whose_records_do_not_fit_are_refused() {
    let id = [7u8; 32];
    let record = |kind: u8, claimed: u32, payload: &[u8]| {
        let mut body = vec![kind];
        body.extend_from_slice(&id);
        body.extend_from_slice(&claimed.to_le_bytes());
        body.extend_from_slice(payload);
        body
    };
    let cases: Vec<(u32, Vec<u8>)> = vec![
        (1, record(b'b', 9, b"abc")),
        (1, record(b'x', 3, b"abc")),
        (2, record(b'b', 3, b"abc")),
        (1, {
            let mut b = record(b'b', 3, b"abc");
            b.push(0);
            b
        }),
        (1, vec![b'b', 1, 2]),
    ];
    for (count, body) in cases {
        let scratch = Scratch::new("segment-bad-records");
        fs::create_dir_all(scratch.path().join("segments")).unwrap();
        fs::write(segment(scratch.path(), 0), frame(count, &body)).unwrap();
        // Torn-tail repair must not hide a frame that hashes correctly.
        let error = SegmentObjectStore::open(scratch.path()).unwrap_err();
        assert!(
            matches!(
                error,
                Error::Malformed {
                    what: "segment file",
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

#[test]
fn a_full_segment_rolls_over_and_every_object_stays_readable() {
    let scratch = Scratch::new("segment-roll");
    let all: Vec<(ObjectId, Vec<u8>)> = (0..6u8).map(|n| blob(&[n; 64])).collect();
    {
        let store =
            SegmentObjectStore::open_with_limit(scratch.path(), 200, Durability::Durable).unwrap();
        for (id, payload) in &all {
            store
                .put_all(&[NewObject::new(*id, ObjectKind::Blob, payload)])
                .unwrap();
        }
        for (id, payload) in &all {
            assert_eq!(&*store.get(*id).unwrap(), payload.as_slice());
        }
    }
    assert!(
        segment(scratch.path(), 3).exists(),
        "six 64-byte objects need several segments"
    );
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    for (id, payload) in &all {
        assert_eq!(&*store.get(*id).unwrap(), payload.as_slice());
    }
    // New writes continue in the last segment.
    put(&store, &[b"more"]);
}

#[test]
fn concurrent_writers_store_every_object_once() {
    let scratch = Scratch::new("segment-threads");
    let store = Arc::new(SegmentObjectStore::open(scratch.path()).unwrap());
    let handles: Vec<_> = (0..8u8)
        .map(|thread| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                // Every thread also writes the shared object.
                put(&store, &[&[thread; 32], b"shared"])
            })
        })
        .collect();
    for handle in handles {
        for id in handle.join().unwrap() {
            assert!(store.contains(id).unwrap());
            store.get(id).unwrap();
        }
    }
    let shared = fs::read(segment(scratch.path(), 0)).unwrap();
    let needle = b"shared";
    let copies = shared.windows(needle.len()).filter(|w| w == needle).count();
    assert_eq!(copies, 1, "the shared object is stored once");
}

#[test]
fn only_segment_names_are_segments() {
    assert_eq!(segment_number("seg-00000007.log"), Some(7));
    for name in [
        "seg-7.log",
        "seg-0000000x.log",
        "other.log",
        "seg-00000007.tmp",
        "seg-00000007",
    ] {
        assert_eq!(segment_number(name), None, "{name}");
    }
    let scratch = Scratch::new("segment-stray");
    fs::create_dir_all(scratch.path().join("segments")).unwrap();
    fs::write(scratch.path().join("segments").join("notes.txt"), "hi").unwrap();
    SegmentObjectStore::open(scratch.path()).unwrap();
}

#[test]
fn a_directory_that_cannot_be_created_is_a_storage_error() {
    let scratch = Scratch::new("segment-blocked");
    fs::write(scratch.path().join("segments"), "a file, not a directory").unwrap();
    let error = SegmentObjectStore::open(scratch.path()).unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "open",
                ..
            }
        ),
        "{error:?}"
    );
}

#[cfg(unix)]
#[test]
fn a_segment_that_cannot_be_read_or_extended_is_a_storage_error() {
    // A directory where a segment should be: it opens, but cannot be read.
    let scratch = Scratch::new("segment-unreadable");
    fs::create_dir_all(segment(scratch.path(), 0)).unwrap();
    let error = SegmentObjectStore::open(scratch.path()).unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "open",
                ..
            }
        ),
        "{error:?}"
    );

    // A segment that is read-only cannot take a batch, and the failed append
    // leaves the file exactly as it was.
    let scratch = Scratch::new("segment-read-only");
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    let path = segment(scratch.path(), 0);
    let mut writer = store.writer.lock().unwrap();
    writer.file = std::fs::File::open(&path).unwrap();
    drop(writer);
    let (id, payload) = blob(b"rejected");
    let error = store
        .put_all(&[NewObject::new(id, ObjectKind::Blob, &payload)])
        .unwrap_err();
    assert!(
        matches!(
            error,
            Error::Storage {
                operation: "put_all",
                ..
            }
        ),
        "{error:?}"
    );
    assert!(!store.contains(id).unwrap());
    assert_eq!(fs::metadata(&path).unwrap().len(), 0);
}

/// The frames in a segment's bytes, as `(start, count, end)`: a test reads the
/// layout back to see how many frames a group wrote.
fn frames_in(bytes: &[u8]) -> Vec<(usize, u32, usize)> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        assert_eq!(&bytes[at..at + 4], b"GWB1", "a frame starts at {at}");
        let count = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
        let body = u64::from_le_bytes(bytes[at + 8..at + 16].try_into().unwrap());
        let end = at + 16 + usize::try_from(body).unwrap() + 32;
        frames.push((at, count, end));
        at = end;
    }
    frames
}

#[test]
fn a_group_is_one_frame_written_when_it_ends() {
    // One write and one sync per group: a crash can then tear only the last
    // frame, which is what lets opening tell a torn tail from damage.
    let scratch = Scratch::new("segment-group");
    let path = segment(scratch.path(), 0);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    let before = put(&store, &[b"before the group"]);
    let len = fs::read(&path).unwrap().len();

    store.begin_group().unwrap();
    let mut ids: Vec<_> = (0..5u8).flat_map(|n| put(&store, &[&[n; 16]])).collect();
    // Already stored, or already staged in this group: neither is staged again.
    put(&store, &[b"before the group", &[0u8; 16]]);
    assert_eq!(
        fs::read(&path).unwrap().len(),
        len,
        "nothing is written yet"
    );
    for (n, id) in ids.iter().enumerate() {
        assert!(
            store.contains(*id).unwrap(),
            "batch {n} is visible in the group"
        );
        assert_eq!(&*store.get(*id).unwrap(), &[u8::try_from(n).unwrap(); 16]);
    }
    store.end_group().unwrap();

    let bytes = fs::read(&path).unwrap();
    let frames = frames_in(&bytes);
    assert_eq!(frames.len(), 2, "the group is one frame after the first");
    assert_eq!(frames[1].1, 5, "with one record per new object");
    // A group that stores nothing new writes nothing.
    store.begin_group().unwrap();
    put(&store, &[&[1u8; 16]]);
    store.end_group().unwrap();
    store.begin_group().unwrap();
    store.end_group().unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);

    drop(store);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    ids.extend(before);
    for id in ids {
        store.get(id).unwrap();
    }
}

#[test]
fn a_group_that_does_not_fit_starts_one_new_segment_with_its_one_frame() {
    let scratch = Scratch::new("segment-group-roll");
    let store =
        SegmentObjectStore::open_with_limit(scratch.path(), 200, Durability::Durable).unwrap();
    let first = put(&store, &[&[9u8; 64]]);
    store.begin_group().unwrap();
    let mut ids: Vec<_> = (0..6u8).flat_map(|n| put(&store, &[&[n; 64]])).collect();
    store.end_group().unwrap();
    // The group's frame is larger than a segment, and is still one frame.
    let rolled = fs::read(segment(scratch.path(), 1)).unwrap();
    assert_eq!(frames_in(&rolled).len(), 1);
    assert_eq!(frames_in(&rolled)[0].1, 6);
    assert!(!segment(scratch.path(), 2).exists());
    drop(store);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    ids.extend(first);
    for id in ids {
        store.get(id).unwrap();
    }
}

#[test]
fn a_group_that_never_ends_leaves_nothing_on_disk() {
    // The crash before a group's flush: its objects were never acknowledged.
    let scratch = Scratch::new("segment-group-unended");
    let path = segment(scratch.path(), 0);
    let kept = {
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        let kept = put(&store, &[b"kept"]);
        store.begin_group().unwrap();
        put(&store, &[b"never flushed"]);
        kept
    };
    let bytes = fs::read(&path).unwrap();
    assert_eq!(frames_in(&bytes).len(), 1);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    assert_eq!(&*store.get(kept[0]).unwrap(), b"kept");
    assert!(
        !store
            .contains(object_id(ObjectKind::Blob, b"never flushed"))
            .unwrap()
    );
}

/// Damages one frame, given the segment's bytes and where the frame starts and
/// ends.
type Damage = fn(&mut [u8], usize, usize);

#[test]
fn a_damaged_frame_with_whole_frames_after_it_is_an_error_not_a_torn_tail() {
    // A crash can only tear the last write, so a bad frame that whole frames
    // follow is damage. Cutting it off would delete acknowledged batches, so
    // opening must refuse and leave the file exactly as it was.
    let damages: [(&str, Damage); 4] = [
        ("a payload byte", |bytes, start, _| {
            let at = start
                + bytes[start..]
                    .windows(6)
                    .position(|w| w == b"second")
                    .unwrap();
            bytes[at] ^= 1;
        }),
        ("the trailer", |bytes, _, end| bytes[end - 1] ^= 1),
        ("the magic", |bytes, start, _| bytes[start] ^= 1),
        ("the body length", |bytes, start, _| bytes[start + 8] ^= 1),
    ];
    let size = |path: &PathBuf| usize::try_from(fs::metadata(path).unwrap().len()).unwrap();
    for (what, damage) in damages {
        let scratch = Scratch::new("segment-damaged-middle");
        let path = segment(scratch.path(), 0);
        let (first, middle, third) = {
            let store = SegmentObjectStore::open(scratch.path()).unwrap();
            let first = put(&store, &[b"first"]);
            let start = size(&path);
            put(&store, &[b"second"]);
            let end = size(&path);
            let third = put(&store, &[b"third, acknowledged"]);
            (first, (start, end), third)
        };
        let original = fs::read(&path).unwrap();
        let mut broken = original.clone();
        damage(&mut broken, middle.0, middle.1);
        fs::write(&path, &broken).unwrap();

        let error = SegmentObjectStore::open(scratch.path()).unwrap_err();
        assert!(
            matches!(
                error,
                Error::Malformed {
                    what: "segment file",
                    ..
                }
            ),
            "{what}: {error:?}"
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            broken,
            "{what}: the file was changed"
        );

        // Nothing was cut: undoing the damage brings every batch back.
        fs::write(&path, &original).unwrap();
        let store = SegmentObjectStore::open(scratch.path()).unwrap();
        assert_eq!(&*store.get(first[0]).unwrap(), b"first", "{what}");
        assert_eq!(
            &*store.get(third[0]).unwrap(),
            b"third, acknowledged",
            "{what}"
        );
    }
}

fn syncs(store: &SegmentObjectStore) -> usize {
    store.syncs.load(std::sync::atomic::Ordering::Relaxed)
}

/// A store that is a cache, in a directory dropped with the test.
fn cache(name: &str) -> (SegmentObjectStore, Scratch) {
    let scratch = Scratch::new(name);
    let store = SegmentObjectStore::open_with(scratch.path(), Durability::Cache).unwrap();
    (store, scratch)
}

#[test]
fn a_cache_passes_the_object_store_conformance_suite() {
    object_store_conformance(|| {
        let scratch = Scratch::new("segment-cache-conformance");
        let store = SegmentObjectStore::open_with(scratch.path(), Durability::Cache).unwrap();
        Owned {
            store,
            _scratch: scratch,
        }
    });
}

#[test]
fn a_durable_store_syncs_and_a_cache_never_does() {
    let scratch = Scratch::new("segment-syncs-durable");
    let durable = SegmentObjectStore::open(scratch.path()).unwrap();
    assert_eq!(Durability::default(), Durability::Durable);
    put(&durable, &[b"one"]);
    assert_eq!(syncs(&durable), 1, "one flush for the frame");

    let (cache, _scratch) = cache("segment-syncs-cache");
    put(&cache, &[b"one", b"two"]);
    cache.begin_group().unwrap();
    put(&cache, &[b"three"]);
    cache.end_group().unwrap();
    assert_eq!(syncs(&cache), 0);
}

#[test]
fn a_cache_that_rolls_over_segments_still_reads_everything_and_never_syncs() {
    let scratch = Scratch::new("segment-cache-roll");
    let store =
        SegmentObjectStore::open_with_limit(scratch.path(), 200, Durability::Cache).unwrap();
    let ids: Vec<_> = (0..6)
        .flat_map(|n| {
            put(
                &store,
                &[format!("object number {n} with some padding").as_bytes()],
            )
        })
        .collect();
    assert!(segment(scratch.path(), 1).exists(), "it rolled");
    for id in ids {
        assert!(store.contains(id).unwrap());
        store.get(id).unwrap();
    }
    assert_eq!(syncs(&store), 0);
}

#[test]
fn a_cache_cuts_a_torn_tail_off_when_it_is_opened_like_any_store() {
    let scratch = Scratch::new("segment-cache-torn");
    let kept = {
        let store = SegmentObjectStore::open_with(scratch.path(), Durability::Cache).unwrap();
        put(&store, &[b"kept"])[0]
    };
    let path = segment(scratch.path(), 0);
    let whole = fs::read(&path).unwrap().len();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"GWB1 and then half a frame")
        .unwrap();
    let store = SegmentObjectStore::open_with(scratch.path(), Durability::Cache).unwrap();
    assert_eq!(fs::read(&path).unwrap().len(), whole);
    assert!(store.contains(kept).unwrap());
    assert_eq!(syncs(&store), 0);
}

#[test]
fn the_store_counts_its_bytes_and_knows_the_kind_of_what_it_holds() {
    let scratch = Scratch::new("segment-bytes");
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    assert_eq!(store.bytes(), 0);
    let ids = put(&store, &[b"first", b"second"]);
    let on_disk = fs::metadata(segment(scratch.path(), 0)).unwrap().len();
    assert_eq!(store.bytes(), on_disk, "every frame counted");
    assert_eq!(store.kind_of(ids[0]), Some(ObjectKind::Blob));
    assert_eq!(store.kind_of(object_id(ObjectKind::Blob, b"absent")), None);

    let tree = object_id(ObjectKind::Tree, b"a tree");
    store
        .put_all(&[NewObject::new(tree, ObjectKind::Tree, b"a tree")])
        .unwrap();
    assert_eq!(store.kind_of(tree), Some(ObjectKind::Tree));

    // A group's staged objects have a kind before they are written.
    store.begin_group().unwrap();
    let staged = put(&store, &[b"staged"])[0];
    assert_eq!(store.kind_of(staged), Some(ObjectKind::Blob));
    store.end_group().unwrap();

    // The count is rebuilt on reopening, and a torn tail is not in it.
    let whole = store.bytes();
    drop(store);
    OpenOptions::new()
        .append(true)
        .open(segment(scratch.path(), 0))
        .unwrap()
        .write_all(b"GWB1 half a frame")
        .unwrap();
    let reopened = SegmentObjectStore::open(scratch.path()).unwrap();
    assert_eq!(reopened.bytes(), whole);
}

#[test]
fn an_abandoned_group_writes_nothing_and_forgets_what_it_staged() {
    let scratch = Scratch::new("segment-group-aborted");
    let path = segment(scratch.path(), 0);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    let kept = put(&store, &[b"kept"]);
    let bytes = fs::read(&path).unwrap();
    store.begin_group().unwrap();
    let abandoned = put(&store, &[b"abandoned"]);
    store.abort_group().unwrap();
    assert!(!store.contains(abandoned[0]).unwrap());
    assert_eq!(fs::read(&path).unwrap(), bytes, "nothing was written");
    // The next group starts clean: its frame holds only its own objects.
    store.begin_group().unwrap();
    let next = put(&store, &[b"next"]);
    store.end_group().unwrap();
    let frames = frames_in(&fs::read(&path).unwrap());
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1].1, 1);
    // And outside a group, abandoning does nothing.
    store.abort_group().unwrap();
    drop(store);
    let store = SegmentObjectStore::open(scratch.path()).unwrap();
    store.get(kept[0]).unwrap();
    store.get(next[0]).unwrap();
    assert!(!store.contains(abandoned[0]).unwrap());
}
