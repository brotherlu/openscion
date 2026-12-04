//! The segment object store: objects appended to a few large files.
//!
//! The filesystem store pays three serial flushes for every object (the file,
//! its shard directory, and `objects/`). This store writes a whole batch as one
//! frame at the end of the active segment and syncs once, so a batch costs one
//! flush however many objects it holds, plus one directory sync when it starts
//! a new segment. An in-memory index from id to location is rebuilt when the
//! store opens, by reading each record's header and skipping its payload.
//!
//! A frame is hashed as a whole, so a crash can leave only a torn frame at the
//! end of the last segment. Opening verifies that segment's frames and cuts a
//! torn tail off: a bad frame that no whole frame follows. A bad frame that
//! whole frames follow cannot come from a crash, which tears only the last
//! write, so it is reported and nothing is cut, since cutting it would delete
//! batches that were acknowledged; so is a damaged frame in any earlier
//! segment. Every
//! read re-hashes the payload against the id asked for and reports damage as
//! [`Error::CorruptObject`]. The format is in `types.rs`, and the promises are in
//! this crate's `README.md`.

mod types;

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use graftwood_core::{Error, NewObject, ObjectId, ObjectStore, Result, check_batch, object_id};

use crate::kinds::{kind_byte, kind_from_byte};
use types::{
    FRAME_HEADER, FRAME_HEADER_LEN, Loc, MAGIC, RECORD_HEADER, RECORD_HEADER_LEN, TRAILER,
    TRAILER_LEN, frame, push_record, segment_name, segment_number,
};

/// The directory under the root that holds the segments.
const SEGMENTS: &str = "segments";
/// A segment is rolled over once it would pass this size: large enough that
/// rolling is rare, small enough that no file is unwieldy.
const SEGMENT_LIMIT: u64 = 256 * 1024 * 1024;

/// Blobs and trees in append-only segment files.
pub struct SegmentObjectStore {
    directory: PathBuf,
    limit: u64,
    /// Read handles, by segment number. Appends never move existing bytes, so
    /// readers need no coordination with the writer beyond the index.
    readers: RwLock<HashMap<u32, Arc<File>>>,
    writer: Mutex<Writer>,
    index: RwLock<HashMap<ObjectId, Loc>>,
}

/// The segment being appended to.
struct Writer {
    number: u32,
    file: File,
    len: u64,
    /// Inside a group (see [`ObjectStore::begin_group`]): appends are not
    /// synced one by one.
    deferred: bool,
    /// Bytes were appended to `file` since it was last synced.
    dirty: bool,
}

impl std::fmt::Debug for SegmentObjectStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SegmentObjectStore")
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl SegmentObjectStore {
    /// Opens the store under `root`, creating `segments/` if it is missing,
    /// rebuilding the index, and cutting a torn tail off the last segment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when a file cannot be read or written, and
    /// [`Error::Malformed`] when a segment, other than a torn tail of the last,
    /// is not a sequence of whole frames.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_limit(root, SEGMENT_LIMIT)
    }

    fn open_with_limit(root: impl AsRef<Path>, limit: u64) -> Result<Self> {
        let directory = root.as_ref().join(SEGMENTS);
        fs::create_dir_all(&directory).map_err(|error| storage("open", &directory, &error))?;
        let mut numbers = BTreeSet::new();
        for entry in
            fs::read_dir(&directory).map_err(|error| storage("open", &directory, &error))?
        {
            let entry = entry.map_err(|error| storage("open", &directory, &error))?;
            if let Some(number) = entry.file_name().to_str().and_then(segment_number) {
                numbers.insert(number);
            }
        }
        let last = numbers.last().copied();
        let mut index = HashMap::new();
        let mut readers = HashMap::new();
        for &number in &numbers {
            let path = directory.join(segment_name(number));
            let file = File::open(&path).map_err(|error| storage("open", &path, &error))?;
            let len = file
                .metadata()
                .map_err(|error| storage("open", &path, &error))?
                .len();
            let good = scan(&file, number, len, Some(number) == last, &mut index, &path)?;
            if good < len {
                truncate(&path, good)?;
            }
            readers.insert(number, Arc::new(file));
        }
        let number = last.unwrap_or(0);
        let path = directory.join(segment_name(number));
        let fresh = last.is_none();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| storage("open", &path, &error))?;
        let len = file
            .metadata()
            .map_err(|error| storage("open", &path, &error))?
            .len();
        if fresh {
            // The first segment is itself an entry of `segments/`.
            sync_directory(&directory).map_err(|error| storage("open", &directory, &error))?;
            readers.insert(
                number,
                Arc::new(File::open(&path).map_err(|error| storage("open", &path, &error))?),
            );
        }
        Ok(Self {
            directory,
            limit,
            readers: RwLock::new(readers),
            writer: Mutex::new(Writer {
                number,
                file,
                len,
                deferred: false,
                dirty: false,
            }),
            index: RwLock::new(index),
        })
    }

    fn reader(&self, number: u32) -> Result<Arc<File>> {
        self.readers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&number)
            .cloned()
            .ok_or_else(|| Error::Storage {
                operation: "get",
                message: format!("segment {number} is not open"),
            })
    }
}

impl ObjectStore for SegmentObjectStore {
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        check_batch(objects)?;
        // One writer at a time: the check for what is already stored, the
        // append, and the index update are one step, so two writers never store
        // the same object twice.
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let mut body = Vec::new();
        let mut fresh = Vec::new();
        {
            let index = self.index.read().unwrap_or_else(PoisonError::into_inner);
            let mut seen = BTreeSet::new();
            for object in objects {
                if index.contains_key(&object.id) || !seen.insert(object.id) {
                    continue;
                }
                // `check_batch` refused every kind but blob and tree.
                let kind = kind_byte(object.kind).unwrap_or(b'b');
                let at = body.len() as u64 + RECORD_HEADER;
                push_record(&mut body, kind, object.id, object.payload);
                fresh.push((object.id, at, object.payload.len(), object.kind));
            }
        }
        if fresh.is_empty() {
            return Ok(());
        }
        let bytes = frame(u32::try_from(fresh.len()).unwrap_or(u32::MAX), &body);
        let rolled = writer.len > 0 && writer.len + bytes.len() as u64 > self.limit;
        if rolled {
            self.roll(&mut writer)?;
        }
        let base = writer.len + FRAME_HEADER;
        let path = self.directory.join(segment_name(writer.number));
        // Inside a group the sync waits for `end_group`, and one covers every
        // append since the group began.
        let deferred = writer.deferred;
        let appended = writer.file.write_all(&bytes).and_then(|()| {
            if deferred {
                Ok(())
            } else {
                writer.file.sync_all()
            }
        });
        if let Err(error) = appended {
            // Cut off whatever part of the frame reached the file, so the next
            // batch does not follow a torn one.
            let _ = writer.file.set_len(writer.len);
            return Err(storage("put_all", &path, &error));
        }
        if rolled {
            sync_directory(&self.directory)
                .map_err(|error| storage("put_all", &self.directory, &error))?;
        }
        writer.len += bytes.len() as u64;
        writer.dirty = deferred;
        let mut index = self.index.write().unwrap_or_else(PoisonError::into_inner);
        for (id, at, len, kind) in fresh {
            let loc = Loc {
                segment: writer.number,
                offset: base + at,
                len: u32::try_from(len).unwrap_or(u32::MAX),
                kind,
            };
            index.insert(id, loc);
        }
        Ok(())
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        let loc = *self
            .index
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .ok_or(Error::NotFound(id))?;
        let file = self.reader(loc.segment)?;
        let mut payload = vec![0; loc.len as usize];
        let path = self.directory.join(segment_name(loc.segment));
        read_at(&file, &mut payload, loc.offset).map_err(|error| storage("get", &path, &error))?;
        let actual = object_id(loc.kind, &payload);
        if actual != id {
            return Err(Error::CorruptObject {
                expected: id,
                actual,
            });
        }
        Ok(Arc::from(payload))
    }

    fn begin_group(&self) -> Result<()> {
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .deferred = true;
        Ok(())
    }

    fn end_group(&self) -> Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        writer.deferred = false;
        if writer.dirty {
            let path = self.directory.join(segment_name(writer.number));
            writer
                .file
                .sync_all()
                .map_err(|error| storage("end_group", &path, &error))?;
            writer.dirty = false;
        }
        Ok(())
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        Ok(self
            .index
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&id))
    }
}

impl SegmentObjectStore {
    /// Starts the next segment, so that the one just filled is never written
    /// again.
    fn roll(&self, writer: &mut Writer) -> Result<()> {
        if writer.dirty {
            // A group's `end_group` syncs only the segment it ends in.
            let old = self.directory.join(segment_name(writer.number));
            writer
                .file
                .sync_all()
                .map_err(|error| storage("put_all", &old, &error))?;
        }
        let number = writer.number + 1;
        let path = self.directory.join(segment_name(number));
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .map_err(|error| storage("put_all", &path, &error))?;
        let reader = File::open(&path).map_err(|error| storage("put_all", &path, &error))?;
        self.readers
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(number, Arc::new(reader));
        *writer = Writer {
            number,
            file,
            len: 0,
            deferred: writer.deferred,
            dirty: false,
        };
        Ok(())
    }
}

/// Reads one segment's frames into `index` and returns how many bytes of it are
/// whole frames. In the last segment a frame that is cut short or fails its hash
/// is a torn tail, and the answer stops before it, but only if no whole frame
/// follows it; anywhere else, or with a whole frame after it, it is an error.
fn scan(
    file: &File,
    number: u32,
    len: u64,
    last: bool,
    index: &mut HashMap<ObjectId, Loc>,
    path: &Path,
) -> Result<u64> {
    let damaged = |reason| Error::Malformed {
        what: "segment file",
        reason,
    };
    let mut at = 0;
    while at < len {
        let outcome = frame_at(file, number, len, at, last, index, path)?;
        match outcome {
            Some(end) => at = end,
            None if last && !whole_frame_after(file, number, len, at, path)? => return Ok(at),
            None if last => {
                return Err(damaged(
                    "a frame fails its hash or is unreadable, and whole frames follow it",
                ));
            }
            None => return Err(damaged("a frame is cut short or fails its hash")),
        }
    }
    Ok(at)
}

/// Whether a whole frame, one whose hash verifies, starts anywhere after the bad
/// frame at `bad` in the last segment. A crash tears only the last write, so if
/// one does, the bad frame is damage and not a torn tail.
///
/// A bad frame's own length cannot be trusted, so this looks for the frame
/// magic at every position after it and verifies a frame at each one found.
/// It reads the rest of the segment once, which on a real torn tail is a part of
/// one batch.
fn whole_frame_after(file: &File, number: u32, len: u64, bad: u64, path: &Path) -> Result<bool> {
    let from = bad + 1;
    let size = usize::try_from(len - from).map_err(|_| Error::Malformed {
        what: "segment file",
        reason: "a segment is impossibly long",
    })?;
    let mut rest = vec![0; size];
    read_at(file, &mut rest, from).map_err(|error| storage("open", path, &error))?;
    let mut scratch = HashMap::new();
    for (offset, window) in rest.windows(MAGIC.len()).enumerate() {
        if window == MAGIC
            && frame_at(
                file,
                number,
                len,
                from + offset as u64,
                true,
                &mut scratch,
                path,
            )?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reads the frame at `at`, adding its records to `index`, and returns where it
/// ends, or `None` if it is incomplete or fails its hash.
fn frame_at(
    file: &File,
    number: u32,
    len: u64,
    at: u64,
    verify: bool,
    index: &mut HashMap<ObjectId, Loc>,
    path: &Path,
) -> Result<Option<u64>> {
    let io = |error: io::Error| storage("open", path, &error);
    let malformed = |reason| Error::Malformed {
        what: "segment file",
        reason,
    };
    if at + FRAME_HEADER > len {
        return Ok(None);
    }
    let mut header = [0; FRAME_HEADER_LEN];
    read_at(file, &mut header, at).map_err(io)?;
    if header[..4] != MAGIC {
        return Ok(None);
    }
    let count = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let mut size = [0; 8];
    size.copy_from_slice(&header[8..]);
    let body_len = u64::from_le_bytes(size);
    let end = at
        .checked_add(FRAME_HEADER + body_len + TRAILER)
        .ok_or_else(|| malformed("a frame is impossibly long"))?;
    if end > len {
        return Ok(None);
    }
    let body_at = at + FRAME_HEADER;
    if verify {
        let size =
            usize::try_from(body_len).map_err(|_| malformed("a frame is impossibly long"))?;
        let mut body = vec![0; size];
        read_at(file, &mut body, body_at).map_err(io)?;
        let mut trailer = [0; TRAILER_LEN];
        read_at(file, &mut trailer, body_at + body_len).map_err(io)?;
        if blake3::hash(&body).as_bytes() != &trailer {
            return Ok(None);
        }
    }
    let mut cursor = body_at;
    let mut found = Vec::new();
    for _ in 0..count {
        if cursor + RECORD_HEADER > body_at + body_len {
            return Err(malformed("a record runs past its frame"));
        }
        let mut record = [0; RECORD_HEADER_LEN];
        read_at(file, &mut record, cursor).map_err(io)?;
        let kind = kind_from_byte(record[0]).ok_or_else(|| malformed("unknown kind"))?;
        let mut id = [0; 32];
        id.copy_from_slice(&record[1..33]);
        let payload = u32::from_le_bytes([record[33], record[34], record[35], record[36]]);
        let offset = cursor + RECORD_HEADER;
        if offset + u64::from(payload) > body_at + body_len {
            return Err(malformed("a record runs past its frame"));
        }
        found.push((
            ObjectId::from_bytes(id),
            Loc {
                segment: number,
                offset,
                len: payload,
                kind,
            },
        ));
        cursor = offset + u64::from(payload);
    }
    if cursor != body_at + body_len {
        return Err(malformed("a frame has bytes its records do not use"));
    }
    index.extend(found);
    Ok(Some(end))
}

/// Cuts `path` back to `len` bytes and syncs it.
fn truncate(path: &Path, len: u64) -> Result<()> {
    let cut = || -> io::Result<()> {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(len)?;
        file.sync_all()
    };
    cut().map_err(|error| storage("open", path, &error))
}

#[cfg(unix)]
fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buffer, offset)
}

#[cfg(windows)]
fn read_at(file: &File, mut buffer: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buffer.is_empty() {
        let n = std::os::windows::fs::FileExt::seek_read(file, buffer, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer = &mut buffer[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Syncs a directory so the entries added to it are durable. Where a
/// directory cannot be opened for syncing, there is nothing to do.
fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(directory)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

fn storage(operation: &'static str, path: &Path, error: &io::Error) -> Error {
    Error::Storage {
        operation,
        message: format!("{}: {error}", path.display()),
    }
}

#[cfg(test)]
mod test;
