//! Whether looking where the daemon points finds what a full scan finds.
//!
//! The change journal exists to make `gw status` and `gw commit` cheaper, and
//! it is only allowed to do that if their answers do not change. The test here
//! checks that claim end to end: it runs `gw` through a real daemon over a real
//! working copy, makes random edits, renames, deletions, and directory moves,
//! and after every step compares `gw status` through the daemon with one that
//! scans the whole tree. The platform watcher is wrapped in one that delays its
//! events, replaces bursts with a report of their directory, and overflows, the
//! ways a real one misbehaves.

#[cfg(test)]
mod test;
