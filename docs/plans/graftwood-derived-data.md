# Plan: Derived data and queries

- **Status:** Done (phase 2, in-memory)
- **Specifications:**
  [`../specs/graftwood-data-model.md`](../specs/graftwood-data-model.md#derived-data),
  [`../specs/graftwood-api.md`](../specs/graftwood-api.md#history-and-ancestry),
  [`../specs/graftwood-architecture.md`](../specs/graftwood-architecture.md#delivery-phases)
- **Builds on:** [`graftwood-data-model.md`](graftwood-data-model.md)

## Goal

Answer history and snapshot questions on the server without a checkout, at a
cost that tracks the question and not the size of the repository: generation
numbers and first-parent skip lists computed on append, path history computed on
demand, and the queries they enable — `IsAncestor`, `MergeBase`, `Log` (with and
without a path), `Diff`, `Stat`, `ListTree`, and `ReadFile` — through the
engine, the HTTP API, and `gw`.

## Non-goals

Rebase, landing, and revert (phase 3); persistent stores (phase 4); line-level
blame; read access control; a path index for file search; benchmark scenarios
for the new queries. Derived values live in memory, next to the log, and are
rebuilt from it on start; persisting them is phase 4's job.

## Settle in the specs first

These are gaps the specs leave open. Each gets a short spec edit, in the
same commit as the task that needs it, before any code depends on the answer.
Recommendations are in bold.

1. **`MergeBase` with several best ancestors** (a criss-cross merge). The spec
   returns one id. **Return the common ancestor with the highest generation,
   breaking ties by the lowest LSN**, and note that it is a deterministic
   choice, not the only valid one.
2. **`Log` when `until` is not on `from`'s first-parent line.** **Fail with a
   new `NotOnFirstParentLine { until }` error** instead of silently walking to
   the root; an unbounded walk is the cost the API exists to prevent.
3. **Bounds on responses.** The API invariant says every response is bounded.
   `Log`, `ListTree`, and `Diff` get a `limit` (defaults 1,000 / 1,000 /
   10,000; hard maximums enforced with `LimitExceeded`) and an opaque `next`
   cursor. **`Diff` pages by path** (the next page starts after the last path),
   because its output is already in path order.
4. **`Diff` across unrelated snapshots.** **`Diff` compares any two
   changesets' root trees**; it does not require ancestry, and it skips every
   subtree whose id is equal on both sides.
5. **Protocol version.** New operations are an additive change: **bump
   `PROTOCOL_VERSION` to `(1, 1)`** in `graftwood-proto`.

## Design

**Where values live.** A `DerivedStore` in `graftwood-core` holds values keyed
by `(kind, version, changeset id)`, as the data-model spec describes. A kind
is a small type declaring its name, version, which parents it needs, and a pure
`derive` function. Eager kinds run inside `create_changeset`, before the append
is acknowledged and before the changeset becomes visible; the root tree stays
where it is and is not migrated.

**Generation** is `1 + max(parent generations)`, root is 1. It is O(parents) per
append.

**Skip list.** Entry `k` is the first-parent ancestor at distance `2^k`, so
`skip[0]` is the first parent and `skip[k] = skip[k-1]`'s own `skip[k-1]`. An
append reads O(log n) other entries and stores at most 64. Because generation
strictly decreases along a first-parent line, "is `a` on `d`'s first-parent
line?" is a binary lift: jump to the farthest skip ancestor whose generation is
still at least `a`'s, repeat, and compare. That is O(log n) and is the fast path
for `IsAncestor`, `Log` ranges, and the `until` check.

**Ancestry.** `IsAncestor(a, d)` returns early on `a == d` and on
`generation(a) > generation(d)`, tries the first-parent lift, and otherwise
searches all parents from `d` with a max-heap on generation, pruning anything
below `generation(a)`. `MergeBase(a, b)` paints down from both sides in
generation order (stopping once every frontier entry is already marked common),
so it never reads below the merge base.

**Path history** is lazy. For a changeset and a path, the value is the newest
changeset at or before it on the first-parent line that changed the path.
Computing it walks the first-parent line, checking each changeset's sorted
changes by binary search, so the cost is the distance to that change, never
the length of history. (Task 8 settled on a value per path rather than one map
per changeset: filling a whole map walks back as far as its least recently
changed path.) Results are memoized; the function is pure,
so a lost race only repeats work. The memo sits behind a `Mutex` inside
`Repository`, which keeps every query `&self` and lets the server hold only the
read lock.

**Snapshot reads** resolve a path through the root tree one level at a time:
`Stat` and `ReadFile` read at most one tree per path component, and `ListTree`
reads only the trees it lists, a page at a time.

**Diff** descends both root trees together, skips any entry whose id matches,
and emits `Upsert` and `Delete` changes in path order, restricted to the
requested prefixes. A file that becomes a directory (or the reverse) is a
`Delete` of the file plus `Upsert`s under it.

**Errors.** New variants stay in the one `Error` enum:
`LimitExceeded { limit }` and `NotOnFirstParentLine { until }`. Each gets a test
that produces it and a mapping to an HTTP status and `ErrorBody` code.

## Tasks, in order

Every task is test-first: the failing test, then the minimal code that passes
it. File paths are under `crates/`.

1. **Specs and protocol payloads** — `graftwood-proto/src/{history,snapshot,diff}/`
   and the spec edits above. `ChangesetSummary { id, lsn, generation, author,
   message, created_at }`, `LogRequest` / `LogPage`, `IsAncestorRequest` /
   `IsAncestorResponse`, `MergeBaseRequest` / `MergeBaseResponse`,
   `DiffRequest` / `DiffPage`, `StatRequest` / `StatEntry`, `ListTreeRequest` /
   `ListedEntry` / `TreePage`, and `ReadFileRequest` (its answer is raw bytes,
   not JSON). Cursors are plain ids and paths, so there is no cursor type. Each
   payload pins its JSON form. `PROTOCOL_VERSION` becomes `(1, 1)`.
2. **Derived framework and generation** — `graftwood-core/src/derived/{mod,types,generation}.rs`,
   `derived/README.md`. The `DerivedStore`, the kind trait, and the generation
   kind, run on append. Tests: the root has generation 1; a merge takes the
   maximum over all parents; recomputing from the log yields identical values;
   bumping a kind's version recomputes without touching changesets.
3. **First-parent skip list** — `derived/skip.rs`. Entries match a brute-force
   walk for histories of length 1 through 200; an append reads O(log n)
   entries, asserted by counting store reads at 10 and at 10,000 changesets.
   Add the first-parent lift as
   `Repository::is_first_parent_ancestor(ancestor, descendant)`. The skip
   list is the first kind that needs only its first parent, so it adds that
   declaration to the kind trait.
4. **Ancestry** — `graftwood-core/src/query/ancestry.rs`. `is_ancestor` and
   `merge_base`. Randomized histories from a seeded generator, with merges,
   compared against a brute-force walk over the whole log, 500 histories per
   run. The seed is fixed so the test is deterministic, and a failure prints
   it. No new dependency: the generator is a few lines in `test.rs`.
5. **Snapshot reads** — `query/snapshot.rs`. `stat`, `list_tree`, `read_file`.
   Tests: nested paths, missing paths, a file where a directory is expected,
   recursive listings capped per page and resumed through the cursor, and a
   count showing `stat` reads one tree per path component.
6. **Diff** — `query/diff.rs`. Tests: identical trees produce nothing; one
   change in a large tree reads only the trees on its path (counted); prefix
   filters; file-to-directory and directory-to-file; `Diff` applied to the
   `from` snapshot reproduces the `to` snapshot on randomized histories.
7. **Log, range form** — `query/log.rs`. Walks the first-parent line with the
   skip list for the `until` check, newest first, paged. Exposed as
   `Repository::log(from, until, limit)`; task 8 adds the path form beside
   it, and the server picks one by whether the request names a path. Tests: ordering,
   exclusive `until`, paging resumes exactly, `NotOnFirstParentLine`, and
   `LimitExceeded` above the maximum.
8. **Path history and Log with a path** — `derived/history.rs`. Lazy kind,
   memoized. Tests: `Log` with a path returns exactly the changesets that
   touched it, checked against a brute-force scan on randomized histories; the
   work for a path touched 10 changesets ago does not grow with 10,000
   unrelated changesets before that (counted); a second call is served from
   the memo.
9. **Server routes** — `graftwood-server/src/api/`. `GET /v1/log`,
   `GET /v1/ancestry/is-ancestor`, `GET /v1/ancestry/merge-base`,
   `POST /v1/diff`, and `GET /v1/changesets/{id}/{stat,tree,files}/{*path}`,
   all under the read lock, each tested over a real socket, with the new errors
   mapped to `ErrorBody`.
10. **Client and docs** — `graftwood/src/{client,commands}/`. `gw log
    [--path P] [--until ID]` and `gw diff FROM TO [--path P]`, with client
    methods for every new operation. Update `graftwood-core`'s crate docs and
    the repository module docs ("Not here yet"), `ROADMAP.md`, the delivery
    phases in the architecture spec, and this plan's checklist, in the same
    commit.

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

Manual end to end:

```sh
cargo run -p graftwood-server &
cargo run -p graftwood -- import path/to/tree
echo change >> path/to/tree/README.md
cargo run -p graftwood -- commit -m "edit" --dir path/to/tree
cargo run -p graftwood -- log --path README.md
cargo run -p graftwood -- diff <first-id> <second-id>
```

## Risks and open questions

- **Rarely changed paths.** Path history walks back to the previous change, so a
  file untouched for a million changesets costs a million steps the first time.
  The memo makes repeats free; a per-directory "last changed" index would remove
  the first-time cost. Revisit once benchmarks on a large synthetic history
  exist.
- **Memory.** Skip lists add up to 64 ids per changeset in memory. That is fine
  for phase 2's in-memory store and must be reconsidered with persistence.
- **Criss-cross merges.** One merge base is returned; callers that need every
  best ancestor (a future three-way merge) will need a different operation.
- **Pagination cursors.** Plain ids and paths now; if a cursor needs to carry
  more, it becomes an opaque token under the same field name.

## Checklist

- [x] Spec gaps settled; payloads and `PROTOCOL_VERSION` `(1, 1)` with wire-form tests
- [x] `DerivedStore`, kind trait, generation numbers
- [x] First-parent skip list and the first-parent lift
- [x] `IsAncestor` and `MergeBase`, agreeing with brute force on random histories
- [x] `Stat`, `ListTree`, `ReadFile`
- [x] `Diff`
- [x] `Log` by range
- [x] Path history and `Log` with a path
- [x] Server routes and error mapping
- [x] `gw log` and `gw diff`; docs, roadmap, and phase notes updated
