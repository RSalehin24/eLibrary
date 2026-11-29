//! "My Books" and saved filters (catalog contract, "Signed-in reader surface"): the user's own
//! rows, keyed by the user id the gateway vouches for, behind the `browse` scope. A shelf entry
//! never grants access; one that points at a book that is no longer visible is hidden on read
//! (INV-CAT-025). A saved filter holds a list query that was valid when saved (INV-CAT-026).

use std::sync::Arc;

use axum::body::to_bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, put};
use contracts_http::Page;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::identity_link::{Decision, PeerDown};
use crate::reply::{CatalogCode, Failure, private_json};
use crate::signed_in::{SignedIn, viewer};
use crate::slug::SlugParam;
use crate::store::{Cursor, cards_of};

const SCOPE: &str = "browse";
const DEFAULT_LIMIT: i64 = 24;
const MAX_LIMIT: i64 = 100;
/// Most saved filters per user (my choice; the limits table has no row yet).
const MAX_FILTERS: i64 = 50;
const MAX_NAME: usize = 100;
/// The list parameters a saved filter may hold.
const FILTER_KEYS: [&str; 10] = [
    "q",
    "sort",
    "writer",
    "translator",
    "editor",
    "compiler",
    "publisher",
    "series",
    "category",
    "language",
];

pub(crate) fn routes() -> axum::Router<Arc<SignedIn>> {
    axum::Router::new()
        .route("/api/catalog/shelf", get(list_route))
        .route(
            "/api/catalog/shelf/{slug}",
            put(add_route).delete(remove_route),
        )
        .route(
            "/api/catalog/saved-filters",
            get(filters_route).post(save_route),
        )
        .route("/api/catalog/saved-filters/{id}", delete(forget_route))
        .route("/api/catalog/me/export", get(export_route))
}

/// The user, when identity allows the `browse` scope.
async fn member(headers: &HeaderMap, signed: &SignedIn) -> Result<Uuid, Failure> {
    let user = viewer(headers, signed)?;
    match signed
        .identity
        .check_scope((user, SCOPE), signed.clock.now())
        .await
    {
        Ok(Decision::Allow) => Ok(user),
        Ok(Decision::Deny(_)) => Err(Failure::Forbidden),
        Err(PeerDown) => Err(Failure::PeerUnavailable),
    }
}

fn paging(raw: Option<&str>) -> Result<(Option<Cursor>, i64), Failure> {
    let (mut after, mut limit) = (None, DEFAULT_LIMIT);
    for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "after" => after = Some(Cursor::parse(value).ok_or(Failure::Invalid("after"))?),
            "limit" => limit = value.parse().map_err(|_| Failure::Invalid("limit"))?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok((after, limit))
    } else {
        Err(Failure::Invalid("limit"))
    }
}

const SHELF: &str = "select v.book_id, v.slug, v.version_id, v.title, v.summary,
        (extract(epoch from s.added_at) * 1000000)::bigint as micros
   from shelf_entries s join visible_books v on v.book_id = s.book_id
  where s.user_id = $1
    and ($2::bigint is null
         or (s.added_at, s.book_id) < ('epoch'::timestamptz + $2::bigint * interval '1 microsecond', $3::uuid))
  order by s.added_at desc, s.book_id desc limit $4";

/// `GET /api/catalog/shelf`: the user's books that are still visible, newest added first.
async fn list_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = member(&headers, &signed).await?;
    let (after, limit) = paging(raw.as_deref())?;
    let rows = sqlx::query(SHELF)
        .bind(user)
        .bind(after.map(|c| c.micros))
        .bind(after.map(|c| c.book_id))
        .bind(limit + 1)
        .fetch_all(&signed.pool)
        .await?;
    let keep = usize::try_from(limit).unwrap_or(0);
    let more = rows.len() > keep;
    let kept: Vec<&sqlx::postgres::PgRow> = rows.iter().take(keep).collect();
    let next = crate::store::next_cursor(&kept, more)?.map(Cursor::encode);
    let items = cards_of(&signed.pool, &kept).await?;
    Ok(private_json(StatusCode::OK, &Page { items, next }))
}

/// `PUT /api/catalog/shelf/{slug}`: adds a visible book (idempotent); anything else is `404`.
async fn add_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = member(&headers, &signed).await?;
    let slug = SlugParam::parse(&slug).ok_or(Failure::NotFound)?;
    let book: Uuid = sqlx::query_scalar("select book_id from visible_books where slug = $1")
        .bind(slug.as_str())
        .fetch_optional(&signed.pool)
        .await?
        .ok_or(Failure::NotFound)?;
    sqlx::query(
        "insert into shelf_entries (user_id, book_id, added_at) values ($1, $2, $3)
         on conflict do nothing",
    )
    .bind(user)
    .bind(book)
    .bind(signed.clock.now().to_offset_date_time())
    .execute(&signed.pool)
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/catalog/shelf/{slug}`: removes the entry for any slug the book ever had
/// (idempotent).
async fn remove_route(
    State(signed): State<Arc<SignedIn>>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = member(&headers, &signed).await?;
    if let Some(slug) = SlugParam::parse(&slug) {
        sqlx::query(
            "delete from shelf_entries where user_id = $1
                and book_id in (select book_id from book_slugs where slug = $2)",
        )
        .bind(user)
        .bind(slug.as_str())
        .execute(&signed.pool)
        .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, sqlx::FromRow)]
struct FilterView {
    id: Uuid,
    name: String,
    query: Value,
    created_at: String,
}

const FILTERS: &str = "select id, name, query,
    to_char(created_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') as created_at
  from saved_filters where user_id = $1 order by created_at desc, id desc";

async fn filters_of(pool: &PgPool, user: Uuid) -> Result<Vec<FilterView>, sqlx::Error> {
    sqlx::query_as(FILTERS).bind(user).fetch_all(pool).await
}

/// `GET /api/catalog/saved-filters`: the user's own, newest first.
async fn filters_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = member(&headers, &signed).await?;
    let items = filters_of(&signed.pool, user).await?;
    Ok(private_json(StatusCode::OK, &json!({ "items": items })))
}

/// Percent-encodes one query value.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(b).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// `key=value` pairs of one saved key; `None` for an unknown key or a value that is not text
/// or a list of text.
fn pairs_of(key: &str, value: &Value) -> Option<Vec<String>> {
    FILTER_KEYS.contains(&key).then_some(())?;
    let values: Vec<&str> = match value {
        Value::String(one) => vec![one.as_str()],
        Value::Array(many) => many.iter().map(Value::as_str).collect::<Option<_>>()?,
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => return None,
    };
    Some(
        values
            .iter()
            .map(|v| format!("{key}={}", encode(v)))
            .collect(),
    )
}

/// The list query string a saved query stands for; `None` when it is not an object of known
/// keys with text or lists of text.
fn query_string(query: &Map<String, Value>) -> Option<String> {
    let all: Option<Vec<Vec<String>>> = query.iter().map(|(k, v)| pairs_of(k, v)).collect();
    Some(all?.concat().join("&"))
}

/// A saved filter that was a valid list query, and its name.
fn checked(bytes: &[u8]) -> Result<(String, Value), Failure> {
    let body: Value = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid("body"))?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| !n.is_empty() && n.chars().count() <= MAX_NAME)
        .ok_or(Failure::Invalid("name"))?;
    let query = body.get("query").ok_or(Failure::Invalid("query"))?;
    query
        .as_object()
        .and_then(query_string)
        .filter(|text| crate::http::valid_list_query(text))
        .ok_or(Failure::Invalid("query"))?;
    Ok((name.to_owned(), query.clone()))
}

async fn within_limit(conn: &mut sqlx::PgConnection, user: Uuid) -> Result<(), Failure> {
    let count: i64 = sqlx::query_scalar("select count(*) from saved_filters where user_id = $1")
        .bind(user)
        .fetch_one(conn)
        .await?;
    if count >= MAX_FILTERS {
        return Err(Failure::Catalog(CatalogCode::TooManySavedFilters));
    }
    Ok(())
}

/// Stores one filter under the user's lock: within the limit and with a name not used yet.
async fn store_filter(
    pool: &PgPool,
    user: Uuid,
    (name, query, at): (&str, &Value, sqlx::types::time::OffsetDateTime),
) -> Result<Uuid, Failure> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtext($1::text))")
        .bind(format!("saved-filters:{user}"))
        .execute(&mut *tx)
        .await?;
    within_limit(&mut tx, user).await?;
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "insert into saved_filters (id, user_id, name, query, created_at) values ($1, $2, $3, $4, $5)
         on conflict (user_id, name) do nothing",
    )
    .bind(id)
    .bind(user)
    .bind(name)
    .bind(query)
    .bind(at)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Failure::Catalog(CatalogCode::DuplicateSavedFilter));
    }
    tx.commit().await?;
    Ok(id)
}

/// `POST /api/catalog/saved-filters` with `{name, query}`: `201` with the filter; a name the
/// user already has is `409 duplicate_saved_filter`, too many `422 limit_exceeded`.
async fn save_route(
    State(signed): State<Arc<SignedIn>>,
    request: Request,
) -> Result<Response, Failure> {
    let (parts, body) = request.into_parts();
    let user = member(&parts.headers, &signed).await?;
    let bytes = to_bytes(body, 16 * 1024)
        .await
        .map_err(|_| Failure::Invalid("body"))?;
    let (name, query) = checked(&bytes)?;
    let at = signed.clock.now().to_offset_date_time();
    let id = store_filter(&signed.pool, user, (&name, &query, at)).await?;
    let items = filters_of(&signed.pool, user).await?;
    let made = items
        .into_iter()
        .find(|f| f.id == id)
        .ok_or(Failure::Internal)?;
    Ok(private_json(StatusCode::CREATED, &made))
}

/// `DELETE /api/catalog/saved-filters/{id}`: deletes the user's own; another's or an unknown id
/// is `404`.
async fn forget_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = member(&headers, &signed).await?;
    let gone = sqlx::query("delete from saved_filters where id = $1 and user_id = $2")
        .bind(id)
        .bind(user)
        .execute(&signed.pool)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(Failure::NotFound);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/catalog/me/export`: the user's own shelf entries and saved filters (D-55), and
/// nothing of anyone else's.
async fn export_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = viewer(&headers, &signed)?;
    let shelf: Vec<(Uuid, String)> = sqlx::query_as(
        "select book_id, to_char(added_at at time zone 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
           from shelf_entries where user_id = $1 order by added_at, book_id",
    )
    .bind(user)
    .fetch_all(&signed.pool)
    .await?;
    let shelf: Vec<Value> = shelf
        .into_iter()
        .map(|(book, at)| json!({ "book_id": book, "added_at": at }))
        .collect();
    let filters = filters_of(&signed.pool, user).await?;
    Ok(private_json(
        StatusCode::OK,
        &json!({ "shelf": shelf, "saved_filters": filters }),
    ))
}
