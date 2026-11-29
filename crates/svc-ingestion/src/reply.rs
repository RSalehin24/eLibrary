//! Responses of the signed-in routes: the one error envelope and the private JSON body.

use axum::Json;
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use contracts_http::{CommonErrorCode, ErrorBody, ErrorEnvelope};
use serde::Serialize;
use uuid::Uuid;

const PEER_RETRY_SECONDS: u64 = 5;

/// Every way the signed-in routes fail; the single place that maps them to HTTP.
#[derive(Debug)]
pub(crate) enum Failure {
    NotFound,
    /// A request field that is not valid.
    Invalid(&'static str),
    /// A route reached without a stamped user.
    Unauthenticated,
    /// The call did not carry the gateway's service token.
    ServiceToken,
    /// Identity denied the scope for this user.
    Forbidden,
    /// Identity did not answer; nothing is allowed on error.
    PeerUnavailable,
    /// Another active request exists for the source; its id helps the operator.
    Conflict(Option<Uuid>),
    /// More items than a bulk action allows.
    LimitExceeded,
    /// The state machine forbids the action here; what it allows from this state.
    InvalidTransition(Vec<&'static str>),
    /// The `Idempotency-Key` was used for another source.
    IdempotencyConflict,
    /// The database that holds the queue did not answer.
    QueueUnavailable,
    Internal,
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database failure");
        Self::Internal
    }
}

const NO_REQUEST: &str = "There is no such request.";
const SIGN_IN: &str = "Sign in first.";
const NO_TOKEN: &str = "The service token is missing or not valid.";
const NOT_ALLOWED: &str = "This is not allowed for you.";
const RETRY: &str = "Try again shortly.";
const BROKEN: &str = "Something went wrong.";

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::PeerUnavailable => common(
                CommonErrorCode::PeerUnavailable,
                RETRY,
                Some(PEER_RETRY_SECONDS),
            ),
            Self::Conflict(existing) => conflict(existing),
            Self::LimitExceeded => common(
                CommonErrorCode::LimitExceeded,
                "Too many requests named in one action.",
                None,
            ),
            Self::InvalidTransition(allowed) => transition(&allowed),
            Self::IdempotencyConflict => common(
                CommonErrorCode::IdempotencyConflict,
                "This key was used for a different request.",
                None,
            ),
            Self::QueueUnavailable => common(
                CommonErrorCode::QueueUnavailable,
                RETRY,
                Some(PEER_RETRY_SECONDS),
            ),
            Self::NotFound => common(CommonErrorCode::NotFound, NO_REQUEST, None),
            Self::Invalid(field) => invalid(field),
            Self::Unauthenticated => common(CommonErrorCode::Unauthenticated, SIGN_IN, None),
            Self::ServiceToken => common(CommonErrorCode::ServiceTokenInvalid, NO_TOKEN, None),
            Self::Forbidden => common(CommonErrorCode::Forbidden, NOT_ALLOWED, None),
            Self::Internal => common(CommonErrorCode::InternalError, BROKEN, None),
        }
    }
}

fn transition(allowed: &[&str]) -> Response {
    let code = CommonErrorCode::InvalidTransition;
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.as_str().to_owned(),
            message: "This is not possible in the request's current state.".to_owned(),
            request_id: String::new(),
            details: Some(serde_json::json!({ "allowed": allowed })),
        },
    };
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    private_json(status, &body)
}

fn conflict(existing: Option<Uuid>) -> Response {
    let code = CommonErrorCode::Conflict;
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.as_str().to_owned(),
            message: "A request for this source is already active.".to_owned(),
            request_id: String::new(),
            details: existing.map(|id| serde_json::json!({ "request_id": id })),
        },
    };
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    private_json(status, &body)
}

fn invalid(field: &str) -> Response {
    let code = CommonErrorCode::ValidationFailed;
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.as_str().to_owned(),
            message: "The request has a field that is not valid.".to_owned(),
            request_id: String::new(),
            details: Some(serde_json::json!({ "fields": [field] })),
        },
    };
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    private_json(status, &body)
}

fn common(code: CommonErrorCode, message: &str, retry_after: Option<u64>) -> Response {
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

/// An operator's JSON body: never stored by any cache.
pub(crate) fn private_json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}
