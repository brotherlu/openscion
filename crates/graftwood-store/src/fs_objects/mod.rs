//! The filesystem object store: one file per object.
//!
//! An object lives at `<root>/objects/ab/cdef…`, named by its id, in a file
//! with a two-byte header (see `types.rs`) followed by the payload. A batch is
//! written in three passes so that a file at its final name is always
//! complete: every object to a temporary file (closed again at once, so a
//! large batch does not hold a descriptor per object), then each file synced
//! and renamed into place, then each directory that gained an entry synced. A
//! crash leaves at most files in `objects/tmp/`, which opening the store
//! removes. Every read re-hashes the file and reports damage as
//! [`Error::CorruptObject`].
//!
//! The syncs are the cost of durability, and a full flush costs about the same
//! however many are in flight, so the second and third passes run them on
//! several threads at once ([`SYNC_WORKERS`]), which lets the drive merge them.
//!
//! The layout, the promises, and what they depend on are in this crate's
//! `README.md`.

mod types;

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use graftwood_core::{Error, NewObject, ObjectId, ObjectStore, Result, check_batch, object_id};

use crate::kinds::{kind_byte, kind_from_byte};
use types::{FORMAT_RAW, Step};

/// The directory under the root that holds the objects.
const OBJECTS: &str = "objects";
/// The directory under `objects/` that holds writes in flight.
const TMP: &str = "tmp";

/// Blobs and trees on a filesystem.
pub struct FsObjectStore {
    objects: PathBuf,
    tmp: PathBuf,
    /// Makes temporary names unique within this process.
    next: AtomicU64,
    /// A seam for tests: called after each [`Step`] of a write, and able to
    /// fail it, to model a crash at that point. Never set outside tests.
    hook: Option<Hook>,
}

/// What a test installs to watch or fail the steps of a write.
type Hook = Box<dyn Fn(Step, &Path) -> io::Result<()> + Send + Sync>;

impl std::fmt::Debug for FsObjectStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FsObjectStore")
            .field("objects", &self.objects)
            .finish_non_exhaustive()
    }
}

/// How many files, or directories, are synced at once. A full flush takes
/// about as long however many are waiting on the drive, so syncing a batch's
/// files together is much faster than one after another: on one laptop SSD,
/// 16 at a time was about four times faster than one at a time. More threads
/// than this gained nothing there.
const SYNC_WORKERS: usize = 16;

/// An object written to a temporary file, waiting to be synced and renamed.
struct Pending {
    temporary: PathBuf,
    destination: PathBuf,
}

impl FsObjectStore {
    /// Opens the store under `root`, creating `objects/` and `objects/tmp/`
    /// if they are missing and removing whatever an earlier crash left in
    /// `objects/tmp/`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when a directory cannot be created or the
    /// leftovers cannot be removed.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let objects = root.as_ref().join(OBJECTS);
        let tmp = objects.join(TMP);
        fs::create_dir_all(&tmp).map_err(|error| storage("open", &tmp, &error))?;
        let leftovers = fs::read_dir(&tmp).map_err(|error| storage("open", &tmp, &error))?;
        for entry in leftovers {
            let path = entry.map_err(|error| storage("open", &tmp, &error))?.path();
            fs::remove_file(&path).map_err(|error| storage("open", &path, &error))?;
        }
        Ok(Self {
            objects,
            tmp,
            next: AtomicU64::new(0),
            hook: None,
        })
    }

    /// The path an object lives at: its id's first two hex characters as a
    /// directory, and the rest as the file.
    fn path_of(&self, id: ObjectId) -> PathBuf {
        let hex = id.to_string();
        self.objects.join(&hex[..2]).join(&hex[2..])
    }

    fn step(&self, step: Step, path: &Path) -> io::Result<()> {
        self.hook.as_ref().map_or(Ok(()), |hook| hook(step, path))
    }
}

impl ObjectStore for FsObjectStore {
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        check_batch(objects)?;
        let mut seen = BTreeSet::new();
        let mut pending = Vec::new();
        for object in objects {
            let destination = self.path_of(object.id);
            let present = destination
                .try_exists()
                .map_err(|error| storage("put_all", &destination, &error))?;
            if present || !seen.insert(object.id) {
                continue;
            }
            pending.push(self.write_temporary(object, destination)?);
        }
        if pending.is_empty() {
            return Ok(());
        }
        // A new shard directory is itself an entry of `objects/`.
        let mut directories: BTreeSet<PathBuf> = BTreeSet::from([self.objects.clone()]);
        directories.extend(concurrently(pending, |item| self.publish(item))?);
        concurrently(directories.into_iter().collect(), |directory| {
            sync_directory(&directory)
                .and_then(|()| self.step(Step::DirSynced, &directory))
                .map_err(|error| storage("put_all", &directory, &error))
        })?;
        Ok(())
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        let path = self.path_of(id);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Error::NotFound(id));
            }
            Err(error) => return Err(storage("get", &path, &error)),
        };
        let malformed = |reason| Error::Malformed {
            what: "object file",
            reason,
        };
        let [format, kind, payload @ ..] = bytes.as_slice() else {
            return Err(malformed("truncated header"));
        };
        if *format != FORMAT_RAW {
            return Err(malformed("unknown format"));
        }
        let kind = kind_from_byte(*kind).ok_or_else(|| malformed("unknown kind"))?;
        let actual = object_id(kind, payload);
        if actual != id {
            return Err(Error::CorruptObject {
                expected: id,
                actual,
            });
        }
        Ok(Arc::from(payload))
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        let path = self.path_of(id);
        path.try_exists()
            .map_err(|error| storage("contains", &path, &error))
    }
}

impl FsObjectStore {
    /// Pass one: writes the object to a fresh temporary file.
    fn write_temporary(&self, object: &NewObject<'_>, destination: PathBuf) -> Result<Pending> {
        let name = format!(
            "{}-{}-{}",
            std::process::id(),
            self.next.fetch_add(1, Ordering::Relaxed),
            object.id
        );
        let temporary = self.tmp.join(name);
        // `check_batch` refused every kind but blob and tree.
        let kind = kind_byte(object.kind).unwrap_or(b'b');
        // The file is closed when this ends: syncing reopens it, so a batch
        // never holds more than one descriptor at a time.
        let write = || -> io::Result<()> {
            let mut file = File::create(&temporary)?;
            file.write_all(&[FORMAT_RAW, kind])?;
            file.write_all(object.payload)?;
            self.step(Step::Written, &temporary)
        };
        write().map_err(|error| storage("put_all", &temporary, &error))?;
        Ok(Pending {
            temporary,
            destination,
        })
    }

    /// Pass two: syncs the file, then renames it into place, and returns the
    /// directory it now lives in.
    fn publish(&self, item: Pending) -> Result<PathBuf> {
        let Pending {
            temporary,
            destination,
        } = item;
        let directory = destination
            .parent()
            .map_or_else(|| self.objects.clone(), Path::to_path_buf);
        let publish = || -> io::Result<()> {
            // Syncing flushes the file's data whichever descriptor asks.
            File::open(&temporary)?.sync_all()?;
            self.step(Step::Synced, &temporary)?;
            fs::create_dir_all(&directory)?;
            fs::rename(&temporary, &destination)?;
            self.step(Step::Renamed, &destination)
        };
        publish().map_err(|error| storage("put_all", &destination, &error))?;
        Ok(directory)
    }
}

/// Applies `work` to every item, on up to [`SYNC_WORKERS`] threads at once,
/// and returns the results in the order of the items. Every item is attempted;
/// if any failed, the error of the first failing item is returned. A batch of
/// one runs on the calling thread.
fn concurrently<T, R>(items: Vec<T>, work: impl Fn(T) -> Result<R> + Sync) -> Result<Vec<R>>
where
    T: Send,
    R: Send,
{
    if items.len() <= 1 {
        return items.into_iter().map(work).collect();
    }
    let per_thread = items.len().div_ceil(SYNC_WORKERS);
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
