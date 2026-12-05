//! Snapshots: a store's objects as a file that carries its own checks.
//!
//! A snapshot is a sequence of the segment format's frames
//! (`types.rs`), one object to a frame, so a frame that is damaged costs one
//! object, not a batch. Each frame is hashed as a whole, and an importing store
//! checks every object against its id as well, so a snapshot can come from
//! anywhere (a file server, an object store, a base image) without being
//! trusted.
//!
//! [`export_directory`] reads a store's segments from disk without opening the
//! store: it never creates, cuts, or locks anything, so it is safe to run on the
//! directory of a store that is being written, which at worst leaves it with a
//! half-written frame at the end of a segment that it stops before.
//! [`SegmentObjectStore::import`] stores what verifies and counts what does not,
//! and it does not fail for a bad object: a snapshot is only ever a cache filler.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use graftwood_core::{Error, NewObject, ObjectId, ObjectKind, ObjectStore, Result, object_id};

use super::types::{
    FRAME_HEADER_LEN, MAGIC, RECORD_HEADER_LEN, TRAILER_LEN, frame, push_record, segment_name,
    segment_number,
};
use super::{SegmentObjectStore, storage};
use crate::kinds::{kind_byte, kind_from_byte};

/// The largest frame body an importer will believe: a damaged length must not
/// become a huge allocation.
const MAX_BODY: u64 = 1 << 31;

/// What writing a snapshot did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Exported {
    /// Objects written.
    pub objects: u64,
    /// Objects, or frames that could not be told apart, that were damaged and
    /// left out.
    pub skipped: u64,
}

/// What reading a snapshot did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct Imported {
    /// Objects stored, or already held.
    pub stored: u64,
    /// Objects left out because their frame or they themselves failed a check.
    pub skipped: u64,
    /// Whether the snapshot ended in something that could not be read as a
    /// frame, so that whatever followed it was not looked at.
    pub truncated: bool,
}

/// One object read out of a frame, not yet checked against its id.
type Record = (ObjectKind, ObjectId, Vec<u8>);

/// What reading one frame came to.
enum Frame {
    /// The input ended cleanly, between frames.
    End,
    /// A frame whose hash verified: its records.
    Whole(Vec<Record>),
    /// A frame whose hash did not verify, or whose records do not parse. Its
    /// length was readable, so the next frame can still be found.
    Damaged,
    /// The input ended inside a frame, or what is there is not a frame.
    Unreadable {
        /// Whether it ended early, which is what a writer in the middle of a
        /// frame looks like, rather than being garbage.
        cut_short: bool,
    },
}

/// Fills `buffer`, and says whether it got all of it, none of it, or part.
fn fill(reader: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..])? {
            0 => break,
            more => filled += more,
        }
    }
    Ok(filled)
}

/// Reads the next frame from `reader`.
fn next_frame(reader: &mut impl Read) -> io::Result<Frame> {
    let mut header = [0_u8; FRAME_HEADER_LEN];
    match fill(reader, &mut header)? {
        0 => return Ok(Frame::End),
        FRAME_HEADER_LEN => {}
        _ => return Ok(Frame::Unreadable { cut_short: true }),
    }
    if header[..4] != MAGIC {
        return Ok(Frame::Unreadable { cut_short: false });
    }
    let count = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let mut length = [0_u8; 8];
    length.copy_from_slice(&header[8..16]);
    let body_len = u64::from_le_bytes(length);
    if body_len > MAX_BODY {
        return Ok(Frame::Unreadable { cut_short: false });
    }
    let Ok(body_len) = usize::try_from(body_len) else {
        return Ok(Frame::Unreadable { cut_short: false });
    };
    let mut body = vec![0; body_len];
    if fill(reader, &mut body)? < body_len {
        return Ok(Frame::Unreadable { cut_short: true });
    }
    let mut trailer = [0_u8; TRAILER_LEN];
    if fill(reader, &mut trailer)? < TRAILER_LEN {
        return Ok(Frame::Unreadable { cut_short: true });
    }
    if blake3::hash(&body).as_bytes() != &trailer {
        return Ok(Frame::Damaged);
    }
    Ok(records(&body, count).map_or(Frame::Damaged, Frame::Whole))
}

/// Parses a verified frame body into its records, or `None` if it does not hold
/// exactly `count` of them.
fn records(mut body: &[u8], count: u32) -> Option<Vec<Record>> {
    let mut out = Vec::new();
    for _ in 0..count {
        if body.len() < RECORD_HEADER_LEN {
            return None;
        }
        let kind = kind_from_byte(body[0])?;
        let mut id = [0_u8; 32];
        id.copy_from_slice(&body[1..33]);
        let len = u32::from_le_bytes([body[33], body[34], body[35], body[36]]);
        let len = usize::try_from(len).ok()?;
        let rest = &body[RECORD_HEADER_LEN..];
        if rest.len() < len {
            return None;
        }
        out.push((kind, ObjectId::from_bytes(id), rest[..len].to_vec()));
        body = &rest[len..];
    }
    body.is_empty().then_some(out)
}

/// Whether `payload` is the object that `id` names as a `kind`.
fn genuine(kind: ObjectKind, id: ObjectId, payload: &[u8]) -> bool {
    object_id(kind, payload) == id
}

/// Writes every object under the store at `root` to `out` as a snapshot, one to
/// a frame, each once. A frame or object that fails its checks is left out and
/// counted; a segment's half-written last frame is not damage, and is not
/// counted.
///
/// # Errors
///
/// Returns [`Error::Storage`] when a segment cannot be read or `out` cannot be
/// written.
pub fn export_directory(root: &Path, out: &mut impl Write) -> Result<Exported> {
    let directory = root.join(super::SEGMENTS);
    let mut numbers = Vec::new();
    for entry in
        std::fs::read_dir(&directory).map_err(|error| storage("export", &directory, &error))?
    {
        let entry = entry.map_err(|error| storage("export", &directory, &error))?;
        if let Some(number) = entry.file_name().to_str().and_then(segment_number) {
            numbers.push(number);
        }
    }
    numbers.sort_unstable();
    let mut done = Exported::default();
    let mut seen = HashSet::new();
    for number in numbers {
        let path = directory.join(segment_name(number));
        let file = File::open(&path).map_err(|error| storage("export", &path, &error))?;
        let mut reader = BufReader::new(file);
        loop {
            let read = next_frame(&mut reader).map_err(|error| storage("export", &path, &error))?;
            match read {
                Frame::End | Frame::Unreadable { cut_short: true } => break,
                Frame::Unreadable { cut_short: false } => {
                    // Garbage where a frame should start: nothing after it in
                    // this segment can be found.
                    done.skipped += 1;
                    break;
                }
                Frame::Damaged => done.skipped += 1,
                Frame::Whole(found) => {
                    for (kind, id, payload) in found {
                        if !genuine(kind, id, &payload) {
                            done.skipped += 1;
                        } else if seen.insert(id) {
                            write_object(out, kind, id, &payload)?;
                            done.objects += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(done)
}

/// Writes one object as a frame of its own.
fn write_object(
    out: &mut impl Write,
    kind: ObjectKind,
    id: ObjectId,
    payload: &[u8],
) -> Result<()> {
    let mut body = Vec::new();
    // Blob and tree are the only kinds a store holds.
    push_record(&mut body, kind_byte(kind).unwrap_or(b'b'), id, payload);
    out.write_all(&frame(1, &body))
        .map_err(|error| Error::Storage {
            operation: "export",
            message: format!("cannot write the snapshot: {error}"),
        })
}

impl SegmentObjectStore {
    /// Reads a snapshot from `input` into the store: every object whose frame
    /// and id check out is stored, and everything else is counted and left
    /// out. A snapshot that is damaged, truncated, or not a snapshot at all is
    /// not an error; the result says how much of it was used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when `input` cannot be read or the store
    /// cannot be written.
    pub fn import(&self, input: &mut impl Read) -> Result<Imported> {
        let mut reader = BufReader::new(input);
        let mut done = Imported::default();
        loop {
            let read = next_frame(&mut reader).map_err(|error| Error::Storage {
                operation: "import",
                message: format!("cannot read the snapshot: {error}"),
            })?;
            match read {
                Frame::End => return Ok(done),
                Frame::Unreadable { .. } => {
                    done.truncated = true;
                    return Ok(done);
                }
                Frame::Damaged => done.skipped += 1,
                Frame::Whole(found) => {
                    let mut batch = Vec::new();
                    for (kind, id, payload) in &found {
                        if genuine(*kind, *id, payload) {
                            batch.push(NewObject::new(*id, *kind, payload));
                        } else {
                            done.skipped += 1;
                        }
                    }
                    self.put_all(&batch)?;
                    done.stored += batch.len() as u64;
                }
            }
        }
    }
}

#[cfg(test)]
mod test;
