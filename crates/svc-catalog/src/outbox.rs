//! The event outbox (events contract, ADR-0022): rows written in the transaction of the change
//! and pulled by consumers with `GET /internal/events?after=<cursor>`.
//!
//! A `bigserial` cursor is taken at insert, not at commit, so without care a consumer could see
//! cursor 6 before cursor 5 commits and pass 5 for good. Every transaction that writes events
//! first takes [`ORDER_LOCK`] until it commits, so cursors become visible in ascending order.

use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

/// Key of the transaction-level advisory lock that orders event writers.
pub const ORDER_LOCK: i64 = 0x6361_745f_6576_656e;

/// One event as the contract's envelope has it.
#[derive(Debug, Serialize)]
pub(crate) struct Envelope {
    cursor: i64,
    id: Uuid,
    #[serde(rename = "type")]
    kind: String,
    v: i32,
    /// UTC, RFC 3339 with milliseconds.
    at: String,
    subject_id: Option<Uuid>,
    request_id: Option<String>,
    payload: Value,
}

#[derive(Debug, Serialize)]
pub(crate) struct EventPage {
    events: Vec<Envelope>,
    /// The cursor to pull after next; unchanged when the page is empty.
    next: i64,
}

/// Holds the order lock until the transaction ends; call before the first event insert, after
/// every other lock the transaction takes, so no lock is ever waited for while holding it.
pub(crate) async fn hold_order(tx: &mut Transaction<'_, Postgres>) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(ORDER_LOCK)
        .execute(&mut **tx)
        .await
        .map(drop)
}

/// Events after `after`, ascending, at most `limit` (validated by the caller).
pub(crate) async fn after(pool: &PgPool, after: i64, limit: i64) -> Result<EventPage, sqlx::Error> {
    let rows = sqlx::query(
        r#"select cursor, id, type, v, subject_id, request_id, payload::text as payload,
                  to_char(at at time zone 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"') as at
           from events where cursor > $1 order by cursor limit $2"#,
    )
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let events = rows.iter().map(envelope).collect::<Result<Vec<_>, _>>()?;
    let next = events.last().map_or(after, |event| event.cursor);
    Ok(EventPage { events, next })
}

fn envelope(row: &PgRow) -> Result<Envelope, sqlx::Error> {
    let payload: String = row.try_get("payload")?;
    Ok(Envelope {
        cursor: row.try_get("cursor")?,
        id: row.try_get("id")?,
        kind: row.try_get("type")?,
        v: row.try_get("v")?,
        at: row.try_get("at")?,
        subject_id: row.try_get("subject_id")?,
        request_id: row.try_get("request_id")?,
        payload: serde_json::from_str(&payload)
            .map_err(|error| sqlx::Error::Decode(error.into()))?,
    })
}
