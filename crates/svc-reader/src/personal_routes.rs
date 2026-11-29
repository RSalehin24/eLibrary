//! The signed-in routes over a user's own reading data that need the session only: the
//! "continue reading" list and bookmark deletion (reader contract, "Own data across books").

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;

use crate::personal::{self, Recent, scoped};
use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, viewer};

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
