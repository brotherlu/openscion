//! Passing requests to the upstream.
//!
//! The daemon answers [`DaemonInfo`] and its own liveness itself, and relays
//! every other request to its one upstream, unchanged, and relays the answer
//! back unchanged, errors included. Relaying is bounded ([`Bound`]): a request
//! that finds the daemon at its limit, or the upstream unreachable, is answered
//! `Unavailable` with status 503, so a client retries the daemon and never goes
//! around it.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use graftwood::{Forwarded, ServerClient};
use graftwood_core::{DaemonInfo, ErrorBody};

use crate::bound::Bound;

/// The most a request body may hold: what the server accepts.
const MAX_BODY_BYTES: usize = 1 << 30;

/// What the daemon's handlers share.
#[derive(Debug)]
pub(crate) struct Proxy {
    upstream: ServerClient,
    instance: String,
    bound: Bound,
}

impl Proxy {
    /// A proxy to `upstream`, named `instance`, with the given bounds.
    pub(crate) fn new(
        upstream: ServerClient,
        instance: String,
        concurrency: usize,
        queue: usize,
    ) -> Self {
        Self {
            upstream,
            instance,
            bound: Bound::new(concurrency, queue),
        }
    }
}

/// The daemon's routes over `proxy`.
pub(crate) fn routes(proxy: Arc<Proxy>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/daemon", get(info))
        .fallback(relay)
        .with_state(proxy)
}

/// The daemon's own liveness, which does not depend on its upstream.
async fn healthz() -> &'static str {
    "ok"
}

async fn info(State(proxy): State<Arc<Proxy>>) -> Json<DaemonInfo> {
    Json(DaemonInfo::new(
        proxy.upstream.base(),
        proxy.instance.clone(),
    ))
}

/// Relays a request to the upstream and its answer back.
async fn relay(State(proxy): State<Arc<Proxy>>, request: Request) -> Response {
    let method = request.method().clone();
    if method != Method::GET && method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Some(permit) = proxy.bound.admit().await else {
        return unavailable("the daemon is at its limit of requests to the server");
    };
    let target = request
        .uri()
        .path_and_query()
        .map_or_else(|| request.uri().path().to_owned(), ToString::to_string);
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Ok(body) = to_bytes(request.into_body(), MAX_BODY_BYTES).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    let upstream = proxy.upstream.clone();
    let call = tokio::task::spawn_blocking(move || {
        if method == Method::GET {
            upstream.forward_get(&target)
        } else {
            upstream.forward_post(&target, content_type.as_deref(), &body)
        }
    })
    .await;
    drop(permit);
    match call {
        Ok(Ok(forwarded)) => answer(forwarded),
        Ok(Err(error)) => unavailable(&format!("the server cannot be reached: {error}")),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The upstream's answer, passed back as it came.
fn answer(forwarded: Forwarded) -> Response {
    let status = StatusCode::from_u16(forwarded.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = Response::new(Body::from(forwarded.body));
    *response.status_mut() = status;
    if let Some(content_type) = forwarded
        .content_type
        .and_then(|value| HeaderValue::from_str(&value).ok())
    {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    response
}

/// `503` with an `Unavailable` error body: retry the daemon with backoff.
fn unavailable(message: &str) -> Response {
    let mut response = (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(ErrorBody::new("Unavailable", message)),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

#[cfg(test)]
mod test;
