//! The working copy: files on disk plus the state that ties them to a
//! changeset.
//!
//! A working copy is a directory with a `.gw/state.json` recording the
//! server, the ref, the base changeset, and every tracked file's blob id and
//! stat data. A scan walks the directory and reports every file with its
//! kind, size, and modification time; a file whose stat data matches the
//! state is not re-read, which is what keeps `gw commit` proportional to
//! what changed rather than to the size of the tree.
//!
//! Symlinks are stored as their target. On Unix a file with any execute bit
//! is an executable. Paths that are not UTF-8 are rejected.

mod types;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use graftwood_core::{EntryKind, ObjectId, ObjectKind, object_id};

use crate::{Error, Result};
pub(crate) use types::{FileState, Scanned, State};

/// The directory `gw` keeps its state in, at the working-copy root.
pub(crate) const STATE_DIR: &str = ".gw";
const STATE_FILE: &str = "state.json";

pub(crate) fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn state_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(STATE_FILE)
}

/// Whether `root` already holds a working copy.
pub(crate) fn is_working_copy(root: &Path) -> bool {
    state_path(root).exists()
}

/// Reads the state of the working copy at `root`.
pub(crate) fn load(root: &Path) -> Result<State> {
    let path = state_path(root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotAWorkingCopy(root.to_path_buf()));
        }
        Err(source) => return Err(Error::Io { path, source }),
    };
    serde_json::from_slice(&bytes).map_err(|error| Error::BadState {
        path,
        message: error.to_string(),
    })
}

/// Writes `state`, stamping `written_at` with the current time.
pub(crate) fn save(root: &Path, state: &mut State) -> Result<()> {
    let dir = root.join(STATE_DIR);
    fs::create_dir_all(&dir).map_err(io_error(&dir))?;
    state.written_at = now();
    let path = state_path(root);
    let bytes = serde_json::to_vec(state).map_err(|error| Error::BadState {
        path: path.clone(),
        message: error.to_string(),
    })?;
    fs::write(&path, bytes).map_err(io_error(&path))
}

fn now() -> u64 {
    nanos(SystemTime::now())
}

fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
    })
}

/// Every file under `root` except the state directory, sorted by path.
pub(crate) fn scan(root: &Path) -> Result<Vec<Scanned>> {
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<Scanned>) -> Result<()> {
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let entry = entry.map_err(io_error(dir))?;
        let full = entry.path();
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| Error::NonUtf8Path(full.clone()))?;
        if prefix.is_empty() && name == STATE_DIR {
            continue;
        }
        let path = format!("{prefix}{name}");
        let meta = fs::symlink_metadata(&full).map_err(io_error(&full))?;
        let kind = if meta.is_dir() {
            walk(&full, &format!("{path}/"), out)?;
            continue;
        } else if meta.file_type().is_symlink() {
            EntryKind::Symlink
        } else if is_executable(&meta) {
            EntryKind::Executable
        } else {
            EntryKind::File
        };
        out.push(Scanned {
            path,
            kind,
            size: meta.len(),
            mtime: meta.modified().map_or(0, nanos),
        });
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_: &fs::Metadata) -> bool {
    false
}

/// The bytes a file is stored as: its contents, or a symlink's target.
pub(crate) fn read_content(root: &Path, file: &Scanned) -> Result<Vec<u8>> {
    let full = root.join(&file.path);
    if file.kind == EntryKind::Symlink {
        let target = fs::read_link(&full).map_err(io_error(&full))?;
        Ok(target.as_os_str().as_encoded_bytes().to_vec())
    } else {
        fs::read(&full).map_err(io_error(&full))
    }
}

/// Whether `file` can be trusted to still hold `known` without re-reading
/// it: same kind, size, and modification time, and modified strictly before
/// the state was written.
pub(crate) fn unchanged(file: &Scanned, known: &FileState, written_at: u64) -> bool {
    file.kind == known.kind
        && file.size == known.size
        && file.mtime == known.mtime
        && file.mtime < written_at
}

/// Hashes `bytes` as a blob.
pub(crate) fn blob_id(bytes: &[u8]) -> ObjectId {
    object_id(ObjectKind::Blob, bytes)
}

/// Writes one file of a checkout, creating its parent directories.
pub(crate) fn write_file(root: &Path, path: &str, kind: EntryKind, bytes: &[u8]) -> Result<()> {
    let full = root.join(path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(io_error(parent))?;
    }
    match kind {
        EntryKind::Symlink => write_symlink(&full, bytes),
        EntryKind::Executable => {
            fs::write(&full, bytes).map_err(io_error(&full))?;
            make_executable(&full)
        }
        EntryKind::File | EntryKind::Tree => fs::write(&full, bytes).map_err(io_error(&full)),
    }
}

/// How many threads write a checkout's files. Creating a file is mostly the
/// filesystem's work, in the kernel, and several creations proceed side by side
/// (more so across directories), so ten thousand files take a fraction of the time
/// they do one after another.
const WRITERS: usize = 8;

/// One file of a checkout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Checkout<'a> {
    pub(crate) path: &'a str,
    pub(crate) kind: EntryKind,
    pub(crate) bytes: &'a [u8],
    /// Remove whatever is at the path first, as an update must: a symlink cannot
    /// be written over, and a file's kind can change.
    pub(crate) replace: bool,
}

/// Writes every file of a checkout, on several threads, and returns each one's
/// size and modification time, in the order given. Every file is attempted; if
/// any failed, the error of the first failing file is returned.
pub(crate) fn write_files(root: &Path, files: &[Checkout<'_>]) -> Result<Vec<(u64, u64)>> {
    let one = |file: &Checkout<'_>| -> Result<(u64, u64)> {
        if file.replace {
            // Only the file, not the directories it leaves empty: another thread
            // may be about to write into one of them.
            let full = root.join(file.path);
            match fs::remove_file(&full) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(Error::Io { path: full, source }),
            }
        }
        write_file(root, file.path, file.kind, file.bytes)?;
        stat(root, file.path)
    };
    if files.len() <= 1 {
        return files.iter().map(one).collect();
    }
    let per_thread = files.len().div_ceil(WRITERS);
    let one = &one;
    let results: Vec<Vec<Result<(u64, u64)>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = files
            .chunks(per_thread)
            .map(|chunk| scope.spawn(move || chunk.iter().map(one).collect()))
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
            })
            .collect()
    });
    results.into_iter().flatten().collect()
}

#[cfg(unix)]
fn write_symlink(full: &Path, target: &[u8]) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(target), full).map_err(io_error(full))
}

#[cfg(not(unix))]
fn write_symlink(full: &Path, target: &[u8]) -> Result<()> {
    fs::write(full, target).map_err(io_error(full))
}

#[cfg(unix)]
fn make_executable(full: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(full, fs::Permissions::from_mode(0o755)).map_err(io_error(full))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<()> {
    Ok(())
}

/// Removes the file or symlink at `path`, if there is one, and then every
/// directory that held only it, stopping at the first that still holds
/// something or at the working-copy root.
pub(crate) fn remove_file(root: &Path, path: &str) -> Result<()> {
    let full = root.join(path);
    match fs::remove_file(&full) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(Error::Io { path: full, source }),
    }
    let mut parent = full.parent();
    while let Some(dir) = parent.filter(|dir| *dir != root) {
        // `remove_dir` only removes an empty directory, which is the test.
        if fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

/// The stat data of a file just written, for the state.
pub(crate) fn stat(root: &Path, path: &str) -> Result<(u64, u64)> {
    let full = root.join(path);
    let meta = fs::symlink_metadata(&full).map_err(io_error(&full))?;
    Ok((meta.len(), meta.modified().map_or(0, nanos)))
}

#[cfg(test)]
mod test;
