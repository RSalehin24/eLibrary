//! `GET /api/ingestion/console/summary` (ingestion contract, "Console, credential"): one
//! versioned snapshot for the console. Only what exists is in it: request counts by status, the
//! queue and the review backlog. The credential and automation parts come with those features.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use platform_time::Instant;
use serde::Serialize;
use sqlx::PgPool;

use crate::reply::{Failure, private_json};
use crate::signed_in::{SignedIn, operator};

const STATUSES: [&str; 7] = [
    "queued",
    "running",
    "awaiting_credential",
    "needs_review",
    "done",
    "failed",
    "cancelled",
];

#[derive(Serialize)]
struct Queue {
    /// Queued jobs, due or not.
    queued: i64,
    /// Queued jobs whose `run_after` has passed.
    due: i64,
    running: i64,
    /// Seconds since the oldest due job became due; 0 when none is due.
    oldest_due_age_seconds: i64,
}

#[derive(Serialize)]
struct Summary {
    /// The id of the newest console event: a client that streams events resumes after it.
    snapshot_version: i64,
    requests: BTreeMap<&'static str, i64>,
    queue: Queue,
    review_backlog: i64,
}

const QUEUE: &str = "select count(*) filter (where state = 'queued'),
        count(*) filter (where state = 'queued' and run_after <= $1),
        count(*) filter (where state = 'running'),
        coalesce(floor(extract(epoch from ($1 - min(run_after) filter
            (where state = 'queued' and run_after <= $1))))::bigint, 0)
   from jobs";

/// What one snapshot read: the event version, request counts by status and the queue row.
struct Snapshot {
    version: i64,
    counts: Vec<(String, i64)>,
    queue: (i64, i64, i64, i64),
}

async fn snapshot(pool: &PgPool, now: Instant) -> Result<Snapshot, sqlx::Error> {
    let mut tx = pool.begin().await?;
    // why: one repeatable-read snapshot, so the version and the counts agree.
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *tx)
        .await?;
    let version = sqlx::query_scalar("select coalesce(max(id), 0) from events")
        .fetch_one(&mut *tx)
        .await?;
    let counts = sqlx::query_as("select status, count(*) from requests group by status")
        .fetch_all(&mut *tx)
        .await?;
    let queue = sqlx::query_as(QUEUE)
        .bind(now.to_offset_date_time())
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Snapshot {
        version,
        counts,
        queue,
    })
}

fn count_of(counts: &[(String, i64)], status: &str) -> i64 {
    counts
        .iter()
        .find(|(name, _)| name == status)
        .map_or(0, |(_, count)| *count)
}

fn summary_of(read: &Snapshot) -> Summary {
    let (queued, due, running, oldest) = read.queue;
    let requests = STATUSES
        .iter()
        .map(|status| (*status, count_of(&read.counts, status)))
        .collect();
    Summary {
        snapshot_version: read.version,
        requests,
        queue: Queue {
            queued,
            due,
            running,
            oldest_due_age_seconds: oldest,
        },
        review_backlog: count_of(&read.counts, "needs_review"),
    }
}

/// `GET /api/ingestion/console/summary`.
pub(crate) async fn summary_route(
    State(signed): State<Arc<SignedIn>>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    operator(&headers, &signed).await?;
    let read = snapshot(&signed.pool, signed.clock.now()).await?;
    Ok(private_json(StatusCode::OK, &summary_of(&read)))
}
