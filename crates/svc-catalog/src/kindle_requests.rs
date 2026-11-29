//! SQL for the Kindle requests a signed-in user makes (`POST /api/catalog/books/{slug}/kindle`,
//! `GET /api/catalog/books/{slug}/kindle-requests`; INV-CAT-029). A request row, its audit row and
//! the `kindle.requested` event are written in one transaction; a limit breach writes nothing.
//! Requests of one user are decided in turn under a per-user lock, so the rate limit and the
//! idempotency key hold under concurrent sends.

use platform_time::Instant;
use serde::Serialize;
use serde_json::json;
use sqlx::{PgExecutor, PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

use crate::outbox;
use crate::slug::SlugParam;

/// Requests per user in [`WINDOW_SECONDS`] (files.md, provisional, C-6).
pub(crate) const MAX_PER_WINDOW: i64 = 10;
const WINDOW_SECONDS: i64 = 3600;
/// Class of the two-key advisory lock that orders one user's requests; the two-key space never
/// meets the one-key locks (`ORDER_LOCK`, `SWEEP_LOCK`).
const USER_LOCK_CLASS: i32 = 0x6b69_6e64;
/// The newest requests the list shows.
const LIST_LIMIT: i64 = 50;

/// A visible book's current version and its EPUB size.
pub(crate) struct Target {
    pub(crate) book_id: Uuid,
    pub(crate) version_id: Uuid,
    pub(crate) epub_bytes: i64,
}

/// One request to create, as checked by the route.
pub(crate) struct NewRequest<'a> {
    pub(crate) user_id: Uuid,
    pub(crate) target: &'a Target,
    pub(crate) address_index: i16,
    pub(crate) idempotency_key: &'a str,
    pub(crate) request_id: Option<&'a str>,
    pub(crate) now: Instant,
}

/// What a create did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Created {
    New(Uuid),
    /// The key was used before for the same book and address: the first request's id.
    Replayed(Uuid),
}

#[derive(Debug)]
pub(crate) enum CreateError {
    /// The key was used before for another book or address.
    KeyReused,
    /// The user reached the limit; seconds until the oldest request in the window ages out.
    RateLimited(u64),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for CreateError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// One of the user's requests as the Files tab shows it.
#[derive(Debug, Serialize)]
pub(crate) struct Item {
    request_id: Uuid,
    address_index: i16,
    /// UTC, RFC 3339 with milliseconds.
    requested_at: String,
    status: String,
    error_class: Option<String>,
    reason: Option<String>,
}

/// The visible book at its current slug, with the current version's EPUB.
pub(crate) async fn target(pool: &PgPool, slug: &SlugParam) -> Result<Option<Target>, sqlx::Error> {
    let row = sqlx::query(
        "select v.book_id, v.version_id, a.size_bytes from visible_books v
         join assets a on a.version_id = v.version_id and a.kind = 'epub' where v.slug = $1",
    )
    .bind(slug.as_str())
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(Target {
            book_id: row.try_get("book_id")?,
            version_id: row.try_get("version_id")?,
            epub_bytes: row.try_get("size_bytes")?,
        })
    })
    .transpose()
}

/// The earlier answer for this key, if the key was used.
///
/// # Errors
/// [`CreateError::KeyReused`] for a key used with another book or address.
pub(crate) async fn replayed<'e>(
    executor: impl PgExecutor<'e>,
    request: &NewRequest<'_>,
) -> Result<Option<Created>, CreateError> {
    let row = sqlx::query(
        "select id, book_id, address_index from kindle_requests
         where user_id = $1 and idempotency_key = $2",
    )
    .bind(request.user_id)
    .bind(request.idempotency_key)
    .fetch_optional(executor)
    .await?;
    row.map(|row| same_request(&row, request)).transpose()
}

fn same_request(row: &PgRow, request: &NewRequest<'_>) -> Result<Created, CreateError> {
    let book: Uuid = row.try_get("book_id")?;
    let index: i16 = row.try_get("address_index")?;
    if book == request.target.book_id && index == request.address_index {
        Ok(Created::Replayed(row.try_get("id")?))
    } else {
        Err(CreateError::KeyReused)
    }
}

/// Creates the request, its audit row and its event in one transaction.
///
/// # Errors
/// A reused key, the rate limit, or a database failure; none of them writes anything.
pub(crate) async fn create(
    pool: &PgPool,
    request: &NewRequest<'_>,
) -> Result<Created, CreateError> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1, hashtext($2::text))")
        .bind(USER_LOCK_CLASS)
        .bind(request.user_id)
        .execute(&mut *tx)
        .await?;
    // why: a send with the same key may have committed while this one waited for the lock.
    if let Some(earlier) = replayed(&mut *tx, request).await? {
        return Ok(earlier);
    }
    limit(&mut tx, request).await?;
    let id = Uuid::now_v7();
    insert_request(&mut tx, request, id).await?;
    insert_audit(&mut tx, request, id).await?;
    outbox::hold_order(&mut tx).await?;
    insert_event(&mut tx, request, id).await?;
    tx.commit().await?;
    Ok(Created::New(id))
}

/// Refuses a request past the per-user limit, with the wait until a slot frees.
async fn limit(
    tx: &mut Transaction<'_, Postgres>,
    request: &NewRequest<'_>,
) -> Result<(), CreateError> {
    let now = request.now.unix_seconds();
    let start = Instant::from_unix_seconds(now.saturating_sub(WINDOW_SECONDS)).ok_or(
        CreateError::Database(sqlx::Error::Protocol("bad window".into())),
    )?;
    let row = sqlx::query(
        "select count(*) as used, floor(min(extract(epoch from requested_at)))::bigint as oldest
         from kindle_requests where user_id = $1 and requested_at > $2",
    )
    .bind(request.user_id)
    .bind(start.to_offset_date_time())
    .fetch_one(&mut **tx)
    .await?;
    let used: i64 = row.try_get("used")?;
    if used < MAX_PER_WINDOW {
        return Ok(());
    }
    let oldest: Option<i64> = row.try_get("oldest")?;
    let wait = oldest.map_or(WINDOW_SECONDS, |oldest| {
        oldest.saturating_add(WINDOW_SECONDS).saturating_sub(now)
    });
    Err(CreateError::RateLimited(
        u64::try_from(wait.max(1)).unwrap_or(1),
    ))
}

async fn insert_request(
    tx: &mut Transaction<'_, Postgres>,
    request: &NewRequest<'_>,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into kindle_requests (id, user_id, book_id, version_id, address_index,
             requested_at, status_at, idempotency_key)
         values ($1, $2, $3, $4, $5, $6, $6, $7)",
    )
    .bind(id)
    .bind(request.user_id)
    .bind(request.target.book_id)
    .bind(request.target.version_id)
    .bind(request.address_index)
    .bind(request.now.to_offset_date_time())
    .bind(request.idempotency_key)
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn insert_audit(
    tx: &mut Transaction<'_, Postgres>,
    request: &NewRequest<'_>,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    let details = json!({
        "book_id": request.target.book_id, "version_id": request.target.version_id,
        "address_index": request.address_index,
    });
    sqlx::query(
        "insert into audit_log (at, actor, action, target, details)
         values ($1, $2, 'kindle.request', $3, $4)",
    )
    .bind(request.now.to_offset_date_time())
    .bind(format!("user:{}", request.user_id))
    .bind(id.to_string())
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn insert_event(
    tx: &mut Transaction<'_, Postgres>,
    request: &NewRequest<'_>,
    id: Uuid,
) -> Result<(), sqlx::Error> {
    // The address itself is read from identity at send time and never copied here.
    let payload = json!({
        "request_id": id, "user_id": request.user_id, "book_id": request.target.book_id,
        "version_id": request.target.version_id, "address_index": request.address_index,
    });
    sqlx::query(
        "insert into events (id, type, v, subject_id, request_id, payload, at)
         values ($1, 'kindle.requested', 1, $2, $3, $4, $5)",
    )
    .bind(Uuid::now_v7())
    .bind(request.user_id)
    .bind(request.request_id)
    .bind(payload)
    .bind(request.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The user's newest requests for `book`, newest first, at most [`LIST_LIMIT`].
pub(crate) async fn own(pool: &PgPool, user: Uuid, book: Uuid) -> Result<Vec<Item>, sqlx::Error> {
    let rows = sqlx::query(
        r#"select id, address_index, status, error_class, reason,
                  to_char(requested_at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')
                      as requested_at
           from kindle_requests where user_id = $1 and book_id = $2
           order by requested_at desc, id desc limit $3"#,
    )
    .bind(user)
    .bind(book)
    .bind(LIST_LIMIT)
    .fetch_all(pool)
    .await?;
    rows.iter().map(item_of).collect()
}

fn item_of(row: &PgRow) -> Result<Item, sqlx::Error> {
    Ok(Item {
        request_id: row.try_get("id")?,
        address_index: row.try_get("address_index")?,
        requested_at: row.try_get("requested_at")?,
        status: row.try_get("status")?,
        error_class: row.try_get("error_class")?,
        reason: row.try_get("reason")?,
    })
}
