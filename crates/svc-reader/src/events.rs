//! Pulls catalog events one page per transaction. The cursor moves in the same transaction as the
//! changes it covers, so a failed page is read again and idempotent handlers make the second read
//! a no-op (REQ-RDR-024).

use std::time::Duration;

use platform_internal_http::{Caller, SignedCall};
use platform_time::Instant;
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;
use thiserror::Error;

use crate::copies::{apply, change_of};

const PAGE_LIMIT: u32 = 100;
const MAX_PAGES: usize = 20;
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const SOURCE: &str = "catalog";
/// The cursor name of identity's feed (`event_cursors.source`).
pub(crate) const IDENTITY: &str = "identity";

/// What a pull needs: the database, the signed caller and catalog's base URL.
#[derive(Clone, Copy)]
pub struct Hub<'a> {
    pub pool: &'a PgPool,
    pub caller: &'a Caller,
    pub catalog_base: &'a str,
}

/// What one pull changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PullReport {
    /// Events that altered a copy.
    pub changed: usize,
    pub cursor: i64,
}

/// Why a pull failed; nothing was changed.
#[derive(Debug, Error)]
pub enum PullError {
    #[error("catalog did not answer")]
    Unreachable,
    #[error("catalog answered with status {0}")]
    Status(u16),
    #[error("the event page could not be read")]
    Malformed,
    #[error("the database failed")]
    Database(#[from] sqlx::Error),
}

#[derive(Deserialize)]
pub(crate) struct Page {
    pub(crate) events: Vec<Event>,
    pub(crate) next: i64,
}

#[derive(Deserialize)]
pub(crate) struct Event {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) v: i64,
    pub(crate) payload: Value,
}

/// Reads one page after the stored cursor and applies it.
///
/// # Errors
/// [`PullError`] when catalog fails or answers badly, or the database fails.
pub async fn pull_once(hub: Hub<'_>, now: Instant) -> Result<PullReport, PullError> {
    let cursor = stored_cursor(hub.pool, SOURCE).await?;
    let page = fetch(hub.caller, (hub.catalog_base, SOURCE), (cursor, now)).await?;
    let mut transaction = hub.pool.begin().await?;
    let mut changed = 0;
    for event in &page.events {
        changed += usize::from(apply_event(&mut transaction, now, event).await?);
    }
    let cursor = advance(&mut transaction, (SOURCE, now), page.next).await?;
    transaction.commit().await?;
    Ok(PullReport { changed, cursor })
}

async fn apply_event(
    connection: &mut sqlx::PgConnection,
    now: Instant,
    event: &Event,
) -> Result<bool, sqlx::Error> {
    match change_of(&event.kind, event.v, &event.payload) {
        Some(change) => apply(connection, now, &change).await,
        None => Ok(false),
    }
}

/// Repeats [`pull_once`] until the cursor stops moving or 20 pages were read; returns the number
/// of events that changed a copy.
///
/// # Errors
/// The first [`PullError`]; pages already applied stay applied.
pub async fn pull_all(hub: Hub<'_>, now: Instant) -> Result<usize, PullError> {
    let mut total = 0;
    let mut pages = 0;
    let mut more = true;
    while more && pages < MAX_PAGES {
        let before = stored_cursor(hub.pool, SOURCE).await?;
        let report = pull_once(hub, now).await?;
        total += report.changed;
        more = report.cursor > before;
        pages += 1;
    }
    Ok(total)
}

pub(crate) async fn stored_cursor(pool: &PgPool, source: &str) -> Result<i64, PullError> {
    let found: Option<i64> =
        sqlx::query_scalar("select cursor from event_cursors where source = $1")
            .bind(source)
            .fetch_optional(pool)
            .await?;
    Ok(found.unwrap_or(0))
}

/// One page of `source`'s feed at `base`, after `cursor`.
pub(crate) async fn fetch(
    caller: &Caller,
    (base, source): (&str, &str),
    (cursor, now): (i64, Instant),
) -> Result<Page, PullError> {
    let url = format!("{base}/internal/events?after={cursor}&limit={PAGE_LIMIT}");
    let reply = caller
        .call(SignedCall {
            method: axum::http::Method::GET,
            url: &url,
            callee: source,
            timeout: CALL_TIMEOUT,
            now,
            body: None,
        })
        .await
        .map_err(|_| PullError::Unreachable)?;
    if reply.status.as_u16() != 200 {
        return Err(PullError::Status(reply.status.as_u16()));
    }
    serde_json::from_slice(&reply.body).map_err(|_| PullError::Malformed)
}

/// Stores the cursor, never moving it backwards; returns the stored value.
pub(crate) async fn advance(
    connection: &mut sqlx::PgConnection,
    (source, now): (&str, Instant),
    next: i64,
) -> Result<i64, PullError> {
    let stored: i64 = sqlx::query_scalar(
        "insert into event_cursors (source, cursor, updated_at) values ($1, greatest($2, 0), $3)
         on conflict (source) do update
             set cursor = greatest(event_cursors.cursor, excluded.cursor), updated_at = excluded.updated_at
         returning cursor",
    )
    .bind(source)
    .bind(next)
    .bind(now.to_offset_date_time())
    .fetch_one(connection)
    .await?;
    Ok(stored)
}
