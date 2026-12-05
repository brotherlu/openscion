//! How engine errors become HTTP responses.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use graftwood_core::{ErrorBody, ParseIdError};

/// A failed API call: an engine error, a malformed id in the URL, or a merge
/// base that does not exist.
///
/// | Error | Status |
/// | --- | --- |
/// | `NotFound`: an unknown changeset, ref, object, or path, or no common ancestor | `404` |
/// | `RefConflict`: a swap lost its race, or a `Land` ran out of attempts | `409` |
/// | `MergeConflict`: a rebase, revert, or land conflicts; the body lists the `paths` | `409` |
/// | `StorageError`: the store failed, or a repository that failed earlier is read-only | `500` |
/// | `CorruptStore`, and `CorruptObject` when reading a stored object | `500` |
/// | `CorruptObject` when an upload does not hash to its id | `400` |
/// | `LimitExceeded`: a page size of zero or above the maximum, or an object fetch past its bounds | `400` |
/// | `NotOnFirstParentLine`: `Log`'s `until` is not on `from`'s line | `400` |
/// | anything else the caller sent wrong | `400` |
#[derive(Debug)]
#[non_exhaustive]
pub enum ApiError {
    /// The engine rejected the call.
    Engine(graftwood_core::Error),
    /// An upload holds a blob that does not hash to the id it was sent
    /// under, which is the caller's mistake and not the store's.
    Upload(graftwood_core::Error),
    /// An id in the URL is not a valid object id.
    BadId(ParseIdError),
    /// The two changesets of a `MergeBase` share no ancestor. One repository
    /// cannot hold such a pair, since every changeset descends from its root,
    /// but the protocol defines the answer.
    NoCommonAncestor,
}

impl From<graftwood_core::Error> for ApiError {
    fn from(error: graftwood_core::Error) -> Self {
        Self::Engine(error)
    }
}

impl From<ParseIdError> for ApiError {
    fn from(error: ParseIdError) -> Self {
        Self::BadId(error)
    }
}

impl ApiError {
    /// The status code and body this error answers with.
    #[must_use]
    pub fn parts(&self) -> (StatusCode, ErrorBody) {
        match self {
            Self::Engine(error) => {
                let status = match error.code() {
                    "NotFound" => StatusCode::NOT_FOUND,
                    "RefConflict" | "MergeConflict" => StatusCode::CONFLICT,
                    // The caller did nothing wrong: the store failed, or the
                    // bytes it holds are damaged.
                    "StorageError" | "CorruptStore" | "CorruptObject" => {
                        StatusCode::INTERNAL_SERVER_ERROR
                    }
                    // Including `LimitExceeded` and `NotOnFirstParentLine`;
                    // `query_errors_have_deliberate_statuses` pins them.
                    _ => StatusCode::BAD_REQUEST,
                };
                let body = ErrorBody::new(error.code(), error.to_string());
                let body = match error {
                    graftwood_core::Error::MergeConflict { paths } => {
                        body.with_paths(paths.clone())
                    }
                    _ => body,
                };
                (status, body)
            }
            Self::Upload(error) => (
                StatusCode::BAD_REQUEST,
                ErrorBody::new(error.code(), error.to_string()),
            ),
            Self::BadId(error) => (
                StatusCode::BAD_REQUEST,
                ErrorBody::new("InvalidArgument", error.to_string()),
            ),
            Self::NoCommonAncestor => (
                StatusCode::NOT_FOUND,
                ErrorBody::new("NotFound", "the changesets share no ancestor"),
            ),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = self.parts();
        (status, Json(body)).into_response()
    }
}
