//! Tells catalog how each Kindle delivery ended (`POST /internal/kindle-requests/{id}/status`,
//! REQ-NTF-009). Only final outcomes are reported (catalog starts at `queued`). A report is sent
//! again every minute until catalog takes it; catalog is idempotent by request id and status. A
//! report never changes the delivery state.

use std::time::Duration;

use platform_time::Instant;
use sqlx::PgPool;
use uuid::Uuid;

use crate::kindle_peers::{Ack, Down, Peers, Report};
use crate::preflight::Reason;
use crate::sender::millis;

const BATCH: i64 = 20;
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// What the reporter needs.
#[derive(Clone, Copy)]
pub struct Deps<'a> {
    pub pool: &'a PgPool,
    pub peers: Peers<'a>,
}

/// A delivery that ended and has not been acknowledged.
struct Ended {
    id: Uuid,
    state: String,
    reason: Option<String>,
    class: Option<String>,
}

/// Reports every unacknowledged final delivery that is due. Returns how many catalog took.
///
/// # Errors
/// A database error; a failed call only schedules the next try.
pub async fn report_due(deps: Deps<'_>, now: Instant) -> Result<usize, sqlx::Error> {
    let mut taken = 0;
    for row in due(deps.pool, now).await? {
        taken += usize::from(report_one(deps, &row, now).await?);
    }
    Ok(taken)
}

/// Sends one report; `true` when catalog stored it.
async fn report_one(deps: Deps<'_>, row: &Ended, now: Instant) -> Result<bool, sqlx::Error> {
    let answer = deps.peers.report((row.id, &report_for(row)), now).await;
    match answer {
        Ok(Ack::Stored) => acknowledge(deps.pool, row.id, now).await.map(|()| true),
        Ok(Ack::Refused) => refused(deps.pool, row.id, now).await.map(|()| false),
        Err(Down) => postpone(deps.pool, row.id, now).await.map(|()| false),
    }
}

async fn refused(pool: &PgPool, id: Uuid, now: Instant) -> Result<(), sqlx::Error> {
    tracing::warn!(delivery = %id, "catalog refused a status report; it is not sent again");
    acknowledge(pool, id, now).await
}

async fn due(pool: &PgPool, now: Instant) -> Result<Vec<Ended>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (Uuid, String, Option<String>, Option<String>)>(
        "select id, state, reason, error_class from kindle_deliveries
          where state in ('sent', 'rejected', 'failed') and reported_at is null
            and next_report_at <= to_timestamp($1::bigint / 1000.0)
          order by next_report_at limit $2",
    )
    .bind(millis(now))
    .bind(BATCH)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, state, reason, class)| Ended {
            id,
            state,
            reason,
            class,
        })
        .collect())
}

/// `sent` stays `sent`; a rejection and a failure both report `failed` with their class and
/// typed reason (notify contract, "Status mapping").
fn report_for(row: &Ended) -> Report {
    if row.state == "sent" {
        return Report {
            status: "sent",
            error_class: None,
            reason: None,
        };
    }
    Report {
        status: "failed",
        error_class: Some(class_of(row.class.as_deref())),
        reason: row
            .reason
            .as_deref()
            .and_then(Reason::parse)
            .map(Reason::as_str),
    }
}

/// A stored class we cannot read counts as permanent: nothing is retried on a guess.
fn class_of(stored: Option<&str>) -> &'static str {
    match stored {
        Some("retryable") => "retryable",
        _ => "permanent",
    }
}

async fn acknowledge(pool: &PgPool, id: Uuid, now: Instant) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update kindle_deliveries set reported_at = to_timestamp($2::bigint / 1000.0) where id = $1",
    )
    .bind(id)
    .bind(millis(now))
    .execute(pool)
    .await
    .map(drop)
}

async fn postpone(pool: &PgPool, id: Uuid, now: Instant) -> Result<(), sqlx::Error> {
    let next = now.checked_add(RETRY_AFTER).unwrap_or(now);
    sqlx::query(
        "update kindle_deliveries set next_report_at = to_timestamp($2::bigint / 1000.0) where id = $1",
    )
    .bind(id)
    .bind(millis(next))
    .execute(pool)
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(state: &str, reason: Option<&str>, class: Option<&str>) -> Ended {
        Ended {
            id: Uuid::nil(),
            state: state.to_owned(),
            reason: reason.map(str::to_owned),
            class: class.map(str::to_owned),
        }
    }

    #[test]
    fn sent_carries_nothing_else() {
        let report = report_for(&ended("sent", None, None));
        assert_eq!(
            (report.status, report.error_class, report.reason),
            ("sent", None, None)
        );
    }

    #[test]
    fn rejections_and_failures_both_report_failed_with_class_and_reason() {
        let rejected = report_for(&ended("rejected", Some("too_large"), Some("permanent")));
        assert_eq!(
            (rejected.status, rejected.error_class, rejected.reason),
            ("failed", Some("permanent"), Some("too_large"))
        );
        let failed = report_for(&ended("failed", Some("smtp_failed"), Some("retryable")));
        assert_eq!(
            (failed.status, failed.error_class, failed.reason),
            ("failed", Some("retryable"), Some("smtp_failed"))
        );
    }

    #[test]
    fn a_failure_without_a_reason_or_with_unknown_values_stays_valid() {
        let denied = report_for(&ended("rejected", None, Some("permanent")));
        assert_eq!(
            (denied.error_class, denied.reason),
            (Some("permanent"), None)
        );
        let odd = report_for(&ended("failed", Some("weird"), None));
        assert_eq!((odd.error_class, odd.reason), (Some("permanent"), None));
    }
}
