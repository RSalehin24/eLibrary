//! Jobs and requests moving together against a real Postgres (gate Q4).

use std::time::Duration;

use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::queue::{ClaimRequest, Failed, Job, JobError, Kind, Settled, cancel, claim};
use svc_ingestion::requests::{
    Change, NewRequest, Revision, Source, Stamp, apply, create, revision_of,
};
use svc_ingestion::retry::ErrorClass;
use svc_ingestion::steps::{
    Advance, Finish, Settle, Started, fail_run, honor_cancel, reap_expired, start, succeed,
};
use svc_ingestion::transition::Event;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const LEASE: Duration = Duration::from_secs(120);

fn t(seconds: i64) -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000 + seconds).ok_or_else(|| "time".into())
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn make(pool: &PgPool) -> Result<(), Failure> {
    let request = NewRequest {
        id: id(1),
        source: Source::Url,
        url_key: "https://s/a".to_owned(),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: id(1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (id(2000), 3),
    };
    let mut conn = pool.acquire().await?;
    create(&mut conn, t(0)?, &request).await?;
    Ok(())
}

/// Claims the next job and starts its request in one transaction.
async fn take(pool: &PgPool, seconds: i64) -> Result<(Job, Started), Failure> {
    let mut tx = pool.begin().await?;
    let now = t(seconds)?;
    let worker = ClaimRequest {
        worker: "w1",
        now,
        lease: LEASE,
    };
    let job = claim(&mut *tx, worker).await?.ok_or("no job")?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now,
    };
    let started = start(&mut tx, &settle).await?;
    tx.commit().await?;
    Ok((job, started))
}

async fn finish(
    pool: &PgPool,
    job: &Job,
    (advance, next, seconds): (Advance, u128, i64),
) -> Result<Settled, Failure> {
    let mut tx = pool.begin().await?;
    let settle = Settle {
        job,
        actor: "worker",
        now: t(seconds)?,
    };
    let done = Finish {
        advance,
        next_job: id(next),
    };
    let settled = succeed(&mut tx, &settle, &done).await?;
    tx.commit().await?;
    Ok(settled)
}

/// Claims the next job and finishes it with a step that leads to `kind`.
async fn pass(pool: &PgPool, kind: Kind, (next, seconds): (u128, i64)) -> Result<(), Failure> {
    let (job, started) = take(pool, seconds).await?;
    assert_eq!(started, Started::Running);
    finish(pool, &job, (Advance::Next(kind), next, seconds + 1)).await?;
    Ok(())
}

/// Claims the next job and fails it with a retryable error; `true` when that ended it.
async fn fail_once(pool: &PgPool, seconds: i64) -> Result<bool, Failure> {
    let (job, _) = take(pool, seconds).await?;
    let mut tx = pool.begin().await?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(seconds)?,
    };
    let result = fail_run(&mut tx, &settle, error(ErrorClass::Retryable)).await?;
    tx.commit().await?;
    Ok(matches!(result, Failed::Ended))
}

/// Claims the next job and lets the reaper take it back.
async fn expire_once(pool: &PgPool, seconds: i64) -> Result<(), Failure> {
    take(pool, seconds).await?;
    let mut conn = pool.acquire().await?;
    reap_expired(
        &mut conn,
        Stamp {
            actor: "reaper",
            now: t(seconds + 1000)?,
        },
    )
    .await?;
    Ok(())
}

async fn request_state(pool: &PgPool) -> Result<(String, Option<String>, String), Failure> {
    let row: (String, Option<String>, Option<String>) =
        sqlx::query_as("select status, outcome, step from requests where id = $1")
            .bind(id(1))
            .fetch_one(pool)
            .await?;
    Ok((row.0, row.1, row.2.unwrap_or_default()))
}

async fn jobs_in(pool: &PgPool, state: &str) -> Result<i64, Failure> {
    Ok(
        sqlx::query_scalar("select count(*) from jobs where state = $1")
            .bind(state)
            .fetch_one(pool)
            .await?,
    )
}

fn error(class: ErrorClass) -> JobError {
    JobError {
        class,
        code: "boom".to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    }
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_whole_pipeline_ends_published_with_one_job_at_a_time() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    pass(&pool, Kind::Curate, (3000, 1)).await?;
    pass(&pool, Kind::DuplicateCheck, (3001, 11)).await?;
    pass(&pool, Kind::Build, (3002, 21)).await?;
    let seconds = 31;
    let (build, _) = take(&pool, seconds).await?;
    finish(&pool, &build, (Advance::Built, 3100, seconds + 1)).await?;
    assert_eq!(
        request_state(&pool).await?,
        (
            "running".to_owned(),
            Some("built".to_owned()),
            "publish".to_owned()
        )
    );
    let (publish, started) = take(&pool, seconds + 2).await?;
    assert_eq!((publish.kind, started), (Kind::Publish, Started::Running));
    let advance = Advance::Published { version_id: id(77) };
    finish(&pool, &publish, (advance, 3200, seconds + 3)).await?;
    let state = request_state(&pool).await?;
    assert_eq!(
        (state.0.as_str(), state.1.as_deref()),
        ("done", Some("published"))
    );
    assert_eq!(jobs_in(&pool, "queued").await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_repeated_success_changes_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (job, _) = take(&pool, 1).await?;
    let first = finish(&pool, &job, (Advance::Next(Kind::Curate), 3000, 2)).await?;
    let again = finish(&pool, &job, (Advance::Next(Kind::Curate), 3001, 3)).await?;
    assert_eq!((first, again), (Settled::Applied, Settled::AlreadyDone));
    assert_eq!(jobs_in(&pool, "queued").await?, 1);
    let audits: i64 = sqlx::query_scalar("select count(*) from audit_log")
        .fetch_one(&pool)
        .await?;
    assert_eq!(audits, 3);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_rolled_back_success_leaves_job_request_and_next_job_alone() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (job, _) = take(&pool, 1).await?;
    let mut tx = pool.begin().await?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(2)?,
    };
    let done = Finish {
        advance: Advance::Next(Kind::Curate),
        next_job: id(3000),
    };
    succeed(&mut tx, &settle, &done).await?;
    tx.rollback().await?;
    assert_eq!(jobs_in(&pool, "running").await?, 1);
    assert_eq!(request_state(&pool).await?.0, "running");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retryable_failure_requeues_both_until_the_attempts_run_out() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let ended = [
        fail_once(&pool, 1).await?,
        fail_once(&pool, 100_001).await?,
        fail_once(&pool, 200_001).await?,
    ];
    assert_eq!(ended, [false, false, true]);
    let state = request_state(&pool).await?;
    assert_eq!(
        (state.0.as_str(), state.1.as_deref()),
        ("failed", Some("failed"))
    );
    let code: Option<String> =
        sqlx::query_scalar("select last_error_code from requests where id = $1")
            .bind(id(1))
            .fetch_one(&pool)
            .await?;
    assert_eq!(code.as_deref(), Some("boom"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retry_leaves_the_request_queued() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (job, _) = take(&pool, 1).await?;
    let mut conn = pool.acquire().await?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(2)?,
    };
    fail_run(&mut conn, &settle, error(ErrorClass::RateLimited)).await?;
    assert_eq!(request_state(&pool).await?.0, "queued");
    assert_eq!(jobs_in(&pool, "queued").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn auth_required_parks_the_request_awaiting_credential() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (job, _) = take(&pool, 1).await?;
    let mut conn = pool.acquire().await?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(2)?,
    };
    fail_run(&mut conn, &settle, error(ErrorClass::AuthRequired)).await?;
    assert_eq!(request_state(&pool).await?.0, "awaiting_credential");
    assert_eq!(jobs_in(&pool, "failed").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_zombie_success_after_the_reaper_writes_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (zombie, _) = take(&pool, 1).await?;
    let mut conn = pool.acquire().await?;
    let stamp = Stamp {
        actor: "reaper",
        now: t(500)?,
    };
    let outcome = reap_expired(&mut conn, stamp).await?;
    assert_eq!((outcome.reaped.requeued, outcome.skipped.len()), (1, 0));
    assert_eq!(request_state(&pool).await?.0, "queued");
    let settled = finish(&pool, &zombie, (Advance::Next(Kind::Curate), 3000, 501)).await?;
    assert_eq!(settled, Settled::Stale);
    assert_eq!(request_state(&pool).await?.0, "queued");
    assert_eq!(jobs_in(&pool, "queued").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_reaper_fails_the_request_when_the_attempts_are_gone() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    expire_once(&pool, 1).await?;
    expire_once(&pool, 2000).await?;
    expire_once(&pool, 4000).await?;
    let state = request_state(&pool).await?;
    assert_eq!(
        (state.0.as_str(), state.1.as_deref()),
        ("failed", Some("failed"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_cancel_flag_ends_job_and_request_together() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let (job, _) = take(&pool, 1).await?;
    let mut conn = pool.acquire().await?;
    cancel(&mut conn, job.hold.id, t(2)?).await?;
    let revision = revision_of(&mut conn, id(1)).await?;
    let change = Change::new(
        revision,
        Event::CancelRequested,
        Stamp {
            actor: "user:1",
            now: t(2)?,
        },
    );
    apply(&mut conn, &change).await?;
    assert_eq!(request_state(&pool).await?.0, "running");
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(3)?,
    };
    assert_eq!(honor_cancel(&mut conn, &settle).await?, Settled::Applied);
    assert_eq!(request_state(&pool).await?.0, "cancelled");
    assert_eq!(jobs_in(&pool, "cancelled").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_request_cancelled_before_the_start_abandons_the_job() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let mut conn = pool.acquire().await?;
    let worker = ClaimRequest {
        worker: "w1",
        now: t(1)?,
        lease: LEASE,
    };
    let job = claim(&mut *conn, worker).await?.ok_or("no job")?;
    let revision: Revision = revision_of(&mut conn, id(1)).await?;
    let change = Change::new(
        revision,
        Event::CancelRequested,
        Stamp {
            actor: "user:1",
            now: t(1)?,
        },
    );
    apply(&mut conn, &change).await?;
    let settle = Settle {
        job: &job,
        actor: "worker",
        now: t(2)?,
    };
    assert_eq!(start(&mut conn, &settle).await?, Started::Abandoned);
    assert_eq!(jobs_in(&pool, "cancelled").await?, 1);
    assert_eq!(request_state(&pool).await?.0, "cancelled");
    Ok(())
}
