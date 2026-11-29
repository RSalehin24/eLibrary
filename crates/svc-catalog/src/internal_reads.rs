//! The internal reads other services call (catalog contract, "Internal routes"): one book's facts,
//! the resync listing, the EPUB of a version and the event pull.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_RANGE, CONTENT_TYPE, ETAG, RANGE, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use contracts_http::Page;
use uuid::Uuid;

use crate::blobs::{BlobId, BlobStore};
use crate::facts::{self, StoredEpub};
use crate::internal::{Internal, caller_only, uuid_param};
use crate::outbox;
use crate::range::{self, Span};
use crate::reply::{Failure, internal_json};

const BOOK_CALLERS: &[&str] = &["identity", "reader", "notify"];
const LISTING_CALLERS: &[&str] = &["reader", "ingestion"];
const EPUB_CALLERS: &[&str] = &["reader", "notify"];
const EVENT_CALLERS: &[&str] = &["reader", "ingestion", "notify"];
const DEFAULT_PAGE: i64 = 100;
/// The event pull batch of the limits table; the resync listing uses the same bound.
const MAX_PAGE: i64 = 500;

pub(crate) fn routes(internal: Arc<Internal>) -> Router {
    Router::new()
        .route("/internal/books", get(listing_route))
        .route("/internal/books/{id}", get(book_route))
        .route(
            "/internal/books/{id}/versions/{version_id}/epub",
            get(epub_route),
        )
        .route("/internal/events", get(events_route))
        .with_state(internal)
}

/// `GET /internal/books/{id}`: `{id, slug, title, state, current_version_id, deleted}`; a
/// deleted book is still found, so callers can tell it from an unknown one.
async fn book_route(
    State(internal): State<Arc<Internal>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    caller_only(&headers, &internal, BOOK_CALLERS)?;
    let id = uuid_param(&id, "id")?;
    let facts = facts::book(&internal.pool, id).await?;
    Ok(internal_json(
        StatusCode::OK,
        &facts.ok_or(Failure::NotFound)?,
    ))
}

/// `GET /internal/books?after=<book id>&limit=<n>`: published books by id, the resync source.
async fn listing_route(
    State(internal): State<Arc<Internal>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    caller_only(&headers, &internal, LISTING_CALLERS)?;
    let after = param(raw.as_deref(), "after")
        .map(|text| uuid_param(text, "after"))
        .transpose()?;
    let limit = page_limit(raw.as_deref())?;
    let listing = facts::listing(&internal.pool, after, limit).await?;
    let page = Page {
        items: listing.items,
        next: listing.next.map(|id| id.to_string()),
    };
    Ok(internal_json(StatusCode::OK, &page))
}

/// `GET /internal/events?after=<cursor>&limit=<n>`: `{events, next}`, ascending.
async fn events_route(
    State(internal): State<Arc<Internal>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    caller_only(&headers, &internal, EVENT_CALLERS)?;
    let after = match param(raw.as_deref(), "after") {
        None => 0,
        Some(text) => cursor(text)?,
    };
    let limit = page_limit(raw.as_deref())?;
    let page = outbox::after(&internal.pool, after, limit).await?;
    Ok(internal_json(StatusCode::OK, &page))
}

/// `GET /internal/books/{id}/versions/{version_id}/epub`: the whole file or one `Range`, only
/// after the bytes were read and matched their hash; a blocked version, a missing file or one
/// that fails its hash is an error and never a partial body (REQ-CAT-032).
async fn epub_route(
    State(internal): State<Arc<Internal>>,
    Path((id, version)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    caller_only(&headers, &internal, EPUB_CALLERS)?;
    let (book, version) = (uuid_param(&id, "id")?, uuid_param(&version, "version_id")?);
    let stored = facts::epub(&internal.pool, book, version)
        .await?
        .ok_or(Failure::NotFound)?;
    let bytes = verified(&internal.blobs, &stored, version).await?;
    let span = range::span(wanted(&headers), length(&bytes));
    Ok(epub_reply(&stored.blob, Bytes::from(bytes), span))
}

/// The `Range` header, when it is text.
pub(crate) fn wanted(headers: &HeaderMap) -> Option<&str> {
    headers.get(RANGE).and_then(|value| value.to_str().ok())
}

pub(crate) fn length(bytes: &[u8]) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// The whole EPUB once its bytes matched their hash; a blocked version or a missing file is a
/// server fault and sends nothing (REQ-CAT-032).
pub(crate) async fn verified(
    blobs: &BlobStore,
    stored: &StoredEpub,
    version: Uuid,
) -> Result<Vec<u8>, Failure> {
    if stored.blocked {
        tracing::error!(%version, "epub of a version with a failed file check was asked for");
        return Err(Failure::Internal);
    }
    let found = blobs.read(&stored.blob).await?;
    found.ok_or_else(|| {
        tracing::error!(%version, "epub file is missing");
        Failure::Internal
    })
}

/// The EPUB reply for `span` of `bytes`: `200`, `206` with `Content-Range`, or `416`; never
/// cached, never sniffed.
pub(crate) fn epub_reply(blob: &BlobId, bytes: Bytes, span: Span) -> Response {
    let len = length(&bytes);
    let (status, body, content_range) = match span {
        Span::Whole => (StatusCode::OK, bytes, None),
        Span::Part { first, last } => (
            StatusCode::PARTIAL_CONTENT,
            slice(&bytes, first, last),
            Some(format!("bytes {first}-{last}/{len}")),
        ),
        Span::Unsatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            Bytes::new(),
            Some(format!("bytes */{len}")),
        ),
    };
    let mut response = (status, Body::from(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if status != StatusCode::RANGE_NOT_SATISFIABLE {
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/epub+zip"),
        );
    }
    set(headers, ETAG, Some(format!("\"{}\"", blob.as_str())));
    set(headers, CONTENT_RANGE, content_range);
    response
}

/// Sets a header from text; a value that is not a legal header is left out.
fn set(headers: &mut HeaderMap, name: HeaderName, value: Option<String>) {
    if let Some(value) = value.and_then(|text| HeaderValue::from_str(&text).ok()) {
        headers.insert(name, value);
    }
}

/// `first..=last`, which `range::span` keeps inside the file.
fn slice(bytes: &Bytes, first: u64, last: u64) -> Bytes {
    let bounds = usize::try_from(first).ok().zip(
        usize::try_from(last)
            .ok()
            .and_then(|end| end.checked_add(1)),
    );
    bounds
        .filter(|&(start, end)| start < end && end <= bytes.len())
        .map_or_else(Bytes::new, |(start, end)| bytes.slice(start..end))
}

/// The first value of `name` in the raw query.
fn param<'q>(raw: Option<&'q str>, name: &str) -> Option<&'q str> {
    raw.unwrap_or_default()
        .split('&')
        .filter_map(|pair| pair.split_once('=').or(Some((pair, ""))))
        .find_map(|(key, value)| (key == name).then_some(value))
}

fn page_limit(raw: Option<&str>) -> Result<i64, Failure> {
    let Some(text) = param(raw, "limit") else {
        return Ok(DEFAULT_PAGE);
    };
    match text.parse::<i64>() {
        Ok(limit) if (1..=MAX_PAGE).contains(&limit) => Ok(limit),
        Ok(_) | Err(_) => Err(Failure::Invalid("limit")),
    }
}

fn cursor(text: &str) -> Result<i64, Failure> {
    match text.parse::<i64>() {
        Ok(cursor) if cursor >= 0 => Ok(cursor),
        Ok(_) | Err(_) => Err(Failure::Invalid("after")),
    }
}

#[cfg(test)]
mod tests {
    use super::{cursor, page_limit, param};

    #[test]
    fn parameters_are_found_by_name() {
        assert_eq!(param(Some("after=5&limit=7"), "limit"), Some("7"));
        assert_eq!(param(Some("limit"), "limit"), Some(""));
        assert_eq!(param(None, "after"), None);
    }

    #[test]
    fn limits_and_cursors_are_checked() {
        assert!(page_limit(None).is_ok_and(|limit| limit == 100));
        assert!(page_limit(Some("limit=500")).is_ok_and(|limit| limit == 500));
        let bad = ["limit=0", "limit=501", "limit=x", "limit"];
        assert!(bad.iter().all(|raw| page_limit(Some(raw)).is_err()));
        assert!(cursor("0").is_ok() && cursor("-1").is_err() && cursor("x").is_err());
    }
}
