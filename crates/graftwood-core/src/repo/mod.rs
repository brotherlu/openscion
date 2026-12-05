//! The repository: the object store, the changeset log, and the refs.
//!
//! [`Repository`] is the engine the server wraps. It accepts blobs, validates
//! and appends changesets — deriving each one's root tree, generation number,
//! and first-parent skip list before the append is acknowledged — answers
//! ancestry, merge-base, and first-parent history questions from them, reads
//! and diffs snapshots by path, and moves refs by compare-and-swap (`docs/specs/graftwood-data-model.md`).
//! A repository built with `new` or `with_clock` keeps everything in memory;
//! one built with `open` reads and writes through whatever [`ObjectStore`] and
//! [`MetadataStore`] it is given, in the order the persistence spec requires:
//! objects before the log, the log before refs, and durable before memory. A
//! storage failure makes it refuse further writes until it is reopened.
//!
//! Rebasing and reverting are planned without appending anything
//! (`plan_rebase`, `plan_revert`) and applied with `rebase`, `revert`, and
//! `apply_plan`. Landing, which retries a lost ref race by rebasing, is `land`
//! in the rebase module; `update_ref` itself still reports a conflict rather
//! than retrying.

mod derive;
mod types;

use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;

use graftwood_proto::{
    Change, Changeset, ChangesetInfo, ChangesetRecord, ChangesetSummary, CreateChangeset, DiffPage,
    DiffRequest, EntryKind, ListTreeRequest, LogPage, ObjectId, ObjectKind, RebaseResponse,
    RefValue, RepoPath, RevertRequest, StatEntry, TreeEntry, TreePage, UpdateRef,
};

use crate::derived::{DerivedStore, Generation, PathHistory, SkipList};
use crate::query::{self, History, Snapshots};
use crate::rebase::{self, Attempt, RebasePlan, Source};
use crate::store::{LogRecord, MetadataStore, NewObject, ObjectStore, Replayed};
use crate::{
    Clock, Error, FrameWriter, MemoryMetadataStore, MemoryObjectStore, Result, SystemClock,
    decode_tree, encode_changeset, object_id,
};
use types::LogEntry;

/// The most changes one changeset may carry.
pub const MAX_CHANGES: usize = 100_000;

/// The longest an author, message, or metadata string may be, in bytes.
pub const MAX_TEXT: usize = 1 << 20;

/// The most ids one object fetch may name ([`Repository::fetch_frames`]).
pub const MAX_FETCH_OBJECTS: usize = 4096;

/// About the most bytes one object fetch may answer with: a fetch whose frames
/// would pass this is refused, unless it names a single object, which is
/// always answered however large it is. A client that is refused splits its
/// request and asks again.
pub const MAX_FETCH_BYTES: usize = 64 << 20;

/// A Graftwood repository: an object store, the changeset log, and the refs.
///
/// It is in memory unless built with [`Repository::open`] over other stores.
///
/// # Examples
///
/// ```
/// use graftwood_core::{
///     Change, CreateChangeset, EntryKind, FixedClock, Repository, RepoPath, UpdateRef,
/// };
///
/// let mut repo = Repository::with_clock(FixedClock(0));
/// let blob = repo.put_blob(b"fn main() {}\n")?;
/// let change = Change::Upsert { path: RepoPath::new("src/main.rs")?, kind: EntryKind::File, blob };
/// let root = repo.create_changeset(CreateChangeset::new(vec![], vec![change], "agent", "init"))?;
/// let main = repo.update_ref("main", UpdateRef::new(None, root.id))?;
/// assert_eq!(main.version, 1);
///
/// let top = repo.tree(root.root_tree)?;
/// assert_eq!(top[0].name, "src");
/// # Ok::<(), graftwood_core::Error>(())
/// ```
#[derive(Debug)]
pub struct Repository {
    objects: Box<dyn ObjectStore>,
    metadata: Box<dyn MetadataStore>,
    /// Why the repository stopped accepting writes, if a durable step failed.
    failed: Option<String>,
    log: Vec<LogEntry>,
    index: HashMap<ObjectId, usize>,
    refs: BTreeMap<String, RefValue>,
    generations: DerivedStore<Generation>,
    skips: DerivedStore<SkipList>,
    path_history: PathHistory,
    clock: Box<dyn Clock>,
}

impl Default for Repository {
    fn default() -> Self {
        Self::new()
    }
}

impl Repository {
    /// An empty repository on the system clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(SystemClock)
    }

    /// An empty, in-memory repository reading time from `clock`.
    #[must_use]
    pub fn with_clock(clock: impl Clock + 'static) -> Self {
        Self::empty(
            Box::new(MemoryObjectStore::new()),
            Box::new(MemoryMetadataStore::new()),
            Box::new(clock),
        )
    }

    fn empty(
        objects: Box<dyn ObjectStore>,
        metadata: Box<dyn MetadataStore>,
        clock: Box<dyn Clock>,
    ) -> Self {
        Self {
            objects,
            metadata,
            failed: None,
            log: Vec::new(),
            index: HashMap::new(),
            refs: BTreeMap::new(),
            generations: DerivedStore::new(),
            skips: DerivedStore::new(),
            path_history: PathHistory::new(),
            clock,
        }
    }

    /// Opens a repository over `objects` and `metadata`: replays the log,
    /// checks it, and derives every changeset's generation number and
    /// first-parent skip list, as an append would.
    ///
    /// The checks are the ones `docs/specs/graftwood-persistence.md` lists:
    /// each record's log sequence number follows the last, its changeset
    /// hashes to its id, it names no changeset that is not earlier in the log,
    /// and its root tree is in the object store; and every ref names a
    /// changeset in the log. A store written only through a repository cannot
    /// fail them, so a failure means the store was damaged or edited.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptStore`] naming the record or ref that breaks a
    /// check, [`Error::CorruptObject`] for a changeset that does not hash to
    /// its id, and [`Error::Storage`] when a store fails.
    pub fn open(
        objects: Box<dyn ObjectStore>,
        metadata: Box<dyn MetadataStore>,
        clock: impl Clock + 'static,
    ) -> Result<Self> {
        let mut repository = Self::empty(objects, metadata, Box::new(clock));
        repository.load()?;
        Ok(repository)
    }

    /// Replaces everything held in memory with what the stores hold: the log,
    /// the refs, and what is derived from them.
    fn load(&mut self) -> Result<()> {
        let mut replay = Replay::new();
        let objects = &*self.objects;
        self.metadata
            .replay(&mut |item| replay.apply(objects, item))?;
        self.log = replay.log;
        self.index = replay.index;
        self.refs = replay.refs;
        self.generations = replay.generations;
        self.skips = replay.skips;
        self.path_history = PathHistory::new();
        Ok(())
    }

    /// Fails if a durable step failed earlier: the repository then refuses
    /// every write until it is reopened, because it can no longer be sure what
    /// the stores hold.
    fn check_writable(&self) -> Result<()> {
        match &self.failed {
            None => Ok(()),
            Some(reason) => Err(Error::Storage {
                operation: "write",
                message: format!("the repository is read-only after a storage failure: {reason}"),
            }),
        }
    }

    /// Passes `result` through, remembering a storage failure so that every
    /// later write is refused.
    fn guard<T>(&mut self, result: Result<T>) -> Result<T> {
        if let Err(Error::Storage { operation, message }) = &result {
            self.failed = Some(format!("{operation}: {message}"));
        }
        result
    }

    /// Runs `work`, which may make several writes, with the stores sharing one
    /// flush among them instead of each paying for its own, and returns what
    /// `work` returned only once everything it wrote is durable.
    ///
    /// This is how a server serves many writers at once: it queues them, and
    /// one thread, holding the write lock, runs the whole queue in a group. The
    /// order of a single write is unchanged (objects, then the log, then refs)
    /// and so is the order of the flush: the objects' first, then the metadata's,
    /// so no durable record ever names an object the store lacks.
    ///
    /// Inside the group each write takes effect in memory as it returns, but the
    /// caller holds the write lock until the flush is done, so no reader sees it
    /// before then, and the caller must not acknowledge anything `work` did
    /// unless this returns `Ok`. If the flush fails the repository stops
    /// accepting writes, as it does for any storage failure, and reads keep
    /// working over memory that may hold writes that never became durable; the
    /// server is expected to be restarted, which rebuilds memory from disk.
    ///
    /// If `work` panics, the group is abandoned rather than ended: the stores
    /// undo its writes (see [`MetadataStore::abort_group`]), memory is rebuilt
    /// from them, since the writes that returned before the panic had already
    /// taken effect there, and the panic then continues to the caller. Nothing
    /// in such a group was acknowledged, and the repository stays writable. If
    /// the stores cannot undo it, the repository stops accepting writes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when a group cannot be started or its flush
    /// fails, or when an earlier storage failure has made the repository
    /// read-only. In every case none of `work`'s writes may be acknowledged.
    pub fn group<R>(&mut self, work: impl FnOnce(&mut Self) -> R) -> Result<R> {
        self.check_writable()?;
        let begun = self.objects.begin_group();
        self.guard(begun)?;
        let begun = self.metadata.begin_group();
        self.guard(begun)?;
        let output = match catch_unwind(AssertUnwindSafe(|| work(self))) {
            Ok(output) => output,
            Err(panic) => {
                self.abandon_group();
                resume_unwind(panic)
            }
        };
        // Objects first: a log record must never become durable before the
        // trees it names. If they fail to flush, the metadata group is left
        // open and never committed.
        let flushed = self.objects.end_group();
        self.guard(flushed)?;
        let flushed = self.metadata.end_group();
        self.guard(flushed)?;
        Ok(output)
    }

    /// Undoes a group whose work panicked: the metadata first, since it is what
    /// names the objects, then the objects, then memory from what is left. A
    /// failure at any step leaves the stores in a state memory cannot vouch for,
    /// so the repository stops accepting writes, as for any storage failure.
    fn abandon_group(&mut self) {
        let undone = self
            .metadata
            .abort_group()
            .and_then(|()| self.objects.abort_group())
            .and_then(|()| self.load());
        if let Err(error) = undone {
            self.failed = Some(format!("abandoning a group whose work panicked: {error}"));
        }
    }

    /// Stores a blob and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the store fails, or when an earlier
    /// storage failure has made the repository read-only.
    pub fn put_blob(&mut self, bytes: &[u8]) -> Result<ObjectId> {
        let id = object_id(ObjectKind::Blob, bytes);
        self.put_blobs_verified(&[(id, bytes)])?;
        Ok(id)
    }

    /// Stores a blob a client uploaded under `id`, after checking the id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptObject`] when `bytes` do not hash to `id`, and
    /// [`Error::Storage`] as for [`Repository::put_blob`].
    pub fn put_blob_verified(&mut self, id: ObjectId, bytes: &[u8]) -> Result<()> {
        self.put_blobs_verified(&[(id, bytes)])
    }

    /// Stores a batch of blobs a client uploaded, each under its id, and
    /// returns once all of them are durable. Nothing is stored if any blob
    /// does not hash to its id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptObject`] for a blob that does not hash to its
    /// id, and [`Error::Storage`] as for [`Repository::put_blob`].
    pub fn put_blobs_verified(&mut self, blobs: &[(ObjectId, &[u8])]) -> Result<()> {
        self.check_writable()?;
        let batch: Vec<_> = blobs
            .iter()
            .map(|&(id, bytes)| NewObject::new(id, ObjectKind::Blob, bytes))
            .collect();
        let stored = self.objects.put_all(&batch);
        self.guard(stored)
    }

    /// The bytes of a blob or tree.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no object has this id.
    pub fn object(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        self.objects.get(id)
    }

    /// The objects `ids` names, as a frame stream in the order named, for
    /// `POST /v1/objects`.
    ///
    /// The answer is bounded, since it is built whole: at most
    /// [`MAX_FETCH_OBJECTS`] ids, and frames of at most [`MAX_FETCH_BYTES`]
    /// unless only one id is named. An id named twice is answered, and
    /// counted, twice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LimitExceeded`] naming the limit a fetch passes,
    /// [`Error::NotFound`] for an id with no object, and [`Error::Storage`]
    /// when the store fails.
    pub fn fetch_frames(&self, ids: &[ObjectId]) -> Result<Vec<u8>> {
        self.fetch_frames_within(ids, MAX_FETCH_OBJECTS, MAX_FETCH_BYTES)
    }

    /// [`Repository::fetch_frames`] with the given limits.
    pub(crate) fn fetch_frames_within(
        &self,
        ids: &[ObjectId],
        max_objects: usize,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        if ids.len() > max_objects {
            return Err(Error::LimitExceeded {
                limit: max_objects as u64,
            });
        }
        let mut frames = FrameWriter::new();
        for &id in ids {
            frames.push(id, &self.object(id)?);
            if ids.len() > 1 && frames.len() > max_bytes {
                return Err(Error::LimitExceeded {
                    limit: max_bytes as u64,
                });
            }
        }
        Ok(frames.finish())
    }

    /// A tree's entries.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no object has this id, and
    /// [`Error::Malformed`] when the object is not a tree.
    pub fn tree(&self, id: ObjectId) -> Result<Vec<TreeEntry>> {
        decode_tree(&self.objects.get(id)?)
    }

    /// Whether the object store holds an object with this id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Storage`] when the store fails.
    pub fn contains_object(&self, id: ObjectId) -> Result<bool> {
        self.objects.contains(id)
    }

    /// The number of changesets in the log.
    #[must_use]
    pub fn log_len(&self) -> usize {
        self.log.len()
    }

    /// Validates a changeset, derives its root tree, generation number, and
    /// first-parent skip list, and appends it to the log.
    ///
    /// Submitting a request identical to an existing changeset, including its
    /// creation time, returns the existing one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] for a missing parent or blob, and
    /// [`Error::InvalidChange`] for any other broken validity rule from
    /// `docs/specs/graftwood-data-model.md#validity`.
    pub fn create_changeset(&mut self, request: CreateChangeset) -> Result<ChangesetInfo> {
        self.check_writable()?;
        let prepared = match self.prepare(request)? {
            Prep::Existing(info) => return Ok(info),
            Prep::Fresh(prepared) => *prepared,
        };
        self.store_trees(&prepared)?;
        let info = self.next_info(&prepared);
        let appended = self
            .metadata
            .append(&LogRecord::new(info, prepared.changeset.clone()));
        self.guard(appended)?;
        self.publish(prepared, info);
        Ok(info)
    }

    /// Validates a request and derives everything it needs, reading but
    /// writing nothing: the changeset, its root tree and the trees to store for
    /// it, and its derived data. A request identical to a changeset already in
    /// the log is that changeset.
    fn prepare(&self, request: CreateChangeset) -> Result<Prep> {
        let changeset = Changeset::from_request(request, self.clock.now_millis());
        self.validate(&changeset)?;
        let id = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
        if let Some(&position) = self.index.get(&id) {
            return Ok(Prep::Existing(self.log[position].info));
        }
        let base = match changeset.parents.first() {
            Some(parent) => Some(self.entry(*parent)?.info.root_tree),
            None => None,
        };
        let generation = self.generations.derive(&changeset)?;
        let skip = self.skips.derive(&changeset)?;
        let derived = derive::derive_root_tree(&*self.objects, base, &changeset.changes)?;
        Ok(Prep::Fresh(Box::new(Prepared {
            id,
            changeset,
            root_tree: derived.root,
            trees: derived.trees,
            generation,
            skip,
        })))
    }

    /// Stores a prepared changeset's trees. Objects before the log: they are
    /// durable before the record that names them, so no record ever names a
    /// snapshot the store lacks.
    fn store_trees(&mut self, prepared: &Prepared) -> Result<()> {
        let batch: Vec<_> = prepared
            .trees
            .iter()
            .map(|(id, payload)| NewObject::new(*id, ObjectKind::Tree, payload))
            .collect();
        let stored = self.objects.put_all(&batch);
        self.guard(stored)
    }

    /// The summary the changeset will have once it is appended.
    fn next_info(&self, prepared: &Prepared) -> ChangesetInfo {
        ChangesetInfo::new(prepared.id, self.log.len() as u64 + 1, prepared.root_tree)
    }

    /// Makes a changeset whose record is durable visible in memory.
    fn publish(&mut self, prepared: Prepared, info: ChangesetInfo) {
        self.generations.insert(prepared.id, prepared.generation);
        self.skips.insert(prepared.id, prepared.skip);
        self.index.insert(prepared.id, self.log.len());
        self.log.push(LogEntry {
            info,
            changeset: prepared.changeset,
        });
    }

    fn validate(&self, changeset: &Changeset) -> Result<()> {
        if changeset.parents.is_empty() && !self.log.is_empty() {
            return Err(invalid("", "only the first changeset may have no parents"));
        }
        for parent in &changeset.parents {
            self.entry(*parent)?;
        }
        if changeset.changes.is_empty() && changeset.parents.len() < 2 {
            return Err(invalid("", "only a merge may have no changes"));
        }
        if changeset.changes.len() > MAX_CHANGES {
            return Err(invalid("", "too many changes"));
        }
        let texts = [&changeset.author, &changeset.message];
        let metadata = changeset
            .metadata
            .iter()
            .flat_map(|(key, value)| [key, value]);
        if changeset.metadata.len() > MAX_CHANGES
            || texts
                .into_iter()
                .chain(metadata)
                .any(|text| text.len() > MAX_TEXT)
        {
            return Err(invalid("", "text or metadata too large"));
        }
        for pair in changeset.changes.windows(2) {
            if pair[0].path() == pair[1].path() {
                return Err(invalid(pair[0].path().as_str(), "path changed twice"));
            }
        }
        for change in &changeset.changes {
            if let Change::Upsert { path, kind, blob } = change {
                if *kind == EntryKind::Tree {
                    return Err(invalid(path.as_str(), "upsert of a tree"));
                }
                if !self.objects.contains(*blob)? {
                    return Err(Error::NotFound(*blob));
                }
            }
        }
        Ok(())
    }

    fn entry(&self, id: ObjectId) -> Result<&LogEntry> {
        self.index
            .get(&id)
            .map(|&position| &self.log[position])
            .ok_or(Error::NotFound(id))
    }

    /// A changeset from the log, with its summary.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no changeset has this id.
    pub fn changeset(&self, id: ObjectId) -> Result<ChangesetRecord> {
        let entry = self.entry(id)?;
        Ok(ChangesetRecord::new(entry.info, entry.changeset.clone()))
    }

    /// A changeset's generation number: `1 + max(parent generations)`, with
    /// the root at 1. A changeset can only be an ancestor of changesets with a
    /// higher generation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no changeset has this id.
    pub fn generation(&self, id: ObjectId) -> Result<u64> {
        self.generations.get(id).copied().ok_or(Error::NotFound(id))
    }

    /// Whether `ancestor` is on `descendant`'s first-parent line: reachable
    /// from it through first parents alone. A changeset is on its own line.
    ///
    /// Costs O(log n) in the length of the line, through the first-parent
    /// skip list. It is the fast path for ancestry and `Log` ranges; an
    /// ancestor reachable only through a merge's other parents is not on the
    /// line.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when either id is not a changeset.
    pub fn is_first_parent_ancestor(
        &self,
        ancestor: ObjectId,
        descendant: ObjectId,
    ) -> Result<bool> {
        crate::derived::is_first_parent_ancestor(
            &self.generations,
            &self.skips,
            ancestor,
            descendant,
        )
    }

    /// Whether `ancestor` is reachable from `descendant` through any parents.
    /// A changeset is its own ancestor.
    ///
    /// Generation numbers prune the search: it never reads a changeset older
    /// than `ancestor`, and a first-parent ancestor is found in O(log n).
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when either id is not a changeset.
    pub fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        query::is_ancestor(self, ancestor, descendant)
    }

    /// The best common ancestor of `a` and `b`: the one with the highest
    /// generation, ties broken by the lowest log position. After a
    /// criss-cross merge there may be several best common ancestors; this is a
    /// deterministic choice among them, not the only valid one.
    ///
    /// Every changeset in a repository descends from its one root, so two
    /// changesets always have a merge base; `None` is the protocol's
    /// "no common ancestor" and does not occur here. The search never reads
    /// below the merge base.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when either id is not a changeset.
    pub fn merge_base(&self, a: ObjectId, b: ObjectId) -> Result<Option<ObjectId>> {
        query::merge_base(self, a, b)
    }

    /// What lives at `path` in `changeset`'s snapshot: its kind and the blob
    /// or tree that stores it. Reads one tree per path component.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when `changeset` is not a changeset, and
    /// [`Error::NoSuchPath`] when nothing lives at the path.
    pub fn stat(&self, changeset: ObjectId, path: &RepoPath) -> Result<StatEntry> {
        query::stat(self, changeset, path)
    }

    /// The bytes of the file at `path` in `changeset`'s snapshot. A symlink's
    /// bytes are its target; ask [`Repository::stat`] for the kind.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when `changeset` is not a changeset, and
    /// [`Error::NoSuchPath`] when no file lives at the path, including when a
    /// directory does.
    pub fn read_file(&self, changeset: ObjectId, path: &RepoPath) -> Result<Arc<[u8]>> {
        query::read_file(self, changeset, path)
    }

    /// One page of a directory's listing, in path order: its children,
    /// subdirectories included, or with `recursive` every file beneath it and
    /// no directories. Pass the page's `next` as the following request's
    /// `after` to continue. A page reads only the trees it lists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LimitExceeded`] for a `limit` of zero or above 10,000,
    /// [`Error::NotFound`] when the changeset is not a changeset, and
    /// [`Error::NoSuchPath`] when no directory lives at the path.
    pub fn list_tree(&self, request: &ListTreeRequest) -> Result<TreePage> {
        query::list_tree(self, request)
    }

    /// One page of the file-level changes that turn `request.from`'s snapshot
    /// into `request.to`'s, in path order, restricted to the path prefixes in
    /// `request.paths` by whole components. The two changesets need not be
    /// related. Applied as a changeset on top of `from`, the changes
    /// reproduce `to`'s snapshot. Pass the page's `next` as the following
    /// request's `after` to continue.
    ///
    /// Subtrees with equal ids on both sides are skipped unread, so the cost
    /// follows the size of the difference, not of the snapshots.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LimitExceeded`] for a `limit` of zero or above
    /// 100,000, and [`Error::NotFound`] when either changeset is unknown.
    pub fn diff(&self, request: &DiffRequest) -> Result<DiffPage> {
        query::diff(self, request)
    }

    /// One page of the first-parent history from `from` back to, but
    /// excluding, `until` (to the root when absent), newest first. Pass the
    /// page's `next` as the following call's `from`, with the same `until`,
    /// to continue.
    ///
    /// `until` is checked in O(log n) through the skip list before the walk
    /// starts, so a page costs only its own length.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LimitExceeded`] for a `limit` of zero or above
    /// 10,000, [`Error::NotFound`] when `from` or `until` is unknown, and
    /// [`Error::NotOnFirstParentLine`] when `until` is not on `from`'s
    /// first-parent line.
    pub fn log(
        &self,
        from: ObjectId,
        until: Option<ObjectId>,
        limit: Option<u32>,
    ) -> Result<LogPage> {
        let (ids, next) = query::log(self, from, until, limit)?;
        self.page(ids, next)
    }

    /// One page of the changesets that changed `path`, or anything beneath
    /// it by whole components, on the first-parent history from `from` back
    /// to, but excluding, `until`, newest first. Only a changeset's changes
    /// relative to its first parent count.
    ///
    /// A page ends as soon as it is full, and its `next` is the first parent
    /// of its last changeset, so the page after may be empty: learning
    /// whether an older change exists could mean walking to the root. The
    /// first look at a stretch of history costs the distance to the changes
    /// found; path history remembers it, so asking again costs a lookup.
    ///
    /// # Errors
    ///
    /// As [`Repository::log`].
    pub fn log_path(
        &self,
        from: ObjectId,
        until: Option<ObjectId>,
        path: &RepoPath,
        limit: Option<u32>,
    ) -> Result<LogPage> {
        let (ids, next) = query::log_path(self, &self.path_history, from, until, path, limit)?;
        self.page(ids, next)
    }

    /// Plans replaying `changeset`'s changes onto `onto`, without appending
    /// anything: the request that would create the rebased changeset, or the
    /// changeset that already holds the result.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] for an unknown changeset or target, and
    /// [`Error::MergeConflict`] listing every conflicting path.
    pub fn plan_rebase(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan> {
        rebase::plan_rebase(self, changeset, onto)
    }

    /// Plans undoing `request.changeset` on top of `request.onto`, without
    /// appending anything.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] for an unknown changeset or target, and
    /// [`Error::MergeConflict`] listing every conflicting path.
    pub fn plan_revert(&self, request: &RevertRequest) -> Result<RebasePlan> {
        rebase::plan_revert(self, request)
    }

    /// Undoes `request.changeset` on top of `request.onto`: plans the revert,
    /// then appends the changeset it calls for. Nothing is appended when the
    /// target already holds the restored content.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] for an unknown changeset or target, and
    /// [`Error::MergeConflict`] listing every conflicting path; a conflict
    /// appends nothing.
    pub fn revert(&mut self, request: &RevertRequest) -> Result<RebaseResponse> {
        let plan = self.plan_revert(request)?;
        self.apply_plan(plan)
    }

    /// Replays `changeset`'s changes onto `onto`: plans the rebase, then
    /// appends the changeset it calls for. Nothing is appended when the plan
    /// finds nothing to apply, or when the same rebase was made before and
    /// the log already holds it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] for an unknown changeset or target, and
    /// [`Error::MergeConflict`] listing every conflicting path; a conflict
    /// appends nothing.
    pub fn rebase(&mut self, changeset: ObjectId, onto: ObjectId) -> Result<RebaseResponse> {
        let plan = self.plan_rebase(changeset, onto)?;
        self.apply_plan(plan)
    }

    /// Appends what `plan` calls for and moves the ref `name` from `tip` to
    /// it, only if the ref still points at `tip`. Both happen under the one
    /// `&mut self`, so a lost race appends nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NoSuchRef`] for a missing ref, and whatever appending
    /// the planned changeset returns.
    pub(crate) fn commit_if_tip(
        &mut self,
        name: &str,
        tip: ObjectId,
        plan: RebasePlan,
    ) -> Result<Attempt> {
        self.check_writable()?;
        let current = self.get_ref(name)?.target;
        if current != tip {
            return Ok(Attempt::Lost { current });
        }
        let landed = match plan {
            RebasePlan::Unchanged(id) => id,
            RebasePlan::Create(request) => match self.prepare(request)? {
                Prep::Existing(info) => info.id,
                Prep::Fresh(prepared) => {
                    // The changeset and the ref move are one durable commit, so
                    // a failure cannot leave the changeset appended with the
                    // ref unmoved.
                    self.store_trees(&prepared)?;
                    let info = self.next_info(&prepared);
                    let swapped = self.metadata.append_and_swap(
                        &LogRecord::new(info, prepared.changeset.clone()),
                        name,
                        Some(tip),
                        info.id,
                    );
                    let value = self.guard(swapped)?;
                    self.publish(*prepared, info);
                    self.refs.insert(name.to_owned(), value.clone());
                    return Ok(Attempt::Won {
                        landed: info.id,
                        ref_version: value.version,
                    });
                }
            },
        };
        // The changeset is already in the log: only the ref moves.
        let value = self.update_ref(name, UpdateRef::new(Some(tip), landed))?;
        Ok(Attempt::Won {
            landed,
            ref_version: value.version,
        })
    }

    /// Carries out a plan from [`Repository::plan_rebase`] or
    /// [`Repository::plan_revert`]: appends the request it holds, or names the
    /// changeset that already holds the result. A plan stays valid however
    /// much is appended after it was made, so a caller may plan under a
    /// shared lock and apply under an exclusive one.
    ///
    /// # Errors
    ///
    /// Returns whatever appending the planned changeset returns.
    pub fn apply_plan(&mut self, plan: RebasePlan) -> Result<RebaseResponse> {
        match plan {
            RebasePlan::Unchanged(id) => Ok(RebaseResponse::new(id, false)),
            RebasePlan::Create(request) => {
                let before = self.log.len();
                let info = self.create_changeset(request)?;
                Ok(RebaseResponse::new(info.id, self.log.len() > before))
            }
        }
    }

    fn page(&self, ids: Vec<ObjectId>, next: Option<ObjectId>) -> Result<LogPage> {
        let changesets = ids
            .into_iter()
            .map(|id| self.summary(id))
            .collect::<Result<_>>()?;
        Ok(LogPage::new(changesets, next))
    }

    fn summary(&self, id: ObjectId) -> Result<ChangesetSummary> {
        let entry = self.entry(id)?;
        let changeset = &entry.changeset;
        Ok(ChangesetSummary::new(
            id,
            entry.info.lsn,
            self.generation(id)?,
            changeset.author.clone(),
            changeset.message.clone(),
            changeset.created_at,
        ))
    }

    /// A ref's current value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPath`] for an invalid name and
    /// [`Error::NoSuchRef`] when the ref does not exist.
    pub fn get_ref(&self, name: &str) -> Result<RefValue> {
        RepoPath::new(name)?;
        self.refs
            .get(name)
            .cloned()
            .ok_or_else(|| Error::NoSuchRef(name.to_owned()))
    }

    /// Moves a ref by compare-and-swap.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidPath`] for an invalid name,
    /// [`Error::NotFound`] when the new target is not in the log, and
    /// [`Error::RefConflict`] when the ref does not hold `update.expected`;
    /// nothing changes on any error.
    pub fn update_ref(&mut self, name: &str, update: UpdateRef) -> Result<RefValue> {
        self.check_writable()?;
        RepoPath::new(name)?;
        self.entry(update.new)?;
        let current = self.refs.get(name);
        if current.map(|value| value.target) != update.expected {
            return Err(Error::RefConflict {
                name: name.to_owned(),
                current: current.map(|value| value.target),
            });
        }
        // Durable before memory, so a failed swap leaves memory as it was.
        let swapped = self.metadata.swap_ref(name, update.expected, update.new);
        let value = self.guard(swapped)?;
        self.refs.insert(name.to_owned(), value.clone());
        Ok(value)
    }
}

/// A changeset that has been validated and derived but not yet stored.
#[derive(Debug)]
struct Prepared {
    id: ObjectId,
    changeset: Changeset,
    root_tree: ObjectId,
    /// The new trees, bottom up, each with its id and canonical payload.
    trees: Vec<(ObjectId, Vec<u8>)>,
    generation: u64,
    skip: Vec<ObjectId>,
}

/// What preparing a request found.
#[derive(Debug)]
enum Prep {
    /// The log already holds exactly this changeset.
    Existing(ChangesetInfo),
    /// A new changeset, ready to store.
    Fresh(Box<Prepared>),
}

/// The state a repository rebuilds from the log when it opens, checking each
/// record as it arrives.
#[derive(Debug)]
struct Replay {
    log: Vec<LogEntry>,
    index: HashMap<ObjectId, usize>,
    refs: BTreeMap<String, RefValue>,
    generations: DerivedStore<Generation>,
    skips: DerivedStore<SkipList>,
}

impl Replay {
    fn new() -> Self {
        Self {
            log: Vec::new(),
            index: HashMap::new(),
            refs: BTreeMap::new(),
            generations: DerivedStore::new(),
            skips: DerivedStore::new(),
        }
    }

    fn apply(&mut self, objects: &dyn ObjectStore, item: Replayed) -> Result<()> {
        match item {
            Replayed::Record(record) => self.record(objects, record),
            Replayed::Ref(value) => {
                if !self.index.contains_key(&value.target) {
                    return Err(corrupt(format!(
                        "ref {:?} names {}, which is not in the log",
                        value.name, value.target
                    )));
                }
                self.refs.insert(value.name.clone(), value);
                Ok(())
            }
        }
    }

    fn record(&mut self, objects: &dyn ObjectStore, record: LogRecord) -> Result<()> {
        let LogRecord { info, changeset } = record;
        let last = self.log.len() as u64;
        if info.lsn != last + 1 {
            return Err(corrupt(format!(
                "log record {} follows record {last}: the log has a gap or a repeat",
                info.lsn
            )));
        }
        let actual = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
        if actual != info.id {
            return Err(Error::CorruptObject {
                expected: info.id,
                actual,
            });
        }
        if self.index.contains_key(&info.id) {
            return Err(corrupt(format!(
                "log record {} repeats changeset {}",
                info.lsn, info.id
            )));
        }
        if let Some(parent) = changeset
            .parents
            .iter()
            .find(|parent| !self.index.contains_key(parent))
        {
            return Err(corrupt(format!(
                "log record {} names parent {parent}, which is not earlier in the log",
                info.lsn
            )));
        }
        if !objects.contains(info.root_tree)? {
            return Err(corrupt(format!(
                "log record {}: root tree {} is missing from the object store",
                info.lsn, info.root_tree
            )));
        }
        let generation = self.generations.derive(&changeset)?;
        let skip = self.skips.derive(&changeset)?;
        self.generations.insert(info.id, generation);
        self.skips.insert(info.id, skip);
        self.index.insert(info.id, self.log.len());
        self.log.push(LogEntry { info, changeset });
        Ok(())
    }
}

fn corrupt(reason: String) -> Error {
    Error::CorruptStore { reason }
}

impl History for Repository {
    fn parents(&self, changeset: ObjectId) -> Result<&[ObjectId]> {
        Ok(&self.entry(changeset)?.changeset.parents)
    }

    fn generation(&self, changeset: ObjectId) -> Result<u64> {
        Self::generation(self, changeset)
    }

    fn lsn(&self, changeset: ObjectId) -> Result<u64> {
        Ok(self.entry(changeset)?.info.lsn)
    }

    fn is_first_parent_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool> {
        Self::is_first_parent_ancestor(self, ancestor, descendant)
    }

    fn changes(&self, changeset: ObjectId) -> Result<&[Change]> {
        Ok(&self.entry(changeset)?.changeset.changes)
    }
}

impl Snapshots for Repository {
    fn root_tree(&self, changeset: ObjectId) -> Result<ObjectId> {
        Ok(self.entry(changeset)?.info.root_tree)
    }

    fn tree(&self, id: ObjectId) -> Result<Vec<TreeEntry>> {
        Self::tree(self, id)
    }

    fn blob(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        self.objects.get(id)
    }
}

impl Source for Repository {
    fn stored(&self, changeset: ObjectId) -> Result<&Changeset> {
        Ok(&self.entry(changeset)?.changeset)
    }
}

fn invalid(path: &str, rule: &'static str) -> Error {
    Error::InvalidChange {
        path: path.to_owned(),
        rule,
    }
}

#[cfg(test)]
mod test;
