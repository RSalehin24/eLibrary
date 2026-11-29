//! The job queue against a real Postgres (gate Q4): claim, fencing, retries, reaper, cancel.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::queue::{
    Beat, Cancelled, ClaimRequest, Enqueued, Failed, Failure, Hold, JobError, Kind, NewJob,
    QueueError, Reaped, Settled, acknowledge_cancel, cancel, cancel_requested, claim, complete,
    enqueue, fail, heartbeat, reap,
};
use svc_ingestion::retry::ErrorClass;
use uuid::Uuid;

type Failure_ = Box<dyn std::error::Error>;

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next_id() -> Uuid {
    Uuid::from_u128(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))
}

const LEASE: Duration = Duration::from_secs(120);

fn t(seconds: i64) -> Result<Instant, Failure_> {
    Instant::from_unix_seconds(1_800_000_000 + seconds).ok_or_else(|| "time".into())
}

fn new_job(key: &str, request: Option<Uuid>, (priority, run_after): (i16, Instant)) -> NewJob {
    NewJob {
        id: next_id(),
        kind: Kind::Scrape,
        request_id: request,
        priority,
        run_after,
        max_attempts: 3,
        idempotency_key: key.to_owned(),
        cursor: serde_json::json!({}),
    }
}

async fn put(pool: &PgPool, now: Instant, job: NewJob) -> Result<Uuid, Failure_> {
    let mut conn = pool.acquire().await?;
    match enqueue(&mut conn, now, job).await? {
        Enqueued::Created(id) | Enqueued::Existing(id) => Ok(id),
    }
}

async fn request(pool: &PgPool, url: &str) -> Result<Uuid, Failure_> {
    let id = next_id();
    sqlx::query(
        "insert into requests (id, source_kind, url_key, origin, requested_by, status, intent,
                               book_id, created_at, updated_at)
         values ($1, 'url', $2, 'operator', 'tester', 'queued', 'create', $3, now(), now())",
    )
    .bind(id)
    .bind(url)
    .bind(next_id())
    .execute(pool)
    .await?;
    Ok(id)
}

async fn take(pool: &PgPool, now: Instant) -> Result<Option<svc_ingestion::queue::Job>, Failure_> {
    let worker = ClaimRequest {
        worker: "w1",
        now,
        lease: LEASE,
    };
    Ok(claim(pool, worker).await?)
}

async fn state_of(pool: &PgPool, id: Uuid) -> Result<String, Failure_> {
    Ok(sqlx::query_scalar("select state from jobs where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?)
}

fn error(class: ErrorClass) -> JobError {
    JobError {
        class,
        code: "code".to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_same_idempotency_key_returns_the_first_job() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let first = put(&pool, t(0)?, new_job("k", None, (0, t(0)?))).await?;
    let mut conn = pool.acquire().await?;
    let again = enqueue(&mut conn, t(1)?, new_job("k", None, (0, t(0)?))).await?;
    assert_eq!(again, Enqueued::Existing(first));
    let rows: i64 = sqlx::query_scalar("select count(*) from jobs")
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_request_has_one_active_job_and_a_finished_one_frees_it() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let req = request(&pool, "https://source.test/a").await?;
    put(&pool, t(0)?, new_job("a", Some(req), (0, t(0)?))).await?;
    let mut conn = pool.acquire().await?;
    let busy = enqueue(&mut conn, t(0)?, new_job("b", Some(req), (0, t(0)?))).await;
    assert!(matches!(busy, Err(QueueError::RequestBusy)));
    let job = take(&pool, t(1)?).await?.ok_or("no job")?;
    complete(&mut conn, job.hold, t(2)?).await?;
    put(&pool, t(3)?, new_job("b", Some(req), (0, t(3)?))).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn claim_takes_the_highest_priority_then_the_earliest_due_and_skips_future_jobs()
-> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let low = put(&pool, t(0)?, new_job("low", None, (0, t(0)?))).await?;
    let high = put(&pool, t(0)?, new_job("high", None, (5, t(10)?))).await?;
    let later = put(&pool, t(0)?, new_job("later", None, (9, t(1000)?))).await?;
    let first = take(&pool, t(20)?).await?.ok_or("none")?;
    assert_eq!(
        (first.hold.id, first.hold.epoch, first.attempt),
        (high, 1, 1)
    );
    let second = take(&pool, t(20)?).await?.ok_or("none")?;
    assert_eq!(second.hold.id, low);
    assert!(take(&pool, t(20)?).await?.is_none());
    assert_eq!(state_of(&pool, later).await?, "queued");
    assert_eq!(first.lease_expires_at, t(140)?);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn concurrent_claims_give_each_job_to_one_worker() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    put_many(&pool, 3).await?;
    let mut ids = claim_concurrently(&pool, 8).await?;
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
    Ok(())
}

async fn put_many(pool: &PgPool, count: usize) -> Result<(), Failure_> {
    let now = t(0)?;
    let jobs = (0..count).map(|n| new_job(&format!("j{n}"), None, (0, now)));
    put_all(pool, now, jobs.collect()).await
}

async fn put_all(pool: &PgPool, now: Instant, jobs: Vec<NewJob>) -> Result<(), Failure_> {
    let mut conn = pool.acquire().await?;
    let mut inserted = Vec::new();
    for job in jobs {
        inserted.push(enqueue(&mut conn, now, job).await?);
    }
    assert!(inserted.iter().all(|e| matches!(e, Enqueued::Created(_))));
    Ok(())
}

async fn claim_concurrently(pool: &PgPool, workers: usize) -> Result<Vec<Uuid>, Failure_> {
    let now = t(5)?;
    let tasks: Vec<_> = (0..workers)
        .map(|_| tokio::spawn(claim_id(pool.clone(), now)))
        .collect();
    let mut ids = Vec::new();
    for task in tasks {
        ids.extend(task.await??);
    }
    Ok(ids)
}

async fn claim_id(pool: PgPool, now: Instant) -> Result<Option<Uuid>, String> {
    let worker = ClaimRequest {
        worker: "w",
        now,
        lease: LEASE,
    };
    let claimed = claim(&pool, worker).await.map_err(|e| e.to_string())?;
    Ok(claimed.map(|job| job.hold.id))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_heartbeat_extends_the_lease_and_stores_the_cursor_only_for_the_current_epoch()
-> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    put(&pool, t(0)?, new_job("h", None, (0, t(0)?))).await?;
    let job = take(&pool, t(1)?).await?.ok_or("none")?;
    let mut conn = pool.acquire().await?;
    let beat = Beat {
        now: t(60)?,
        until: t(180)?,
        cursor: Some(serde_json::json!({"page": 4})),
    };
    assert!(heartbeat(&mut conn, job.hold, beat.clone()).await?);
    let cursor: serde_json::Value = sqlx::query_scalar("select cursor from jobs where id = $1")
        .bind(job.hold.id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(cursor, serde_json::json!({"page": 4}));
    let stale = Hold {
        id: job.hold.id,
        epoch: job.hold.epoch + 1,
    };
    assert!(!heartbeat(&mut conn, stale, beat).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn completion_is_idempotent_for_its_epoch_and_stale_for_another() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    put(&pool, t(0)?, new_job("c", None, (0, t(0)?))).await?;
    let job = take(&pool, t(1)?).await?.ok_or("none")?;
    let mut conn = pool.acquire().await?;
    assert_eq!(
        complete(&mut conn, job.hold, t(2)?).await?,
        Settled::Applied
    );
    assert_eq!(
        complete(&mut conn, job.hold, t(3)?).await?,
        Settled::AlreadyDone
    );
    let other = Hold {
        id: job.hold.id,
        epoch: 9,
    };
    assert_eq!(complete(&mut conn, other, t(3)?).await?, Settled::Stale);
    assert_eq!(state_of(&pool, job.hold.id).await?, "succeeded");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retryable_failure_waits_out_its_backoff_and_the_last_attempt_fails()
-> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let id = put(&pool, t(0)?, new_job("r", None, (0, t(0)?))).await?;
    let mut conn = pool.acquire().await?;
    let job = take(&pool, t(1)?).await?.ok_or("none")?;
    let mut bad = error(ErrorClass::Retryable);
    bad.jitter = Duration::from_secs(3);
    let outcome = fail(
        &mut conn,
        job.hold,
        Failure {
            error: bad,
            now: t(10)?,
        },
    )
    .await?;
    assert_eq!(outcome, Failed::Requeued { run_after: t(73)? });
    assert!(take(&pool, t(72)?).await?.is_none());
    let second = take(&pool, t(73)?).await?.ok_or("none")?;
    assert_eq!((second.hold.epoch, second.attempt), (2, 2));
    let failure = Failure {
        error: error(ErrorClass::Retryable),
        now: t(100)?,
    };
    fail(&mut conn, second.hold, failure.clone()).await?;
    let third = take(&pool, t(1000)?).await?.ok_or("none")?;
    assert_eq!(third.attempt, 3);
    assert_eq!(fail(&mut conn, third.hold, failure).await?, Failed::Ended);
    assert_eq!(state_of(&pool, id).await?, "failed");
    Ok(())
}

async fn fail_with(
    pool: &PgPool,
    hold: Hold,
    (error, now): (JobError, Instant),
) -> Result<Failed, Failure_> {
    let mut conn = pool.acquire().await?;
    Ok(fail(&mut conn, hold, Failure { error, now }).await?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn permanent_and_auth_errors_fail_at_once() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let id = put(&pool, t(0)?, new_job("p", None, (0, t(0)?))).await?;
    let job = take(&pool, t(1)?).await?.ok_or("none")?;
    let end = fail_with(&pool, job.hold, (error(ErrorClass::AuthRequired), t(2)?)).await?;
    assert_eq!(end, Failed::Ended);
    assert_eq!(state_of(&pool, id).await?, "failed");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_rate_limit_keeps_the_wait_asked_and_a_stale_hold_changes_nothing() -> Result<(), Failure_>
{
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    put(&pool, t(0)?, new_job("q", None, (0, t(0)?))).await?;
    let job = take(&pool, t(3)?).await?.ok_or("none")?;
    let mut limited = error(ErrorClass::RateLimited);
    limited.retry_after = Some(Duration::from_secs(90));
    let outcome = fail_with(&pool, job.hold, (limited, t(4)?)).await?;
    assert_eq!(outcome, Failed::Requeued { run_after: t(94)? });
    let stale = fail_with(&pool, job.hold, (error(ErrorClass::Permanent), t(5)?)).await?;
    assert_eq!(stale, Failed::Stale);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_reaper_requeues_expired_leases_and_fences_the_zombie() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let mut conn = pool.acquire().await?;
    let fresh = put(&pool, t(0)?, new_job("fresh", None, (0, t(0)?))).await?;
    let zombie = take(&pool, t(0)?).await?.ok_or("none")?;
    assert_eq!(zombie.hold.id, fresh);
    // Not expired yet: nothing happens.
    assert_eq!(reap(&mut conn, t(100)?).await?, Reaped::default());
    let first = reap(&mut conn, t(121)?).await?;
    assert_eq!((first.requeued, first.failed), (1, 0));
    assert_eq!(state_of(&pool, fresh).await?, "queued");
    // The zombie's late writes touch nothing, even after the job is claimed again.
    let again = take(&pool, t(122)?).await?.ok_or("none")?;
    assert_eq!(again.hold.epoch, 2);
    let done = complete(&mut conn, zombie.hold, t(123)?).await?;
    assert_eq!(done, Settled::Stale);
    let beat = Beat {
        now: t(124)?,
        until: t(500)?,
        cursor: None,
    };
    assert!(!heartbeat(&mut conn, zombie.hold, beat).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_reaper_fails_a_job_whose_attempts_are_used_up() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let mut conn = pool.acquire().await?;
    let id = put(&pool, t(0)?, new_job("gone", None, (0, t(0)?))).await?;
    take(&pool, t(0)?).await?;
    expire_and_reclaim(&pool, 121).await?;
    expire_and_reclaim(&pool, 300).await?;
    let last = reap(&mut conn, t(500)?).await?;
    assert_eq!((last.requeued, last.failed), (0, 1));
    let code: Option<String> = sqlx::query_scalar("select error_code from jobs where id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(code.as_deref(), Some("lease_expired"));
    assert_eq!(state_of(&pool, id).await?, "failed");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn cancel_ends_a_queued_job_at_once_and_flags_a_running_one() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let mut conn = pool.acquire().await?;
    let queued = put(&pool, t(0)?, new_job("x", None, (0, t(100)?))).await?;
    assert_eq!(cancel(&mut conn, queued, t(1)?).await?, Cancelled::Now);
    assert_eq!(
        cancel(&mut conn, queued, t(2)?).await?,
        Cancelled::NotActive
    );
    put(&pool, t(0)?, new_job("y", None, (0, t(0)?))).await?;
    let job = take(&pool, t(3)?).await?.ok_or("none")?;
    assert!(!cancel_requested(&mut conn, job.hold).await?);
    assert_eq!(
        acknowledge_cancel(&mut conn, job.hold, t(4)?).await?,
        Settled::Stale
    );
    assert_eq!(
        cancel(&mut conn, job.hold.id, t(5)?).await?,
        Cancelled::Flagged
    );
    assert!(cancel_requested(&mut conn, job.hold).await?);
    assert_eq!(
        acknowledge_cancel(&mut conn, job.hold, t(6)?).await?,
        Settled::Applied
    );
    assert_eq!(state_of(&pool, job.hold.id).await?, "cancelled");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_running_job_without_a_lease_is_refused_by_the_table() -> Result<(), Failure_> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let broken = sqlx::query(
        "insert into jobs (id, kind, state, run_after, idempotency_key, created_at)
         values ($1, 'scrape', 'running', now(), 'z', now())",
    )
    .bind(next_id())
    .execute(&pool)
    .await;
    assert!(broken.is_err());
    Ok(())
}

/// Lets the lease run out at `seconds`, reaps and claims the job again.
async fn expire_and_reclaim(pool: &PgPool, seconds: i64) -> Result<(), Failure_> {
    let mut conn = pool.acquire().await?;
    reap(&mut conn, t(seconds)?).await?;
    take(pool, t(seconds)?).await?;
    Ok(())
}
