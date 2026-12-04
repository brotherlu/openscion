//! The byte that names an object's kind in a durable record.
//!
//! Both object stores write the kind next to the payload, because an id is
//! `BLAKE3(kind ‖ 0x20 ‖ len ‖ 0x00 ‖ payload)` and a read needs the kind to
//! check what it read against the id it was asked for.

use graftwood_core::ObjectKind;

/// The byte that names a kind, or `None` for a kind the object store does not
/// hold: changesets live in the log.
pub(crate) fn kind_byte(kind: ObjectKind) -> Option<u8> {
    match kind {
        ObjectKind::Blob => Some(b'b'),
        ObjectKind::Tree => Some(b't'),
        ObjectKind::Changeset => None,
    }
}

/// The kind a byte names.
pub(crate) fn kind_from_byte(byte: u8) -> Option<ObjectKind> {
    match byte {
        b'b' => Some(ObjectKind::Blob),
        b't' => Some(ObjectKind::Tree),
        _ => None,
    }
}
