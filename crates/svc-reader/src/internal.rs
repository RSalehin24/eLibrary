//! The reader's internal routes (reader contract, "Internal API"): the copy listing that catalog
//! compares against its published versions to find drift. Service tokens only (D-101).

use std::sync::Arc;

use axum::extract::{RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;

use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, caller_of};

const CATALOG: &str = "catalog";
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;

#[derive(Serialize, sqlx::FromRow)]
struct Listed {
    book_id: Uuid,
    version_id: Uuid,
    state: String,
}

#[derive(Serialize)]
struct Page {
    items: Vec<Listed>,
    next: Option<String>,
}

struct Paging {
    after: Option<(Uuid, Uuid)>,
    limit: i64,
}

/// `after` is `<book id>_<version id>`, as the previous page's `next` gave it.
fn cursor(text: &str) -> Option<(Uuid, Uuid)> {
    let (book, version) = text.split_once('_')?;
    Some((Uuid::parse_str(book).ok()?, Uuid::parse_str(version).ok()?))
}

fn parse(raw: Option<&str>) -> Result<Paging, Failure> {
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

/// `GET /internal/copies`: `{items: [{book_id, version_id, state}], next}`, every copy in every
/// state, in key order.
pub(crate) async fn copies_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, Failure> {
    if caller_of(&headers, &signed)? != CATALOG {
        return Err(Failure::ServiceToken);
    }
    let Paging { after, limit } = parse(raw.as_deref())?;
    let (book, version) = after.unwrap_or((Uuid::nil(), Uuid::nil()));
    let mut items: Vec<Listed> = sqlx::query_as(
        "select book_id, version_id, state from reading_copies
         where ($1::bool is false or (book_id, version_id) > ($2, $3))
         order by book_id, version_id limit $4",
    )
    .bind(after.is_some())
    .bind(book)
    .bind(version)
    .bind(limit + 1)
    .fetch_all(&signed.pool)
    .await?;
    let size = usize::try_from(limit).unwrap_or(0);
    let more = items.len() > size;
    items.truncate(size);
    let next = items
        .last()
        .filter(|_| more)
        .map(|last| format!("{}_{}", last.book_id, last.version_id));
    Ok(private_json(StatusCode::OK, &Page { items, next }))
}
