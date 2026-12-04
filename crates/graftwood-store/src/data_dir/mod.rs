//! The data directory: everything a durable server keeps, in one place.
//!
//! ```text
//! <dir>/FORMAT              "graftwood-store 2": the layout this build writes
//! <dir>/segments/…          the segment object store
//! <dir>/metadata.sqlite3    the log and the refs
//! ```
//!
//! A directory whose `FORMAT` says `graftwood-store 1` keeps its objects one
//! file each under `objects/`, and is still opened that way; only a new
//! directory gets segments. Nothing converts one to the other.
//!
//! [`DataDir::open`] creates the directory when it is missing or empty and
//! validates it otherwise: a directory that is not empty and has no `FORMAT`,
//! or has one this build does not know, is refused, because the server must
//! never adopt a directory it did not create. [`DataDir::repository`] then
//! opens a [`Repository`] over the stores, which replays and checks the log.
//!
//! The metadata database is opened **before** the object store. Its exclusive
//! lock is what keeps a second process out of the directory, and opening the
//! object store removes the temporary files of writes in flight: a second
//! process that did that first would delete the running server's files before
//! it learned it was not allowed in.

mod types;

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use graftwood_core::{Clock, Error, ObjectStore, Repository, Result, SystemClock};

use crate::{FsObjectStore, SegmentObjectStore, SqliteMetadataStore};
use types::{FORMAT_FILE, FORMAT_FILES, FORMAT_SEGMENTS, FORMAT_TEMP, METADATA_FILE};

/// An open data directory: its object store and its metadata store.
pub struct DataDir {
    objects: Box<dyn ObjectStore>,
    metadata: SqliteMetadataStore,
}

impl std::fmt::Debug for DataDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataDir").finish_non_exhaustive()
    }
}

impl DataDir {
    /// Opens the data directory at `path`, creating and initializing it if it
    /// does not exist or is empty, and holds it exclusively until the result
    /// is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the directory is not empty and has no
    /// `FORMAT`, when its `FORMAT` is not the one this build reads, when
    /// another process has it open, and when a file cannot be read or written.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let root = path.as_ref();
        let layout = prepare(root)?;
        // The lock first, then the store that cleans up after crashes.
        let metadata = SqliteMetadataStore::open(root.join(METADATA_FILE))?;
        let objects: Box<dyn ObjectStore> = match layout {
            Layout::Files => Box::new(FsObjectStore::open(root)?),
            Layout::Segments => Box::new(SegmentObjectStore::open(root)?),
        };
        Ok(Self { objects, metadata })
    }

    /// Opens a [`Repository`] over the directory's stores, reading time from
    /// `clock`. This replays and checks the log.
    ///
    /// # Errors
    ///
    /// Returns what [`Repository::open`] returns: [`Error::CorruptStore`] or
    /// [`Error::CorruptObject`] for a directory that was damaged, and
    /// [`Error::Storage`] when a store fails.
    pub fn repository(self, clock: impl Clock + 'static) -> Result<Repository> {
        Repository::open(self.objects, Box::new(self.metadata), clock)
    }

    /// Takes the stores apart, to wrap them or to use them directly.
    #[must_use]
    pub fn into_parts(self) -> (Box<dyn ObjectStore>, SqliteMetadataStore) {
        (self.objects, self.metadata)
    }
}

/// Opens a [`Repository`] over the data directory at `path`, on the system
/// clock.
///
/// # Errors
///
/// As for [`DataDir::open`] and [`DataDir::repository`].
pub fn open_repository(path: impl AsRef<Path>) -> Result<Repository> {
    DataDir::open(path)?.repository(SystemClock)
}

/// How a directory keeps its objects, as its `FORMAT` says.
enum Layout {
    /// One file per object (`FORMAT` 1).
    Files,
    /// Segments (`FORMAT` 2).
    Segments,
}

/// Creates the directory and its `FORMAT` if it is new, or checks `FORMAT`
/// if it is not, and says which layout the directory has.
fn prepare(root: &Path) -> Result<Layout> {
    fs::create_dir_all(root).map_err(|error| storage(root, &error))?;
    let marker = root.join(FORMAT_FILE);
    match fs::read_to_string(&marker) {
        Ok(text) if text == FORMAT_SEGMENTS => Ok(Layout::Segments),
        Ok(text) if text == FORMAT_FILES => Ok(Layout::Files),
        Ok(text) => Err(refuse(
            root,
            &format!(
                "its {FORMAT_FILE} says {:?}, and this build reads {:?} and {:?}",
                text.trim_end(),
                FORMAT_FILES.trim_end(),
                FORMAT_SEGMENTS.trim_end()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            initialize(root).map(|()| Layout::Segments)
        }
        Err(error) => Err(storage(&marker, &error)),
    }
}

/// Writes `FORMAT` into a directory that must be empty.
fn initialize(root: &Path) -> Result<()> {
    let temporary = root.join(FORMAT_TEMP);
    // A marker half-written by a crash during an earlier initialization.
    match fs::remove_file(&temporary) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(storage(&temporary, &error));
        }
        _ => {}
    }
    let entries = fs::read_dir(root).map_err(|error| storage(root, &error))?;
    if entries.count() > 0 {
        return Err(refuse(root, "it is not empty and has no FORMAT file"));
    }
    write_marker(root, &temporary).map_err(|error| storage(root, &error))
}

/// Writes the marker to a temporary name, syncs it, renames it into place,
/// and syncs the directory, so `FORMAT` is either absent or whole.
fn write_marker(root: &Path, temporary: &Path) -> io::Result<()> {
    let mut file = File::create(temporary)?;
    file.write_all(FORMAT_SEGMENTS.as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, root.join(FORMAT_FILE))?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

fn refuse(root: &Path, why: &str) -> Error {
    Error::Storage {
        operation: "open",
        message: format!(
            "{} is not a graftwood data directory: {why}",
            root.display()
        ),
    }
}

fn storage(path: &Path, error: &io::Error) -> Error {
    Error::Storage {
        operation: "open",
        message: format!("{}: {error}", path.display()),
    }
}

#[cfg(test)]
mod test;
