//! Where a job and its request meet (state machines sections 1 to 3): claiming a job starts its
//! request, a finished step moves the request and inserts the next job, a failure requeues or
//! ends both, and the reaper moves the requests of expired jobs. Each function runs in the
//! caller's transaction, so the job row, the request row, the audit row and the event row
//! commit together or not at all (INV-ING-035). Time and the actor come from the caller.

use platform_time::Instant;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::attempts;
use crate::queue::{
    Failed, Failure, Job, JobError, Kind, NewJob, Reaped, ReapedJob, Settled, abandon,
    acknowledge_cancel, complete, enqueue, fail, reap,
};
use crate::requests::{Change, RequestError, Stamp, apply, revision_of, state_of};
use crate::retry::ErrorClass;
use crate::transition::{Event, Status};

/// The job being settled, who settles it, and when.
#[derive(Debug, Clone, Copy)]
pub struct Settle<'a> {
    pub job: &'a Job,
    pub actor: &'a str,
    pub now: Instant,
}

impl Settle<'_> {
    fn stamp(&self) -> Stamp<'_> {
        Stamp {
            actor: self.actor,
            now: self.now,
        }
    }
}

/// How a claimed job's request took the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Started {
    /// The request is `running` now (or already was, for a publish after the build).
    Running,
    /// The request cannot run (cancelled, discarded or finished meanwhile); the job was
    /// cancelled and nothing else changed.
    Abandoned,
    /// The job has no request (a sync, a tick, a retention run).
    NoRequest,
}

/// Starts the request of a job just claimed in this transaction: `queued` becomes `running`.
///
/// # Errors
/// On a database error.
pub async fn start(conn: &mut PgConnection, settle: &Settle<'_>) -> Result<Started, RequestError> {
    let Some(request) = settle.job.request_id else {
        return Ok(Started::NoRequest);
    };
    let status = state_of(conn, request).await?.status;
    if status == Status::Running {
        return Ok(Started::Running);
    }
    if status != Status::Queued {
        abandon(conn, settle.job.hold, settle.now).await?;
        return Ok(Started::Abandoned);
    }
    let revision = revision_of(conn, request).await?;
    let mut change = Change::new(revision, Event::Claimed, settle.stamp());
    change.job_id = Some(settle.job.hold.id);
    apply(conn, &change).await?;
    Ok(Started::Running)
}

/// What a step produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advance {
    /// The step finished; the next one is this job kind (`curate` after `scrape`, ...).
    Next(Kind),
    /// The build gate passed; the publish job follows and the request keeps running.
    Built,
    /// Catalog accepted the publish call.
    Published { version_id: Uuid },
    /// A person must look (review items, an unclear duplicate).
    NeedsReview,
    /// Catalog refused the publish call.
    CatalogRejected,
}

/// A finished step: what it produced and the id of the next job, if one follows.
#[derive(Debug, Clone, Copy)]
pub struct Finish {
    pub advance: Advance,
    pub next_job: Uuid,
}

fn event_of(advance: Advance) -> Event {
    match advance {
        Advance::Next(_) => Event::StepDone,
        Advance::Built => Event::Built,
        Advance::Published { .. } => Event::Published,
        Advance::NeedsReview => Event::NeedsReview,
        Advance::CatalogRejected => Event::CatalogRejected,
    }
}

fn follow_up(advance: Advance) -> Option<Kind> {
    match advance {
        Advance::Next(kind) => Some(kind),
        Advance::Built => Some(Kind::Publish),
        Advance::Published { .. } | Advance::NeedsReview | Advance::CatalogRejected => None,
    }
}

/// The job that follows a finished step.
struct Follow {
    request: Uuid,
    kind: Kind,
    state_version: i64,
    id: Uuid,
}

fn next_job(settle: &Settle<'_>, follow: &Follow) -> NewJob {
    NewJob {
        id: follow.id,
        kind: follow.kind,
        request_id: Some(follow.request),
        priority: 0,
        run_after: settle.now,
        max_attempts: 3,
        idempotency_key: format!(
            "{}:{}:v{}",
            follow.kind.as_str(),
            follow.request,
            follow.state_version
        ),
        cursor: serde_json::json!({}),
    }
}

/// Settles a job that succeeded and moves its request in the same transaction: the job is
/// `succeeded`, the request takes the event, and the next job is inserted. A repeat for the
/// same lease epoch changes nothing; a stale hold writes nothing.
///
/// # Errors
/// On a database error, or when the request does not allow the event.
pub async fn succeed(
    conn: &mut PgConnection,
    settle: &Settle<'_>,
    finish: &Finish,
) -> Result<Settled, RequestError> {
    let settled = complete(conn, settle.job.hold, settle.now).await?;
    let (Settled::Applied, Some(request)) = (settled, settle.job.request_id) else {
        return Ok(settled);
    };
    let revision = revision_of(conn, request).await?;
    let mut change = Change::new(revision, event_of(finish.advance), settle.stamp());
    change.job_id = Some(settle.job.hold.id);
    change.step = follow_up(finish.advance).map(Kind::as_str);
    if let Advance::Published { version_id } = finish.advance {
        change.version_id = Some(version_id);
    }
    let moved = apply(conn, &change).await?;
    if let Some(kind) = follow_up(finish.advance) {
        let follow = Follow {
            request,
            kind,
            state_version: moved.state_version,
            id: finish.next_job,
        };
        enqueue(conn, settle.now, next_job(settle, &follow)).await?;
    }
    Ok(settled)
}

/// Settles a failed run by the error's class. The job is queued again or ended by the queue's
/// rules, and the request follows: a retry waits `queued`, `auth_required` parks it in
/// `awaiting_credential`, anything else ends it `failed`.
///
/// # Errors
/// On a database error, or when the request does not allow the event.
pub async fn fail_run(
    conn: &mut PgConnection,
    settle: &Settle<'_>,
    error: JobError,
) -> Result<Failed, RequestError> {
    let (class, code) = (error.class, error.code.clone());
    let failure = Failure {
        error,
        now: settle.now,
    };
    let result = fail(conn, settle.job.hold, failure).await?;
    let Some(request) = settle.job.request_id else {
        return Ok(result);
    };
    let event = match result {
        Failed::Stale => return Ok(result),
        Failed::Requeued { .. } => Event::RetryLater,
        Failed::Ended if class == ErrorClass::AuthRequired => Event::AuthRequired,
        Failed::Ended => Event::Failed,
    };
    let revision = revision_of(conn, request).await?;
    let mut change = Change::new(revision, event, settle.stamp());
    change.job_id = Some(settle.job.hold.id);
    change.error = Some((class, &code));
    apply(conn, &change).await?;
    Ok(result)
}

/// A running job saw the cancel flag: the job ends `cancelled` and so does its request.
///
/// # Errors
/// On a database error, or when the request does not allow the event.
pub async fn honor_cancel(
    conn: &mut PgConnection,
    settle: &Settle<'_>,
) -> Result<Settled, RequestError> {
    let settled = acknowledge_cancel(conn, settle.job.hold, settle.now).await?;
    let (Settled::Applied, Some(request)) = (settled, settle.job.request_id) else {
        return Ok(settled);
    };
    let revision = revision_of(conn, request).await?;
    let mut change = Change::new(revision, Event::CancelHonored, settle.stamp());
    change.job_id = Some(settle.job.hold.id);
    apply(conn, &change).await?;
    Ok(settled)
}

/// What a reaper pass did to the requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReapOutcome {
    pub reaped: Reaped,
    /// Jobs whose request was not `running`; the job was moved, the request left alone.
    pub skipped: Vec<Uuid>,
}

/// Moves the request of one reaped job; gives the job id back when the request was not in a
/// state that allows it (the job stays moved).
async fn move_request(
    conn: &mut PgConnection,
    stamp: Stamp<'_>,
    job: &ReapedJob,
) -> Result<Option<Uuid>, RequestError> {
    let Some(request) = job.request_id else {
        return Ok(None);
    };
    let (event, class) = if job.ended {
        (Event::Failed, ErrorClass::Permanent)
    } else {
        (Event::RetryLater, ErrorClass::Retryable)
    };
    let revision = revision_of(conn, request).await?;
    let mut change = Change::new(revision, event, stamp);
    change.job_id = Some(job.id);
    change.error = Some((class, "lease_expired"));
    match apply(conn, &change).await {
        Ok(_) => Ok(None),
        Err(RequestError::NotAllowed { .. }) => Ok(Some(job.id)),
        Err(other) => Err(other),
    }
}

/// Runs the reaper and moves the request of every job it touched: queued again is a retry,
/// ended is `failed` (`lease_expired`).
///
/// # Errors
/// On a database error.
pub async fn reap_expired(
    conn: &mut PgConnection,
    stamp: Stamp<'_>,
) -> Result<ReapOutcome, RequestError> {
    let reaped = reap(conn, stamp.now).await?;
    let ids: Vec<Uuid> = reaped.jobs.iter().map(|job| job.id).collect();
    attempts::lose(conn, &ids, stamp.now).await?;
    let mut skipped = Vec::new();
    for job in &reaped.jobs {
        skipped.extend(move_request(conn, stamp, job).await?);
    }
    Ok(ReapOutcome { reaped, skipped })
}
