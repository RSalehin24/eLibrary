//! The Kindle delivery status notify reports back (`POST /internal/kindle-requests/{id}/status`,
//! INV-CAT-029). A request starts `queued` and ends `sent` or `failed`; the first final report
//! wins. A repeated report is a no-op (idempotent by request id and status), a late `queued` never
//! moves a request back, and a final status never turns into the other one.

use platform_time::Instant;
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// The request body as sent; unknown fields are refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatusBody {
    status: String,
    error_class: Option<String>,
    reason: Option<String>,
}

/// A checked report: `failed` carries its error class and maybe a typed reason, the others
/// carry neither (notify contract, "Notify states map to the reported status").
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    status: &'static str,
    error_class: Option<&'static str>,
    reason: Option<&'static str>,
}

const STATUSES: &[&str] = &["queued", "sent", "failed"];
const CLASSES: &[&str] = &["retryable", "permanent"];
const REASONS: &[&str] = &[
    "unsupported_format",
    "too_large",
    "no_address",
    "sender_not_approved",
    "smtp_failed",
];

fn known(set: &[&'static str], text: &str) -> Option<&'static str> {
    set.iter().copied().find(|item| *item == text)
}

impl Report {
    /// The report, or the field that is wrong.
    pub(crate) fn parse(body: &StatusBody) -> Result<Self, &'static str> {
        let status = known(STATUSES, &body.status).ok_or("status")?;
        let report = Self {
            status,
            error_class: optional(CLASSES, body.error_class.as_deref(), "error_class")?,
            reason: optional(REASONS, body.reason.as_deref(), "reason")?,
        };
        consistent(report)
    }
}

/// `None` stays absent; a present value must be one of `set`, or `field` is refused.
fn optional(
    set: &[&'static str],
    text: Option<&str>,
    field: &'static str,
) -> Result<Option<&'static str>, &'static str> {
    text.map(|text| known(set, text).ok_or(field)).transpose()
}

fn consistent(report: Report) -> Result<Report, &'static str> {
    let failed = report.status == "failed";
    if failed != report.error_class.is_some() {
        return Err("error_class");
    }
    if !failed && report.reason.is_some() {
        return Err("reason");
    }
    Ok(report)
}

/// What a report does to the stored status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Already there, or a late `queued` after a final status: nothing changes.
    Keep,
    Move,
    /// A final status cannot become the other final status.
    Refuse,
}

pub(crate) fn step(current: &str, reported: &str) -> Step {
    match (current, reported) {
        _ if current == reported => Step::Keep,
        ("queued", _) => Step::Move,
        (_, "queued") => Step::Keep,
        _ => Step::Refuse,
    }
}

/// The stored status after a report; the reply body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Stored {
    request_id: Uuid,
    status: String,
    error_class: Option<String>,
    reason: Option<String>,
}

#[derive(Debug)]
pub(crate) enum ReportError {
    Unknown,
    FinalStatus,
    Database(sqlx::Error),
}

impl From<sqlx::Error> for ReportError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

/// One report for one request, at the time it arrived.
pub(crate) struct Delivery<'a> {
    pub(crate) request_id: Uuid,
    pub(crate) report: &'a Report,
    pub(crate) now: Instant,
}

/// Applies a report under a row lock, so two reports for one request are decided in turn.
///
/// # Errors
/// An unknown request, a final status that would change, or a database failure.
pub(crate) async fn apply(pool: &PgPool, delivery: &Delivery<'_>) -> Result<Stored, ReportError> {
    let Delivery {
        request_id, report, ..
    } = *delivery;
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "select status, error_class, reason from kindle_requests where id = $1 for update",
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ReportError::Unknown)?;
    let current = Stored {
        request_id,
        status: row.try_get("status")?,
        error_class: row.try_get("error_class")?,
        reason: row.try_get("reason")?,
    };
    match step(&current.status, report.status) {
        Step::Keep => Ok(current),
        Step::Refuse => Err(ReportError::FinalStatus),
        Step::Move => record(tx, delivery).await,
    }
}

async fn record(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    delivery: &Delivery<'_>,
) -> Result<Stored, ReportError> {
    let Delivery {
        request_id,
        report,
        now,
    } = *delivery;
    sqlx::query(
        "update kindle_requests set status = $2, error_class = $3, reason = $4, status_at = $5
         where id = $1",
    )
    .bind(request_id)
    .bind(report.status)
    .bind(report.error_class)
    .bind(report.reason)
    .bind(now.to_offset_date_time())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Stored {
        request_id,
        status: report.status.to_owned(),
        error_class: report.error_class.map(str::to_owned),
        reason: report.reason.map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Report, StatusBody, Step, step};

    fn parse(body: Value) -> Result<Report, &'static str> {
        let parsed: StatusBody = serde_json::from_value(body).map_err(|_| "body")?;
        Report::parse(&parsed)
    }

    #[test]
    fn a_failure_needs_its_class_and_only_a_failure_has_one() {
        assert!(parse(json!({"status": "sent"})).is_ok());
        assert!(
            parse(json!({"status": "failed", "error_class": "permanent", "reason": "too_large"}))
                .is_ok()
        );
        assert!(parse(json!({"status": "failed", "error_class": "retryable"})).is_ok());
        let refused = [
            (json!({"status": "sending"}), "status"),
            (json!({"status": "failed"}), "error_class"),
            (
                json!({"status": "sent", "error_class": "permanent"}),
                "error_class",
            ),
            (json!({"status": "queued", "reason": "too_large"}), "reason"),
            (
                json!({"status": "failed", "error_class": "fatal"}),
                "error_class",
            ),
            (
                json!({"status": "failed", "error_class": "permanent", "reason": "x"}),
                "reason",
            ),
            (json!({"status": "sent", "extra": 1}), "body"),
        ];
        let wrong: Vec<String> = refused
            .iter()
            .filter(|(body, field)| parse(body.clone()).err() != Some(*field))
            .map(|(body, _)| body.to_string())
            .collect();
        assert!(wrong.is_empty(), "not refused as expected: {wrong:?}");
    }

    #[test]
    fn statuses_only_move_forward_and_the_first_final_one_wins() {
        let table = [
            ("queued", "queued", Step::Keep),
            ("queued", "sent", Step::Move),
            ("queued", "failed", Step::Move),
            ("sent", "sent", Step::Keep),
            ("sent", "queued", Step::Keep),
            ("sent", "failed", Step::Refuse),
            ("failed", "failed", Step::Keep),
            ("failed", "queued", Step::Keep),
            ("failed", "sent", Step::Refuse),
        ];
        let wrong: Vec<(&str, &str)> = table
            .into_iter()
            .filter(|(current, reported, expected)| step(current, reported) != *expected)
            .map(|(current, reported, _)| (current, reported))
            .collect();
        assert!(wrong.is_empty(), "wrong step for: {wrong:?}");
    }
}
