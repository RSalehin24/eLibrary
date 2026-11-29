//! The operator's actions on one request (`POST /requests/{id}/actions/{action}`): `cancel`,
//! `retry`, `reprocess` and `discard`. Each is one transaction: the state table decides (`requests::apply`),
//! and the jobs follow, so a request never says `queued` without a job to run or `cancelled`
//! with a job still queued.

use std::time::Duration;

use platform_time::Instant;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::queue::{Kind, NewJob, QueueError, cancel, enqueue};
use crate::requests::{Change, Moved, RequestError, Stamp, apply, revision_of};
use crate::transition::Event;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Cancel,
    Retry,
    Reprocess,
    Discard,
}

impl Action {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "cancel" => Some(Self::Cancel),
            "retry" => Some(Self::Retry),
            "reprocess" => Some(Self::Reprocess),
            "discard" => Some(Self::Discard),
            _ => None,
        }
    }

    fn event(self) -> Event {
        match self {
            Self::Cancel => Event::CancelRequested,
            Self::Retry => Event::Retry,
            Self::Reprocess => Event::Reprocess,
            Self::Discard => Event::Discard,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ActionError {
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error("database error: {0}")]
    Sql(#[from] sqlx::Error),
    /// A request that should have a job to retry has none.
    #[error("the request has no job to run again")]
    NoJob,
}

/// The newest job of a request, the one a retry starts again.
struct Last {
    id: Uuid,
    kind: Kind,
    state: String,
    cursor: serde_json::Value,
    max_attempts: i32,
}

async fn last_job(conn: &mut PgConnection, request: Uuid) -> Result<Last, ActionError> {
    let row = sqlx::query(
        "select id, kind, state, cursor, max_attempts from jobs
          where request_id = $1 order by created_at desc, id desc limit 1",
    )
    .bind(request)
    .fetch_optional(conn)
    .await?
    .ok_or(ActionError::NoJob)?;
    let kind: String = row.try_get("kind")?;
    Ok(Last {
        id: row.try_get("id")?,
        kind: Kind::parse(&kind).ok_or(ActionError::NoJob)?,
        state: row.try_get("state")?,
        cursor: row.try_get("cursor")?,
        max_attempts: row.try_get("max_attempts")?,
    })
}

/// Cancels every queued job of the request at once and flags a running one.
async fn cancel_jobs(
    conn: &mut PgConnection,
    request: Uuid,
    now: Instant,
) -> Result<(), ActionError> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select id from jobs where request_id = $1 and state in ('queued', 'running')",
    )
    .bind(request)
    .fetch_all(&mut *conn)
    .await?;
    for id in ids {
        cancel(conn, id, now).await?;
    }
    Ok(())
}

/// Runs the last step again from its stored cursor: a failed or cancelled job gets a new job
/// with the same kind and cursor; a job that is still queued is made due now.
async fn run_again(
    conn: &mut PgConnection,
    (request, version): (Uuid, i64),
    now: Instant,
) -> Result<&'static str, ActionError> {
    let last = last_job(conn, request).await?;
    match last.state.as_str() {
        "queued" => {
            sqlx::query("update jobs set run_after = $2 where id = $1")
                .bind(last.id)
                .bind(now.to_offset_date_time())
                .execute(conn)
                .await?;
        }
        "failed" | "cancelled" => {
            let new = NewJob {
                id: Uuid::now_v7(),
                kind: last.kind,
                request_id: Some(request),
                priority: 0,
                run_after: now,
                max_attempts: last.max_attempts,
                idempotency_key: format!("{}:{request}:retry:{version}", last.kind.as_str()),
                cursor: last.cursor,
            };
            // why: the key names the request version, so a repeat finds the same job.
            enqueue(conn, now, new).await?;
        }
        _ => return Err(ActionError::NoJob),
    }
    Ok(last.kind.as_str())
}

/// The scrape cache lives at most this long after a page was fetched (acquisition README).
const CACHE_DAYS: i64 = 30;

/// Where a reprocess starts: at `curate` while the scrape cache can still exist (its pages
/// were fetched within 30 days), else with a new scrape.
async fn reprocess_kind(
    conn: &mut PgConnection,
    (request, now): (Uuid, Instant),
) -> Result<Kind, ActionError> {
    let oldest = now.to_offset_date_time() - Duration::from_secs(CACHE_DAYS as u64 * 86_400);
    let cached: bool = sqlx::query_scalar(
        "select coalesce(min(fetched_at) > $2, false) from scrape_pages where request_id = $1",
    )
    .bind(request)
    .bind(oldest)
    .fetch_one(conn)
    .await?;
    Ok(if cached { Kind::Curate } else { Kind::Scrape })
}

/// Queues the job a reprocess starts with.
async fn reprocess(
    conn: &mut PgConnection,
    (request, version): (Uuid, i64),
    now: Instant,
) -> Result<(), ActionError> {
    let kind = reprocess_kind(conn, (request, now)).await?;
    let last = last_job(conn, request).await?;
    let new = NewJob {
        id: Uuid::now_v7(),
        kind,
        request_id: Some(request),
        priority: 0,
        run_after: now,
        max_attempts: last.max_attempts,
        idempotency_key: format!("{}:{request}:reprocess:{version}", kind.as_str()),
        cursor: serde_json::json!({}),
    };
    enqueue(conn, now, new).await?;
    Ok(())
}

/// Applies `action` to the request and moves its jobs to match.
///
/// # Errors
/// `RequestError::NotAllowed` when the table forbids it (with the allowed events),
/// `ActiveRequestExists` when a retry finds its source taken again, `NotFound`, or a failure.
pub(crate) async fn act(
    pool: &PgPool,
    (id, action): (Uuid, Action),
    (actor, now): (&str, Instant),
) -> Result<Moved, ActionError> {
    let mut tx = pool.begin().await?;
    let revision = revision_of(&mut tx, id).await?;
    let mut change = Change::new(revision, action.event(), Stamp { actor, now });
    // why: the step shown next is the job's kind; read it before the retry changes the request.
    let step = match action {
        Action::Retry => Some(last_job(&mut tx, id).await?.kind),
        Action::Reprocess => Some(reprocess_kind(&mut tx, (id, now)).await?),
        Action::Cancel | Action::Discard => None,
    };
    change.step = step.map(Kind::as_str);
    let moved = apply(&mut tx, &change).await?;
    match action {
        Action::Cancel => cancel_jobs(&mut tx, id, now).await?,
        Action::Retry => {
            run_again(&mut tx, (id, moved.state_version), now).await?;
        }
        Action::Reprocess => reprocess(&mut tx, (id, moved.state_version), now).await?,
        Action::Discard => {}
    }
    tx.commit().await?;
    Ok(moved)
}
