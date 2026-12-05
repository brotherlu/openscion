//! Unit tests for the registry, over a scripted backend: events, rescans,
//! the journal's bound, and the freshness fence.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use graftwood_core::{ChangesRequest, ChangesResponse, RepoPath, Rescan};

use super::{Registry, WatchError};
use crate::watch::backend::Raw;
use crate::watch::backend::scripted::Scripted;

/// A working copy: a directory with `.gw/` in it.
fn working_copy(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gwr-{}-{name}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".gw")).unwrap();
    // The platform reports real paths: `/var` is `/private/var` on macOS.
    fs::canonicalize(dir).unwrap()
}

fn registry(backend: &Arc<Scripted>, bound: usize, timeout: Duration) -> Registry {
    Registry::new(
        Arc::clone(backend) as Arc<_>,
        "instance-under-test".to_owned(),
        bound,
        timeout,
    )
}

fn quick() -> (Arc<Scripted>, Registry) {
    let backend = Arc::new(Scripted::new());
    let registry = registry(&backend, 1000, Duration::from_secs(5));
    (backend, registry)
}

fn text(root: &Path) -> String {
    root.to_str().unwrap().to_owned()
}

fn ask(registry: &Registry, root: &Path, since: &graftwood_core::Token) -> ChangesResponse {
    registry.changes(&ChangesRequest::new(text(root), since.clone()))
}

fn names(paths: &[RepoPath]) -> Vec<&str> {
    paths.iter().map(RepoPath::as_str).collect()
}

/// Unpacks an answer that lists changes: its files, directories, and token.
fn changed(answer: ChangesResponse) -> (Vec<String>, Vec<String>, graftwood_core::Token) {
    match answer {
        ChangesResponse::Changed { paths, dirs, token } => (
            names(&paths).into_iter().map(str::to_owned).collect(),
            names(&dirs).into_iter().map(str::to_owned).collect(),
            token,
        ),
        other => panic!("expected changes, got {other:?}"),
    }
}

fn rescanned(answer: &ChangesResponse) -> Rescan {
    match answer {
        ChangesResponse::Rescan { rescan, .. } => *rescan,
        other => panic!("expected a rescan, got {other:?}"),
    }
}

#[test]
fn watching_is_idempotent_and_names_this_daemon() {
    let (_, registry) = quick();
    let root = working_copy("idem");
    let first = registry.watch(&text(&root)).unwrap();
    let second = registry.watch(&text(&root)).unwrap();
    assert_eq!(first.instance, "instance-under-test");
    assert_eq!(first.root, text(&root));
    assert_eq!(first, second);
}

#[test]
fn only_an_absolute_path_to_a_directory_can_be_watched() {
    let (_, registry) = quick();
    for bad in ["relative/dir", "/definitely/not/there"] {
        assert_eq!(
            registry.watch(bad),
            Err(WatchError::NotADirectory(bad.to_owned()))
        );
    }
    let file = working_copy("file").join("a.txt");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(
        registry.watch(file.to_str().unwrap()),
        Err(WatchError::NotADirectory(_))
    ));
}

#[test]
fn events_become_the_paths_since_a_token_and_the_answer_resumes() {
    let (backend, registry) = quick();
    let root = working_copy("events");
    let start = registry.watch(&text(&root)).unwrap();
    fs::write(root.join("a.txt"), b"a").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/lib.rs"), b"l").unwrap();
    backend.touch(&root, "a.txt");
    backend.touch(&root, "src/lib.rs");

    let (files, dirs, token) = changed(ask(&registry, &root, &start));
    assert_eq!(
        (files, dirs),
        (vec!["a.txt".into(), "src/lib.rs".into()], vec![])
    );

    // From the new token, only later events.
    fs::write(root.join("b.txt"), b"b").unwrap();
    backend.touch(&root, "b.txt");
    let (files, _, _) = changed(ask(&registry, &root, &token));
    assert_eq!(files, ["b.txt"]);

    // And from it again with nothing new: nothing.
    let (_, _, token) = changed(ask(&registry, &root, &start));
    let (files, dirs, _) = changed(ask(&registry, &root, &token));
    assert_eq!((files, dirs), (vec![], vec![]));
}

#[test]
fn a_directory_or_a_path_that_is_gone_is_listed_as_a_directory() {
    let (backend, registry) = quick();
    let root = working_copy("dirs");
    let start = registry.watch(&text(&root)).unwrap();
    fs::create_dir_all(root.join("moved-in/deep")).unwrap();
    backend.touch(&root, "moved-in");
    backend.touch(&root, "deleted.txt");
    backend.touch(&root, "kept.txt");
    fs::write(root.join("kept.txt"), b"k").unwrap();
    let (files, dirs, _) = changed(ask(&registry, &root, &start));
    assert_eq!(files, ["kept.txt"]);
    assert_eq!(dirs, ["deleted.txt", "moved-in"]);
}

#[test]
fn a_symlink_to_a_directory_is_a_path_not_a_directory() {
    let (backend, registry) = quick();
    let root = working_copy("link");
    let start = registry.watch(&text(&root)).unwrap();
    fs::create_dir(root.join("real")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("real", root.join("link")).unwrap();
    backend.touch(&root, "link");
    let (files, dirs, _) = changed(ask(&registry, &root, &start));
    assert_eq!((files, dirs), (vec!["link".to_owned()], vec![]));
}

#[test]
fn events_under_the_state_directory_and_outside_the_root_are_not_changes() {
    let (backend, registry) = quick();
    let root = working_copy("ignored");
    let start = registry.watch(&text(&root)).unwrap();
    backend.touch(&root, ".gw/state");
    backend.touch(&root, ".gw/nested/file");
    backend.emit(
        &root,
        Raw::Changed {
            path: PathBuf::from("/somewhere/else.txt"),
            removed: false,
        },
    );
    let (files, dirs, _) = changed(ask(&registry, &root, &start));
    assert_eq!((files, dirs), (vec![], vec![]));
}

#[test]
fn lost_events_make_the_client_scan_until_it_holds_a_later_token() {
    for reason in [Rescan::Overflow, Rescan::PlatformRescan, Rescan::WatchLimit] {
        let (backend, registry) = quick();
        let root = working_copy("lost");
        let start = registry.watch(&text(&root)).unwrap();
        backend.emit(&root, Raw::Lost(reason));
        let answer = ask(&registry, &root, &start);
        assert_eq!(rescanned(&answer), reason);

        // The token the rescan came with is taken after the loss.
        fs::write(root.join("after.txt"), b"x").unwrap();
        backend.touch(&root, "after.txt");
        let (files, _, _) = changed(ask(&registry, &root, answer.token()));
        assert_eq!(files, ["after.txt"]);
    }
}

#[test]
fn a_name_that_is_not_a_repository_path_cannot_be_reported_so_the_client_scans() {
    let (backend, registry) = quick();
    let root = working_copy("longname");
    let start = registry.watch(&text(&root)).unwrap();
    backend.touch(&root, &"x".repeat(300));
    assert_eq!(
        rescanned(&ask(&registry, &root, &start)),
        Rescan::PlatformRescan
    );
}

#[test]
fn a_root_the_platform_cannot_watch_is_always_a_rescan() {
    let backend = Arc::new(Scripted::new());
    backend.hit_the_limit();
    let registry = registry(&backend, 1000, Duration::from_secs(5));
    let root = working_copy("limit");
    let start = registry.watch(&text(&root)).unwrap();
    assert_eq!(
        rescanned(&ask(&registry, &root, &start)),
        Rescan::WatchLimit
    );
}

#[test]
fn a_token_from_another_daemon_or_root_or_the_future_is_refused() {
    let (_, registry) = quick();
    let root = working_copy("foreign");
    let start = registry.watch(&text(&root)).unwrap();

    let mut other = start.clone();
    other.instance = "an-older-daemon".to_owned();
    assert_eq!(
        rescanned(&ask(&registry, &root, &other)),
        Rescan::OtherInstance
    );

    let mut future = start.clone();
    future.sequence += 1000;
    assert_eq!(
        rescanned(&ask(&registry, &root, &future)),
        Rescan::OtherInstance
    );

    let mut elsewhere = start;
    elsewhere.root = "/another/root".to_owned();
    assert_eq!(
        rescanned(&ask(&registry, &root, &elsewhere)),
        Rescan::Unregistered
    );
}

#[test]
fn a_root_never_watched_is_unregistered() {
    let (_, registry) = quick();
    let root = working_copy("never");
    let token = graftwood_core::Token::new("instance-under-test", text(&root), 0);
    assert_eq!(
        rescanned(&ask(&registry, &root, &token)),
        Rescan::Unregistered
    );
}

#[test]
fn a_write_to_the_root_directory_itself_is_not_a_change() {
    let (backend, registry) = quick();
    let root = working_copy("rootwrite");
    let start = registry.watch(&text(&root)).unwrap();
    backend.emit(
        &root,
        Raw::Changed {
            path: root.clone(),
            removed: false,
        },
    );
    let (files, dirs, _) = changed(ask(&registry, &root, &start));
    assert_eq!((files, dirs), (vec![], vec![]));
}

#[test]
fn a_root_that_is_deleted_is_dropped_and_a_new_watch_starts_after_the_old_token() {
    let (backend, registry) = quick();
    let root = working_copy("gone");
    let old = registry.watch(&text(&root)).unwrap();
    backend.emit(
        &root,
        Raw::Changed {
            path: root.clone(),
            removed: true,
        },
    );
    // Wait for the event to be applied.
    let mut answer = ask(&registry, &root, &old);
    for _ in 0..200 {
        if rescanned(&answer) == Rescan::Unregistered {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
        answer = ask(&registry, &root, &old);
    }
    assert_eq!(rescanned(&answer), Rescan::Unregistered);

    // Watching it again starts a new journal, and the old token is from
    // before it.
    let fresh = registry.watch(&text(&root)).unwrap();
    assert!(fresh.sequence > old.sequence);
    assert_eq!(
        rescanned(&ask(&registry, &root, &old)),
        Rescan::Unregistered
    );
    assert!(matches!(
        ask(&registry, &root, &fresh),
        ChangesResponse::Changed { .. }
    ));
}

#[test]
fn past_the_journal_bound_an_old_token_rescans_and_a_new_one_does_not() {
    let backend = Arc::new(Scripted::new());
    let registry = registry(&backend, 4, Duration::from_secs(5));
    let root = working_copy("bound");
    let start = registry.watch(&text(&root)).unwrap();
    for n in 0..10 {
        backend.touch(&root, &format!("f{n}.txt"));
    }
    assert_eq!(
        rescanned(&ask(&registry, &root, &start)),
        Rescan::JournalBound
    );
    // A token taken now is past everything dropped.
    let answer = ask(&registry, &root, &start);
    let (files, _, _) = changed(ask(&registry, &root, answer.token()));
    assert_eq!(files, Vec::<String>::new());
}

#[test]
fn a_slow_watcher_still_reports_an_edit_made_before_the_question() {
    let backend = Arc::new(Scripted::delayed(Duration::from_millis(150)));
    let registry = registry(&backend, 1000, Duration::from_secs(5));
    let root = working_copy("slow");
    let start = registry.watch(&text(&root)).unwrap();
    fs::write(root.join("edited.txt"), b"x").unwrap();
    backend.touch(&root, "edited.txt");
    // The event is still 150 ms away. The answer waits for it.
    let (files, _, _) = changed(ask(&registry, &root, &start));
    assert_eq!(files, ["edited.txt"]);
}

#[test]
fn a_watcher_too_slow_to_confirm_in_time_means_scan_never_a_miss() {
    let backend = Arc::new(Scripted::delayed(Duration::from_secs(3)));
    let registry = registry(&backend, 1000, Duration::from_millis(100));
    let root = working_copy("stalled");
    let start = registry.watch(&text(&root)).unwrap();
    fs::write(root.join("edited.txt"), b"x").unwrap();
    backend.touch(&root, "edited.txt");
    assert_eq!(
        rescanned(&ask(&registry, &root, &start)),
        Rescan::Unconfirmed
    );
}

#[test]
fn a_root_without_a_state_directory_cannot_be_confirmed() {
    let (_, registry) = quick();
    let root = working_copy("nostate");
    fs::remove_dir_all(root.join(".gw")).unwrap();
    let start = registry.watch(&text(&root)).unwrap();
    assert_eq!(
        rescanned(&ask(&registry, &root, &start)),
        Rescan::Unconfirmed
    );
}

#[test]
fn a_confirmation_leaves_no_sentinel_behind() {
    let (_, registry) = quick();
    let root = working_copy("tidy");
    let start = registry.watch(&text(&root)).unwrap();
    for _ in 0..3 {
        let _ = ask(&registry, &root, &start);
    }
    let left: Vec<_> = fs::read_dir(root.join(".gw")).unwrap().collect();
    assert!(left.is_empty(), "{left:?}");
}
