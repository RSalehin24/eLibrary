//! `POST /api/ingestion/requests` (ingestion contract, "Requests"): the operator names a source
//! address, and one transaction creates the request, its `scrape` job, the audit and console
//! rows and the idempotency record. No pipeline work runs here (REQ-ING-005): the worker picks
//! the job up.

use std::time::Duration;

use platform_time::Instant;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::requests::{NewRequest, RequestError, Source, create};

/// The scrape job's attempt limit (automation default, ingestion contract).
const SCRAPE_ATTEMPTS: i32 = 3;
/// How long an `Idempotency-Key` is remembered (HTTP conventions).
const WINDOW: Duration = Duration::from_hours(24);
/// Advisory lock class for the (actor, key) pair; the second key is a hash of the pair.
const KEY_LOCK_CLASS: i32 = 0x4944_454d;

/// What the operator asked for, after validation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ask<'a> {
    pub actor: &'a str,
    pub key: &'a str,
    pub url_key: &'a str,
}

/// How the creation ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Created {
    New(Uuid),
    /// The same key and source were used before; the first request.
    Replayed(Uuid),
    /// The key was used for another source.
    KeyReused,
    /// Another request for this source is still active.
    Busy,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CreateError {
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    #[error(transparent)]
    Request(RequestError),
}

async fn replayed(
    tx: &mut Transaction<'_, Postgres>,
    ask: &Ask<'_>,
    now: Instant,
) -> Result<Option<Created>, sqlx::Error> {
    let oldest = now.to_offset_date_time() - WINDOW;
    sqlx::query(
        "delete from request_idempotency where actor = $1 and key = $2 and created_at <= $3",
    )
    .bind(ask.actor)
    .bind(ask.key)
    .bind(oldest)
    .execute(&mut **tx)
    .await?;
    let row: Option<(String, Uuid)> = sqlx::query_as(
        "select url_key, request_id from request_idempotency where actor = $1 and key = $2",
    )
    .bind(ask.actor)
    .bind(ask.key)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|earlier| verdict(earlier, ask)))
}

/// The earlier request of a key: a replay for the same source, else a reused key.
fn verdict((url_key, id): (String, Uuid), ask: &Ask<'_>) -> Created {
    if url_key == ask.url_key {
        Created::Replayed(id)
    } else {
        Created::KeyReused
    }
}

fn new_request(ask: &Ask<'_>) -> NewRequest {
    NewRequest {
        id: Uuid::now_v7(),
        source: Source::Url,
        url_key: ask.url_key.to_owned(),
        origin: "operator",
        requested_by: ask.actor.to_owned(),
        intent: "create",
        book_id: Uuid::now_v7(),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (Uuid::now_v7(), SCRAPE_ATTEMPTS),
    }
}

async fn remember(
    tx: &mut Transaction<'_, Postgres>,
    (ask, id): (&Ask<'_>, Uuid),
    now: Instant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into request_idempotency (actor, key, url_key, request_id, created_at)
         values ($1, $2, $3, $4, $5)",
    )
    .bind(ask.actor)
    .bind(ask.key)
    .bind(ask.url_key)
    .bind(id)
    .bind(now.to_offset_date_time())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Creates the request, or reports why not. A busy source or a reused key writes nothing.
///
/// # Errors
/// A database failure, which writes nothing.
pub(crate) async fn start(
    pool: &PgPool,
    ask: &Ask<'_>,
    now: Instant,
) -> Result<Created, CreateError> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1, hashtext($2))")
        .bind(KEY_LOCK_CLASS)
        .bind(format!("{}\u{1f}{}", ask.actor, ask.key))
        .execute(&mut *tx)
        .await?;
    if let Some(earlier) = replayed(&mut tx, ask, now).await? {
        return Ok(earlier);
    }
    let new = new_request(ask);
    match create(&mut tx, now, &new).await {
        Ok(()) => {}
        Err(RequestError::ActiveRequestExists) => return Ok(Created::Busy),
        Err(RequestError::Sql(error)) => return Err(CreateError::Sql(error)),
        Err(other) => return Err(CreateError::Request(other)),
    }
    remember(&mut tx, (ask, new.id), now).await?;
    tx.commit().await?;
    Ok(Created::New(new.id))
}

/// The id of the active request for this source, for the `conflict` answer.
///
/// # Errors
/// A database failure.
pub(crate) async fn active_for(pool: &PgPool, url_key: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select id from requests where url_key = $1
         and status in ('queued', 'running', 'awaiting_credential', 'needs_review')",
    )
    .bind(url_key)
    .fetch_optional(pool)
    .await
}
