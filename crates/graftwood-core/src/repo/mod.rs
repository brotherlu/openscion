//! The repository: the object store, the changeset log, and the refs.
//!
//! [`Repository`] is the engine the server wraps. It accepts blobs, validates
//! and appends changesets — deriving each one's root tree, generation number,
//! and first-parent skip list before the append is acknowledged — answers
//! ancestry, merge-base, and first-parent history questions from them, reads
//! and diffs snapshots by path, and moves refs by compare-and-swap (`docs/specs/graftwood-data-model.md`).
//! Everything is in memory; there is no persistence yet.
//!
//! Rebasing and reverting are planned without appending anything
//! (`plan_rebase`, `plan_revert`) and applied with `rebase`, `revert`, and
//! `apply_plan`. Landing, which retries a lost ref race by rebasing, is `land`
//! in the rebase module; `update_ref` itself still reports a conflict rather
//! than retrying.

mod derive;
mod types;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use graftwood_proto::{
    Change, Changeset, ChangesetInfo, ChangesetRecord, ChangesetSummary, CreateChangeset, DiffPage,
    DiffRequest, EntryKind, ListTreeRequest, LogPage, ObjectId, ObjectKind, RebaseResponse,
    RefValue, RepoPath, RevertRequest, StatEntry, TreeEntry, TreePage, UpdateRef,
};

use crate::derived::{DerivedStore, Generation, PathHistory, SkipList};
use crate::query::{self, History, Snapshots};
use crate::rebase::{self, Attempt, RebasePlan, Source};
use crate::{
    Clock, Error, MemoryObjectStore, Result, SystemClock, decode_tree, encode_changeset, object_id,
};
use types::LogEntry;

/// The most changes one changeset may carry.
pub const MAX_CHANGES: usize = 100_000;

/// The longest an author, message, or metadata string may be, in bytes.
pub const MAX_TEXT: usize = 1 << 20;

/// An in-memory Graftwood repository.
///
/// # Examples
///
/// ```
/// use graftwood_core::{
///     Change, CreateChangeset, EntryKind, FixedClock, Repository, RepoPath, UpdateRef,
/// };
///
/// let mut repo = Repository::with_clock(FixedClock(0));
/// let blob = repo.put_blob(b"fn main() {}\n");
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
    objects: MemoryObjectStore,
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

    /// An empty repository reading time from `clock`.
    #[must_use]
    pub fn with_clock(clock: impl Clock + 'static) -> Self {
        Self {
            objects: MemoryObjectStore::new(),
            log: Vec::new(),
            index: HashMap::new(),
            refs: BTreeMap::new(),
            generations: DerivedStore::new(),
            skips: DerivedStore::new(),
            path_history: PathHistory::new(),
            clock: Box::new(clock),
        }
    }

    /// Stores a blob and returns its id.
    pub fn put_blob(&mut self, bytes: &[u8]) -> ObjectId {
        self.objects.put(ObjectKind::Blob, bytes)
    }

    /// Stores a blob a client uploaded under `id`, after checking the id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CorruptObject`] when `bytes` do not hash to `id`.
    pub fn put_blob_verified(&mut self, id: ObjectId, bytes: &[u8]) -> Result<()> {
        self.objects.put_verified(ObjectKind::Blob, id, bytes)
    }

    /// The bytes of a blob or tree.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no object has this id.
    pub fn object(&self, id: ObjectId) -> Result<Arc<[u8]>> {
        self.objects.get(id)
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

    /// The object store, for size and count statistics.
    #[must_use]
    pub fn objects(&self) -> &MemoryObjectStore {
        &self.objects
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
        let changeset = Changeset::from_request(request, self.clock.now_millis());
        self.validate(&changeset)?;
        let id = object_id(ObjectKind::Changeset, &encode_changeset(&changeset));
        if let Some(&position) = self.index.get(&id) {
            return Ok(self.log[position].info);
        }
        let base = match changeset.parents.first() {
            Some(parent) => self.entry(*parent)?.info.root_tree,
            None => self.objects.put(ObjectKind::Tree, &[]),
        };
        let generation = self.generations.derive(&changeset)?;
        let skip = self.skips.derive(&changeset)?;
        let root_tree = derive::derive_root_tree(&mut self.objects, base, &changeset.changes)?;
        let info = ChangesetInfo::new(id, self.log.len() as u64 + 1, root_tree);
        self.generations.insert(id, generation);
        self.skips.insert(id, skip);
        self.index.insert(id, self.log.len());
        self.log.push(LogEntry { info, changeset });
        Ok(info)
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
                if !self.objects.contains(*blob) {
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
        let current = self.get_ref(name)?.target;
        if current != tip {
            return Ok(Attempt::Lost { current });
        }
        let landed = match plan {
            RebasePlan::Unchanged(id) => id,
            RebasePlan::Create(request) => self.create_changeset(request)?.id,
        };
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
        RepoPath::new(name)?;
        self.entry(update.new)?;
        let current = self.refs.get(name);
        if current.map(|value| value.target) != update.expected {
            return Err(Error::RefConflict {
                name: name.to_owned(),
                current: current.map(|value| value.target),
            });
        }
        let version = current.map_or(1, |value| value.version + 1);
        let value = RefValue::new(name, update.new, version);
        self.refs.insert(name.to_owned(), value.clone());
        Ok(value)
    }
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
