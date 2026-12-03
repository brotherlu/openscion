//! Path order, and how a cursor in it decides which subtrees to visit.
//!
//! Paths sort by their bytes, but a tree sorts its entries by name alone, so
//! a directory `foo` sorts before a sibling `foo.rs` while every path beneath
//! it sorts after (`.` is below `/`). A walk that visits each directory as
//! though it were named `foo/` therefore comes out in byte order, and in that
//! order every path beneath a directory is contiguous. That contiguity is what
//! lets a cursor skip a whole subtree without reading it.

use graftwood_proto::{EntryKind, TreeEntry};

/// The bytes an entry sorts by among its siblings in path order: its name,
/// followed by `/` for a directory.
pub(super) fn path_order(entry: &TreeEntry) -> impl Iterator<Item = u8> + '_ {
    let slash = (entry.kind == EntryKind::Tree).then_some(b'/');
    entry.name.bytes().chain(slash)
}

/// What a walk resuming after a cursor does with a directory.
pub(super) enum Visit<'a> {
    /// Every path in the directory is at or before the cursor.
    Skip,
    /// Enter it, carrying the cursor in when it falls inside the directory,
    /// or none when every path in it comes after.
    Enter(Option<&'a str>),
}

/// What a walk resuming after `cursor` does on reaching the directory whose
/// paths all start with `inner` (which ends in `/`).
///
/// Every path beneath `inner` starts with it, so the cursor is inside the
/// directory, past all of it, or before all of it.
pub(super) fn visit<'a>(cursor: Option<&'a str>, inner: &str) -> Visit<'a> {
    match cursor {
        Some(cursor) if cursor.starts_with(inner) => Visit::Enter(Some(cursor)),
        Some(cursor) if cursor > inner => Visit::Skip,
        _ => Visit::Enter(None),
    }
}
