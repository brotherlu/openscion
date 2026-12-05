//! Unit tests for the change journal.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use graftwood_core::{RepoPath, Rescan};

use super::Journal;

fn path(text: &str) -> RepoPath {
    RepoPath::new(text).unwrap()
}

fn names(paths: Vec<RepoPath>) -> Vec<String> {
    paths.into_iter().map(|p| p.as_str().to_owned()).collect()
}

#[test]
fn a_journal_lists_what_was_touched_after_a_point() {
    let mut journal = Journal::new(100);
    journal.touch(path("a"), 1);
    journal.touch(path("b/c"), 2);
    journal.touch(path("d"), 3);
    assert_eq!(names(journal.since(0, 0).unwrap()), ["a", "b/c", "d"]);
    assert_eq!(names(journal.since(1, 0).unwrap()), ["b/c", "d"]);
    assert_eq!(names(journal.since(3, 0).unwrap()), Vec::<String>::new());
}

#[test]
fn a_path_touched_again_is_listed_once_and_late() {
    let mut journal = Journal::new(100);
    journal.touch(path("a"), 1);
    journal.touch(path("b"), 2);
    journal.touch(path("a"), 3);
    assert_eq!(journal.len(), 2);
    assert_eq!(names(journal.since(2, 0).unwrap()), ["a"]);
}

#[test]
fn a_point_from_before_the_journal_started_must_scan() {
    let journal = Journal::new(100);
    assert_eq!(journal.since(4, 5), Err(Rescan::Unregistered));
    assert!(journal.since(5, 5).is_ok());
}

#[test]
fn lost_events_make_every_earlier_point_scan_and_later_ones_fine() {
    let mut journal = Journal::new(100);
    journal.touch(path("a"), 1);
    journal.lose(Rescan::Overflow, 5);
    journal.touch(path("b"), 6);
    assert_eq!(journal.since(4, 0), Err(Rescan::Overflow));
    assert_eq!(journal.since(0, 0), Err(Rescan::Overflow));
    // A point at or after the loss was taken once the loss was behind it.
    assert_eq!(names(journal.since(5, 0).unwrap()), ["b"]);
}

#[test]
fn the_latest_loss_names_the_reason() {
    let mut journal = Journal::new(100);
    journal.lose(Rescan::Overflow, 2);
    journal.lose(Rescan::PlatformRescan, 4);
    assert_eq!(journal.since(1, 0), Err(Rescan::PlatformRescan));
    assert_eq!(journal.since(3, 0), Err(Rescan::PlatformRescan));
    assert!(journal.since(4, 0).is_ok());
}

#[test]
fn past_its_bound_the_journal_drops_the_older_half_and_raises_the_floor() {
    let mut journal = Journal::new(4);
    for sequence in 1..=5 {
        journal.touch(path(&format!("f{sequence}")), sequence);
    }
    // Five paths exceeded four: the two newest stay, the floor is the highest
    // dropped sequence.
    assert_eq!(journal.len(), 2);
    assert_eq!(journal.since(0, 0), Err(Rescan::JournalBound));
    assert_eq!(journal.since(2, 0), Err(Rescan::JournalBound));
    assert_eq!(names(journal.since(3, 0).unwrap()), ["f4", "f5"]);
    assert_eq!(names(journal.since(4, 0).unwrap()), ["f5"]);
}

#[test]
fn a_tiny_bound_still_works() {
    let mut journal = Journal::new(0);
    for sequence in 1..=10 {
        journal.touch(path(&format!("f{sequence}")), sequence);
    }
    assert!(journal.len() <= 2);
    assert_eq!(journal.since(10, 0).unwrap(), Vec::new());
}
