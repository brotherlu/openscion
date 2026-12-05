//! Unit tests for how the proxy shapes its answers.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use axum::body::to_bytes;
use axum::http::{StatusCode, header};
use graftwood::Forwarded;
use graftwood_core::ErrorBody;

use super::fetch::failed;
use super::{answer, unavailable};
use crate::objects::Failure;
use graftwood_core::{ObjectId, ObjectKind, object_id};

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

async fn body_of(response: axum::response::Response) -> ErrorBody {
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn each_way_an_object_can_fail_has_its_own_answer() {
    let id: ObjectId = object_id(ObjectKind::Blob, b"x");

    let refusal = Forwarded {
        status: 404,
        content_type: Some("application/json".to_owned()),
        body: b"{\"code\":\"NotFound\",\"message\":\"no\"}".to_vec(),
    };
    let upstream = failed(&Failure::Upstream(refusal));
    assert_eq!(
        upstream.status(),
        StatusCode::NOT_FOUND,
        "the server's own answer"
    );

    for failure in [
        Failure::Unreachable("down".to_owned()),
        Failure::Busy,
        Failure::Abandoned,
    ] {
        let response = failed(&failure);
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{failure:?}"
        );
        assert_eq!(body_of(response).await.code, "Unavailable");
    }

    let forged = failed(&Failure::Forged(id));
    assert_eq!(forged.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(body_of(forged).await.code, "CorruptObject");

    let missing = failed(&Failure::Missing(id));
    assert_eq!(missing.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(body_of(missing).await.code, "NotFound");
}
