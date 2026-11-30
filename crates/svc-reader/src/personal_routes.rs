//! The signed-in routes over a user's own reading data that need the session only: the
//! "continue reading" list and bookmark deletion (reader contract, "Own data across books").

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;

use crate::highlights::{self, Edited};
use crate::personal::{self, Recent, scoped};
use crate::preferences::{self, NewPreferences, Preferences};
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, viewer};
use crate::ticketed::body_of;

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;

/// The paging parameters `after` and `limit`; anything else is refused.
struct Paging {
    after: Option<(i64, Uuid)>,
    limit: i64,
}

fn parse_paging(raw: Option<&str>) -> Result<Paging, Failure> {
    let mut paging = Paging {
        after: None,
        limit: DEFAULT_LIMIT,
    };
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "after" => paging.after = Some(cursor(value).ok_or(Failure::Invalid("after"))?),
            "limit" => paging.limit = value.parse().map_err(|_| Failure::Invalid("limit"))?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    if (1..=MAX_LIMIT).contains(&paging.limit) {
        Ok(paging)
    } else {
        Err(Failure::Invalid("limit"))
    }
}

#[derive(Serialize)]
struct RecentPage {
    items: Vec<Recent>,
    next: Option<String>,
}

/// `after` is `<microseconds>_<book id>`, as the previous page's `next` gave it.
fn cursor(text: &str) -> Option<(i64, Uuid)> {
    let (micros, book) = text.split_once('_')?;
    Some((micros.parse().ok()?, Uuid::parse_str(book).ok()?))
}

fn next_cursor(items: &[Recent]) -> Option<String> {
    items
        .last()
        .map(|last| format!("{}_{}", last.updated_micros, last.book_id))
}

/// `GET /api/reader/me/progress`: progress across books, newest first.
pub(crate) async fn progress_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let Paging { after, limit } = parse_paging(raw.as_deref())?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let mut items = personal::recent(&mut transaction, user, (after, limit + 1)).await?;
    transaction.commit().await?;
    let more = items.len() > usize::try_from(limit).unwrap_or(0);
    items.truncate(usize::try_from(limit).unwrap_or(0));
    let next = more.then(|| next_cursor(&items)).flatten();
    Ok(private_json(StatusCode::OK, &RecentPage { items, next }))
}

/// `DELETE /api/reader/bookmarks/{id}`: removes one of the user's bookmarks; any other id,
/// including another account's, is `not_found`. Needs the session only, not a ticket.
pub(crate) async fn delete_bookmark_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = viewer(&headers, &signed)?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let removed = personal::delete_bookmark(&mut transaction, (user, id)).await?;
    transaction.commit().await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Failure::NotFound)
    }
}

#[derive(Serialize)]
struct Export {
    progress: Vec<personal::ExportedProgress>,
    bookmarks: Vec<personal::ExportedBookmark>,
    highlights: Vec<highlights::Exported>,
    preferences: Preferences,
}

/// `GET /api/reader/me/export`: all of the user's own reading data, and nothing else's.
pub(crate) async fn export_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let export = Export {
        progress: personal::export_progress(&mut transaction, user).await?,
        bookmarks: personal::export_bookmarks(&mut transaction, user).await?,
        highlights: highlights::export(&mut transaction, user).await?,
        preferences: preferences::load(&mut transaction, user).await?,
    };
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &export))
}

/// `GET /api/reader/me/preferences`: the saved preferences, or the defaults (revision 0).
pub(crate) async fn preferences_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let found = preferences::load(&mut transaction, user).await?;
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &found))
}

/// `PUT /api/reader/me/preferences`: replaces the preferences.
pub(crate) async fn save_preferences_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let new: NewPreferences =
        serde_json::from_slice(&body).map_err(|_| Failure::Invalid("body"))?;
    if let Some(field) = new.invalid_field() {
        return Err(Failure::Invalid(field));
    }
    let mut transaction = scoped(&signed.pool, user).await?;
    let saved = preferences::save(&mut transaction, user, (&new, signed.clock.now())).await?;
    transaction.commit().await?;
    Ok(private_json(StatusCode::OK, &saved))
}

/// The revision the client saw, from `If-Match` (quotes allowed); a missing or non-numeric
/// value is `validation_failed`.
fn seen_revision(headers: &HeaderMap) -> Result<i64, Failure> {
    headers
        .get("if-match")
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().trim_matches('"').parse::<i64>().ok())
        .filter(|revision| *revision >= 1)
        .ok_or(Failure::Invalid("if-match"))
}

/// `PATCH /api/reader/highlights/{id}` with `If-Match: <revision>`: edits colour, kind or note
/// (`null` clears it); a stale revision is `412 stale_revision`, any id that is not the
/// caller's is `404`. Needs the session only.
pub(crate) async fn edit_highlight_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    request: Request,
) -> Result<Response, Failure> {
    let user = viewer(request.headers(), &signed)?;
    let seen = seen_revision(request.headers())?;
    let body = body_of(request).await?;
    let edit = highlights::parse_edit(&body).map_err(Failure::Invalid)?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let done = highlights::edit(
        &mut transaction,
        (user, id),
        (&edit, seen, signed.clock.now()),
    );
    let edited = done.await?;
    transaction.commit().await?;
    match edited {
        Edited::Updated(highlight) => Ok(private_json(StatusCode::OK, &highlight)),
        Edited::Stale => Err(Failure::StaleRevision),
        Edited::Missing => Err(Failure::NotFound),
    }
}

/// `DELETE /api/reader/highlights/{id}`: removes one of the user's highlights; any other id,
/// a repeat included, is `404`. Needs the session only.
pub(crate) async fn delete_highlight_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = viewer(&headers, &signed)?;
    let mut transaction = scoped(&signed.pool, user).await?;
    let removed = highlights::delete(&mut transaction, (user, id)).await?;
    transaction.commit().await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Failure::NotFound)
    }
}
