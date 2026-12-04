# Plan: Rebase and landing

- **Status:** Done (phase 3, in-memory)
- **Specifications:**
  [`../specs/graftwood-rebase-landing.md`](../specs/graftwood-rebase-landing.md),
  [`../specs/graftwood-api.md`](../specs/graftwood-api.md#rebase-revert-and-landing),
  [`../specs/graftwood-data-model.md`](../specs/graftwood-data-model.md#changesets)
- **Builds on:** [`graftwood-derived-data.md`](graftwood-derived-data.md)

## Goal

Absorb lost races on the server. `Rebase` replays a changeset onto a later
one with file-level conflicts. `Revert` undoes a changeset on top of any later
snapshot. `Land` moves a ref with a compare-and-swap retry loop that rebases
after every lost race. All three run through the engine, the HTTP API, and
`gw`, and `gw commit` lands instead of failing on `RefConflict`.

## Non-goals

These are taken from the spec:
- line-level merge;
- access control;
- persistence;
- `gw update` and working-copy conflict resolution;
- idempotent `Land` retries.

Also out of scope for this plan: benchmark scenarios for landing under
contention. They wait for the benchmark harness to grow a concurrent driver.

## Decisions to confirm in review

The spec settles these, and each one shapes code. If review changes one, the
task named after it changes with it.

1. **Conflicts include file-versus-directory clashes.** A kept `Upsert` whose
   ancestor directory became a file on `onto` conflicts, even though the path
   itself is "unchanged" (task 2).
2. **A rebase with nothing to apply returns `onto` and creates nothing**
   (`created: false`). A one-parent changeset with no changes is invalid, so
   there is nothing it could create (tasks 2, 5).
3. **A rebased merge keeps its other parents.** `IsAncestor(side, rebased)`
   stays true (task 2).
4. **`rebased-from` names the changeset passed in.** It replaces an earlier
   value, and `Land` always rebases the original (tasks 2, 5).
5. **`Land` appends only together with a winning swap**, so lost attempts leave
   no orphans (task 5).
6. **`ErrorBody` gains an optional `paths`**, and the protocol becomes `(1, 2)`
   (task 1).
7. **`gw commit` lands and then brings the working copy up to `landed`** by
   applying `Diff(changeset, landed)` (task 8).

## Design

**Where it lives.** It is a new engine module,
`graftwood-core/src/rebase/`, beside `query/`. Rebasing is a computation over
snapshots that ends in an append, so it is neither a pure query nor part of the
store.

**Plan, then apply.** Planning is pure and `&self`. Because changesets are
immutable, a plan computed against a fixed `onto` stays valid however many
other changesets are appended before it is applied. That makes the lock scope
easy: the server plans under the read lock and appends under the write lock.

```rust
pub enum RebasePlan {
    /// Append this request to create the rebased changeset.
    Create(CreateChangeset),
    /// Nothing to create: the content is already at this changeset.
    Unchanged(ObjectId),
}

impl Repository {
    pub fn plan_rebase(&self, changeset: ObjectId, onto: ObjectId) -> Result<RebasePlan>;
    pub fn plan_revert(&self, request: &RevertRequest) -> Result<RebasePlan>;
    pub fn rebase(&mut self, changeset: ObjectId, onto: ObjectId) -> Result<RebaseResponse>;
    pub fn revert(&mut self, request: &RevertRequest) -> Result<RebaseResponse>;
}

/// The retry loop, over a repository shared between threads.
pub fn land(repository: &RwLock<Repository>, request: &LandRequest) -> Result<LandResponse>;
```

**Planning a rebase** walks each change's path once in `base` and once in
`onto`, collecting the entries along the way. The kept, dropped, and conflict
rules compare the two final entries. The clash rule checks the `onto` entries
of the path's ancestor directories. That is O(changes × depth) tree reads,
which the read-counting `Snapshots` fakes from phase 2 can assert. The planner
is written over the crate-private `History` and `Snapshots` traits, like the
queries, so the same fakes work for it.

**Revert** builds the inverse with one `Stat` per change against
`base(changeset)`, then plans it with `changeset` as the base.

**Land** is written over a crate-private `Landing` trait with these steps:
- read the tip;
- check ancestry;
- plan;
- `commit_if_tip(tip, plan)`, which appends and swaps under one write lock, or
  reports that the ref moved.

`RwLock<Repository>` implements it, and a test double moves the ref between
steps to force lost races deterministically. A poisoned lock is recovered with
`PoisonError::into_inner`, as the server already does: every engine write
validates before it mutates.

**Errors.** There is one new engine variant,
`MergeConflict { paths: Vec<RepoPath> }`, with code `MergeConflict`. A
`Land` that runs out of attempts returns the existing `RefConflict`.
`max_attempts` outside 1..=100 returns the existing `LimitExceeded`. In the
server, `MergeConflict` answers `409` with `paths` in the `ErrorBody`. In
`gw`, a new client variant `Error::MergeConflict { url, paths }` is raised
when a body carries that code.

## Tasks, in order

Every task is test-first: the failing test, then the minimal code that passes
it. File paths are under `crates/`.

1. **Protocol payloads.** Files: `graftwood-proto/src/rebase/`, plus
   `failure/` and `version/`.
   - New types: `RebaseRequest { changeset, onto }`,
     `RevertRequest { changeset, onto, author, message }`,
     `RebaseResponse { id, created }`,
     `LandRequest { changeset, ref, max_attempts? }` (the Rust field is
     `ref_name`, renamed to `ref` on the wire), and
     `LandResponse { landed, ref_version, moved, attempts }`.
   - `ErrorBody` gains `paths: Vec<RepoPath>`, defaulted and skipped when
     empty. `PROTOCOL_VERSION` becomes `(1, 2)`.
   - Tests: each payload pins its JSON form. An `ErrorBody` with no paths
     serializes exactly as in phase 2, and a phase-2 body decodes.
2. **Rebase planning.** Files: `graftwood-core/src/rebase/{mod,types,plan,test}.rs`,
   the `MergeConflict` variant, and `rebase/README.md`. Implements
   `Repository::plan_rebase`. Tests:
   - each rule on a small history: kept, dropped, conflicting, and
     file-versus-directory both ways;
   - every conflict reported at once, in path order;
   - `onto == base` and nothing to apply;
   - a rebased merge's parents, and the metadata;
   - a seeded random model check against whole-snapshot maps (spec
     acceptance 1), printing the seed on failure;
   - tree reads counted at 10 and 10,000 changesets between `base` and
     `onto` (acceptance 2).
3. **Rebase.** Implements `Repository::rebase`, which plans and then appends.
   Tests:
   - the created changeset's snapshot equals the plan's model;
   - `created: false` cases append nothing (`log_len`);
   - `MergeConflict` appends nothing;
   - a public API test.
4. **Revert.** File: `rebase/revert.rs`. Implements `plan_revert` and `revert`.
   Tests:
   - `Revert(c, onto = c)` reproduces `base(c)` for random `c`
     (acceptance 3);
   - reverting the root changeset;
   - a revert that conflicts with a later edit;
   - a revert whose effect is already on `onto`;
   - the `reverts` metadata.
5. **Land.** File: `rebase/land.rs`, with the `Landing` trait and
   `graftwood_core::land`. Tests:
   - the fast path;
   - already landed (acceptance 7), and content already on the tip;
   - `NotFound` for a missing ref, and `LimitExceeded` for 0 and 101;
   - a test double that loses every race: `RefConflict` after exactly
     `max_attempts` attempts, nothing appended (acceptance 6);
   - a test double that loses twice and then wins: `attempts: 3`, and
     `rebased-from` names the original;
   - eight real threads landing disjoint files (acceptance 4);
   - two landing the same file (acceptance 5).
6. **Server routes.** File: `graftwood-server/src/api/`. Adds `POST /v1/rebase`,
   `/v1/revert`, and `/v1/land`. Rebase and revert plan under the read lock
   and append under the write lock; land calls `graftwood_core::land` on the
   shared lock. `MergeConflict` answers `409` with `paths`. Tests, over a real
   socket:
   - every route;
   - every new error's status and body;
   - concurrent lands from client threads.
7. **Client and commands.** Files: `graftwood/src/{client,commands,cli}/`.
   - Client methods: `rebase`, `revert`, `land`, and the
     `Error::MergeConflict` variant.
   - Commands: `gw rebase ID ONTO`, `gw land ID [--ref R]`, and
     `gw revert ID [--ref R] [-m MSG]`.
   - Tests: exact output, a conflict printed with its paths, and argument
     defaults.
8. **`gw commit` lands.** Files: `graftwood/src/commands/commit.rs` and
   `workcopy/`.
   - `commit` creates the changeset, lands it, and, when it was rebased,
     applies `Diff(changeset, landed)` within the sparse path, writing and
     deleting files, refreshing their recorded state, and moving the base to
     `landed`.
   - Tests:
     - two clones committing disjoint files both succeed, and the second's
       working copy matches the snapshot it landed (acceptance 9);
     - a sparse clone takes only changes under its path;
     - a conflicting commit prints the paths and changes neither the working
       copy nor its state file.
9. **Docs.** Update these, in the same commit:
   - `graftwood-core`'s crate docs, and the repository module docs ("Not here
     yet");
   - the server and `gw` READMEs and crate docs;
   - `ROADMAP.md` and the delivery phases in the architecture spec;
   - the spec's status, and this plan's checklist.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --all-targets --all-features
cargo test --all-features
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo llvm-cov --all-features --json --output-path coverage.json
.github/scripts/check-file-coverage.sh 90 coverage.json
```

Manual end to end, with two working copies racing:

```sh
cargo run -p graftwood-server &
cargo run -p graftwood -- import path/to/tree
cargo run -p graftwood -- clone /tmp/a && cargo run -p graftwood -- clone /tmp/b
echo a > /tmp/a/a.txt && cargo run -p graftwood -- commit -m a --dir /tmp/a
echo b > /tmp/b/b.txt && cargo run -p graftwood -- commit -m b --dir /tmp/b   # rebases
ls /tmp/b                                                                     # holds a.txt
cargo run -p graftwood -- log
```

## Risks and open questions

- **Directory replacements conflict coarsely.** Replacing a directory with a
  file conflicts with any change beneath it. That is correct, but it can
  surprise; the error names the directory's path.
- **No renames.** A rename is a `Delete` plus an `Upsert`, so a rename racing
  an edit of the old path conflicts on the old path. That is acceptable for
  file-level merge.
- **Orphans from `gw commit`.** A conflicting commit leaves its changeset in
  the log, unreferenced. The changeset is valid and fetchable, and
  "unreferenced changeset" is how work in progress is represented, so this is
  by design. `gw` prints its id so it can be landed after a fix.
- **One write lock per attempt.** The in-memory engine serializes appends
  anyway. Phase 4 replaces "append and swap under one lock" with an append
  followed by a durable compare-and-swap, and the spec already allows the
  orphans that ordering can leave.
- **Deterministic ids in tests.** Under a fixed clock, rebasing the same
  changeset onto the same tip twice produces the same id, which the log
  deduplicates. Tests that count appends must vary messages or the clock, as
  the phase 2 random tests already do.

## Checklist

- [x] Spec accepted; payloads, `ErrorBody.paths`, and `PROTOCOL_VERSION` `(1, 2)`
- [x] Rebase planning, agreeing with the model on random histories
- [x] `Rebase`
- [x] `Revert`
- [x] `Land`, with the retry loop and concurrency tests
- [x] Server routes and error mapping
- [x] Client methods and `gw rebase`, `land`, `revert`
- [x] `gw commit` lands and updates the working copy
- [x] Docs, roadmap, and phase notes updated
