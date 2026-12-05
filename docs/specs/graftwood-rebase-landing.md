# Graftwood rebase and landing

- **Status:** Implemented (phase 3, in memory)
- **Owner:** Maintainers
- **Parent spec:** [`graftwood-api.md`](graftwood-api.md#rebase-revert-and-landing)
- **Data model:** [`graftwood-data-model.md`](graftwood-data-model.md#changesets)
- **Phase:** 3 of the [delivery phases](graftwood-architecture.md#delivery-phases)

This spec defines `Rebase`, `Revert`, and `Land` exactly enough to implement and
test them: what conflicts, what an operation creates, what it returns, and how
landing behaves under contention. The API spec lists the operations and their
place among the others; this spec is the source of truth for their behavior.

## Problem

Phase 1 moves a ref only by compare-and-swap. When two writers start from the
same tip, the second swap fails with `RefConflict`, and `gw commit` can only
report it. At agent scale that is the common case, not the exception: many
writers land small, mostly disjoint changes onto one trunk, and a lost race
must be absorbed by the server — rebase onto the new tip and try again —
without a global lock, a merge queue, or a round trip to the writer.

## Goals

- **`Rebase`** replays a changeset onto another, on the server, at a cost that
  tracks the changeset's size, not the distance between its parent and the
  target.
- **`Revert`** undoes a changeset on top of any later snapshot.
- **`Land`** moves a ref to include a changeset, rebasing on lost races, with no
  lock that spans more than one ref or blocks other writers.
- **Conflicts are file-level, complete, and atomic.** Every conflicting path is
  reported at once, and a conflict creates nothing.
- **`gw commit` lands**, so a commit that loses a race succeeds when it does not
  conflict.

## Non-goals

- **Line-level three-way merge.** Two changes to one file conflict, however far
  apart the lines (see [Open questions](#open-questions)).
- **Access control.** `PermissionDenied` stays specified in the API spec and
  unimplemented until there is authentication.
- **Persistence.** Phase 4. This phase runs over the in-memory engine.
- **Updating a working copy without committing** (`gw update`), and resolving
  conflicts in a working copy. Phase 5 owns the client workflow.
- **Idempotent retries of `Land` across a lost response.** See
  [Open questions](#open-questions).

## Proposed behavior

### Terms

- `base(c)` is `c`'s first parent, or the empty snapshot for the root changeset.
- `entry(s, p)` is what snapshot `s` holds at path `p`: a file of some kind and
  blob, a directory (a tree id), or nothing. A path that runs through a file
  (`a/b` when `a` is a file) holds nothing.
- A change **applies cleanly** to a snapshot when adding it obeys the
  data-model validity rules: a `Delete` names an existing file, an `Upsert` is
  not a no-op, and the result is a well-formed tree.

### Rebase

| Request | Response |
| --- | --- |
| `changeset`, `onto` | `{ id, created: bool }` or `MergeConflict { paths }` |

Let `c = changeset`, `b = base(c)`, and `o = onto`. For each change of `c`, at
path `p`, in path order:

1. If `entry(o, p) == entry(b, p)`, the change is **kept**.
2. Otherwise, if `entry(o, p)` already equals what the change would leave at
   `p` — the same kind and blob for an `Upsert`, nothing for a `Delete` — the
   change is **dropped**: `o` already has it.
3. Otherwise `p` **conflicts**.

Then the kept changes, taken together, must apply cleanly to `o`; every path
whose change does not (an `Upsert` of `a/b` where `o` added a file `a`) also
conflicts. The comparison at `p` covers directories too: a change that replaces
directory `a` with a file conflicts when `o` changed anything under `a`,
because `entry` at `a` is then a different tree.

- **Any conflict** fails the rebase with `MergeConflict`, listing every
  conflicting path in path order, and creates nothing.
- **Nothing kept** (every change dropped, or `c` had none) creates nothing and
  returns `{ id: o, created: false }`: the content is already on `o`. A
  changeset with one parent and no changes is invalid, so there is nothing to
  create.
- **`o == b`** returns `{ id: c, created: false }`: `c` already sits on `o`.
  This is decided first, so it wins over "nothing kept": a merge with no
  changes of its own, already on `o`, returns itself and keeps its ancestry.
- **Otherwise** it creates one changeset and returns `{ id, created: true }`:
  - `parents`: `o`, then `c`'s other parents in order, minus any equal to `o`.
    A rebased merge keeps the ancestry it recorded, so `IsAncestor(side, id)`
    stays true;
  - `changes`: the kept changes;
  - `author`, `message`: `c`'s;
  - `metadata`: `c`'s, with `rebased-from` set to `c`'s id (replacing any
    earlier value: it names the changeset this one was replayed from).

**Cost.** Two `Stat`s per change and the validity check of the result:
O(changes × path depth). It never reads history between `b` and `o`.

### Revert

| Request | Response |
| --- | --- |
| `changeset`, `onto`, `author`, `message` | `{ id, created: bool }` or `MergeConflict { paths }` |

The **inverse** of `c` undoes each change relative to `base(c)`: an `Upsert`
at `p` becomes `entry(base(c), p)` restored, or a `Delete` when `base(c)` held
nothing there; a `Delete` at `p` restores `entry(base(c), p)`. Revert is a
rebase of the inverse, with `c` itself as the base, onto `onto`, by the rules
above. The created changeset takes the request's `author` and `message`, and
`metadata` holds only `reverts: <c>`. Reverting the root changeset deletes
every file it added. An inverse with nothing left to apply returns
`{ id: onto, created: false }`.

### Land

| Request | Response |
| --- | --- |
| `changeset`, `ref`, `max_attempts?` | `{ landed, ref_version, moved: bool, attempts }` |

```text
for attempt in 1..=max_attempts:
    tip = ResolveRef(ref)                                  # NotFound if absent
    if IsAncestor(changeset, tip):
        return { landed: changeset, moved: false }         # already landed
    plan = Rebase(changeset, onto = tip), computed without creating
    if plan has nothing to apply:
        return { landed: tip, moved: false }               # content already there
    atomically, if ref still points at tip:
        append plan's changeset (or use changeset when tip == base(changeset))
        swap ref from tip to it
        return { landed, moved: true, attempts: attempt }
return RefConflict { name: ref, current }                  # contention outlasted the budget
```

- **`max_attempts`** defaults to 10, at most 100. Zero or more than 100 fails
  with `LimitExceeded`.
- **A `MergeConflict`** from the rebase ends the loop at once and is returned.
  The caller — typically an agent — resolves it and lands again.
- **A lost race** (the ref moved after `tip` was read) retries from the new tip,
  rebasing the **original** `changeset` again, so `rebased-from` always names
  it.
- **No orphans in phase 3.** The append happens only together with a winning
  swap, so a lost attempt leaves nothing in the log. A distributed
  implementation may append before it swaps and leave unreferenced rebased
  changesets behind; they are valid changesets, never wrong.
- **Never backwards.** `landed` always has the old tip as an ancestor, or is the
  old tip.
- **Fast path.** When `tip == base(changeset)` the changeset itself lands, with
  no rebase.

**Lock scope.** `Rebase` and `Revert` plan under the repository's read lock,
beside every other reader, and take the write lock only to append: a plan stays
valid however much is appended before it is applied. The server's `Land` is
different: it runs whole under the write lock, as one write in the server's
group commit (see [the persistence spec](graftwood-persistence.md#group-commit)),
reading the tip, planning, appending, and swapping there. Planning under the
write lock holds readers back for the planning time, but a landing then always
sees the tip the landings ahead of it left, so on one server it never loses a
race and the retry loop does not run. The engine's `land` over a shared
`RwLock<Repository>` still plans under the read lock and retries, for callers
that drive it without a combiner.

### Wire form

| Method | Path | Request | Response |
| --- | --- | --- | --- |
| `POST` | `/v1/rebase` | `RebaseRequest` | `RebaseResponse` |
| `POST` | `/v1/revert` | `RevertRequest` | `RebaseResponse` |
| `POST` | `/v1/land` | `LandRequest` | `LandResponse` |

- `MergeConflict` answers `409` with code `MergeConflict`. `ErrorBody` gains an
  optional `paths: [RepoPath]`, present only for `MergeConflict` and omitted
  from the JSON otherwise, so phase-2 clients still decode every body.
- A `Land` that exhausts its attempts answers `409 RefConflict`, as a lost
  `UpdateRef` does.
- The new payloads are additive: `PROTOCOL_VERSION` becomes `(1, 2)`.

### Client

- **`gw commit`** creates the changeset on its working copy's base, then lands
  it on the working copy's ref. If the changeset was rebased, `gw` applies
  `Diff(changeset, landed)` — exactly the changes other writers made — to the
  working copy, within its sparse path, and records `landed` as the new base.
  On `MergeConflict` it prints the paths and leaves the working copy and the
  ref untouched; the created changeset stays in the log, unreferenced.
- **`gw land ID [--ref R]`** lands an existing changeset.
- **`gw revert ID [--ref R] [-m MSG]`** reverts `ID` onto the ref's tip and
  lands the result. The default message is `Revert "<subject>"`.
- **`gw rebase ID ONTO`** prints the rebased id. `ID` and `ONTO` take an id or a
  ref name, as `gw log` and `gw diff` do.

## Invariants

- `Rebase` and `Revert` create exactly one changeset or none.
- A `MergeConflict` creates nothing and moves nothing.
- `Land` moves at most one ref, at most once, and only forward: after a moving
  `Land`, the old tip is an ancestor of the new one.
- In phase 3, `Land` appends a changeset only together with the swap that
  makes it reachable.
- The rebased snapshot equals `onto`'s snapshot with the kept changes applied.
  The rebase reads nothing between `base` and `onto`.
- A `Revert` that creates a changeset restores every path `c` touched to its
  entry in `base(c)`; a path `onto` changed since `c` conflicts instead.
- No operation holds a lock while it plans a rebase.

## Acceptance criteria

Against the in-memory engine and over the HTTP API:

1. **Rebase model check.** On seeded random histories, every `Rebase` agrees
   with a brute-force model built on whole-snapshot maps: the same conflicting
   paths, or the same resulting snapshot.
2. **Cost.** Rebasing a one-file changeset onto a tip 10,000 changesets later
   reads the same number of trees as onto a tip 10 changesets later (counted).
3. **Revert round trip.** `Revert(c, onto = c)` yields `base(c)`'s snapshot,
   for random `c`.
4. **Disjoint lands.** N threads each land a changeset touching its own file,
   all from the same tip: every `Land` succeeds, the final tip's snapshot holds
   all N files, and the log grew by exactly N−1 during the lands: the first
   changeset sits on the tip and lands itself, and each of the others lands
   one rebased copy, so no attempt leaves an orphan.
5. **Same-file lands.** Two lands of different content at one path from the
   same tip: exactly one succeeds and the other fails with `MergeConflict`.
6. **Retry budget.** A `Land` that loses every race (forced by a test double)
   fails with `RefConflict` after exactly `max_attempts` attempts and appends
   nothing.
7. **Already landed.** Landing a changeset that is already an ancestor of the
   tip moves nothing and reports `moved: false`.
8. **Every new error** has a test that produces it, each payload pins its JSON
   form, and `ErrorBody` without `paths` keeps its phase-2 JSON exactly.
9. **Commit under contention.** Two working copies cloned from one tip commit
   disjoint files; both commits succeed. The second one lands rebased, and its
   working copy ends with the first's file and matches the snapshot it landed;
   a fresh clone holds both files. (The first working copy cannot see the
   second's file until it updates, which is phase 5.)

## Open questions

- **Line-level merge.** A three-way content merge for text files would turn
  many conflicts into clean rebases, at a cost that grows with file size. Worth
  measuring once agents' conflict rates are known.
- **Idempotent `Land`.** If a `Land` response is lost, a retry lands a second,
  rebased copy (whose changes are then dropped as already present, so it
  returns `moved: false` with `landed` at the tip — safe, but it loses the
  `landed` id the first call produced). An idempotency key, or finding an
  earlier `rebased-from: <id>` on the line, would return the original answer.
- **Fairness.** Under heavy contention one writer could keep losing. A bounded
  attempt budget surfaces it as `RefConflict`; whether the server should queue
  writers per ref is a question for the network-tier phase.
