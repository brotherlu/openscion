//! The Graftwood API routes: objects, changesets, refs, history, snapshots,
//! and diffs over the engine.
//!
//! Each handler takes the shared [`Repository`], makes one engine call, and
//! translates the result to HTTP. Reads take the read lock, so queries run
//! side by side. JSON carries every payload except object and file bytes:
//! objects travel as a frame stream (`id ‖ u64 length ‖ bytes`, see
//! `graftwood_core::FrameWriter`) so a batch of thousands of files is one
//! request with no base64 overhead, and a file read answers with the file's
//! bytes alone. GET reads take their arguments in the query string, named as
//! the protocol request's fields; paths in the URL are percent-encoded.
//!
//! | Method | Path | Request | Response |
//! | --- | --- | --- | --- |
//! | `POST` | `/v1/blobs` | blob frames | `StoredObjects` |
//! | `POST` | `/v1/objects` | `FetchObjects` | object frames, in request order |
//! | `POST` | `/v1/changesets` | `CreateChangeset` | `ChangesetInfo` |
//! | `GET` | `/v1/changesets/{id}` | — | `ChangesetRecord` |
//! | `GET` | `/v1/refs/{name}` | — | `RefValue` |
//! | `POST` | `/v1/refs/{name}` | `UpdateRef` | `RefValue`, or `409` on conflict |
//! | `GET` | `/v1/log` | `LogRequest` in the query | `LogPage` |
//! | `GET` | `/v1/ancestry/is-ancestor` | `IsAncestorRequest` in the query | `IsAncestorResponse` |
//! | `GET` | `/v1/ancestry/merge-base` | `MergeBaseRequest` in the query | `MergeBaseResponse` |
//! | `POST` | `/v1/diff` | `DiffRequest` | `DiffPage` |
//! | `GET` | `/v1/changesets/{id}/stat/{*path}` | — | `StatEntry` |
//! | `GET` | `/v1/changesets/{id}/tree[/{*path}]` | `recursive`, `limit`, `after` in the query | `TreePage` |
//! | `GET` | `/v1/changesets/{id}/files/{*path}` | — | the file's bytes |
//! | `POST` | `/v1/rebase` | `RebaseRequest` | `RebaseResponse`, or `409` with the conflicting `paths` |
//! | `POST` | `/v1/revert` | `RevertRequest` | `RebaseResponse`, or `409` with the conflicting `paths` |
//! | `POST` | `/v1/land` | `LandRequest` | `LandResponse`, or `409` (`MergeConflict` or `RefConflict`) |
//!
//! Rebase and revert plan under the read lock, beside every other reader, and
//! take the write lock only to append the changeset the plan calls for. Land
//! runs the engine's retry loop on the shared lock, which takes the write lock
//! only for the append and the ref swap of each attempt.
//!
//! Failures answer with an `ErrorBody`; see [`ApiError`] for the status codes.

mod failure;

use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use graftwood_core::{
    ChangesetInfo, ChangesetRecord, CreateChangeset, DiffPage, DiffRequest, FetchObjects,
    FrameWriter, IsAncestorRequest, IsAncestorResponse, LandRequest, LandResponse, ListTreeRequest,
    LogPage, LogRequest, MergeBaseRequest, MergeBaseResponse, ObjectId, RebaseRequest,
    RebaseResponse, RefValue, RepoPath, Repository, RevertRequest, StatEntry, StoredObjects,
    TreePage, UpdateRef, decode_frames,
};
use serde::Deserialize;

pub use failure::ApiError;

/// The repository every request shares.
pub type SharedRepository = Arc<RwLock<Repository>>;

/// The largest request body the API accepts: a batch of blobs.
pub const MAX_BODY_BYTES: usize = 1 << 30;

/// The API routes, with the shared repository as their state.
pub(crate) fn routes() -> Router<SharedRepository> {
    Router::new()
        .route("/v1/blobs", post(put_blobs))
        .route("/v1/objects", post(fetch_objects))
        .route("/v1/changesets", post(create_changeset))
        .route("/v1/changesets/{id}", get(get_changeset))
        .route("/v1/refs/{*name}", get(get_ref).post(update_ref))
        .route("/v1/log", get(log))
        .route("/v1/ancestry/is-ancestor", get(is_ancestor))
        .route("/v1/ancestry/merge-base", get(merge_base))
        .route("/v1/diff", post(diff))
        .route("/v1/rebase", post(rebase))
        .route("/v1/revert", post(revert))
        .route("/v1/land", post(land))
        .route("/v1/changesets/{id}/stat/{*path}", get(stat))
        .route("/v1/changesets/{id}/tree", get(list_root))
        .route("/v1/changesets/{id}/tree/{*path}", get(list_tree))
        .route("/v1/changesets/{id}/files/{*path}", get(read_file))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

// A handler that panicked mid-write cannot leave the repository half-updated:
// every engine call validates before it mutates. So a poisoned lock still
// guards consistent data, and the server keeps serving rather than failing
// every later request.
fn read(repository: &SharedRepository) -> RwLockReadGuard<'_, Repository> {
    repository.read().unwrap_or_else(PoisonError::into_inner)
}

fn write(repository: &SharedRepository) -> RwLockWriteGuard<'_, Repository> {
    repository.write().unwrap_or_else(PoisonError::into_inner)
}

async fn put_blobs(
    State(repository): State<SharedRepository>,
    body: Bytes,
) -> Result<Json<StoredObjects>, ApiError> {
    let frames = decode_frames(&body)?;
    // One batch, so the store pays for durability once and nothing is stored
    // if any blob does not hash to its id.
    write(&repository)
        .put_blobs_verified(&frames)
        .map_err(|error| match error {
            graftwood_core::Error::CorruptObject { .. } => ApiError::Upload(error),
            other => other.into(),
        })?;
    Ok(Json(StoredObjects::new(
        frames.iter().map(|&(id, _)| id).collect(),
    )))
}

async fn fetch_objects(
    State(repository): State<SharedRepository>,
    Json(request): Json<FetchObjects>,
) -> Result<impl IntoResponse, ApiError> {
    let repository = read(&repository);
    let mut frames = FrameWriter::new();
    for id in request.ids {
        frames.push(id, &repository.object(id)?);
    }
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        frames.finish(),
    ))
}

async fn create_changeset(
    State(repository): State<SharedRepository>,
    Json(request): Json<CreateChangeset>,
) -> Result<Json<ChangesetInfo>, ApiError> {
    Ok(Json(write(&repository).create_changeset(request)?))
}

async fn get_changeset(
    State(repository): State<SharedRepository>,
    Path(id): Path<String>,
) -> Result<Json<ChangesetRecord>, ApiError> {
    let id: ObjectId = id.parse()?;
    Ok(Json(read(&repository).changeset(id)?))
}

async fn get_ref(
    State(repository): State<SharedRepository>,
    Path(name): Path<String>,
) -> Result<Json<RefValue>, ApiError> {
    Ok(Json(read(&repository).get_ref(&name)?))
}

async fn update_ref(
    State(repository): State<SharedRepository>,
    Path(name): Path<String>,
    Json(update): Json<UpdateRef>,
) -> Result<Json<RefValue>, ApiError> {
    Ok(Json(write(&repository).update_ref(&name, update)?))
}

async fn log(
    State(repository): State<SharedRepository>,
    Query(request): Query<LogRequest>,
) -> Result<Json<LogPage>, ApiError> {
    let repository = read(&repository);
    let page = match &request.path {
        None => repository.log(request.from, request.until, request.limit)?,
        Some(path) => repository.log_path(request.from, request.until, path, request.limit)?,
    };
    Ok(Json(page))
}

async fn is_ancestor(
    State(repository): State<SharedRepository>,
    Query(request): Query<IsAncestorRequest>,
) -> Result<Json<IsAncestorResponse>, ApiError> {
    let answer = read(&repository).is_ancestor(request.ancestor, request.descendant)?;
    Ok(Json(IsAncestorResponse::new(answer)))
}

async fn merge_base(
    State(repository): State<SharedRepository>,
    Query(request): Query<MergeBaseRequest>,
) -> Result<Json<MergeBaseResponse>, ApiError> {
    let base = read(&repository).merge_base(request.a, request.b)?;
    let base = base.ok_or(ApiError::NoCommonAncestor)?;
    Ok(Json(MergeBaseResponse::new(base)))
}

async fn diff(
    State(repository): State<SharedRepository>,
    Json(request): Json<DiffRequest>,
) -> Result<Json<DiffPage>, ApiError> {
    Ok(Json(read(&repository).diff(&request)?))
}

async fn rebase(
    State(repository): State<SharedRepository>,
    Json(request): Json<RebaseRequest>,
) -> Result<Json<RebaseResponse>, ApiError> {
    // Plan under the read lock. A plan stays valid however much is appended
    // before it is applied, so the write lock is held only to append.
    let plan = read(&repository).plan_rebase(request.changeset, request.onto)?;
    Ok(Json(write(&repository).apply_plan(plan)?))
}

async fn revert(
    State(repository): State<SharedRepository>,
    Json(request): Json<RevertRequest>,
) -> Result<Json<RebaseResponse>, ApiError> {
    let plan = read(&repository).plan_revert(&request)?;
    Ok(Json(write(&repository).apply_plan(plan)?))
}

async fn land(
    State(repository): State<SharedRepository>,
    Json(request): Json<LandRequest>,
) -> Result<Json<LandResponse>, ApiError> {
    Ok(Json(graftwood_core::land(&repository, &request)?))
}

async fn stat(
    State(repository): State<SharedRepository>,
    Path((id, path)): Path<(String, String)>,
) -> Result<Json<StatEntry>, ApiError> {
    let (id, path) = located(&id, path)?;
    Ok(Json(read(&repository).stat(id, &path)?))
}

async fn read_file(
    State(repository): State<SharedRepository>,
    Path((id, path)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let (id, path) = located(&id, path)?;
    let bytes = read(&repository).read_file(id, &path)?;
    Ok((
        [(header::CONTENT_TYPE, "application/octet-stream")],
        bytes.to_vec(),
    ))
}

/// The query string of a tree listing; the changeset and the directory come
/// from the URL path.
#[derive(Debug, Deserialize)]
struct TreeQuery {
    #[serde(default)]
    recursive: bool,
    limit: Option<u32>,
    after: Option<RepoPath>,
}

async fn list_root(
    State(repository): State<SharedRepository>,
    Path(id): Path<String>,
    Query(query): Query<TreeQuery>,
) -> Result<Json<TreePage>, ApiError> {
    list(&repository, id.parse()?, None, query)
}

async fn list_tree(
    State(repository): State<SharedRepository>,
    Path((id, path)): Path<(String, String)>,
    Query(query): Query<TreeQuery>,
) -> Result<Json<TreePage>, ApiError> {
    let (id, path) = located(&id, path)?;
    list(&repository, id, Some(path), query)
}

fn list(
    repository: &SharedRepository,
    changeset: ObjectId,
    path: Option<RepoPath>,
    query: TreeQuery,
) -> Result<Json<TreePage>, ApiError> {
    let mut request = ListTreeRequest::new(changeset);
    request.path = path;
    request.recursive = query.recursive;
    request.limit = query.limit;
    request.after = query.after;
    Ok(Json(read(repository).list_tree(&request)?))
}

/// Parses a changeset id and a path taken from the URL.
fn located(id: &str, path: String) -> Result<(ObjectId, RepoPath), ApiError> {
    let path = RepoPath::new(path).map_err(graftwood_core::Error::from)?;
    Ok((id.parse()?, path))
}

#[cfg(test)]
mod test;
