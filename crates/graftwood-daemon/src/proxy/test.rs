//! Unit tests for how the proxy shapes its answers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::body::to_bytes;
use axum::http::{StatusCode, header};
use graftwood::Forwarded;
use graftwood_core::ErrorBody;

use super::{answer, unavailable};

#[tokio::test]
async fn an_upstream_answer_keeps_its_status_content_type_and_body() {
    let response = answer(Forwarded {
        status: 409,
        content_type: Some("application/json".to_owned()),
        body: b"{\"code\":\"RefConflict\"}".to_vec(),
    });
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/json"
    );
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&body[..], b"{\"code\":\"RefConflict\"}");
}

#[tokio::test]
async fn an_answer_without_a_content_type_has_none() {
    let response = answer(Forwarded {
        status: 200,
        content_type: None,
        body: b"ok".to_vec(),
    });
    assert!(response.headers().get(header::CONTENT_TYPE).is_none());
}

#[tokio::test]
async fn an_impossible_upstream_status_is_a_bad_gateway() {
    let response = answer(Forwarded {
        status: 99,
        content_type: None,
        body: Vec::new(),
    });
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn unavailable_is_a_503_with_a_typed_body_and_a_retry_hint() {
    let response = unavailable("busy");
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers().get(header::RETRY_AFTER).unwrap(), "1");
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body: ErrorBody = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        (body.code.as_str(), body.message.as_str()),
        ("Unavailable", "busy")
    );
}
