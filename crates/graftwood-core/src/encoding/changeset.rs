//! The canonical changeset encoding, format version 1.

use std::collections::BTreeMap;

use graftwood_proto::{Change, Changeset, CreateChangeset, EntryKind, ObjectId, RepoPath};

use super::tree::{kind_byte, kind_from_byte};
use crate::{Error, Result};

const FORMAT_VERSION: u8 = 1;

/// Encodes a changeset canonically; its id is the hash of these bytes.
///
/// Integers are big-endian and every string is a `u32` byte length followed
/// by its UTF-8 bytes. Changes are written in the order given, which for a
/// stored [`Changeset`] is path order.
///
/// Counts and lengths are written as `u32`. The repository bounds every count
/// and string far below that before it encodes anything, so a value that does
/// not fit is never produced for a changeset it accepts; one that somehow did
/// would saturate and still encode deterministically.
#[must_use]
pub fn encode_changeset(changeset: &Changeset) -> Vec<u8> {
    let mut out = vec![FORMAT_VERSION];
    put_len(&mut out, changeset.parents.len());
    for parent in &changeset.parents {
        out.extend_from_slice(parent.as_bytes());
    }
    put_len(&mut out, changeset.changes.len());
    for change in &changeset.changes {
        match change {
            Change::Upsert { path, kind, blob } => {
                out.push(b'u');
                put_str(&mut out, path.as_str());
                out.push(kind_byte(*kind));
                out.extend_from_slice(blob.as_bytes());
            }
            Change::Delete { path } => {
                out.push(b'd');
                put_str(&mut out, path.as_str());
            }
        }
    }
    put_str(&mut out, &changeset.author);
    put_str(&mut out, &changeset.message);
    out.extend_from_slice(&changeset.created_at.to_be_bytes());
    put_len(&mut out, changeset.metadata.len());
    for (key, value) in &changeset.metadata {
        put_str(&mut out, key);
        put_str(&mut out, value);
    }
    out
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    let len = u32::try_from(len).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    put_len(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

fn malformed(reason: &'static str) -> Error {
    Error::Malformed {
        what: "changeset",
        reason,
    }
}

/// A cursor over the bytes being decoded.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.bytes.len() < len {
            return Err(malformed("truncated"));
        }
        let (head, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| malformed("truncated"))?;
        Ok(u32::from_be_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| malformed("truncated"))?;
        Ok(u64::from_be_bytes(bytes))
    }

    fn id(&mut self) -> Result<ObjectId> {
        let bytes: [u8; ObjectId::LEN] = self
            .take(ObjectId::LEN)?
            .try_into()
            .map_err(|_| malformed("truncated"))?;
        Ok(ObjectId::from_bytes(bytes))
    }

    fn string(&mut self) -> Result<String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| malformed("text is not UTF-8"))
    }

    /// A count of items that each take at least `min_size` bytes, checked
    /// against what remains so a forged count cannot allocate more than the
    /// input could hold.
    fn count(&mut self, min_size: usize) -> Result<usize> {
        let count = self.u32()? as usize;
        if count > self.bytes.len() / min_size {
            return Err(malformed("truncated"));
        }
        Ok(count)
    }
}

/// Decodes a canonical changeset encoding, the inverse of
/// [`encode_changeset`].
///
/// The decoder accepts only canonical bytes: changes sorted strictly by path,
/// metadata sorted strictly by key, no trailing bytes. That makes the encoding
/// injective, so the bytes that hash to an id are the only ones that decode to
/// that changeset.
///
/// # Errors
///
/// Returns [`Error::Malformed`] when the bytes are truncated, name an unknown
/// format version or change tag, hold an invalid path, text that is not
/// UTF-8, an upsert of a tree, or changes or metadata out of order, or have
/// bytes left over.
///
/// # Examples
///
/// ```
/// use graftwood_core::{Changeset, CreateChangeset, decode_changeset, encode_changeset};
///
/// let changeset = Changeset::from_request(CreateChangeset::new(vec![], vec![], "a", "m"), 7);
/// let bytes = encode_changeset(&changeset);
/// assert_eq!(decode_changeset(&bytes)?, changeset);
/// # Ok::<(), graftwood_core::Error>(())
/// ```
pub fn decode_changeset(bytes: &[u8]) -> Result<Changeset> {
    let mut reader = Reader { bytes };
    if reader.u8()? != FORMAT_VERSION {
        return Err(malformed("unknown format version"));
    }
    let parent_count = reader.count(ObjectId::LEN)?;
    let mut parents = Vec::with_capacity(parent_count);
    for _ in 0..parent_count {
        parents.push(reader.id()?);
    }
    // A change is at least a tag, a length, and a one-byte path.
    let change_count = reader.count(1 + 4 + 1)?;
    let mut changes: Vec<Change> = Vec::with_capacity(change_count);
    for _ in 0..change_count {
        let tag = reader.u8()?;
        let path = RepoPath::new(reader.string()?).map_err(|_| malformed("invalid path"))?;
        let change = match tag {
            b'u' => {
                let kind =
                    kind_from_byte(reader.u8()?).map_err(|_| malformed("unknown entry kind"))?;
                if kind == EntryKind::Tree {
                    return Err(malformed("upsert of a tree"));
                }
                Change::Upsert {
                    path,
                    kind,
                    blob: reader.id()?,
                }
            }
            b'd' => Change::Delete { path },
            _ => return Err(malformed("unknown change tag")),
        };
        if changes
            .last()
            .is_some_and(|last| last.path() >= change.path())
        {
            return Err(malformed("changes out of order"));
        }
        changes.push(change);
    }
    let author = reader.string()?;
    let message = reader.string()?;
    let created_at = reader.u64()?;
    // An entry is two lengths.
    let metadata_count = reader.count(8)?;
    let mut metadata = BTreeMap::new();
    let mut previous: Option<String> = None;
    for _ in 0..metadata_count {
        let key = reader.string()?;
        let value = reader.string()?;
        if previous.as_ref().is_some_and(|last| *last >= key) {
            return Err(malformed("metadata out of order"));
        }
        previous = Some(key.clone());
        metadata.insert(key, value);
    }
    if !reader.bytes.is_empty() {
        return Err(malformed("trailing bytes"));
    }
    let mut request = CreateChangeset::new(parents, changes, author, message);
    request.metadata = metadata;
    Ok(Changeset::from_request(request, created_at))
}
