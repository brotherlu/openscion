//! A bounded object store made of two generations.
//!
//! The node store must not grow without limit, and objects are immutable and
//! content-addressed, which is what makes a very simple answer enough: keep two
//! stores, *current* and *previous*, each a directory of its own.
//!
//! - Reads try current, then previous. An object found in previous is copied
//!   into current, so whatever is in use keeps moving forward.
//! - Writes go to current. When current has grown past half the bound, previous
//!   is deleted, current becomes previous, and a new current starts.
//!
//! So an object nobody asked for during a whole generation leaves with the
//! generation it was in, and one that is asked for stays. There is no
//! per-object bookkeeping and no pass that walks the store looking for garbage.
//! The store holds at most the bound plus a batch or two: each generation stops
//! growing at half of it.
//!
//! A generation's directory is deleted when the last reader of it is gone, so
//! rotating never pulls a file from under a read in progress.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use std::io::{Read, Write};

use graftwood_core::{Error, NewObject, ObjectId, ObjectStore, Result};
use graftwood_store::{Durability, Exported, Imported, SegmentObjectStore, export_directory};

/// What a generation's directory is called: `gen-` and its number.
const PREFIX: &str = "gen-";

/// One generation: a segment store in a directory of its own.
#[derive(Debug)]
struct Generation {
    number: u64,
    directory: PathBuf,
    store: SegmentObjectStore,
    /// Set when the generation has been rotated out: its directory is deleted
    /// when the last reader lets go of it.
    doomed: AtomicBool,
}

impl Drop for Generation {
    fn drop(&mut self) {
        if self.doomed.load(Ordering::SeqCst) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

/// The two generations at one moment.
#[derive(Debug, Clone)]
struct Pair {
    current: Arc<Generation>,
    previous: Option<Arc<Generation>>,
}

/// An object store bounded to about `max_bytes`, kept as two generations.
#[derive(Debug)]
pub(crate) struct Generations {
    root: PathBuf,
    /// Each generation is rotated out once it passes half of this.
    half: u64,
    pair: RwLock<Pair>,
}

impl Generations {
    /// Opens the generations under `root`, creating the first if there are
    /// none: the highest-numbered directory is current, the next is previous,
    /// and any older ones, left by a crash during a rotation, are deleted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the directory cannot be read or a
    /// generation cannot be opened.
    pub(crate) fn open(root: impl AsRef<Path>, max_bytes: u64) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root).map_err(|error| storage(&root, &error))?;
        let mut numbers: Vec<u64> = fs::read_dir(&root)
            .map_err(|error| storage(&root, &error))?
            .filter_map(|entry| {
                let name = entry.ok()?.file_name();
                name.to_str()?.strip_prefix(PREFIX)?.parse().ok()
            })
            .collect();
        numbers.sort_unstable();
        let keep = numbers.len().saturating_sub(2);
        for stale in &numbers[..keep] {
            let _ = fs::remove_dir_all(root.join(format!("{PREFIX}{stale}")));
        }
        let kept = &numbers[keep..];
        let open = |number: u64| open_generation(&root, number);
        let pair = match kept {
            [] => Pair {
                current: Arc::new(open(0)?),
                previous: None,
            },
            [only] => Pair {
                current: Arc::new(open(*only)?),
                previous: None,
            },
            [older, newer] => Pair {
                current: Arc::new(open(*newer)?),
                previous: Some(Arc::new(open(*older)?)),
            },
            _ => unreachable!("at most two generations are kept"),
        };
        Ok(Self {
            root,
            half: (max_bytes / 2).max(1),
            pair: RwLock::new(pair),
        })
    }

    fn pair(&self) -> Pair {
        self.pair
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts a new generation if `current` has grown past its share. Only the
    /// caller that finds `current` still current rotates; a second caller that
    /// raced it sees the new one and does nothing.
    fn rotate_if_full(&self, current: &Arc<Generation>) -> Result<()> {
        if current.store.bytes() <= self.half {
            return Ok(());
        }
        let mut pair = self.pair.write().unwrap_or_else(PoisonError::into_inner);
        if !Arc::ptr_eq(&pair.current, current) {
            return Ok(());
        }
        let next = Arc::new(open_generation(&self.root, current.number + 1)?);
        if let Some(old) = pair.previous.take() {
            old.doomed.store(true, Ordering::SeqCst);
        }
        pair.previous = Some(Arc::clone(&pair.current));
        pair.current = next;
        Ok(())
    }

    /// Whether nothing is stored in either generation.
    pub(crate) fn is_empty(&self) -> bool {
        let pair = self.pair();
        pair.current.store.bytes() == 0
            && pair
                .previous
                .as_ref()
                .is_none_or(|old| old.store.bytes() == 0)
    }

    /// Reads a snapshot into the current generation: every object that checks
    /// out is stored, and what does not is counted and left out. A snapshot
    /// bigger than the generation's share makes it larger than that until the
    /// next write rotates it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when `input` cannot be read or the store
    /// cannot be written.
    pub(crate) fn import(&self, input: &mut impl Read) -> Result<Imported> {
        let pair = self.pair();
        let done = pair.current.store.import(input)?;
        self.rotate_if_full(&pair.current)?;
        Ok(done)
    }

    /// The bytes held by the current and the previous generation.
    #[cfg(test)]
    pub(crate) fn sizes(&self) -> (u64, Option<u64>) {
        let pair = self.pair();
        (
            pair.current.store.bytes(),
            pair.previous.as_ref().map(|p| p.store.bytes()),
        )
    }

    /// The number of the current generation.
    #[cfg(test)]
    pub(crate) fn current_number(&self) -> u64 {
        self.pair().current.number
    }
}

impl ObjectStore for Generations {
    fn put_all(&self, objects: &[NewObject<'_>]) -> Result<()> {
        let pair = self.pair();
        pair.current.store.put_all(objects)?;
        self.rotate_if_full(&pair.current)
    }

    fn get(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        let pair = self.pair();
        match pair.current.store.get(id) {
            Err(Error::NotFound(_)) => {}
            found => return found,
        }
        let Some(previous) = &pair.previous else {
            return Err(Error::NotFound(id));
        };
        let bytes = previous.store.get(id)?;
        // In use: move it forward, so it outlives the generation it was in. A
        // store that cannot take the copy still answers the read.
        if let Some(kind) = previous.store.kind_of(id) {
            let copy = [NewObject::new(id, kind, &bytes)];
            if pair.current.store.put_all(&copy).is_ok() {
                self.rotate_if_full(&pair.current)?;
            }
        }
        Ok(bytes)
    }

    fn contains(&self, id: ObjectId) -> Result<bool> {
        let pair = self.pair();
        if pair.current.store.contains(id)? {
            return Ok(true);
        }
        match &pair.previous {
            Some(previous) => previous.store.contains(id),
            None => Ok(false),
        }
    }
}

/// Writes the current generation of the store under `root`, the highest-numbered
/// one, to `out` as a snapshot. It reads the files without opening the store, so
/// it is safe to run while a daemon is writing to it.
///
/// # Errors
///
/// Returns [`Error::Storage`] when the directory has no generation or a file
/// cannot be read, and when `out` cannot be written.
pub(crate) fn export_current(root: &Path, out: &mut impl Write) -> Result<Exported> {
    let newest = fs::read_dir(root)
        .map_err(|error| storage(root, &error))?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?.strip_prefix(PREFIX)?.parse::<u64>().ok()
        })
        .max()
        .ok_or_else(|| Error::Storage {
            operation: "export",
            message: format!("{} holds no generation of objects", root.display()),
        })?;
    export_directory(&root.join(format!("{PREFIX}{newest}")), out)
}

fn open_generation(root: &Path, number: u64) -> Result<Generation> {
    let directory = root.join(format!("{PREFIX}{number}"));
    let store = SegmentObjectStore::open_with(&directory, Durability::Cache)?;
    Ok(Generation {
        number,
        directory,
        store,
        doomed: AtomicBool::new(false),
    })
}

fn storage(path: &Path, error: &std::io::Error) -> Error {
    Error::Storage {
        operation: "open",
        message: format!("{}: {error}", path.display()),
    }
}

#[cfg(test)]
mod test;
