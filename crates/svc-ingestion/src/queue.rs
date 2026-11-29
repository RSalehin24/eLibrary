//! The Postgres job queue (domain model section 3, state machines section 3, orchestration):
//! claim with a lease, fenced writes, retries by error class, cancel and the reaper. Every
//! function is one statement or a short sequence meant to run in the caller's transaction, so
//! a step's success and the next job's insert can commit together. Time comes from the caller.

use std::time::Duration;

use platform_time::Instant;
use sqlx::{PgConnection, PgExecutor, Row};
use uuid::Uuid;

use crate::retry::{ErrorClass, Next, decide};

/// What a job does (the `jobs.kind` values).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Scrape,
    Curate,
    DuplicateCheck,
    Build,
    Publish,
    Sync,
    CheckCredential,
    SchedulerTick,
    Retention,
}

const KINDS: [(Kind, &str); 9] = [
    (Kind::Scrape, "scrape"),
    (Kind::Curate, "curate"),
    (Kind::DuplicateCheck, "duplicate_check"),
    (Kind::Build, "build"),
    (Kind::Publish, "publish"),
    (Kind::Sync, "sync"),
    (Kind::CheckCredential, "check_credential"),
    (Kind::SchedulerTick, "scheduler_tick"),
    (Kind::Retention, "retention"),
];

impl Kind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        KINDS
            .iter()
            .find(|(kind, _)| *kind == self)
            .map_or("", |(_, name)| name)
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        KINDS
            .iter()
            .find(|(_, name)| *name == text)
            .map(|(kind, _)| *kind)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("queue database error: {0}")]
    Sql(#[from] sqlx::Error),
    /// The request already has an active job.
    #[error("the request already has an active job")]
    RequestBusy,
    #[error("a job row holds an unknown kind `{0}`")]
    UnknownKind(String),
}

/// A job to insert, `queued`.
#[derive(Debug, Clone)]
pub struct NewJob {
    pub id: Uuid,
    pub kind: Kind,
    pub request_id: Option<Uuid>,
    pub priority: i16,
    pub run_after: Instant,
    pub max_attempts: i32,
    /// Unique over all jobs: a second insert with the same key returns the first job.
    pub idempotency_key: String,
    pub cursor: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    Created(Uuid),
    /// A job with this idempotency key exists; nothing was inserted.
    Existing(Uuid),
}

const INSERT: &str =
    "insert into jobs (id, kind, request_id, state, priority, run_after, max_attempts,
         cursor, idempotency_key, created_at)
     values ($1, $2, $3, 'queued', $4, $5, $6, $7, $8, $9)
     on conflict (idempotency_key) do nothing
     returning id";

fn is_request_busy(error: &sqlx::Error) -> bool {
    let name = error
        .as_database_error()
        .and_then(|database| database.constraint());
    name == Some("jobs_one_active_per_request")
}

fn insert_error(error: sqlx::Error) -> QueueError {
    if is_request_busy(&error) {
        return QueueError::RequestBusy;
    }
    QueueError::Sql(error)
}

/// Inserts a queued job, or returns the one that already has its idempotency key. A request
/// with an active job gives `RequestBusy`.
///
/// # Errors
/// On a database error or a busy request.
pub async fn enqueue(
    conn: &mut PgConnection,
    now: Instant,
    new: NewJob,
) -> Result<Enqueued, QueueError> {
    let inserted = sqlx::query_scalar::<_, Uuid>(INSERT)
        .bind(new.id)
        .bind(new.kind.as_str())
        .bind(new.request_id)
        .bind(new.priority)
        .bind(new.run_after.to_offset_date_time())
        .bind(new.max_attempts)
        .bind(&new.cursor)
        .bind(&new.idempotency_key)
        .bind(now.to_offset_date_time())
        .fetch_optional(&mut *conn)
        .await
        .map_err(insert_error)?;
    if let Some(id) = inserted {
        return Ok(Enqueued::Created(id));
    }
    let existing = sqlx::query_scalar("select id from jobs where idempotency_key = $1")
        .bind(&new.idempotency_key)
        .fetch_one(conn)
        .await?;
    Ok(Enqueued::Existing(existing))
}

/// The right to write for one run of a job: its id and the lease epoch it was claimed under.
/// A write whose epoch is no longer the job's matches nothing (fencing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hold {
    pub id: Uuid,
    pub epoch: i32,
}

/// A claimed job.
#[derive(Debug, Clone)]
pub struct Job {
    pub hold: Hold,
    pub kind: Kind,
    pub request_id: Option<Uuid>,
    /// This run's number, from 1.
    pub attempt: i32,
    pub max_attempts: i32,
    pub cursor: serde_json::Value,
    pub lease_expires_at: Instant,
}

/// Who claims, when, and for how long.
#[derive(Debug, Clone, Copy)]
pub struct ClaimRequest<'a> {
    pub worker: &'a str,
    pub now: Instant,
    pub lease: Duration,
}

const CLAIM: &str =
    "update jobs set state = 'running', lease_owner = $1, lease_epoch = lease_epoch + 1,
        lease_expires_at = $2, heartbeat_at = $3, attempt = attempt + 1,
        started_at = coalesce(started_at, $3)
     where id = (select id from jobs
                  where state = 'queued' and run_after <= $3 and attempt < max_attempts
                  order by priority desc, run_after, id
                  for update skip locked limit 1)
     returning id, kind, request_id, attempt, max_attempts, lease_epoch, cursor";

fn job_of(row: &sqlx::postgres::PgRow, lease_expires_at: Instant) -> Result<Job, QueueError> {
    let kind: String = row.try_get("kind")?;
    Ok(Job {
        hold: Hold {
            id: row.try_get("id")?,
            epoch: row.try_get("lease_epoch")?,
        },
        kind: Kind::parse(&kind).ok_or(QueueError::UnknownKind(kind))?,
        request_id: row.try_get("request_id")?,
        attempt: row.try_get("attempt")?,
        max_attempts: row.try_get("max_attempts")?,
        cursor: row.try_get("cursor")?,
        lease_expires_at,
    })
}

/// Takes the next due job under a lease, or `None`. Many workers may call this at once; each
/// job goes to exactly one of them.
///
/// # Errors
/// On a database error.
pub async fn claim(
    executor: impl PgExecutor<'_>,
    request: ClaimRequest<'_>,
) -> Result<Option<Job>, QueueError> {
    let expires = request
        .now
        .checked_add(request.lease)
        .unwrap_or(request.now);
    let row = sqlx::query(CLAIM)
        .bind(request.worker)
        .bind(expires.to_offset_date_time())
        .bind(request.now.to_offset_date_time())
        .fetch_optional(executor)
        .await?;
    row.map(|row| job_of(&row, expires)).transpose()
}

/// A heartbeat: the new lease end, and optionally the cursor to store with it.
#[derive(Debug, Clone)]
pub struct Beat {
    pub now: Instant,
    pub until: Instant,
    pub cursor: Option<serde_json::Value>,
}

/// Extends the lease (and stores the cursor). `false` when the hold is stale: the job was
/// reaped, cancelled or claimed again, and the executor must stop.
///
/// # Errors
/// On a database error.
pub async fn heartbeat(
    conn: &mut PgConnection,
    hold: Hold,
    beat: Beat,
) -> Result<bool, QueueError> {
    let done = sqlx::query(
        "update jobs set lease_expires_at = $3, heartbeat_at = $4, cursor = coalesce($5, cursor)
          where id = $1 and lease_epoch = $2 and state = 'running'",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .bind(beat.until.to_offset_date_time())
    .bind(beat.now.to_offset_date_time())
    .bind(beat.cursor)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// How a settling write ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    Applied,
    /// The same epoch had already settled it the same way.
    AlreadyDone,
    /// The hold is stale; nothing was written.
    Stale,
}

/// Marks the job `succeeded`. Call it in the transaction that inserts the next job. A second
/// call for the same epoch is a no-op.
///
/// # Errors
/// On a database error.
pub async fn complete(
    conn: &mut PgConnection,
    hold: Hold,
    now: Instant,
) -> Result<Settled, QueueError> {
    let done = sqlx::query(
        "update jobs set state = 'succeeded', finished_at = $3, lease_owner = null,
                lease_expires_at = null
          where id = $1 and lease_epoch = $2 and state = 'running'",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .bind(now.to_offset_date_time())
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() == 1 {
        return Ok(Settled::Applied);
    }
    let again = sqlx::query_scalar::<_, bool>(
        "select exists (select 1 from jobs
                         where id = $1 and lease_epoch = $2 and state = 'succeeded')",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .fetch_one(conn)
    .await?;
    Ok(if again {
        Settled::AlreadyDone
    } else {
        Settled::Stale
    })
}

/// What an executor reports when a step fails.
#[derive(Debug, Clone)]
pub struct JobError {
    pub class: ErrorClass,
    pub code: String,
    /// What the source asked for with `Retry-After`.
    pub retry_after: Option<Duration>,
    /// Added to a back-off so many jobs do not return together.
    pub jitter: Duration,
}

/// The error and the time it happened.
#[derive(Debug, Clone)]
pub struct Failure {
    pub error: JobError,
    pub now: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failed {
    /// Queued again, not before this time.
    Requeued {
        run_after: Instant,
    },
    /// Ended `failed`.
    Ended,
    Stale,
}

const REQUEUE: &str = "update jobs set state = 'queued', run_after = $3, lease_owner = null,
        lease_expires_at = null, error_class = $4, error_code = $5, retry_after = $6
     where id = $1 and lease_epoch = $2 and state = 'running'";

const END: &str = "update jobs set state = 'failed', finished_at = $3, lease_owner = null,
        lease_expires_at = null, error_class = $4, error_code = $5
     where id = $1 and lease_epoch = $2 and state = 'running'";

async fn attempts_of(
    conn: &mut PgConnection,
    hold: Hold,
) -> Result<Option<(i32, i32)>, QueueError> {
    let row = sqlx::query(
        "select attempt, max_attempts from jobs
          where id = $1 and lease_epoch = $2 and state = 'running' for update",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .fetch_optional(conn)
    .await?;
    row.map(|row| Ok((row.try_get("attempt")?, row.try_get("max_attempts")?)))
        .transpose()
}

async fn end(conn: &mut PgConnection, hold: Hold, failure: &Failure) -> Result<Failed, QueueError> {
    sqlx::query(END)
        .bind(hold.id)
        .bind(hold.epoch)
        .bind(failure.now.to_offset_date_time())
        .bind(failure.error.class.as_str())
        .bind(&failure.error.code)
        .execute(conn)
        .await?;
    Ok(Failed::Ended)
}

async fn requeue(
    conn: &mut PgConnection,
    hold: Hold,
    (failure, wait): (&Failure, Duration),
) -> Result<Failed, QueueError> {
    let run_after = failure.now.checked_add(wait).unwrap_or(failure.now);
    let after = run_after.to_offset_date_time();
    let error = &failure.error;
    sqlx::query(REQUEUE)
        .bind(hold.id)
        .bind(hold.epoch)
        .bind(after)
        .bind(error.class.as_str())
        .bind(&error.code)
        .bind(error.retry_after.map(|_| after))
        .execute(conn)
        .await?;
    Ok(Failed::Requeued { run_after })
}

/// Settles a failed run by its error class: queued again with a later `run_after`, or `failed`.
///
/// # Errors
/// On a database error.
pub async fn fail(
    conn: &mut PgConnection,
    hold: Hold,
    failure: Failure,
) -> Result<Failed, QueueError> {
    let Some(attempts) = attempts_of(conn, hold).await? else {
        return Ok(Failed::Stale);
    };
    let error = &failure.error;
    match decide(error.class, attempts, (error.retry_after, error.jitter)) {
        Next::Requeue(wait) => requeue(conn, hold, (&failure, wait)).await,
        Next::Fail => end(conn, hold, &failure).await,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancelled {
    /// It was queued and is cancelled now.
    Now,
    /// It is running: the flag is set and the executor ends it at its next check.
    Flagged,
    /// It is not active.
    NotActive,
}

/// Cancels a job: a queued one at once, a running one by flag.
///
/// # Errors
/// On a database error.
pub async fn cancel(
    conn: &mut PgConnection,
    id: Uuid,
    now: Instant,
) -> Result<Cancelled, QueueError> {
    let queued = sqlx::query(
        "update jobs set state = 'cancelled', finished_at = $2, cancel_requested = true
          where id = $1 and state = 'queued'",
    )
    .bind(id)
    .bind(now.to_offset_date_time())
    .execute(&mut *conn)
    .await?;
    if queued.rows_affected() == 1 {
        return Ok(Cancelled::Now);
    }
    let running =
        sqlx::query("update jobs set cancel_requested = true where id = $1 and state = 'running'")
            .bind(id)
            .execute(conn)
            .await?;
    Ok(if running.rows_affected() == 1 {
        Cancelled::Flagged
    } else {
        Cancelled::NotActive
    })
}

/// Whether the running job has been asked to cancel. Executors read it before every page and
/// between steps. A stale hold reads `false`; the next heartbeat tells it to stop.
///
/// # Errors
/// On a database error.
pub async fn cancel_requested(conn: &mut PgConnection, hold: Hold) -> Result<bool, QueueError> {
    let flag = sqlx::query_scalar::<_, bool>(
        "select cancel_requested from jobs where id = $1 and lease_epoch = $2 and state = 'running'",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .fetch_optional(conn)
    .await?;
    Ok(flag.unwrap_or(false))
}

/// Ends a running job `cancelled` once its executor saw the flag (the cursor was stored first).
///
/// # Errors
/// On a database error.
pub async fn acknowledge_cancel(
    conn: &mut PgConnection,
    hold: Hold,
    now: Instant,
) -> Result<Settled, QueueError> {
    let done = sqlx::query(
        "update jobs set state = 'cancelled', finished_at = $3, lease_owner = null,
                lease_expires_at = null
          where id = $1 and lease_epoch = $2 and state = 'running' and cancel_requested",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .bind(now.to_offset_date_time())
    .execute(conn)
    .await?;
    Ok(if done.rows_affected() == 1 {
        Settled::Applied
    } else {
        Settled::Stale
    })
}

/// One job the reaper moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReapedJob {
    pub id: Uuid,
    pub request_id: Option<Uuid>,
    /// `true`: ended `failed` (`lease_expired`); `false`: queued again.
    pub ended: bool,
}

/// What one reaper pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaped {
    pub requeued: i64,
    pub failed: i64,
    pub jobs: Vec<ReapedJob>,
}

const REAP: &str = "with expired as (
        select id, attempt, max_attempts from jobs
         where state = 'running' and lease_expires_at < $1 for update skip locked),
     back as (
        update jobs j set state = 'queued', run_after = $1, lease_owner = null,
               lease_expires_at = null, error_class = 'retryable', error_code = 'lease_expired'
          from expired e where j.id = e.id and e.attempt < e.max_attempts
          returning j.id, j.request_id),
     gone as (
        update jobs j set state = 'failed', finished_at = $1, lease_owner = null,
               lease_expires_at = null, error_class = 'permanent', error_code = 'lease_expired'
          from expired e where j.id = e.id and e.attempt >= e.max_attempts
          returning j.id, j.request_id)
     select id, request_id, false as ended from back
     union all
     select id, request_id, true as ended from gone";

fn reaped_job(row: &sqlx::postgres::PgRow) -> Result<ReapedJob, QueueError> {
    Ok(ReapedJob {
        id: row.try_get("id")?,
        request_id: row.try_get("request_id")?,
        ended: row.try_get("ended")?,
    })
}

/// Moves every running job whose lease has expired back to `queued` (attempts left) or to
/// `failed` with code `lease_expired`. The only time-driven transition; idempotent.
///
/// # Errors
/// On a database error.
pub async fn reap(conn: &mut PgConnection, now: Instant) -> Result<Reaped, QueueError> {
    let rows = sqlx::query(REAP)
        .bind(now.to_offset_date_time())
        .fetch_all(conn)
        .await?;
    let jobs = rows.iter().map(reaped_job).collect::<Result<Vec<_>, _>>()?;
    let failed = jobs.iter().filter(|job| job.ended).count();
    Ok(Reaped {
        requeued: i64::try_from(jobs.len() - failed).unwrap_or(i64::MAX),
        failed: i64::try_from(failed).unwrap_or(i64::MAX),
        jobs,
    })
}

/// Ends a running job `cancelled` without a flag: its request cannot run any more (it was
/// cancelled or discarded between the claim and the start).
///
/// # Errors
/// On a database error.
pub async fn abandon(
    conn: &mut PgConnection,
    hold: Hold,
    now: Instant,
) -> Result<Settled, QueueError> {
    let done = sqlx::query(
        "update jobs set state = 'cancelled', finished_at = $3, lease_owner = null,
                lease_expires_at = null
          where id = $1 and lease_epoch = $2 and state = 'running'",
    )
    .bind(hold.id)
    .bind(hold.epoch)
    .bind(now.to_offset_date_time())
    .execute(conn)
    .await?;
    Ok(if done.rows_affected() == 1 {
        Settled::Applied
    } else {
        Settled::Stale
    })
}
