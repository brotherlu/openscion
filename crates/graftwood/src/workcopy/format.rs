//! The binary form of a working copy's state.
//!
//! The state used to be JSON, which a 10,000-file tree turned into a 3 MB file
//! parsed and rewritten whole by every command: about 6 ms of a 26 ms commit,
//! mostly turning 64-character hex ids back into bytes. This form is the same
//! data without the text:
//!
//! ```text
//! "GWS2"
//! str server · str ref_name · u8 has_sparse [· str sparse] · [32] base · u64 written_at
//! u8 has_token [· str instance · str root · u64 sequence]
//! u32 count, then per file, in path order:
//!   u16 path_len · path · u8 kind · [32] blob · u64 size · u64 mtime
//! ```
//!
//! where `str` is a `u32` length and UTF-8 bytes, and every integer is
//! little-endian. `GWS1` is the same without the token line, and is still read.
//! A file that starts with neither is read as the JSON of earlier versions.

use std::collections::BTreeMap;

use graftwood_core::{EntryKind, ObjectId, Token};

use super::types::{FileState, State};

/// The four bytes that start a binary state file.
const MAGIC: [u8; 4] = *b"GWS2";
/// The four bytes that started it before the token was added.
const MAGIC_V1: [u8; 4] = *b"GWS1";

/// Whether `bytes` start like a binary state file of either version.
pub(super) fn is_binary(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC) || bytes.starts_with(&MAGIC_V1)
}

/// Encodes `state`.
pub(super) fn encode(state: &State) -> Vec<u8> {
    let mut out = Vec::with_capacity(128 + state.files.len() * 80);
    out.extend_from_slice(&MAGIC);
    push_str(&mut out, &state.server);
    push_str(&mut out, &state.ref_name);
    match &state.sparse {
        Some(sparse) => {
            out.push(1);
            push_str(&mut out, sparse);
        }
        None => out.push(0),
    }
    out.extend_from_slice(state.base.as_bytes());
    out.extend_from_slice(&state.written_at.to_le_bytes());
    match &state.token {
        Some(token) => {
            out.push(1);
            push_str(&mut out, &token.instance);
            push_str(&mut out, &token.root);
            out.extend_from_slice(&token.sequence.to_le_bytes());
        }
        None => out.push(0),
    }
    out.extend_from_slice(
        &u32::try_from(state.files.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for (path, file) in &state.files {
        out.extend_from_slice(&u16::try_from(path.len()).unwrap_or(u16::MAX).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        out.push(kind_byte(file.kind));
        out.extend_from_slice(file.blob.as_bytes());
        out.extend_from_slice(&file.size.to_le_bytes());
        out.extend_from_slice(&file.mtime.to_le_bytes());
    }
    out
}

/// Decodes a binary state file, or says what is wrong with it.
pub(super) fn decode(bytes: &[u8]) -> Result<State, &'static str> {
    let mut reader = Reader { bytes };
    let magic = reader.take(4)?;
    let has_token_field = if magic == MAGIC {
        true
    } else if magic == MAGIC_V1 {
        false
    } else {
        return Err("not a binary state file");
    };
    let server = reader.string()?;
    let ref_name = reader.string()?;
    let sparse = match reader.u8()? {
        0 => None,
        1 => Some(reader.string()?),
        _ => return Err("bad sparse flag"),
    };
    let base = reader.id()?;
    let written_at = reader.u64()?;
    let token = if has_token_field {
        match reader.u8()? {
            0 => None,
            1 => Some(Token::new(
                reader.string()?,
                reader.string()?,
                reader.u64()?,
            )),
            _ => return Err("bad token flag"),
        }
    } else {
        None
    };
    let count = reader.u32()?;
    let mut files = BTreeMap::new();
    for _ in 0..count {
        let length = usize::from(reader.u16()?);
        let path = std::str::from_utf8(reader.take(length)?)
            .map_err(|_| "a path is not UTF-8")?
            .to_owned();
        let kind = kind_from_byte(reader.u8()?)?;
        let blob = reader.id()?;
        let size = reader.u64()?;
        let mtime = reader.u64()?;
        files.insert(
            path,
            FileState {
                kind,
                blob,
                size,
                mtime,
            },
        );
    }
    if !reader.bytes.is_empty() {
        return Err("trailing bytes after the last file");
    }
    Ok(State {
        server,
        ref_name,
        base,
        sparse,
        written_at,
        token,
        files,
    })
}

fn push_str(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u32::try_from(text.len()).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn kind_byte(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::File => 0,
        EntryKind::Executable => 1,
        EntryKind::Symlink => 2,
        EntryKind::Tree => 3,
    }
}

fn kind_from_byte(byte: u8) -> Result<EntryKind, &'static str> {
    match byte {
        0 => Ok(EntryKind::File),
        1 => Ok(EntryKind::Executable),
        2 => Ok(EntryKind::Symlink),
        3 => Ok(EntryKind::Tree),
        _ => Err("unknown entry kind"),
    }
}

/// A cursor over the bytes that fails, rather than panics, when they run out.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], &'static str> {
        if self.bytes.len() < count {
            return Err("the file ends early");
        }
        let (taken, rest) = self.bytes.split_at(count);
        self.bytes = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, &'static str> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, &'static str> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, &'static str> {
        let mut array = [0; 8];
        array.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(array))
    }

    fn id(&mut self) -> Result<ObjectId, &'static str> {
        let mut array = [0; 32];
        array.copy_from_slice(self.take(32)?);
        Ok(ObjectId::from_bytes(array))
    }

    fn string(&mut self) -> Result<String, &'static str> {
        let length = usize::try_from(self.u32()?).map_err(|_| "a string is too long")?;
        std::str::from_utf8(self.take(length)?)
            .map(str::to_owned)
            .map_err(|_| "a string is not UTF-8")
    }
}
