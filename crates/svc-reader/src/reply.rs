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
    /// A request field that is not valid.
    Invalid(&'static str),
    /// A route reached without a stamped user.
    Unauthenticated,
    /// The call did not carry the gateway's service token.
    ServiceToken,
    /// Identity denied the scope for this user and book.
    Forbidden,
    /// Identity did not answer; nothing is allowed on error.
    PeerUnavailable,
    /// A refusal from the error catalog's "Reader" table.
    Reader(ReaderCode),
    /// The per-user open limit is reached; seconds until it frees.
    RateLimited(u64),
    /// A per-book limit of the user's own data is reached.
    LimitExceeded,
    /// `If-Match` names a revision that is not the stored one.
    StaleRevision,
    Internal,
}

/// The reader-specific codes (error catalog, "Reader").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReaderCode {
    TicketInvalid,
    TicketExpired,
    ReadOnceConsumed,
    CopyUnavailable,
}

impl ReaderCode {
    fn parts(self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::TicketInvalid => (
                StatusCode::FORBIDDEN,
                "ticket_invalid",
                "The reading ticket is not valid; open the book again.",
            ),
            Self::TicketExpired => (
                StatusCode::GONE,
                "ticket_expired",
                "The reading ticket has expired; open the book again.",
            ),
            Self::ReadOnceConsumed => (
                StatusCode::FORBIDDEN,
                "read_once_consumed",
                "The single reading of this book was already used.",
            ),
            Self::CopyUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "copy_unavailable",
                "The book is not ready to read yet.",
            ),
        }
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database failure");
        Self::Internal
    }
}

const NO_BOOK: &str = "There is no such book.";
const SIGN_IN: &str = "Sign in first.";
const NO_TOKEN: &str = "The service token is missing or not valid.";
const NOT_ALLOWED: &str = "This is not allowed for you.";
const RETRY: &str = "Try again shortly.";
const STALE: &str = "This was changed elsewhere; reload it.";
const LIMIT: &str = "You have as many of these as allowed.";
const BROKEN: &str = "Something went wrong.";

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let retry = Some(PEER_RETRY_SECONDS);
        match self {
            Self::Reader(code) => reader(code),
            Self::RateLimited(wait) => rate_limited(wait),
            Self::LimitExceeded => common(CommonErrorCode::LimitExceeded, LIMIT, None),
            Self::StaleRevision => common(CommonErrorCode::StaleRevision, STALE, None),
            Self::PeerUnavailable => common(CommonErrorCode::PeerUnavailable, RETRY, retry),
            Self::NotFound => common(CommonErrorCode::NotFound, NO_BOOK, None),
            Self::Invalid(field) => invalid(field),
            Self::Unauthenticated => common(CommonErrorCode::Unauthenticated, SIGN_IN, None),
            Self::ServiceToken => common(CommonErrorCode::ServiceTokenInvalid, NO_TOKEN, None),
            Self::Forbidden => common(CommonErrorCode::Forbidden, NOT_ALLOWED, None),
            Self::Internal => common(CommonErrorCode::InternalError, BROKEN, None),
        }
    }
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

fn reader(code: ReaderCode) -> Response {
    let (status, name, message) = code.parts();
    let wait = (code == ReaderCode::CopyUnavailable).then_some(PEER_RETRY_SECONDS);
    coded(status, (name, message), wait)
}

fn rate_limited(wait: u64) -> Response {
    let body = ("rate_limited", "Too many requests; wait.");
    coded(StatusCode::TOO_MANY_REQUESTS, body, Some(wait))
}

fn common(code: CommonErrorCode, message: &str, retry_after: Option<u64>) -> Response {
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    coded(status, (code.as_str(), message), retry_after)
}

fn coded(status: StatusCode, (code, message): (&str, &str), retry_after: Option<u64>) -> Response {
    let body = ErrorEnvelope {
        error: ErrorBody {
            code: code.to_owned(),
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
