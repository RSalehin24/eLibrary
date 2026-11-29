//! `GET /api/ingestion/requests` and `GET /api/ingestion/requests/{id}` (ingestion contract,
//! "Requests"): what the console lists and opens. Reads only; an operator sees every request.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, operator};

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const LONGEST_QUERY: usize = 200;
const STATUSES: [&str; 7] = [
    "queued",
    "running",
    "awaiting_credential",
    "needs_review",
    "done",
    "failed",
    "cancelled",
];
const OUTCOMES: [&str; 5] = ["built", "needs_review", "duplicate", "failed", "published"];

/// One request as the console shows it. The error is typed, never free text.
#[derive(Debug, Serialize, sqlx::FromRow)]
pub(crate) struct RequestView {
    id: Uuid,
    status: String,
    outcome: Option<String>,
    step: Option<String>,
    intent: String,
    origin: String,
    source_kind: String,
    url_key: String,
    book_id: Uuid,
    version_id: Option<Uuid>,
    parent_request_id: Option<Uuid>,
    edition_label: Option<String>,
    target_book_id: Option<Uuid>,
    cancel_requested: bool,
    last_error_class: Option<String>,
    last_error_code: Option<String>,
    created_at: String,
    updated_at: String,
    state_version: i64,
    #[serde(skip)]
    created_micros: i64,
}

/// The columns of a [`RequestView`], as a literal so queries stay static strings.
macro_rules! columns {
    () => {
        "id, status, outcome, step, intent, origin, source_kind, url_key, book_id,
    version_id, parent_request_id, edition_label, target_book_id, cancel_requested,
    last_error_class, last_error_code,
    to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') as created_at,
    to_char(updated_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') as updated_at,
    state_version,
    (extract(epoch from created_at) * 1000000)::bigint as created_micros"
    };
}

const LIST: &str = concat!(
    "select ",
    columns!(),
    " from requests
     where ($1::text is null or status = $1)
       and ($2::text is null or outcome = $2)
       and ($3::text is null or position($3 in lower(url_key)) > 0)
       and ($4::bigint is null
            or ((extract(epoch from created_at) * 1000000)::bigint, id) < ($4, $5))
     order by created_at desc, id desc
     limit $6"
);

const ONE: &str = concat!("select ", columns!(), " from requests where id = $1");

#[derive(Default)]
struct Filter {
    status: Option<String>,
    outcome: Option<String>,
    q: Option<String>,
    after: Option<(i64, Uuid)>,
    limit: i64,
}

fn known(value: &str, list: &[&str], field: &'static str) -> Result<String, Failure> {
    list.contains(&value)
        .then(|| value.to_owned())
        .ok_or(Failure::Invalid(field))
}

fn cursor(text: &str) -> Option<(i64, Uuid)> {
    let (micros, id) = text.split_once('_')?;
    Some((micros.parse().ok()?, Uuid::parse_str(id).ok()?))
}

fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let text = std::str::from_utf8(&[high, low]).ok()?.to_owned();
    u8::from_str_radix(&text, 16).ok()
}

/// The text of a query value: `+` is a space and `%XX` a byte; anything else is itself.
fn decode(value: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.bytes();
    while let Some(b) = rest.next() {
        let byte = match b {
            b'+' => b' ',
            b'%' => hex_byte(rest.next()?, rest.next()?)?,
            other => other,
        };
        bytes.push(byte);
    }
    String::from_utf8(bytes).ok()
}

fn parse_filter(raw: Option<&str>) -> Result<Filter, Failure> {
    let mut filter = Filter {
        limit: DEFAULT_LIMIT,
        ..Filter::default()
    };
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        apply(&mut filter, name, value)?;
    }
    if (1..=MAX_LIMIT).contains(&filter.limit) {
        Ok(filter)
    } else {
        Err(Failure::Invalid("limit"))
    }
}

fn apply(filter: &mut Filter, name: &str, value: &str) -> Result<(), Failure> {
    match name {
        "status" => filter.status = Some(known(value, &STATUSES, "status")?),
        "outcome" => filter.outcome = Some(known(value, &OUTCOMES, "outcome")?),
        "q" => filter.q = Some(search_text(value)?),
        "after" => filter.after = Some(cursor(value).ok_or(Failure::Invalid("after"))?),
        "limit" => filter.limit = value.parse().map_err(|_| Failure::Invalid("limit"))?,
        _ => return Err(Failure::Invalid("query")),
    }
    Ok(())
}

fn search_text(value: &str) -> Result<String, Failure> {
    let text = decode(value).ok_or(Failure::Invalid("q"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > LONGEST_QUERY {
        return Err(Failure::Invalid("q"));
    }
    Ok(trimmed.to_lowercase())
}

#[derive(Serialize)]
struct RequestPage {
    items: Vec<RequestView>,
    next: Option<String>,
}

async fn fetch(pool: &PgPool, filter: &Filter) -> Result<Vec<RequestView>, sqlx::Error> {
    let (micros, id) = filter.after.unzip();
    sqlx::query_as(LIST)
        .bind(&filter.status)
        .bind(&filter.outcome)
        .bind(&filter.q)
        .bind(micros)
        .bind(id.unwrap_or_else(Uuid::nil))
        .bind(filter.limit + 1)
        .fetch_all(pool)
        .await
}

/// `GET /api/ingestion/requests`: newest first, filters `status`, `outcome`, `q` (a part of the
/// source path), keyset `after` and `limit` 1 to 100.
pub(crate) async fn list_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let filter = parse_filter(raw.as_deref())?;
    let mut items = fetch(&signed.pool, &filter).await?;
    let keep = usize::try_from(filter.limit).unwrap_or(0);
    let more = items.len() > keep;
    items.truncate(keep);
    let next = more
        .then(|| {
            items
                .last()
                .map(|last| format!("{}_{}", last.created_micros, last.id))
        })
        .flatten();
    Ok(private_json(StatusCode::OK, &RequestPage { items, next }))
}

/// One request by id.
pub(crate) async fn load(pool: &PgPool, id: Uuid) -> Result<Option<RequestView>, sqlx::Error> {
    sqlx::query_as(ONE).bind(id).fetch_optional(pool).await
}

/// `GET /api/ingestion/requests/{id}`: one request, or `not_found`.
pub(crate) async fn one_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    load(&signed.pool, id)
        .await?
        .map(|view| private_json(StatusCode::OK, &view))
        .ok_or(Failure::NotFound)
}
