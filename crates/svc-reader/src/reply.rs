//! Responses of the signed-in routes: the one error envelope and the private JSON body.

use axum::Json;
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use contracts_http::{CommonErrorCode, ErrorBody, ErrorEnvelope};
use serde::Serialize;

const PEER_RETRY_SECONDS: u64 = 5;

/// Every way the signed-in routes fail; the single place that maps them to HTTP.
#[derive(Debug)]
pub(crate) enum Failure {
    NotFound,
    /// A route reached without a stamped user.
    Unauthenticated,
    /// The call did not carry the gateway's service token.
    ServiceToken,
    /// Identity denied the scope for this user and book.
    Forbidden,
    /// Identity did not answer; nothing is allowed on error.
    PeerUnavailable,
    Internal,
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database failure");
        Self::Internal
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, message) = match self {
            Self::NotFound => (CommonErrorCode::NotFound, "There is no such book."),
            Self::Unauthenticated => (CommonErrorCode::Unauthenticated, "Sign in first."),
            Self::ServiceToken => (
                CommonErrorCode::ServiceTokenInvalid,
                "The service token is missing or not valid.",
            ),
            Self::Forbidden => (CommonErrorCode::Forbidden, "This is not allowed for you."),
            Self::PeerUnavailable => (CommonErrorCode::PeerUnavailable, "Try again shortly."),
            Self::Internal => (CommonErrorCode::InternalError, "Something went wrong."),
        };
        let wait = matches!(self, Self::PeerUnavailable).then_some(PEER_RETRY_SECONDS);
        envelope(code, message, wait)
    }
}

fn envelope(code: CommonErrorCode, message: &str, retry_after: Option<u64>) -> Response {
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.as_str().to_owned(),
            message: message.to_owned(),
            // why: the gateway does not pass a request id yet.
            request_id: String::new(),
            details: None,
        },
    };
    let mut response = private_json(status, &body);
    if let Some(seconds) = retry_after {
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// A signed-in user's JSON body: never stored by any cache.
pub(crate) fn private_json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}
