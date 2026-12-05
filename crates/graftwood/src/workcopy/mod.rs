//! The working copy: files on disk plus the state that ties them to a
//! changeset.
//!
//! A working copy is a directory with a `.gw/state` file (binary, see
//! `format.rs`; earlier versions wrote `.gw/state.json`, which is still read)
//! recording the server, the ref, the base changeset, and every tracked file's
//! blob id and stat data. A scan walks the directory and reports every file with its
//! kind, size, and modification time; a file whose stat data matches the
//! state is not re-read, which is what keeps `gw commit` proportional to
//! what changed rather than to the size of the tree.
//!
//! Symlinks are stored as their target. On Unix a file with any execute bit
//! is an executable. Paths that are not UTF-8 are rejected.
//!
//! A checkout writes what the server says, so it never writes outside the
//! working copy, whatever the tree holds: it refuses a path whose way down
//! passes through a symlink, refuses the top-level `.gw` in any case, and
//! writes a checkout's symlinks only after its other files. The last matters
//! on a case-insensitive filesystem, where a tree's symlink `A` and its file
//! `a/x` name the same thing (see [`write_files`]).

mod changes;
mod format;
mod types;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use graftwood_core::{EntryKind, ObjectId, ObjectKind, object_id};

use crate::{Error, Result};
pub(crate) use changes::{Changes, changes, changes_guided};
pub(crate) use types::{FileState, Scanned, State};

/// The directory `gw` keeps its state in, at the working-copy root.
pub(crate) const STATE_DIR: &str = ".gw";
const STATE_FILE: &str = "state";
/// The state file of versions that wrote JSON. Still read; removed when the state
/// is next saved.
const LEGACY_STATE_FILE: &str = "state.json";

pub(crate) fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn state_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(STATE_FILE)
}

fn legacy_state_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(LEGACY_STATE_FILE)
}

/// Whether `root` already holds a working copy.
pub(crate) fn is_working_copy(root: &Path) -> bool {
    state_path(root).exists() || legacy_state_path(root).exists()
}

/// Reads the state of the working copy at `root`.
pub(crate) fn load(root: &Path) -> Result<State> {
    let (path, bytes) = match read_state(&state_path(root)) {
        Ok(Some(bytes)) => (state_path(root), bytes),
        Ok(None) => match read_state(&legacy_state_path(root)) {
            Ok(Some(bytes)) => (legacy_state_path(root), bytes),
            Ok(None) => return Err(Error::NotAWorkingCopy(root.to_path_buf())),
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    };
    let decoded = if format::is_binary(&bytes) {
        format::decode(&bytes).map_err(str::to_owned)
    } else {
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())
    };
    decoded.map_err(|message| Error::BadState { path, message })
}

/// The bytes of a state file, or `None` if there is no such file.
fn read_state(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Writes `state`, stamping `written_at` with the current time, and retires the
/// JSON state file of an earlier version if there is one.
pub(crate) fn save(root: &Path, state: &mut State) -> Result<()> {
    let dir = root.join(STATE_DIR);
    fs::create_dir_all(&dir).map_err(io_error(&dir))?;
    state.written_at = now();
    let path = state_path(root);
    fs::write(&path, format::encode(state)).map_err(io_error(&path))?;
    let legacy = legacy_state_path(root);
    match fs::remove_file(&legacy) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::Io {
            path: legacy,
            source,
        }),
    }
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
///
/// A scan stats every file, which is the cost of finding what changed without a
/// watcher, and on ten thousand files it was most of a commit. The directories of
/// each level are listed on several threads at once.
pub(crate) fn scan(root: &Path) -> Result<Vec<Scanned>> {
    let mut out = Vec::new();
    let mut level = vec![(root.to_path_buf(), String::new())];
    while !level.is_empty() {
        let listed = in_parallel(level, |(dir, prefix)| list(&dir, &prefix))?;
        level = Vec::new();
        for (files, directories) in listed {
            out.extend(files);
            level.extend(directories);
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// The files of one directory, and its subdirectories to list next.
type Listed = (Vec<Scanned>, Vec<(PathBuf, String)>);

fn list(dir: &Path, prefix: &str) -> Result<Listed> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    for entry in fs::read_dir(dir).map_err(io_error(dir))? {
        let entry = entry.map_err(io_error(dir))?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| Error::NonUtf8Path(entry.path()))?;
        if prefix.is_empty() && name == STATE_DIR {
            continue;
        }
        let path = format!("{prefix}{name}");
        // Does not follow symlinks, and is cheaper than a stat of the full path.
        let meta = entry.metadata().map_err(io_error(&entry.path()))?;
        match scanned(path.clone(), &meta) {
            Some(file) => files.push(file),
            None => directories.push((entry.path(), format!("{path}/"))),
        }
    }
    Ok((files, directories))
}

/// What a scan records about a file, from its metadata; `None` for a
/// directory.
fn scanned(path: String, meta: &fs::Metadata) -> Option<Scanned> {
    let kind = if meta.is_dir() {
        return None;
    } else if meta.file_type().is_symlink() {
        EntryKind::Symlink
    } else if is_executable(meta) {
        EntryKind::Executable
    } else {
        EntryKind::File
    };
    Some(Scanned {
        path,
        kind,
        size: meta.len(),
        mtime: meta.modified().map_or(0, nanos),
    })
}

/// The canonical path of `root` as the text the daemon is told: symlinks
/// resolved, so a token names the same directory however it was reached.
///
/// # Errors
///
/// Returns [`Error::Io`] when `root` cannot be resolved.
pub(crate) fn canonical(root: &Path) -> Result<String> {
    let resolved = fs::canonicalize(root).map_err(io_error(root))?;
    Ok(resolved.to_string_lossy().into_owned())
}

/// What is at one path of a working copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Examined {
    /// Nothing.
    Missing,
    /// A directory.
    Directory,
    /// A file, executable, or symlink, with its stat data.
    File(Scanned),
}

/// Stats one path under `root`, without following a symlink.
///
/// # Errors
///
/// Returns [`Error::Io`] when the path cannot be read for a reason other than
/// being absent.
pub(crate) fn examine(root: &Path, path: &str) -> Result<Examined> {
    let full = root.join(path);
    match fs::symlink_metadata(&full) {
        Ok(meta) => Ok(scanned(path.to_owned(), &meta).map_or(Examined::Directory, Examined::File)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(Examined::Missing)
        }
        Err(source) => Err(Error::Io { path: full, source }),
    }
}

/// Every file under the directory `path` of `root`, sorted by path. A path
/// that is not a directory has none.
///
/// # Errors
///
/// Returns [`Error::Io`] when a directory cannot be listed.
pub(crate) fn scan_under(root: &Path, path: &str) -> Result<Vec<Scanned>> {
    let mut out = Vec::new();
    let mut level = vec![(root.join(path), format!("{path}/"))];
    while !level.is_empty() {
        let listed = in_parallel(level, |(dir, prefix)| list(&dir, &prefix))?;
        level = Vec::new();
        for (files, directories) in listed {
            out.extend(files);
            level.extend(directories);
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// Applies `work` to every item on up to [`WRITERS`] threads, and returns the
/// results in the order of the items. Every item is attempted; if any failed, the
/// error of the first failing item is returned.
fn in_parallel<T, R>(items: Vec<T>, work: impl Fn(T) -> Result<R> + Sync) -> Result<Vec<R>>
where
    T: Send,
    R: Send,
{
    if items.len() <= 1 {
        return items.into_iter().map(work).collect();
    }
    let per_thread = items.len().div_ceil(WRITERS);
    let mut chunks: Vec<Vec<T>> = Vec::new();
    let mut items = items.into_iter();
    loop {
        let chunk: Vec<T> = items.by_ref().take(per_thread).collect();
        if chunk.is_empty() {
            break;
        }
        chunks.push(chunk);
    }
    let work = &work;
    let results: Vec<Vec<Result<R>>> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(move || chunk.into_iter().map(work).collect()))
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

/// Whether `path` is in the working copy's own state directory, which no
/// checkout may touch. Any case is refused, since on a case-insensitive
/// filesystem `.GW` is `.gw`; a `.gw` deeper down is an ordinary directory.
fn is_reserved(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case(STATE_DIR))
}

/// Refuses a path a checkout must not write or remove: one in the state
/// directory, or one whose way down passes through a symlink. Paths come from
/// the server, and a symlink on the way could lead anywhere the user can
/// write, so every directory above the path must be a real directory (or not
/// exist yet, in which case it is created as one). The path itself may be a
/// symlink: that is an entry of the working copy, replaced or removed like
/// any other.
fn check_path(root: &Path, path: &str) -> Result<()> {
    if is_reserved(path) {
        return Err(unsafe_path(path, "the working copy's own state directory"));
    }
    let mut dir = root.to_path_buf();
    let mut above = path.split('/').collect::<Vec<_>>();
    above.pop();
    for component in above {
        dir.push(component);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(unsafe_path(
                    path,
                    "a directory above it is a symlink, which could lead outside the working copy",
                ));
            }
            Ok(_) => {}
            // Nothing below a missing directory exists either.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(source) => return Err(Error::Io { path: dir, source }),
        }
    }
    Ok(())
}

fn unsafe_path(path: &str, reason: &'static str) -> Error {
    Error::UnsafePath {
        path: path.to_owned(),
        reason,
    }
}

/// Writes one file of a checkout, creating its parent directories.
///
/// # Errors
///
/// Returns [`Error::UnsafePath`] for a path [`check_path`] refuses, and
/// [`Error::Io`] when the write fails.
pub(crate) fn write_file(root: &Path, path: &str, kind: EntryKind, bytes: &[u8]) -> Result<()> {
    check_path(root, path)?;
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

/// Writes every file of a checkout and returns each one's size and
/// modification time, in the order given.
///
/// A path in the state directory refuses the whole checkout before anything
/// is written. Then the files that are not symlinks are written, on several
/// threads, and only after them the symlinks, one at a time. So no symlink of
/// this checkout exists while files are written, and none can be created
/// between another path's check and its write: on a case-insensitive
/// filesystem a tree's symlink `A` and its file `a/x` name the same thing,
/// and `a/` is then already a directory when `A` is attempted, which fails.
/// Within each phase every file is attempted; if any failed, the error of the
/// first failing file is returned.
pub(crate) fn write_files(root: &Path, files: &[Checkout<'_>]) -> Result<Vec<(u64, u64)>> {
    if let Some(file) = files.iter().find(|file| is_reserved(file.path)) {
        return Err(unsafe_path(
            file.path,
            "the working copy's own state directory",
        ));
    }
    let one = |file: &Checkout<'_>| -> Result<(u64, u64)> {
        check_path(root, file.path)?;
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
    let (links, others): (Vec<usize>, Vec<usize>) =
        (0..files.len()).partition(|&at| files[at].kind == EntryKind::Symlink);
    let mut stats = vec![(0, 0); files.len()];
    let written = in_parallel(others.clone(), |at| one(&files[at]))?;
    for (at, stat) in others.into_iter().zip(written) {
        stats[at] = stat;
    }
    let mut failed = None;
    for at in links {
        match one(&files[at]) {
            Ok(stat) => stats[at] = stat,
            Err(error) => {
                failed.get_or_insert(error);
            }
        }
    }
    failed.map_or(Ok(stats), Err)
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
    check_path(root, path)?;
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
