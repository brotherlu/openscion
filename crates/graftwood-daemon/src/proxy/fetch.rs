//! The two routes that touch the node store: fetching objects and uploading
//! blobs.
//!
//! **`POST /v1/objects`** answers what the store holds and fetches the rest
//! from the upstream in one request, checking every object against its id
//! before it is stored or returned. Objects another request is already
//! fetching are waited for, not fetched twice (`objects/mod.rs`). A request the
//! store can answer whole never reaches the upstream.
//!
//! **`POST /v1/blobs`** goes to the upstream first, unchanged, and the blobs
//! are stored here only after the upstream has acknowledged them. The store
//! never holds an object that was not received from the upstream or delivered
//! to it.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use graftwood::Forwarded;
use graftwood_core::{ErrorBody, FetchObjects, FrameWriter, ObjectId};

use super::{Proxy, answer, pass_on, unavailable};
use crate::objects::{Failure, Outcome, wait_for};

/// `POST /v1/objects`.
pub(super) async fn objects(
    State(proxy): State<Arc<Proxy>>,
    Json(request): Json<FetchObjects>,
) -> Response {
    let ids = request.ids;
    let node = Arc::clone(&proxy.objects);
    let wanted = ids.clone();
    let Ok(mut plan) = tokio::task::spawn_blocking(move || node.lookup(&wanted)).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let mut got: std::collections::HashMap<ObjectId, Outcome> = plan
        .found
        .iter()
        .map(|(id, bytes)| (*id, Ok(Arc::clone(bytes))))
        .collect();

    if let Some(lead) = plan.lead.take() {
        let fetched = fetch_upstream(&proxy, &lead.ids()).await;
        let Ok(led) = tokio::task::spawn_blocking(move || lead.fill(fetched)).await else {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        };
        got.extend(led);
    }
    // Only now, with this request's own fetch done, wait for other requests'.
    let follow = std::mem::take(&mut plan.follow);
    let Ok(followed) = tokio::task::spawn_blocking(move || wait_for(&follow)).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    got.extend(followed);

    let mut frames = FrameWriter::new();
    for id in &ids {
        match got.get(id) {
            Some(Ok(bytes)) => frames.push(*id, bytes),
            Some(Err(failure)) => return failed(failure),
            None => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        }
    }
    (
        [(header::CONTENT_TYPE, "application/octet-stream")],
        frames.finish(),
    )
        .into_response()
}

/// One request to the upstream for `ids`, within the bound.
async fn fetch_upstream(proxy: &Proxy, ids: &[ObjectId]) -> Result<Forwarded, Failure> {
    let Some(permit) = proxy.bound.admit().await else {
        return Err(Failure::Busy);
    };
    let body = serde_json::to_vec(&FetchObjects::new(ids.to_vec())).unwrap_or_default();
    let upstream = proxy.upstream.clone();
    let call = tokio::task::spawn_blocking(move || {
        upstream.forward_post("/v1/objects", Some("application/json"), &body)
    })
    .await;
    drop(permit);
    match call {
        Ok(Ok(forwarded)) => Ok(forwarded),
        Ok(Err(error)) => Err(Failure::Unreachable(error.to_string())),
        Err(error) => Err(Failure::Unreachable(error.to_string())),
    }
}

/// The response for an object that could not be had.
pub(super) fn failed(failure: &Failure) -> Response {
    match failure {
        Failure::Upstream(forwarded) => answer(forwarded.clone()),
        Failure::Unreachable(message) => {
            unavailable(&format!("the server cannot be reached: {message}"))
        }
        Failure::Busy | Failure::Abandoned => {
            unavailable("the daemon is at its limit of requests to the server")
        }
        Failure::Forged(id) => (
            StatusCode::BAD_GATEWAY,
            Json(ErrorBody::new(
                "CorruptObject",
                format!("the server sent bytes that do not hash to {id}"),
            )),
        )
            .into_response(),
        Failure::Missing(id) => (
            StatusCode::BAD_GATEWAY,
            Json(ErrorBody::new(
                "NotFound",
                format!("the server's answer did not include {id}"),
            )),
        )
            .into_response(),
    }
}

/// `POST /v1/blobs`.
pub(super) async fn blobs(State(proxy): State<Arc<Proxy>>, request: Request) -> Response {
    match pass_on(&proxy, request).await {
        Ok((forwarded, body)) => {
            if forwarded.status == 200 {
                let node = Arc::clone(&proxy.objects);
                // A failed join only means the copy was not kept.
                let _ = tokio::task::spawn_blocking(move || node.remember_blobs(&body)).await;
            }
            answer(forwarded)
        }
        Err(response) => *response,
    }
}
