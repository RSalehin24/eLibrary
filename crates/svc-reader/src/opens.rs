//! The `opens` audit table and the per-user open limit (REQ-RDR-011; INV-RDR-011): every open and
//! redemption leaves one insert-only row without the ticket secret.

use std::time::Duration;

use platform_time::Instant;
use sqlx::PgPool;
use uuid::Uuid;

/// Opens one user may start per hour (limits table).
pub const OPENS_PER_HOUR: i64 = 30;
const WINDOW: Duration = Duration::from_secs(3600);

/// What happened to an open or a redemption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    TicketIssued,
    Redeemed,
    Denied,
    CopyUnavailable,
    Expired,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Self::TicketIssued => "ticket_issued",
            Self::Redeemed => "redeemed",
            Self::Denied => "denied",
            Self::CopyUnavailable => "copy_unavailable",
            Self::Expired => "expired",
        }
    }
}

/// One audit row.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Open<'a> {
    pub user: Uuid,
    pub book: Uuid,
    pub version: Uuid,
    pub ticket: Option<Uuid>,
    pub outcome: Outcome,
    pub reason: Option<&'a str>,
}

pub(crate) async fn record(pool: &PgPool, open: Open<'_>, now: Instant) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into opens (at, user_id, book_id, version_id, ticket_id, outcome, reason)
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(now.to_offset_date_time())
    .bind(open.user)
    .bind(open.book)
    .bind(open.version)
    .bind(open.ticket)
    .bind(open.outcome.name())
    .bind(open.reason)
    .execute(pool)
    .await
    .map(drop)
}

/// Seconds until the user may open again, or `None` while under the limit. Counts the opens
/// started in the last hour (tickets issued, denials and unavailable copies, not redemptions).
pub(crate) async fn wait_for(
    pool: &PgPool,
    user: Uuid,
    now: Instant,
) -> Result<Option<u64>, sqlx::Error> {
    let since = now
        .unix_seconds()
        .saturating_sub(i64::try_from(WINDOW.as_secs()).unwrap_or(3600));
    let times: Vec<i64> = sqlx::query_scalar(
        "select extract(epoch from at)::bigint from opens
         where user_id = $1 and at > to_timestamp($2)
           and outcome in ('ticket_issued', 'denied', 'copy_unavailable')
         order by at desc limit $3",
    )
    .bind(user)
    .bind(since)
    .bind(OPENS_PER_HOUR)
    .fetch_all(pool)
    .await?;
    let oldest = usize::try_from(OPENS_PER_HOUR - 1)
        .ok()
        .and_then(|last| times.get(last).copied());
    Ok(oldest.map(|at| {
        let frees = at + i64::try_from(WINDOW.as_secs()).unwrap_or(3600);
        u64::try_from(frees - now.unix_seconds())
            .unwrap_or(1)
            .max(1)
    }))
}

/// What the book route needs to know about a ticket's open: its user, book and version.
pub(crate) async fn issued(
    pool: &PgPool,
    ticket: Uuid,
) -> Result<Option<(Uuid, Uuid, Uuid)>, sqlx::Error> {
    sqlx::query_as(
        "select user_id, book_id, version_id from opens
         where ticket_id = $1 and outcome = 'ticket_issued'",
    )
    .bind(ticket)
    .fetch_optional(pool)
    .await
}
