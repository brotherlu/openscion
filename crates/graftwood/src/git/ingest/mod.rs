//! Importing a branch's first-parent history into a ref.
//!
//! [`import`] opens the repository, finds where the ref's last import stopped
//! ([`resume`](crate::git::resume)), and then works in windows of commits:
//!
//! 1. **Plan** each commit: diff its tree against the previous commit's, read
//!    the blobs of the files that changed, and turn it into a changeset
//!    request without a parent.
//! 2. **Upload** the window's new blobs, in batches.
//! 3. **Create** the changesets in order, each on the one before.
//! 4. **Record** them: move the ref to the last by compare-and-swap from the
//!    value it had when the window began.
//!
//! A changeset's id includes the time the server gave it, so one that was
//! created and not recorded cannot be created again identically. Recording a
//! window at a time bounds what an interrupted import wastes, and lets the
//! next run continue from the last window recorded. If the swap is lost,
//! another import moved the ref first: the window's changesets are counted as
//! orphaned, and the import starts over from the ref's new value, which usually
//! leaves nothing to do.

mod types;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

use graftwood_core::{ObjectId, UpdateRef};

pub(crate) use types::{Settings, Summary};

use crate::git::commit;
use crate::git::plan::{self, Planned};
use crate::git::resume::resume;
use crate::git::tree::{self, TreeEntry};
use crate::git::{Fetched, Kind, Reader};
use crate::{Error, Result, ServerClient, commands, workcopy};

/// A window ends once this many bytes of new blobs are waiting to be sent.
const WINDOW_BYTES: usize = 64 << 20;
/// The largest blob sent: the server's request limit less room for framing.
const MAX_BLOB: usize = (1 << 30) - (1 << 20);
/// How many times a lost race for the ref is retried.
const ATTEMPTS: usize = 10;
/// How many times, and how far apart, a refused root is checked for a ref
/// that another import is about to make.
const ROOT_CHECKS: usize = 8;
const ROOT_WAIT: std::time::Duration = std::time::Duration::from_millis(25);
/// Parsed trees kept before the cache is emptied.
const TREE_CACHE: usize = 100_000;

/// Imports the first-parent history of `branch` (or `HEAD`) in the git
/// repository at `repo` into `ref_name`, and says what it did.
///
/// # Errors
///
/// Returns [`Error::NotAnImportRef`] or [`Error::Diverged`] when the ref
/// cannot be continued, [`Error::TooManyChanges`] for a commit too large for
/// one changeset, [`Error::RefRaced`] after repeated lost races, and the
/// errors of reading git and talking to the server.
pub(crate) fn import(
    client: &ServerClient,
    repo: &Path,
    branch: Option<&str>,
    ref_name: &str,
    settings: &Settings,
) -> Result<Summary> {
    let mut reader = Reader::open(repo)?;
    let tip = reader.resolve(branch)?;
    let mut summary = Summary::default();
    for _ in 0..ATTEMPTS {
        let mut run = Run {
            client,
            reader: &mut reader,
            ref_name,
            settings,
            trees: Trees::new(),
            blobs: Blobs::new(),
            previous_tree: None,
            parent: None,
            recorded: None,
        };
        if run.go(&tip, &mut summary)? {
            return Ok(summary);
        }
    }
    Err(Error::RefRaced {
        ref_name: ref_name.to_owned(),
    })
}

/// One attempt at an import, from the ref's value when it began.
struct Run<'a> {
    client: &'a ServerClient,
    reader: &'a mut Reader,
    ref_name: &'a str,
    settings: &'a Settings,
    trees: Trees,
    blobs: Blobs,
    /// The root tree of the last commit planned.
    previous_tree: Option<String>,
    /// The last changeset created.
    parent: Option<ObjectId>,
    /// What the ref points at, as far as this attempt knows.
    recorded: Option<ObjectId>,
}

impl Run<'_> {
    /// Imports everything pending. Returns `false` when another import moved
    /// the ref first and the attempt must start over.
    fn go(&mut self, tip: &str, summary: &mut Summary) -> Result<bool> {
        let start = resume(self.client, self.reader, self.ref_name, tip)?;
        self.parent = start.expected;
        self.recorded = start.expected;
        summary.tip = start.expected;
        if let Some(after) = &start.after {
            self.previous_tree = Some(self.tree_of(after)?);
        }
        let window = self.settings.window.max(1);
        let mut next = 0;
        while next < start.pending.len() {
            let mut staged = Vec::new();
            let mut tally = Summary::default();
            while next < start.pending.len()
                && staged.len() < window
                && self.blobs.queued < WINDOW_BYTES
            {
                let planned = self.stage(&start.pending[next])?;
                tally.commits += 1;
                tally.skip(&planned.skips);
                staged.push(planned);
                next += 1;
            }
            if !self.publish(staged, tally, summary)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The root tree of the commit `id`.
    fn tree_of(&mut self, id: &str) -> Result<String> {
        Ok(self.commit(id)?.tree)
    }

    /// Reads and parses commit `id`.
    fn commit(&mut self, id: &str) -> Result<commit::GitCommit> {
        match self.reader.object(id)? {
            Some(object) if object.kind == Kind::Commit => commit::parse(id, &object.bytes),
            _ => Err(Error::BadGitObject {
                id: id.to_owned(),
                message: "not a commit the repository holds".to_owned(),
            }),
        }
    }

    /// Plans one commit against the one before it, reading what it needs.
    fn stage(&mut self, id: &str) -> Result<Planned> {
        let commit = self.commit(id)?;
        let reader = &mut *self.reader;
        let trees = &mut self.trees;
        let diff = tree::diff(self.previous_tree.as_deref(), &commit.tree, &mut |tree| {
            trees.load(reader, tree)
        })?;
        let keep = !self.settings.dry_run;
        let blobs = &mut self.blobs;
        let planned = plan::plan(id, &commit, diff, &self.settings.plan, &mut |blob| {
            blobs.fetch(reader, blob, keep)
        })?;
        self.previous_tree = Some(commit.tree);
        Ok(planned)
    }

    /// Uploads, creates, and records one window. Returns `false` when the ref
    /// swap was lost.
    fn publish(
        &mut self,
        staged: Vec<Planned>,
        mut tally: Summary,
        summary: &mut Summary,
    ) -> Result<bool> {
        if self.settings.dry_run {
            tally.created = staged
                .iter()
                .filter(|planned| planned.has_changes())
                .count();
            tally.without_changeset = tally.commits - tally.created;
            summary.absorb(tally);
            return Ok(true);
        }
        commands::upload(self.client, &self.blobs.take())?;
        for planned in staged {
            let parents: Vec<ObjectId> = self.parent.into_iter().collect();
            let root = parents.is_empty();
            let Some(request) = planned.request(parents) else {
                tally.without_changeset += 1;
                continue;
            };
            let id = match self.client.create_changeset(&request) {
                Ok(info) => info.id,
                // A repository holds one root. If it was another import that
                // made it, its ref will appear in a moment.
                Err(Error::Server { code, .. }) if root && code == "InvalidChange" => {
                    return self.root_taken(tally.created, summary);
                }
                Err(error) => return Err(error),
            };
            self.parent = Some(id);
            tally.created += 1;
            // The root is recorded at once: until it is, no other import can
            // tell the repository is taken from the repository being empty.
            if root && !self.record(id)? {
                summary.orphaned += tally.created;
                return Ok(false);
            }
        }
        let unrecorded = self.parent.filter(|last| self.recorded != Some(*last));
        if let Some(last) = unrecorded
            && !self.record(last)?
        {
            summary.orphaned += tally.created;
            return Ok(false);
        }
        summary.tip = self.recorded;
        summary.absorb(tally);
        Ok(true)
    }

    /// Moves the ref to `id`, from the value this attempt last knew it to
    /// have. Returns `false` when another import moved it first.
    fn record(&mut self, id: ObjectId) -> Result<bool> {
        match self
            .client
            .update_ref(self.ref_name, UpdateRef::new(self.recorded, id))
        {
            Ok(_) => {
                self.recorded = Some(id);
                Ok(true)
            }
            Err(Error::Server { code, .. }) if code == "RefConflict" => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// The server refused a second root. If the ref shows up within a moment
    /// another import made the root, and this attempt starts over from it;
    /// if not, the repository is not empty.
    fn root_taken(&mut self, created: usize, summary: &mut Summary) -> Result<bool> {
        for _ in 0..ROOT_CHECKS {
            if self.client.get_ref(self.ref_name).is_ok() {
                summary.orphaned += created;
                return Ok(false);
            }
            std::thread::sleep(ROOT_WAIT);
        }
        Err(Error::RepositoryNotEmpty)
    }
}

/// Parsed trees, by id: one commit's tree is the next one's parent tree.
struct Trees {
    cache: HashMap<String, Rc<Vec<TreeEntry>>>,
    /// How many are kept before the cache is emptied.
    limit: usize,
}

impl Trees {
    fn new() -> Self {
        Self {
            cache: HashMap::new(),
            limit: TREE_CACHE,
        }
    }

    fn load(&mut self, reader: &mut Reader, id: &str) -> Result<Rc<Vec<TreeEntry>>> {
        if let Some(found) = self.cache.get(id) {
            return Ok(found.clone());
        }
        let object = reader
            .object(id)?
            .filter(|object| object.kind == Kind::Tree);
        let object = object.ok_or_else(|| Error::BadGitObject {
            id: id.to_owned(),
            message: "not a tree the repository holds".to_owned(),
        })?;
        let parsed = Rc::new(tree::parse(id, &object.bytes, reader.id_width())?);
        if self.cache.len() >= self.limit {
            self.cache.clear();
        }
        self.cache.insert(id.to_owned(), parsed.clone());
        Ok(parsed)
    }
}

/// The blobs read so far: their Graftwood ids, and the ones waiting to be
/// sent. A blob that appears in many commits is read once.
struct Blobs {
    /// The largest blob kept; a larger one is skipped.
    limit: usize,
    /// Git blob id to Graftwood id, `None` for one too large to send.
    ids: HashMap<String, Option<ObjectId>>,
    /// Graftwood ids already queued or sent.
    seen: HashSet<ObjectId>,
    /// New blobs not yet uploaded.
    queue: Vec<(ObjectId, Vec<u8>)>,
    /// Bytes in `queue`.
    queued: usize,
}

impl Blobs {
    fn new() -> Self {
        Self {
            limit: MAX_BLOB,
            ids: HashMap::new(),
            seen: HashSet::new(),
            queue: Vec::new(),
            queued: 0,
        }
    }

    /// The Graftwood id of git blob `git`, reading and queueing it the first
    /// time unless `keep` is false (a dry run), or `None` when it is larger
    /// than the server takes.
    fn fetch(&mut self, reader: &mut Reader, git: &str, keep: bool) -> Result<Option<ObjectId>> {
        if let Some(known) = self.ids.get(git) {
            return Ok(*known);
        }
        let id = match reader.fetch(git, self.limit)? {
            Fetched::Found(object) if object.kind == Kind::Blob => {
                let id = workcopy::blob_id(&object.bytes);
                if keep && self.seen.insert(id) {
                    self.queued += object.bytes.len();
                    self.queue.push((id, object.bytes));
                }
                Some(id)
            }
            Fetched::TooLarge(_) => None,
            Fetched::Found(_) | Fetched::Missing => {
                return Err(Error::BadGitObject {
                    id: git.to_owned(),
                    message: "not a blob the repository holds".to_owned(),
                });
            }
        };
        self.ids.insert(git.to_owned(), id);
        Ok(id)
    }

    /// Hands over the queued blobs.
    fn take(&mut self) -> Vec<(ObjectId, Vec<u8>)> {
        self.queued = 0;
        std::mem::take(&mut self.queue)
    }
}

#[cfg(test)]
mod test;
