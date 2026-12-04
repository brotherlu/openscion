//! Unit tests for the filesystem object store: the conformance suite, the
//! file format byte for byte, damaged files, and a failure injected at every
//! step of a write.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use graftwood_core::testing::object_store_conformance;
use graftwood_core::{Error, NewObject, ObjectId, ObjectKind, ObjectStore, object_id};

use super::FsObjectStore;
use super::types::Step;
use crate::test_support::Scratch;

/// A store and the directory it lives in, dropped together.
#[derive(Debug)]
struct Owned {
    store: FsObjectStore,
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

#[test]
fn the_filesystem_store_conforms() {
    object_store_conformance(|| {
        let scratch = Scratch::new("conformance");
        let store = FsObjectStore::open(scratch.path()).unwrap();
        Owned {
            store,
            _scratch: scratch,
        }
    });
}

fn blob(text: &str) -> (ObjectId, Vec<u8>) {
    let bytes = text.as_bytes().to_vec();
    (object_id(ObjectKind::Blob, &bytes), bytes)
}

fn put(store: &FsObjectStore, items: &[(ObjectId, Vec<u8>)]) -> graftwood_core::Result<()> {
    let batch: Vec<_> = items
        .iter()
        .map(|(id, bytes)| NewObject::new(*id, ObjectKind::Blob, bytes))
        .collect();
    store.put_all(&batch)
}

/// The path an object's file must live at.
fn file_of(root: &Path, id: ObjectId) -> PathBuf {
    let hex = id.to_string();
    root.join("objects").join(&hex[..2]).join(&hex[2..])
}

/// Installs a hook that records every step and fails the one `fail` picks.
fn watch(
    store: &mut FsObjectStore,
    fail: Option<(Step, usize)>,
) -> Arc<Mutex<Vec<(Step, PathBuf)>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    store.hook = Some(Box::new(move |step, path| {
        let mut log = log.lock().unwrap();
        log.push((step, path.to_path_buf()));
        let nth = log.iter().filter(|(s, _)| *s == step).count();
        match fail {
            Some((target, n)) if target == step && n == nth => {
                Err(io::Error::other("injected failure"))
            }
            _ => Ok(()),
        }
    }));
    seen
}

fn count(seen: &Mutex<Vec<(Step, PathBuf)>>, step: Step) -> usize {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| *s == step)
        .count()
}

#[test]
fn an_object_file_is_a_two_byte_header_and_its_payload() {
    let scratch = Scratch::new("format");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let hello = blob("hello");
    let tree_payload = b"fa\0".iter().copied().chain([7; 32]).collect::<Vec<u8>>();
    let tree = (object_id(ObjectKind::Tree, &tree_payload), tree_payload);
    let batch = [
        NewObject::new(hello.0, ObjectKind::Blob, &hello.1),
        NewObject::new(tree.0, ObjectKind::Tree, &tree.1),
    ];
    store.put_all(&batch).unwrap();

    let mut expected = vec![0, b'b'];
    expected.extend_from_slice(b"hello");
    assert_eq!(
        fs::read(file_of(scratch.path(), hello.0)).unwrap(),
        expected
    );
    let mut expected = vec![0, b't'];
    expected.extend_from_slice(&tree.1);
    assert_eq!(fs::read(file_of(scratch.path(), tree.0)).unwrap(), expected);

    // The shard is the id's first two lowercase hex characters, and the file
    // the other sixty-two.
    let hex = hello.0.to_string();
    let shard = scratch.path().join("objects").join(&hex[..2]);
    assert!(shard.is_dir());
    assert_eq!(hex[2..].len(), 62);
    assert!(
        hex.chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
    );
    assert!(shard.join(&hex[2..]).is_file());
    // Nothing is left in the temporary directory.
    assert_eq!(
        fs::read_dir(scratch.path().join("objects/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn damaged_files_are_reported_and_never_returned() {
    let scratch = Scratch::new("damaged");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let item = blob("a payload long enough to damage");
    put(&store, std::slice::from_ref(&item)).unwrap();
    let path = file_of(scratch.path(), item.0);
    let good = fs::read(&path).unwrap();
    let corrupt = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        store.get(item.0).unwrap_err()
    };

    // A truncated payload, a flipped byte, and a kind that no longer matches
    // the id are all damage.
    for damaged in [
        good[..good.len() - 1].to_vec(),
        {
            let mut flipped = good.clone();
            flipped[5] ^= 1;
            flipped
        },
        {
            let mut swapped = good.clone();
            swapped[1] = b't';
            swapped
        },
        good[..2].to_vec(),
    ] {
        assert!(
            matches!(corrupt(&damaged), Error::CorruptObject { expected, .. } if expected == item.0),
            "{damaged:?}"
        );
    }
    // A header that cannot be read as one is malformed.
    let malformed = |error: Error| match error {
        Error::Malformed { what, reason } => {
            assert_eq!(what, "object file");
            reason
        }
        other => panic!("expected Malformed, got {other:?}"),
    };
    assert_eq!(malformed(corrupt(&[])), "truncated header");
    assert_eq!(malformed(corrupt(&[0])), "truncated header");
    let mut unknown_format = good.clone();
    unknown_format[0] = 1;
    assert_eq!(malformed(corrupt(&unknown_format)), "unknown format");
    let mut unknown_kind = good.clone();
    unknown_kind[1] = b'z';
    assert_eq!(malformed(corrupt(&unknown_kind)), "unknown kind");

    fs::write(&path, &good).unwrap();
    assert_eq!(&*store.get(item.0).unwrap(), &item.1[..]);
}

#[test]
fn opening_removes_what_a_crash_left_in_the_temporary_directory() {
    let scratch = Scratch::new("leftovers");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let item = blob("kept");
    put(&store, std::slice::from_ref(&item)).unwrap();
    let tmp = scratch.path().join("objects/tmp");
    fs::write(tmp.join("half-written"), [0, b'b', 1, 2]).unwrap();
    fs::write(tmp.join("another"), []).unwrap();
    drop(store);

    let reopened = FsObjectStore::open(scratch.path()).unwrap();
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0);
    assert_eq!(&*reopened.get(item.0).unwrap(), &item.1[..]);
}

#[test]
fn a_batch_writes_each_new_object_once_and_syncs_each_directory_once() {
    let scratch = Scratch::new("steps");
    let mut store = FsObjectStore::open(scratch.path()).unwrap();
    let seen = watch(&mut store, None);
    let items: Vec<_> = (0..12).map(|n| blob(&format!("object {n}"))).collect();
    // A duplicate within the batch is one object.
    let mut batch = items.clone();
    batch.push(items[0].clone());
    put(&store, &batch).unwrap();
    assert_eq!(count(&seen, Step::Written), 12);
    assert_eq!(count(&seen, Step::Synced), 12);
    assert_eq!(count(&seen, Step::Renamed), 12);
    let directories: BTreeSet<_> = items
        .iter()
        .map(|(id, _)| file_of(scratch.path(), *id).parent().unwrap().to_path_buf())
        .chain([scratch.path().join("objects")])
        .collect();
    let synced: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(step, _)| *step == Step::DirSynced)
        .map(|(_, path)| path.clone())
        .collect();
    assert_eq!(synced.len(), directories.len(), "each directory once");
    assert_eq!(synced.into_iter().collect::<BTreeSet<_>>(), directories);

    // Objects already present are not written again, nor their directories
    // synced.
    seen.lock().unwrap().clear();
    put(&store, &items).unwrap();
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_failure_at_any_step_of_a_write_leaves_only_complete_files() {
    let items: Vec<_> = (0..4).map(|n| blob(&format!("crash object {n}"))).collect();
    let totals = {
        let scratch = Scratch::new("crash-count");
        let mut store = FsObjectStore::open(scratch.path()).unwrap();
        let seen = watch(&mut store, None);
        put(&store, &items).unwrap();
        [Step::Written, Step::Synced, Step::Renamed, Step::DirSynced]
            .map(|step| (step, count(&seen, step)))
    };
    for (step, total) in totals {
        for n in 1..=total {
            let scratch = Scratch::new("crash");
            let mut store = FsObjectStore::open(scratch.path()).unwrap();
            watch(&mut store, Some((step, n)));
            let context = format!("failing {step:?} number {n} of {total}");

            let error = put(&store, &items).unwrap_err();
            assert!(
                matches!(
                    error,
                    Error::Storage {
                        operation: "put_all",
                        ..
                    }
                ),
                "{context}: {error:?}"
            );
            // Each object is there whole, or not there: never damaged.
            for (id, bytes) in &items {
                match store.get(*id) {
                    Ok(found) => assert_eq!(&*found, &bytes[..], "{context}"),
                    Err(Error::NotFound(_)) => {}
                    Err(other) => panic!("{context}: {other:?}"),
                }
            }
            drop(store);

            // A restart clears the leftovers and the batch can be written
            // again in full.
            let reopened = FsObjectStore::open(scratch.path()).unwrap();
            assert_eq!(
                fs::read_dir(scratch.path().join("objects/tmp"))
                    .unwrap()
                    .count(),
                0,
                "{context}"
            );
            put(&reopened, &items).unwrap();
            for (id, bytes) in &items {
                assert_eq!(&*reopened.get(*id).unwrap(), &bytes[..], "{context}");
            }
        }
    }
}

/// A blob whose id starts with `prefix`.
fn blob_with_prefix(prefix: &str) -> (ObjectId, Vec<u8>) {
    (0..100_000)
        .map(|n| blob(&format!("search {n}")))
        .find(|(id, _)| id.to_string().starts_with(prefix))
        .expect("an id with the prefix exists")
}

#[test]
fn filesystem_failures_are_storage_errors() {
    let scratch = Scratch::new("errors");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let item = blob_with_prefix("ab");
    let objects = scratch.path().join("objects");

    // A file where the shard directory should be.
    fs::write(objects.join("ab"), b"in the way").unwrap();
    assert!(matches!(
        store.contains(item.0),
        Err(Error::Storage {
            operation: "contains",
            ..
        })
    ));
    assert!(matches!(
        put(&store, std::slice::from_ref(&item)),
        Err(Error::Storage {
            operation: "put_all",
            ..
        })
    ));
    assert!(matches!(
        store.get(item.0),
        Err(Error::Storage {
            operation: "get",
            ..
        })
    ));
    fs::remove_file(objects.join("ab")).unwrap();

    // A directory where the object file should be.
    fs::create_dir_all(file_of(scratch.path(), item.0)).unwrap();
    assert!(matches!(
        store.get(item.0),
        Err(Error::Storage {
            operation: "get",
            ..
        })
    ));
}

#[test]
fn a_store_cannot_open_where_a_file_is_in_the_way() {
    let scratch = Scratch::new("open-errors");
    let blocked = scratch.path().join("blocked");
    fs::write(&blocked, b"a file").unwrap();
    assert!(matches!(
        FsObjectStore::open(&blocked),
        Err(Error::Storage {
            operation: "open",
            ..
        })
    ));

    // A leftover that cannot be removed, here a directory in `tmp/`.
    let root = scratch.path().join("root");
    FsObjectStore::open(&root).unwrap();
    fs::create_dir(root.join("objects/tmp/stuck")).unwrap();
    assert!(matches!(
        FsObjectStore::open(&root),
        Err(Error::Storage {
            operation: "open",
            ..
        })
    ));
}

#[test]
fn overlapping_batches_written_at_once_lose_nothing() {
    let scratch = Scratch::new("threads");
    let store = Arc::new(FsObjectStore::open(scratch.path()).unwrap());
    let items: Vec<_> = (0..60).map(|n| blob(&format!("shared {n}"))).collect();
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let store = Arc::clone(&store);
            let mut mine = items.clone();
            mine.rotate_left(thread * 15);
            scope.spawn(move || put(&store, &mine).unwrap());
        }
    });
    for (id, bytes) in &items {
        assert_eq!(&*store.get(*id).unwrap(), &bytes[..]);
    }
    assert_eq!(
        fs::read_dir(scratch.path().join("objects/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn the_store_has_a_debug_form_naming_its_directory() {
    let scratch = Scratch::new("debug");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let text = format!("{store:?}");
    assert!(text.starts_with("FsObjectStore"), "{text}");
    assert!(text.contains("objects"), "{text}");
}

#[test]
fn empty_batches_and_empty_payloads_are_fine() {
    let scratch = Scratch::new("empty");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    put(&store, &[]).unwrap();
    let empty = blob("");
    put(&store, std::slice::from_ref(&empty)).unwrap();
    assert_eq!(store.get(empty.0).unwrap().len(), 0);
    assert_eq!(
        fs::read(file_of(scratch.path(), empty.0)).unwrap(),
        [0, b'b']
    );
}

#[test]
fn a_file_is_synced_before_it_is_renamed_and_directories_after_every_rename() {
    let scratch = Scratch::new("order");
    let mut store = FsObjectStore::open(scratch.path()).unwrap();
    let root = scratch.path().to_path_buf();
    let rename_count = Arc::new(Mutex::new(0_usize));
    let in_hook = Arc::clone(&rename_count);
    let items: Vec<_> = (0..6).map(|n| blob(&format!("ordered {n}"))).collect();
    let total = items.len();
    let finals: Vec<PathBuf> = items.iter().map(|(id, _)| file_of(&root, *id)).collect();
    // The hook looks at the real filesystem at each step.
    store.hook = Some(Box::new(move |step, path| {
        match step {
            Step::Written => assert!(path.exists(), "a temporary file was not written"),
            Step::Synced => {
                assert!(
                    path.exists(),
                    "the temporary file is gone before the rename"
                );
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                let id = name.rsplit('-').next().unwrap().to_owned();
                let destination = finals
                    .iter()
                    .find(|candidate| candidate.to_string_lossy().ends_with(&id[2..]))
                    .unwrap();
                assert!(
                    !destination.exists(),
                    "{id} already had its final name when it was synced"
                );
            }
            Step::Renamed => {
                assert!(path.exists(), "a renamed file is missing");
                *in_hook.lock().unwrap() += 1;
            }
            Step::DirSynced => assert_eq!(
                *in_hook.lock().unwrap(),
                total,
                "a directory was synced before every rename"
            ),
        }
        Ok(())
    }));
    put(&store, &items).unwrap();
    assert_eq!(*rename_count.lock().unwrap(), total);
}

#[test]
fn a_large_batch_does_not_hold_a_file_descriptor_per_object() {
    let scratch = Scratch::new("many");
    let store = FsObjectStore::open(scratch.path()).unwrap();
    let items: Vec<_> = (0..2_000).map(|n| blob(&format!("many {n}"))).collect();
    put(&store, &items).unwrap();
    for (id, bytes) in items.iter().step_by(97) {
        assert_eq!(&*store.get(*id).unwrap(), &bytes[..]);
    }
    assert_eq!(
        fs::read_dir(scratch.path().join("objects/tmp"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn concurrent_work_returns_results_in_order_and_the_first_failure() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let doubled = super::concurrently((0..100).collect(), |n: u32| Ok(n * 2)).unwrap();
    assert_eq!(doubled, (0..100).map(|n| n * 2).collect::<Vec<_>>());

    // Items 10 and 50 fail: the error of the earlier one comes back, and every
    // item was still attempted.
    let attempted = AtomicUsize::new(0);
    let failed = super::concurrently((0..100).collect(), |n: u32| {
        attempted.fetch_add(1, Ordering::SeqCst);
        if n == 10 || n == 50 {
            Err(Error::Storage {
                operation: "test",
                message: format!("item {n}"),
            })
        } else {
            Ok(n)
        }
    })
    .unwrap_err();
    assert_eq!(
        failed,
        Error::Storage {
            operation: "test",
            message: "item 10".to_owned(),
        }
    );
    assert_eq!(attempted.load(Ordering::SeqCst), 100);

    // Nothing, and one thing, are fine.
    assert_eq!(super::concurrently(Vec::<u32>::new(), Ok).unwrap().len(), 0);
    assert_eq!(super::concurrently(vec![7_u32], Ok).unwrap(), [7]);
}

#[test]
fn a_panic_on_a_worker_thread_reaches_the_caller() {
    let result = std::panic::catch_unwind(|| {
        let _ = super::concurrently((0..40).collect(), |n: u32| -> graftwood_core::Result<u32> {
            assert_ne!(n, 25, "a worker died");
            Ok(n)
        });
    });
    assert!(result.is_err());
}

#[test]
fn a_batch_is_synced_on_several_threads_and_one_object_on_the_calling_thread() {
    let scratch = Scratch::new("threads-used");
    let mut store = FsObjectStore::open(scratch.path()).unwrap();
    let threads = Arc::new(Mutex::new(std::collections::HashSet::new()));
    let seen = Arc::clone(&threads);
    store.hook = Some(Box::new(move |step, _| {
        if step == Step::Synced {
            seen.lock().unwrap().insert(std::thread::current().id());
        }
        Ok(())
    }));
    let items: Vec<_> = (0..64).map(|n| blob(&format!("spread {n}"))).collect();
    put(&store, &items).unwrap();
    let several = threads.lock().unwrap().len();
    assert!(several > 1, "a batch of 64 was synced on {several} thread");
    assert!(several <= super::SYNC_WORKERS, "{several}");

    threads.lock().unwrap().clear();
    put(&store, &[blob("alone")]).unwrap();
    let alone: Vec<_> = threads.lock().unwrap().iter().copied().collect();
    assert_eq!(alone, [std::thread::current().id()]);
}
