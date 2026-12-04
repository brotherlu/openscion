//! The pieces of the object file format, and the steps of a write.

/// The format byte of an object file whose payload is stored as it is.
pub(super) const FORMAT_RAW: u8 = 0;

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
