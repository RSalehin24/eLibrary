//! The management routes (`/api/catalog/manage`, scope `manage_catalog`; catalog contract,
//! "Management"): the operator's list and detail across every state, unpublish (`archive`) and
//! soft delete. Each change commits the state, the search index, the event and the audit row
//! together or not at all. The gateway's token proves the stamped user; identity decides the
//! scope, and anything but an Allow refuses.

use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use platform_time::Instant;
use serde::Serialize;
use serde_json::json;
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use crate::identity_link::{Decision, PeerDown};
use crate::outbox::hold_order;
use crate::reply::{Failure, private_json};
use crate::search_index::reindex;
use crate::signed_in::{SignedIn, viewer};

const SCOPE: &str = "manage_catalog";
const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const STATES: [&str; 3] = ["published", "archived", "deleted"];

pub(crate) fn routes() -> axum::Router<Arc<SignedIn>> {
    book_routes().merge(agent_routes())
}

fn agent_routes() -> axum::Router<Arc<SignedIn>> {
    axum::Router::new()
        .route("/api/catalog/manage/agents", get(crate::agents::list_route))
        .route(
            "/api/catalog/manage/agents/merge",
            post(crate::agent_merge::merge_route),
        )
        .route(
            "/api/catalog/manage/agents/{id}",
            get(crate::agents::detail_route),
        )
        .route(
            "/api/catalog/manage/agents/{id}/split",
            post(crate::agent_merge::split_route),
        )
        .route(
            "/api/catalog/manage/agents/{id}/aliases",
            post(crate::agents::alias_route),
        )
}

fn book_routes() -> axum::Router<Arc<SignedIn>> {
    axum::Router::new()
        .route("/api/catalog/manage/books", get(list_route))
        .route(
            "/api/catalog/manage/books/{id}",
            get(detail_route).delete(delete_route),
        )
        .route(
            "/api/catalog/manage/books/{id}/archive",
            post(archive_route),
        )
        .route("/api/catalog/manage/books/{id}/source", get(source_route))
        .route(
            "/api/catalog/manage/books/{id}/restore",
            post(crate::restore::restore_route),
        )
        .route(
            "/api/catalog/manage/books/{id}/undelete",
            post(crate::restore::undelete_route),
        )
        .route(
            "/api/catalog/manage/books/{id}/metadata",
            axum::routing::patch(crate::metadata::patch_route),
        )
        .route(
            "/api/catalog/manage/books/{id}/metadata-history",
            get(crate::metadata::history_route),
        )
}

/// The operator the gateway vouches for: `viewer`, and identity allows `manage_catalog`.
pub(crate) async fn operator(headers: &HeaderMap, signed: &SignedIn) -> Result<Uuid, Failure> {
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

/// One book as the operator sees it: its state is published, archived or deleted.
#[derive(Serialize)]
struct BookView {
    id: Uuid,
    slug: String,
    title: Option<String>,
    state: String,
    current_version_id: Option<Uuid>,
    latest_version_id: Option<Uuid>,
    revision: i64,
}

const BOOK: &str = "select b.id, b.slug, b.current_version_id, b.latest_version_id, b.revision,
    case when b.deleted_at is not null then 'deleted'
         when b.current_version_id is not null then 'published' else 'archived' end as state,
    coalesce(cv.title, lv.title) as title,
    coalesce(cv.title_exact_key, lv.title_exact_key) as title_key,
    (extract(epoch from b.created_at) * 1000000)::bigint as micros
  from books b
  left join book_versions cv on cv.id = b.current_version_id
  left join book_versions lv on lv.id = b.latest_version_id";

fn view_of(row: &PgRow) -> Result<BookView, sqlx::Error> {
    Ok(BookView {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        title: row.try_get("title")?,
        state: row.try_get("state")?,
        current_version_id: row.try_get("current_version_id")?,
        latest_version_id: row.try_get("latest_version_id")?,
        revision: row.try_get("revision")?,
    })
}

#[derive(Serialize)]
struct Listing {
    items: Vec<BookView>,
    next: Option<String>,
}

/// The list parameters.
struct Paging {
    state: Option<String>,
    /// The exact key of `q`: books whose title key contains it.
    needle: Option<String>,
    after: Option<(i64, Uuid)>,
    limit: i64,
}

fn paging(raw: Option<&str>) -> Result<Paging, Failure> {
    let mut found = Paging {
        state: None,
        needle: None,
        after: None,
        limit: DEFAULT_LIMIT,
    };
    for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name {
            "state" if STATES.contains(&value) => found.state = Some(value.to_owned()),
            "state" => return Err(Failure::Invalid("state")),
            "q" if found.needle.is_some() => return Err(Failure::Invalid("q")),
            "q" => found.needle = Some(needle(value)?),
            "after" => found.after = Some(cursor(value).ok_or(Failure::Invalid("after"))?),
            "limit" => found.limit = value.parse().map_err(|_| Failure::Invalid("limit"))?,
            _ => return Err(Failure::Invalid("query")),
        }
    }
    if (1..=MAX_LIMIT).contains(&found.limit) {
        Ok(found)
    } else {
        Err(Failure::Invalid("limit"))
    }
}

/// Longest `q`, in characters (my choice, not in the limits table).
const MAX_QUERY: usize = 200;

/// The key `q` stands for: percent-decoded, trimmed, 1 to 200 characters, and its exact key must
/// not be empty (a text of no letters or digits matches everything, so it is refused).
fn needle(value: &str) -> Result<String, Failure> {
    let invalid = || Failure::Invalid("q");
    let decoded = crate::percent::decode(value).ok_or_else(invalid)?;
    let text = decoded.trim();
    if !(1..=MAX_QUERY).contains(&text.chars().count()) {
        return Err(invalid());
    }
    let key = domain_text::ExactKey::new(text);
    Some(key.as_str().to_owned())
        .filter(|k| !k.is_empty())
        .ok_or_else(invalid)
}

fn cursor(text: &str) -> Option<(i64, Uuid)> {
    let (micros, id) = text.split_once('-')?;
    Some((micros.parse().ok()?, Uuid::parse_str(id).ok()?))
}

/// The cursor after the last kept row, when more rows follow.
fn next_of(kept: &[&PgRow], more: bool) -> Result<Option<String>, sqlx::Error> {
    let Some(row) = kept.last().filter(|_| more) else {
        return Ok(None);
    };
    let micros: i64 = row.try_get("micros")?;
    let id: Uuid = row.try_get("id")?;
    Ok(Some(format!("{micros}-{id}")))
}

async fn fetch_list(pool: &PgPool, found: &Paging) -> Result<Listing, sqlx::Error> {
    let sql = format!(
        "select * from ({BOOK}) books_view
          where ($1::text is null or state = $1)
            and ($2::bigint is null or (micros, id) < ($2, $3::uuid))
            and ($5::text is null or position($5 in title_key) > 0)
          order by micros desc, id desc limit $4"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&found.state)
        .bind(found.after.map(|a| a.0))
        .bind(found.after.map(|a| a.1))
        .bind(found.limit + 1)
        .bind(&found.needle)
        .fetch_all(pool)
        .await?;
    let keep = usize::try_from(found.limit).unwrap_or(0);
    let more = rows.len() > keep;
    let kept: Vec<&PgRow> = rows.iter().take(keep).collect();
    let next = next_of(&kept, more)?;
    let items = kept
        .iter()
        .map(|row| view_of(row))
        .collect::<Result<_, _>>()?;
    Ok(Listing { items, next })
}

/// `GET /api/catalog/manage/books`: every book in every state, newest first; filter `state`.
async fn list_route(
    State(signed): State<Arc<SignedIn>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let found = paging(raw.as_deref())?;
    let listing = fetch_list(&signed.pool, &found).await?;
    Ok(private_json(StatusCode::OK, &listing))
}

#[derive(Serialize)]
struct VersionView {
    id: Uuid,
    version_no: i32,
    state: String,
    archived_reason: Option<String>,
    build_hash: String,
}

#[derive(Serialize)]
struct Detail {
    #[serde(flatten)]
    book: BookView,
    versions: Vec<VersionView>,
}

async fn versions_of(pool: &PgPool, book: Uuid) -> Result<Vec<VersionView>, sqlx::Error> {
    let rows: Vec<(Uuid, i32, String, Option<String>, String)> = sqlx::query_as(
        "select id, version_no, state, archived_reason, build_hash from book_versions
          where book_id = $1 order by version_no desc",
    )
    .bind(book)
    .fetch_all(pool)
    .await?;
    let version = |(id, version_no, state, archived_reason, build_hash)| VersionView {
        id,
        version_no,
        state,
        archived_reason,
        build_hash,
    };
    Ok(rows.into_iter().map(version).collect())
}

/// `GET /api/catalog/manage/books/{id}`: the book with its versions.
async fn detail_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let sql = format!("{BOOK} where b.id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&signed.pool)
        .await?
        .ok_or(Failure::NotFound)?;
    let versions = versions_of(&signed.pool, id).await?;
    let detail = Detail {
        book: view_of(&row)?,
        versions,
    };
    Ok(private_json(StatusCode::OK, &detail))
}

#[derive(Serialize)]
struct SourceView {
    source_url: String,
    source_key: String,
    first_linked_at: String,
}

/// `GET /api/catalog/manage/books/{id}/source`: the links to the book's sources, the only place
/// they are shown; `404` for an unknown book.
async fn source_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let known: Option<Uuid> = sqlx::query_scalar("select id from books where id = $1")
        .bind(id)
        .fetch_optional(&signed.pool)
        .await?;
    known.ok_or(Failure::NotFound)?;
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        r#"select source_url, source_key,
                  to_char(first_linked_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
             from book_sources where book_id = $1 order by first_linked_at, source_key"#,
    )
    .bind(id)
    .fetch_all(&signed.pool)
    .await?;
    let items: Vec<SourceView> = rows
        .into_iter()
        .map(|(source_url, source_key, first_linked_at)| SourceView {
            source_url,
            source_key,
            first_linked_at,
        })
        .collect();
    Ok(private_json(StatusCode::OK, &json!({ "items": items })))
}

/// What the book was before a change: its pointer and whether it was deleted.
struct Locked {
    current: Option<Uuid>,
    deleted: bool,
}

async fn lock(tx: &mut sqlx::PgConnection, book: Uuid) -> Result<Locked, Failure> {
    let row = sqlx::query(
        "select current_version_id, deleted_at is not null as deleted from books
          where id = $1 for update",
    )
    .bind(book)
    .fetch_optional(tx)
    .await?
    .ok_or(Failure::NotFound)?;
    Ok(Locked {
        current: row.try_get("current_version_id")?,
        deleted: row.try_get("deleted")?,
    })
}

/// What a change tells the outside: the event type, the audit action, the book, its version
/// and why.
pub(crate) struct Change {
    pub(crate) kind: &'static str,
    pub(crate) action: &'static str,
    pub(crate) book: Uuid,
    pub(crate) version: Option<Uuid>,
    pub(crate) reason: &'static str,
}

async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    change: &Change,
    (actor, now): (&str, Instant),
) -> Result<(), sqlx::Error> {
    hold_order(tx).await?;
    let payload = json!({
        "book_id": change.book, "version_id": change.version, "reason": change.reason,
    });
    insert_event(tx, (change.kind, change.book, &payload), now).await?;
    insert_audit(tx, change, (actor, now)).await
}

/// One outbox row; the caller holds the order lock (`hold_order`).
pub(crate) async fn insert_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    (kind, book, payload): (&str, Uuid, &serde_json::Value),
    now: Instant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into events (id, type, v, subject_id, request_id, payload, at)
         values ($1, $2, 1, $3, null, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(book)
    .bind(payload)
    .bind(now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The audit row of a change.
pub(crate) async fn insert_audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    change: &Change,
    (actor, now): (&str, Instant),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into audit_log (at, actor, action, target, details) values ($1, $2, $3, $4, $5)",
    )
    .bind(now.to_offset_date_time())
    .bind(actor)
    .bind(change.action)
    .bind(change.book.to_string())
    .bind(json!({ "book_id": change.book, "version_id": change.version }))
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// Archives the version and clears the book's pointer.
async fn archive_rows(
    tx: &mut sqlx::PgConnection,
    (book, version): (Uuid, Uuid),
    at: sqlx::types::time::OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update book_versions set state = 'archived', archived_reason = 'unpublished',
                state_changed_at = $2 where id = $1 and state = 'published'",
    )
    .bind(version)
    .bind(at)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update books set current_version_id = null, updated_at = $2, revision = revision + 1
          where id = $1",
    )
    .bind(book)
    .bind(at)
    .execute(tx)
    .await
    .map(drop)
}

async fn archive(pool: &PgPool, book: Uuid, (actor, now): (&str, Instant)) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let before = lock(&mut tx, book).await?;
    let version = before
        .current
        .filter(|_| !before.deleted)
        .ok_or(Failure::InvalidTransition)?;
    archive_rows(&mut tx, (book, version), now.to_offset_date_time()).await?;
    reindex(&mut tx, book).await?;
    let change = Change {
        kind: "book.unpublished",
        action: "book.archive",
        book,
        version: Some(version),
        reason: "archived",
    };
    record(&mut tx, &change, (actor, now)).await?;
    tx.commit().await?;
    Ok(())
}

async fn soft_delete(
    pool: &PgPool,
    (book, user): (Uuid, Uuid),
    (actor, now): (&str, Instant),
) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let before = lock(&mut tx, book).await?;
    if before.deleted {
        return Ok(());
    }
    sqlx::query(
        "update books set deleted_at = $2, deleted_by = $3, updated_at = $2,
                revision = revision + 1 where id = $1",
    )
    .bind(book)
    .bind(now.to_offset_date_time())
    .bind(user)
    .execute(&mut *tx)
    .await?;
    reindex(&mut tx, book).await?;
    if before.current.is_some() {
        let change = Change {
            kind: "book.unpublished",
            action: "book.delete",
            book,
            version: before.current,
            reason: "deleted",
        };
        record(&mut tx, &change, (actor, now)).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// `POST /api/catalog/manage/books/{id}/archive`: unpublish; `409 invalid_transition` when the
/// book is not published.
async fn archive_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = operator(&headers, &signed).await?;
    let actor = format!("user:{user}");
    archive(&signed.pool, id, (&actor, signed.clock.now())).await?;
    one(&signed.pool, id).await
}

/// `DELETE /api/catalog/manage/books/{id}`: soft delete; a book already deleted is `204` again.
async fn delete_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, Failure> {
    let user = operator(&headers, &signed).await?;
    let actor = format!("user:{user}");
    soft_delete(&signed.pool, (id, user), (&actor, signed.clock.now())).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn one(pool: &PgPool, id: Uuid) -> Result<Response, Failure> {
    let sql = format!("{BOOK} where b.id = $1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_one(pool)
        .await?;
    Ok(private_json(StatusCode::OK, &view_of(&row)?))
}
