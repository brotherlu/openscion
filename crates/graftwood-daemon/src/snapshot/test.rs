//! Unit tests for snapshots of the node store: taking one, and booting from it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use graftwood_core::{NewObject, ObjectId, ObjectKind, ObjectStore, object_id};

use super::{boot, write_snapshot};
use crate::generations::Generations;
use crate::{Daemon, DaemonConfig, Error};

fn dir(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gws-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn put(store: &Generations, text: &str) -> ObjectId {
    let payload = text.as_bytes();
    let id = object_id(ObjectKind::Blob, payload);
    store
        .put_all(&[NewObject::new(id, ObjectKind::Blob, payload)])
        .unwrap();
    id
}

/// A store with a few objects in it, and where it is.
fn filled(name: &str) -> (PathBuf, Vec<ObjectId>) {
    let root = dir(name).join("store");
    let store = Generations::open(&root, 1 << 20).unwrap();
    let ids = ["alpha", "bravo", "charlie"]
        .map(|text| put(&store, text))
        .to_vec();
    (root, ids)
}

#[test]
fn a_snapshot_boots_an_empty_store_and_every_object_is_served() {
    let (root, ids) = filled("round");
    let file = dir("round-file").join("objects.snapshot");
    let exported = write_snapshot(&root, &file).unwrap();
    assert_eq!(exported.objects, 3);
    assert!(!file.with_extension("snapshot.partial").exists());

    let fresh = Generations::open(dir("round-fresh").join("store"), 1 << 20).unwrap();
    assert!(fresh.is_empty());
    let loaded = boot(&fresh, &file).unwrap().unwrap();
    assert_eq!(
        (loaded.stored, loaded.skipped, loaded.truncated),
        (3, 0, false)
    );
    assert!(!fresh.is_empty());
    for id in ids {
        assert!(fresh.contains(id).unwrap());
    }
}

#[test]
fn a_store_that_holds_anything_ignores_the_snapshot_and_never_opens_it() {
    let (root, _) = filled("busy");
    let store = Generations::open(&root, 1 << 20).unwrap();
    let missing = dir("busy-file").join("no-such-file");
    assert_eq!(boot(&store, &missing).unwrap(), None);
}

#[test]
fn a_snapshot_that_is_missing_or_unreadable_is_an_error_and_a_damaged_one_is_not() {
    let fresh = Generations::open(dir("missing").join("store"), 1 << 20).unwrap();
    let missing = dir("missing-file").join("no-such-file");
    assert!(matches!(
        boot(&fresh, &missing),
        Err(Error::Snapshot { .. })
    ));

    // A file that is not a snapshot loads nothing and says so.
    let junk = dir("junk-file").join("junk");
    fs::write(&junk, b"definitely not a snapshot").unwrap();
    let loaded = boot(&fresh, &junk).unwrap().unwrap();
    assert_eq!((loaded.stored, loaded.truncated), (0, true));
}

#[test]
fn a_snapshot_holds_the_current_generation_and_not_the_previous_one() {
    let root = dir("generations").join("store");
    let store = Generations::open(&root, 4096).unwrap();
    let mut old = Vec::new();
    // Fill generations until at least one has rotated out.
    for n in 0..6 {
        old.push(put(&store, &format!("{n:0>1000}")));
    }
    let newest = put(&store, &format!("{:0>1000}", 99));
    drop(store);

    let file = dir("generations-file").join("snapshot");
    write_snapshot(&root, &file).unwrap();
    let fresh = Generations::open(dir("generations-fresh").join("store"), 1 << 20).unwrap();
    boot(&fresh, &file).unwrap().unwrap();
    assert!(
        fresh.contains(newest).unwrap(),
        "it is in the current generation"
    );
    assert!(
        old.iter().any(|id| !fresh.contains(*id).unwrap()),
        "what only an older generation held is not in it"
    );
}

#[test]
fn a_store_with_nothing_to_snapshot_is_an_error_and_leaves_no_file() {
    let nowhere = dir("nothing").join("store");
    let file = dir("nothing-file").join("snapshot");
    assert!(matches!(
        write_snapshot(&nowhere, &file),
        Err(Error::Snapshot { .. })
    ));
    assert!(!file.exists());
    assert!(!file.with_extension("partial").exists());
}

#[test]
fn a_file_that_cannot_be_written_is_an_error() {
    let (root, _) = filled("unwritable");
    let blocked = dir("unwritable-file").join("a-directory-not-a-file");
    fs::create_dir_all(&blocked).unwrap();
    assert!(matches!(
        write_snapshot(&root, &blocked.join("inside").join("snapshot")),
        Err(Error::Snapshot { .. })
    ));
}

#[tokio::test]
async fn a_daemon_boots_from_a_snapshot_before_it_listens_and_says_what_it_loaded() {
    let (root, _) = filled("daemon");
    let file = dir("daemon-file").join("snapshot");
    write_snapshot(&root, &file).unwrap();

    let home = dir("daemon-home");
    let config = DaemonConfig::new(home.join("d.sock"), "http://127.0.0.1:1").with_boot_from(&file);
    let daemon = Daemon::bind(&config).unwrap();
    assert_eq!(daemon.booted().unwrap().stored, 3);
    drop(daemon);

    // The store now holds objects, so a second start leaves the snapshot alone.
    let again = Daemon::bind(&config).unwrap();
    assert_eq!(again.booted(), None);
}

#[tokio::test]
async fn a_daemon_pointed_at_a_missing_snapshot_does_not_start() {
    let home = dir("daemon-missing");
    let socket = home.join("d.sock");
    let config = DaemonConfig::new(&socket, "http://127.0.0.1:1")
        .with_boot_from(home.join("no-such-snapshot"));
    assert!(matches!(Daemon::bind(&config), Err(Error::Snapshot { .. })));
    assert!(!socket.exists(), "it never listened");
}
