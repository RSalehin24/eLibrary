//! The routes that need the session and a reading ticket (reader contract, "Progress,
//! bookmarks"): the ticket proves the user opened this book now, so personal data of a book is
//! written only by someone reading it (REQ-RDR-016). The header is `<ticket_id>.<secret>`
//! (D-136); identity verifies it on every call, without consuming a read-once grant.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::highlights::{self, NewHighlight, Placement};
use crate::identity_link::{TicketCheck, Verified};
use crate::personal::{self, Anchor, BookmarkError, NewBookmark, NewProgress, scoped};
use crate::reading::{read_package, ready_package, refusal, ticket_header, ticket_target};
use crate::reply::{Failure, ReaderCode, private_json};
use crate::search;
use crate::signed_in::{SignedIn, viewer};

/// A ticket that passed: who, which book and which version it was issued for.
struct Gate {
    user: Uuid,
    book: Uuid,
    version: Uuid,
}

/// Checks the header, that the ticket is this user's for the book named in the path, and with
/// identity that it is still valid. A refusal is the ticket's own error, never a not-found.
async fn gate(signed: &SignedIn, headers: &HeaderMap, slug: &str) -> Result<Gate, Failure> {
    let user = viewer(headers, signed)?;
    let (ticket_id, secret) = ticket_header(headers)?;
    let (book, version) = ticket_target(&signed.pool, (ticket_id, user)).await?;
    let copy_slug: Option<String> = sqlx::query_scalar(
        "select slug from reading_copies where book_id = $1 and version_id = $2",
    )
    .bind(book)
    .bind(version)
    .fetch_optional(&signed.pool)
    .await?;
    if copy_slug.as_deref() != Some(slug) {
        return Err(Failure::Reader(ReaderCode::TicketInvalid));
    }
    let check = TicketCheck {
        id: ticket_id,
        secret,
        book,
        version,
        redeem: false,
    };
    verify(signed, check, user).await?;
    Ok(Gate {
        user,
        book,
        version,
    })
}

/// Asks identity whether the ticket still holds for `user`.
async fn verify(signed: &SignedIn, check: TicketCheck<'_>, user: Uuid) -> Result<(), Failure> {
    let verified = signed
        .identity
        .verify(check, signed.clock.now())
        .await
        .map_err(|_| Failure::PeerUnavailable)?;
    match verified {
        Verified::User(who) if who == user => Ok(()),
        Verified::User(_) => Err(Failure::Reader(ReaderCode::TicketInvalid)),
        Verified::Denied(why) => Err(Failure::Reader(refusal(why).2)),
    }
}

/// The largest body of these routes (my choice, not in the limits table).
const MAX_BODY: usize = 64 * 1024;

pub(crate) async fn body_of(request: Request) -> Result<Bytes, Failure> {
    axum::body::to_bytes(request.into_body(), MAX_BODY)
        .await
        .map_err(|_| Failure::Invalid("body"))
}

/// `GET /api/reader/books/{slug}/progress`: the stored position; `404` when there is none yet.
pub(crate) async fn progress_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let gate = gate(&signed, &headers, &slug).await?;
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let found = personal::progress(&mut transaction, (gate.user, gate.book)).await?;
    transaction.commit().await?;
    let stored = found.ok_or(Failure::NotFound)?;
    Ok(private_json(StatusCode::OK, &stored))
}

/// `PUT /api/reader/books/{slug}/progress`: stores the position when its revision is higher; a
/// stale or repeated write changes nothing and the answer is what is stored.
pub(crate) async fn put_progress_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let gate = gate(&signed, request.headers(), &slug).await?;
    let body = body_of(request).await?;
    let new: NewProgress = serde_json::from_slice(&body).map_err(|_| Failure::Invalid("body"))?;
    if !new.valid() {
        return Err(Failure::Invalid("body"));
    }
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let ids = (gate.user, gate.book, gate.version);
    let stored = personal::put_progress(&mut transaction, ids, (&new, signed.clock.now())).await?;
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &stored))
}

#[derive(Serialize)]
struct Bookmarks {
    items: Vec<personal::Bookmark>,
}

/// `GET /api/reader/books/{slug}/bookmarks`: the user's bookmarks of the book, oldest first.
pub(crate) async fn bookmarks_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let gate = gate(&signed, &headers, &slug).await?;
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let items = personal::bookmarks(&mut transaction, (gate.user, gate.book)).await?;
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &Bookmarks { items }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBookmarkBody {
    anchor: Anchor,
    label: Option<String>,
}

#[derive(Serialize)]
struct Created {
    #[serde(flatten)]
    bookmark: personal::Bookmark,
    created: bool,
}

/// The checked body of a new bookmark.
fn bookmark_body(body: &[u8]) -> Result<NewBookmarkBody, Failure> {
    let new: NewBookmarkBody =
        serde_json::from_slice(body).map_err(|_| Failure::Invalid("body"))?;
    let label_fits = new
        .label
        .as_ref()
        .is_none_or(|l| l.chars().count() <= personal::MAX_LABEL);
    if new.anchor.valid() && label_fits {
        Ok(new)
    } else {
        Err(Failure::Invalid("body"))
    }
}

/// `POST /api/reader/books/{slug}/bookmarks`: `201` for a new bookmark, `200` with
/// `created: false` for the one already at that place; the 1,001st is `limit_exceeded`.
pub(crate) async fn create_bookmark_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let gate = gate(&signed, request.headers(), &slug).await?;
    let new = bookmark_body(&body_of(request).await?)?;
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let request = NewBookmark {
        id: Uuid::now_v7(),
        anchor: &new.anchor,
        version: gate.version,
        label: new.label.as_deref(),
        now: signed.clock.now(),
    };
    let made = personal::create_bookmark(&mut transaction, (gate.user, gate.book), &request).await;
    let (bookmark, created) = made.map_err(|error| match error {
        BookmarkError::LimitExceeded => Failure::LimitExceeded,
        BookmarkError::Anchor(_) | BookmarkError::Database(_) => Failure::Internal,
    })?;
    transaction.commit().await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok(private_json(status, &Created { bookmark, created }))
}

#[derive(Serialize)]
struct Highlights {
    items: Vec<highlights::Highlight>,
}

/// `GET /api/reader/books/{slug}/highlights`: the user's highlights and notes of the book.
pub(crate) async fn highlights_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let gate = gate(&signed, &headers, &slug).await?;
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let items = highlights::list(&mut transaction, (gate.user, gate.book)).await?;
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &Highlights { items }))
}

/// `POST /api/reader/books/{slug}/highlights`: `{anchor (with a quote), color, kind, note?}`;
/// `201` with the stored highlight, `422 limit_exceeded` at 5,000 per book.
pub(crate) async fn create_highlight_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    request: Request,
) -> Result<Response, Failure> {
    let gate = gate(&signed, request.headers(), &slug).await?;
    let body = body_of(request).await?;
    let new: NewHighlight = serde_json::from_slice(&body).map_err(|_| Failure::Invalid("body"))?;
    if let Some(field) = new.invalid_field() {
        return Err(Failure::Invalid(field));
    }
    let place = Placement {
        id: Uuid::now_v7(),
        version: gate.version,
        now: signed.clock.now(),
    };
    let mut transaction = scoped(&signed.pool, gate.user).await?;
    let made = highlights::create(&mut transaction, (gate.user, gate.book), (&new, place)).await?;
    transaction.commit().await?;
    let stored = made.ok_or(Failure::LimitExceeded)?;
    Ok(private_json(StatusCode::CREATED, &stored))
}

/// The gate of the routes that name the ticket in the path: the header's id must be the path's.
async fn ticket_gate(
    signed: &SignedIn,
    headers: &HeaderMap,
    ticket_id: Uuid,
) -> Result<Gate, Failure> {
    let user = viewer(headers, signed)?;
    let (header_id, secret) = ticket_header(headers)?;
    if header_id != ticket_id {
        return Err(Failure::Reader(ReaderCode::TicketInvalid));
    }
    let (book, version) = ticket_target(&signed.pool, (ticket_id, user)).await?;
    let check = TicketCheck {
        id: ticket_id,
        secret,
        book,
        version,
        redeem: false,
    };
    verify(signed, check, user).await?;
    Ok(Gate {
        user,
        book,
        version,
    })
}

/// The decoded `q` of a search query string; any other parameter, a missing, empty or too long
/// `q`, or a bad escape is `validation_failed`.
fn search_query(raw: Option<&str>) -> Result<String, Failure> {
    let invalid = || Failure::Invalid("q");
    let pairs: Vec<&str> = raw.unwrap_or_default().split('&').collect();
    let [pair] = pairs.as_slice() else {
        return Err(invalid());
    };
    let value = pair.strip_prefix("q=").ok_or_else(invalid)?;
    let decoded = search::percent_decode(value).ok_or_else(invalid)?;
    search::clean_query(&decoded).ok_or_else(invalid)
}

#[derive(Serialize)]
struct Found {
    items: Vec<search::Hit>,
}

/// `GET /api/reader/tickets/{ticket_id}/search?q=`: where the query occurs in the opened version,
/// as `{items: [{section_id, snippet, offset}]}` (offsets are UTF-16 units of the section's text
/// layer), at most 50, in reading order. Needs a Ready copy, else `503 copy_unavailable`.
pub(crate) async fn search_route(
    State(signed): State<Arc<SignedIn>>,
    Path(ticket_id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    let query = search_query(request.uri().query())?;
    let gate = ticket_gate(&signed, request.headers(), ticket_id).await?;
    let stored = ready_package(&signed.pool, (gate.book, gate.version)).await?;
    let unavailable = || Failure::Reader(ReaderCode::CopyUnavailable);
    let bytes = read_package(&signed, stored)
        .await
        .ok_or_else(unavailable)?;
    let items =
        tokio::task::spawn_blocking(move || search::search(&bytes, &query, search::MAX_HITS))
            .await
            .map_err(|_| Failure::Internal)?
            .map_err(|_| Failure::Internal)?;
    Ok(private_json(StatusCode::OK, &Found { items }))
}
