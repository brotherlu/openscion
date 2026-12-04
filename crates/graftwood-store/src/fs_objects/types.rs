//! The pieces of the object file format, and the steps of a write.

use graftwood_core::ObjectKind;

/// The format byte of an object file whose payload is stored as it is.
pub(super) const FORMAT_RAW: u8 = 0;

/// The byte that names a kind in an object file, or `None` for a kind the
/// object store does not hold.
pub(super) fn kind_byte(kind: ObjectKind) -> Option<u8> {
    match kind {
        ObjectKind::Blob => Some(b'b'),
        ObjectKind::Tree => Some(b't'),
        ObjectKind::Changeset => None,
    }
}

/// The kind a byte in an object file names.
pub(super) fn kind_from_byte(byte: u8) -> Option<ObjectKind> {
    match byte {
        b'b' => Some(ObjectKind::Blob),
        b't' => Some(ObjectKind::Tree),
        _ => None,
    }
}

/// A point in writing a batch, at which a test can make the write fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// An object's temporary file was written.
    Written,
    /// An object's temporary file was synced.
    Synced,
    /// An object's file was renamed to its final name.
    Renamed,
    /// A directory that gained an entry was synced.
    DirSynced,
}
