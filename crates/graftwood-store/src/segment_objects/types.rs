//! The pieces of the segment file format.
//!
//! A segment is a sequence of batch frames:
//!
//! ```text
//! "GWB1"  u32 count  u64 body_len  body  [32] BLAKE3(body)
//! ```
//!
//! and the body is `count` records, `[u8 kind][32 id][u32 len][payload]`, all
//! integers little-endian. A frame is written with one `write` and one sync, so
//! it is whole or it is the torn tail of the last segment, and then no whole
//! frame follows it.

use graftwood_core::{ObjectId, ObjectKind};

/// The four bytes that start every batch frame.
pub(super) const MAGIC: [u8; 4] = *b"GWB1";
/// Bytes in a frame header: the magic, the record count, and the body length.
pub(super) const FRAME_HEADER_LEN: usize = 16;
/// Bytes in a frame trailer: the BLAKE3 hash of the body.
pub(super) const TRAILER_LEN: usize = 32;
/// Bytes in a record header: the kind, the id, and the payload length.
pub(super) const RECORD_HEADER_LEN: usize = 37;
/// [`FRAME_HEADER_LEN`] as a file offset.
pub(super) const FRAME_HEADER: u64 = 16;
/// [`TRAILER_LEN`] as a file offset.
pub(super) const TRAILER: u64 = 32;
/// [`RECORD_HEADER_LEN`] as a file offset.
pub(super) const RECORD_HEADER: u64 = 37;

/// How hard a store works to keep what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Durability {
    /// Every write is flushed to the drive before it returns, and so is the
    /// directory entry of every new segment: what a write acknowledged
    /// survives a crash. This is what a server's store needs.
    #[default]
    Durable,
    /// Nothing is flushed. What was written is in the operating system's hands,
    /// and a crash may lose the end of it, which opening the store cuts off
    /// like any torn tail. For a store that only holds copies of what lives
    /// elsewhere: every read is checked against the object's id, so a lost or
    /// damaged object costs a refetch and never a wrong answer.
    Cache,
}

/// Where an object's payload is.
#[derive(Debug, Clone, Copy)]
pub(super) struct Loc {
    pub(super) segment: u32,
    pub(super) offset: u64,
    pub(super) len: u32,
    pub(super) kind: ObjectKind,
}

/// Appends one record to a batch body.
pub(super) fn push_record(body: &mut Vec<u8>, kind: u8, id: ObjectId, payload: &[u8]) {
    body.push(kind);
    body.extend_from_slice(id.as_bytes());
    body.extend_from_slice(
        &u32::try_from(payload.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    body.extend_from_slice(payload);
}

/// Wraps a body into a frame.
pub(super) fn frame(count: u32, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 48);
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(blake3::hash(body).as_bytes());
    out
}

/// The name of segment `number`.
pub(super) fn segment_name(number: u32) -> String {
    format!("seg-{number:08}.log")
}

/// The number in a segment's file name, or `None` for any other name.
pub(super) fn segment_number(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("seg-")?.strip_suffix(".log")?;
    if digits.len() != 8 {
        return None;
    }
    digits.parse().ok()
}
