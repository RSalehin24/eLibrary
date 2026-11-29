//! Responses: the one error envelope, the public cache header and the slug redirect.

use axum::Json;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, LOCATION, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use contracts_http::{CommonErrorCode, ErrorBody, ErrorEnvelope};
use serde::Serialize;

const PUBLIC_CACHE: &str = "public, max-age=60";
const PRIVATE_CACHE: &str = "private, no-store";
const PEER_RETRY_SECONDS: u64 = 5;
const CONFLICT: (CommonErrorCode, &str) = (
    CommonErrorCode::Conflict,
    "This does not fit the current state; reload and check.",
);
const STALE: (CommonErrorCode, &str) = (
    CommonErrorCode::StaleRevision,
    "The book changed since you read it; reload and try again.",
);
const NO_BOOK: (CommonErrorCode, &str) = (CommonErrorCode::NotFound, "There is no such book.");
const BROKEN: (CommonErrorCode, &str) = (CommonErrorCode::InternalError, "Something went wrong.");

/// Every way the routes fail; the single place that maps them to HTTP.
pub(crate) enum Failure {
    /// The named request parameter is not valid or not supported yet.
    Invalid(&'static str),
    NotFound,
    /// The slug is an old one; the book now has this slug.
    Moved(String),
    /// An internal call without a valid service token, or from a caller the route does not serve.
    ServiceToken,
    /// The body is above the route's size cap.
    BodyTooLarge,
    /// The book is deleted, so nothing can be published to it.
    InvalidTransition,
    /// No Kindle request has this id.
    NoKindleRequest,
    /// The Kindle request already ended `sent` or `failed` and the report names the other one.
    FinalStatus,
    /// A catalog refusal from the error catalog's "Catalog" table.
    Catalog(CatalogCode),
    /// A signed-in route reached without a stamped user.
    Unauthenticated,
    /// Identity denied the scope for this user and book.
    Forbidden,
    /// Identity did not answer; nothing is allowed on error.
    PeerUnavailable,
    /// The per-user limit is reached; seconds until it frees.
    RateLimited(u64),
    /// The `Idempotency-Key` was used before with another request.
    IdempotencyConflict,
    /// `If-Match` names a revision that is not the book's current one.
    StaleRevision,
    /// The request conflicts with the current state of the named agents or books.
    Conflict,
    Internal,
}

const DUPLICATE_FILTER: (StatusCode, &str, &str) = (
    StatusCode::CONFLICT,
    "duplicate_saved_filter",
    "You already have a saved filter with this name.",
);
const TOO_MANY_FILTERS: (StatusCode, &str, &str) = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "limit_exceeded",
    "You have as many saved filters as allowed.",
);

/// The catalog-specific codes this stage returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CatalogCode {
    NoCredit,
    SlugTaken,
    /// Internal publish: checksum, size or type mismatch, or an artifact that was never staged.
    InvalidArtifact,
    /// No Kindle address at the index, or a file above the Kindle size cap.
    KindleNotAvailable,
    /// The user already has a saved filter with this name.
    DuplicateSavedFilter,
    /// The user has as many saved filters as allowed.
    TooManySavedFilters,
}

impl CatalogCode {
    fn parts(self) -> (StatusCode, &'static str, &'static str) {
        match self {
            Self::NoCredit => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "no_credit",
                "A published book needs a writer, translator, editor or compiler credit.",
            ),
            Self::SlugTaken => (
                StatusCode::CONFLICT,
                "slug_taken",
                "The slug is already used.",
            ),
            Self::InvalidArtifact => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_artifact",
                "An artifact is missing or does not match its checksum, size or type.",
            ),
            Self::KindleNotAvailable => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "kindle_not_available",
                "This book cannot be sent to that Kindle address.",
            ),
            Self::DuplicateSavedFilter => DUPLICATE_FILTER,
            Self::TooManySavedFilters => TOO_MANY_FILTERS,
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        tracing::error!(%error, "blob failure");
        Self::Internal
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "database failure");
        Self::Internal
    }
}

#[derive(Serialize)]
struct Redirect<'a> {
    redirect_to: &'a str,
}

impl CatalogCode {
    fn respond(self) -> Response {
        let (status, code, message) = self.parts();
        coded(status, &body(code, message, None))
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Moved(slug) => moved(&slug),
            Self::Invalid(field) => envelope(
                CommonErrorCode::ValidationFailed,
                "The request has a field that is not valid.",
                Some(field),
            ),
            Self::Catalog(code) => code.respond(),
            Self::PeerUnavailable => retry_after(self.plain(), PEER_RETRY_SECONDS),
            Self::RateLimited(wait) => retry_after(self.plain(), wait),
            Self::NotFound
            | Self::ServiceToken
            | Self::BodyTooLarge
            | Self::InvalidTransition
            | Self::NoKindleRequest
            | Self::FinalStatus
            | Self::Unauthenticated
            | Self::Forbidden
            | Self::IdempotencyConflict
            | Self::StaleRevision
            | Self::Conflict
            | Self::Internal => self.plain(),
        }
    }
}

impl Failure {
    /// The envelope of a failure without a field or extra header.
    fn plain(&self) -> Response {
        let (code, message) = match self {
            Self::NotFound | Self::Moved(_) => NO_BOOK,
            // why: the error catalog maps a caller the route does not serve to 401 as well.
            Self::ServiceToken => (
                CommonErrorCode::ServiceTokenInvalid,
                "The service token is missing or not valid.",
            ),
            Self::BodyTooLarge => (CommonErrorCode::BodyTooLarge, "The body is too large."),
            Self::InvalidTransition => (CommonErrorCode::InvalidTransition, "Book deleted."),
            Self::NoKindleRequest => (
                CommonErrorCode::NotFound,
                "There is no such Kindle request.",
            ),
            Self::FinalStatus => (
                CommonErrorCode::InvalidTransition,
                "The Kindle request already has a final status.",
            ),
            Self::Unauthenticated => (CommonErrorCode::Unauthenticated, "Sign in first."),
            Self::Forbidden => (CommonErrorCode::Forbidden, "This is not allowed for you."),
            Self::PeerUnavailable => (CommonErrorCode::PeerUnavailable, "Try again shortly."),
            Self::RateLimited(_) => (CommonErrorCode::RateLimited, "Too many requests; wait."),
            Self::IdempotencyConflict => (
                CommonErrorCode::IdempotencyConflict,
                "The Idempotency-Key was used with another request.",
            ),
            Self::StaleRevision => STALE,
            Self::Conflict => CONFLICT,
            // why: `Invalid` and `Catalog` carry their own envelope in `into_response`.
            Self::Invalid(_) | Self::Catalog(_) | Self::Internal => BROKEN,
        };
        plain(code, message)
    }
}

fn retry_after(mut response: Response, seconds: u64) -> Response {
    set(response.headers_mut(), RETRY_AFTER, &seconds.to_string());
    response
}

fn plain(code: CommonErrorCode, message: &str) -> Response {
    envelope(code, message, None)
}

fn envelope(code: CommonErrorCode, message: &str, field: Option<&str>) -> Response {
    let status =
        StatusCode::from_u16(code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    coded(status, &body(code.as_str(), message, field))
}

fn body(code: &str, message: &str, field: Option<&str>) -> ErrorEnvelope {
    ErrorEnvelope {
        error: ErrorBody {
            code: code.to_owned(),
            message: message.to_owned(),
            // why: the gateway does not pass a request id yet.
            request_id: String::new(),
            details: field.map(|name| serde_json::json!({ "fields": [name] })),
        },
    }
}

/// An error envelope; never cached.
fn coded(status: StatusCode, envelope: &ErrorEnvelope) -> Response {
    internal_json(status, envelope)
}

fn moved(slug: &str) -> Response {
    let target = format!("/api/catalog/books/{slug}");
    let mut response = (
        StatusCode::MOVED_PERMANENTLY,
        Json(Redirect { redirect_to: slug }),
    )
        .into_response();
    if let Ok(value) = HeaderValue::from_str(&target) {
        response.headers_mut().insert(LOCATION, value);
    }
    response
}

/// A cover image: its type, an `ETag` from the content hash, `nosniff` and the shared cache header.
pub(crate) fn public_image(media_type: &str, etag: &str, bytes: Vec<u8>) -> Response {
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    set(headers, CONTENT_TYPE, media_type);
    set(headers, ETAG, etag);
    response
}

/// `304` for a request whose `If-None-Match` already names this `ETag`.
pub(crate) fn not_modified(etag: &str) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE));
    set(headers, ETAG, etag);
    response
}

/// Sets a header from text; a value that is not a legal header is left out.
fn set(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

/// A public metadata body: JSON with the shared cache header.
pub(crate) fn public_json<T: Serialize>(body: &T) -> Response {
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PUBLIC_CACHE));
    response
}

/// An internal JSON body; never cached.
pub(crate) fn internal_json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A signed-in user's JSON body: never stored by any cache.
pub(crate) fn private_json<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static(PRIVATE_CACHE));
    response
}
