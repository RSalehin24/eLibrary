//! `request_attempts`: one row per run of a request's job. Written in the transaction that
//! starts or settles the run.

use platform_time::Instant;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::queue::Job;
use crate::retry::ErrorClass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    Succeeded,
    Failed,
    /// Failed with attempts left; the job runs again.
    Requeued,
    Cancelled,
    /// The lease expired and the reaper took the job back.
    Lost,
}

impl Closing {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Requeued => "requeued",
            Self::Cancelled => "cancelled",
            Self::Lost => "lost",
        }
    }
}

/// Records the start of a run. A job without a request has no attempt row.
///
/// # Errors
/// On a database error.
pub async fn open(conn: &mut PgConnection, job: &Job, now: Instant) -> Result<(), sqlx::Error> {
    let Some(request) = job.request_id else {
        return Ok(());
    };
    sqlx::query(
        "insert into request_attempts (job_id, attempt_no, request_id, started_at)
         values ($1, $2, $3, $4) on conflict do nothing",
    )
    .bind(job.hold.id)
    .bind(job.attempt)
    .bind(request)
    .bind(now.to_offset_date_time())
    .execute(conn)
    .await?;
    Ok(())
}

/// How a run ended and what it reported.
#[derive(Debug, Clone, Copy)]
pub struct Ending<'a> {
    pub closing: Closing,
    pub error: Option<(ErrorClass, &'a str)>,
    pub now: Instant,
}

/// Closes the run of `job` that is still open.
///
/// # Errors
/// On a database error.
pub async fn close(
    conn: &mut PgConnection,
    job: &Job,
    ending: Ending<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update request_attempts set status = $3, finished_at = $4, error_class = $5, error_code = $6
          where job_id = $1 and attempt_no = $2 and status = 'running'",
    )
    .bind(job.hold.id)
    .bind(job.attempt)
    .bind(ending.closing.as_str())
    .bind(ending.now.to_offset_date_time())
    .bind(ending.error.map(|(class, _)| class.as_str()))
    .bind(ending.error.map(|(_, code)| code))
    .execute(conn)
    .await?;
    Ok(())
}

/// Marks every open run of the reaped jobs `lost`.
///
/// # Errors
/// On a database error.
pub async fn lose(conn: &mut PgConnection, jobs: &[Uuid], now: Instant) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update request_attempts set status = 'lost', finished_at = $2,
                error_class = 'retryable', error_code = 'lease_expired'
          where job_id = any($1) and status = 'running'",
    )
    .bind(jobs)
    .bind(now.to_offset_date_time())
    .execute(conn)
    .await?;
    Ok(())
}
