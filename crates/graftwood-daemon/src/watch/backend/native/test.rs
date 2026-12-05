//! Tests for the platform watcher: how `notify` events become reports, and,
//! on a real filesystem, that the events the journal depends on arrive.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use graftwood_core::Rescan;
use notify::event::{AccessKind, CreateKind, DataChange, Flag, ModifyKind, RemoveKind, RenameMode};
use notify::{Event, EventKind};

use super::{Backend, Failure, Notify, Raw, failure, translate};

fn event(kind: EventKind, paths: &[&str]) -> Event {
    let mut event = Event::new(kind);
    for path in paths {
        event = event.add_path(PathBuf::from(path));
    }
    event
}

/// What the watcher reports for an event of `kind` on `paths`.
fn reports(kind: EventKind, paths: &[&str]) -> Vec<Raw> {
    translate(Ok(event(kind, paths)))
}

fn changed(path: &str, removed: bool) -> Raw {
    Raw::Changed {
        path: PathBuf::from(path),
        removed,
    }
}

#[test]
fn writes_creations_and_metadata_changes_are_changes() {
    for kind in [
        EventKind::Create(CreateKind::File),
        EventKind::Modify(ModifyKind::Data(DataChange::Content)),
        EventKind::Modify(ModifyKind::Metadata(
            notify::event::MetadataKind::Permissions,
        )),
        EventKind::Any,
    ] {
        assert_eq!(reports(kind, &["/r/a"]), [changed("/r/a", false)]);
    }
}

#[test]
fn removals_and_the_departing_side_of_a_rename_say_removed() {
    assert_eq!(
        reports(EventKind::Remove(RemoveKind::File), &["/r/a"]),
        [changed("/r/a", true)]
    );
    assert_eq!(
        reports(
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            &["/r/a"]
        ),
        [changed("/r/a", true)]
    );
    assert_eq!(
        reports(
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            &["/r/b"]
        ),
        [changed("/r/b", false)]
    );
}

#[test]
fn a_whole_rename_reports_both_ends_and_only_the_first_is_removed() {
    assert_eq!(
        reports(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &["/r/a", "/r/b"]
        ),
        [changed("/r/a", true), changed("/r/b", false)]
    );
}

#[test]
fn opening_and_closing_are_not_changes() {
    assert_eq!(reports(EventKind::Access(AccessKind::Any), &["/r/a"]), []);
}

#[test]
fn a_rescan_flag_is_lost_events_alongside_the_paths_it_names() {
    let flagged = Event::new(EventKind::Other)
        .add_path(PathBuf::from("/r/sub"))
        .set_flag(Flag::Rescan);
    assert_eq!(
        translate(Ok(flagged)),
        [Raw::Lost(Rescan::Overflow), changed("/r/sub", false)]
    );
}

#[test]
fn errors_mean_lost_events_and_a_reached_limit_says_so() {
    let limit = notify::Error::new(notify::ErrorKind::MaxFilesWatch);
    assert_eq!(translate(Err(limit)), [Raw::Lost(Rescan::WatchLimit)]);
    let other = notify::Error::generic("the queue broke");
    assert_eq!(translate(Err(other)), [Raw::Lost(Rescan::Overflow)]);
}

#[test]
fn a_watch_that_cannot_start_is_a_failure_and_the_limit_is_its_own() {
    assert_eq!(
        failure(&notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
        Failure::Limit
    );
    assert!(matches!(
        failure(&notify::Error::generic("no")),
        Failure::Failed(message) if message.contains("no")
    ));
    let sink = std::sync::Arc::new(|_: Raw| {});
    let missing = Notify::default().watch(std::path::Path::new("/definitely/not/there"), sink);
    assert!(matches!(missing, Err(Failure::Failed(_))));
}

/// Waits for an event on `path` matching `wanted`, up to five seconds.
fn await_event(
    events: &mpsc::Receiver<Raw>,
    path: &std::path::Path,
    wanted: impl Fn(bool) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match events.recv_timeout(left) {
            Ok(Raw::Changed {
                path: seen,
                removed,
            }) if seen == path && wanted(removed) => {
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

/// A real directory, watched; the canonical path, because the platform reports
/// those (`/var` is `/private/var` on macOS).
fn watched(name: &str) -> (PathBuf, mpsc::Receiver<Raw>, super::Handle) {
    let root = std::env::temp_dir().join(format!("gwn-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let (sender, receiver) = mpsc::channel();
    let sender = std::sync::Mutex::new(sender);
    let sink = std::sync::Arc::new(move |raw| {
        let _ = sender.lock().unwrap().send(raw);
    });
    let handle = Notify::default().watch(&root, sink).unwrap();
    (root, receiver, handle)
}

#[test]
fn live_a_new_file_and_a_write_to_it_are_reported() {
    let (root, events, _watch) = watched("write");
    let file = root.join("a.txt");
    fs::write(&file, b"one").unwrap();
    assert!(
        await_event(&events, &file, |_| true),
        "no event for the new file"
    );
    fs::write(&file, b"two").unwrap();
    assert!(
        await_event(&events, &file, |removed| !removed),
        "no event for the write"
    );
}

#[test]
fn live_a_removal_and_a_rename_are_reported() {
    let (root, events, _watch) = watched("remove");
    let (from, to) = (root.join("from.txt"), root.join("to.txt"));
    fs::write(&from, b"x").unwrap();
    assert!(await_event(&events, &from, |_| true));
    fs::rename(&from, &to).unwrap();
    assert!(
        await_event(&events, &to, |removed| !removed),
        "no event at the new name"
    );
    fs::remove_file(&to).unwrap();
    assert!(
        await_event(&events, &to, |removed| removed),
        "no removal event"
    );
}

#[test]
fn live_a_file_in_a_directory_made_after_the_watch_began_is_reported() {
    let (root, events, _watch) = watched("nested");
    let dir = root.join("made-later");
    fs::create_dir(&dir).unwrap();
    assert!(
        await_event(&events, &dir, |_| true),
        "no event for the directory"
    );
    // The platform needs a moment to start watching the new directory.
    std::thread::sleep(Duration::from_millis(200));
    let file = dir.join("inside.txt");
    fs::write(&file, b"x").unwrap();
    assert!(
        await_event(&events, &file, |_| true),
        "no event inside the new directory"
    );
}

#[test]
fn live_a_directory_renamed_into_place_is_reported_at_its_name() {
    let (root, events, _watch) = watched("moved");
    let outside = root.with_file_name(format!(
        "{}-outside",
        root.file_name().unwrap().to_str().unwrap()
    ));
    fs::create_dir_all(outside.join("deep")).unwrap();
    fs::write(outside.join("deep/f.txt"), b"x").unwrap();
    let target = root.join("arrived");
    fs::rename(&outside, &target).unwrap();
    assert!(
        await_event(&events, &target, |removed| !removed),
        "no event for the moved directory"
    );
}
