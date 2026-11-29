//! The worker loop pieces against a real Postgres (gate Q4): claim, run, settle, reap.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use platform_testkit::{FakeClock, TestDatabase};
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::queue::{Job, JobError, Kind, Settled};
use svc_ingestion::requests::{NewRequest, Source, create};
use svc_ingestion::retry::ErrorClass;
use svc_ingestion::steps::Advance;
use svc_ingestion::worker::{
    Context, Executor, Outcome, Running, Worked, Worker, reap_once, work_once,
};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const START: i64 = 1_800_000_000;

/// Gives the scripted outcomes in order; `Cancelled` is what it answers when the job was flagged.
struct Scripted {
    outcomes: Mutex<VecDeque<Outcome>>,
    pool: PgPool,
    flag_first: bool,
}

impl Executor for Scripted {
    fn run<'a>(&'a self, job: &'a Job, context: &'a Context) -> Running<'a> {
        Box::pin(scripted_run(self, job, context))
    }
}

async fn flagged(script: &Scripted, job: &Job, context: &Context) -> bool {
    let flag = "update jobs set cancel_requested = true where id = $1";
    let _ = sqlx::query(flag)
        .bind(job.hold.id)
        .execute(&script.pool)
        .await;
    context.cancel_requested().await.unwrap_or(false)
}

async fn scripted_run(script: &Scripted, job: &Job, context: &Context) -> Outcome {
    if script.flag_first && flagged(script, job, context).await {
        return Outcome::Cancelled;
    }
    let next = script
        .outcomes
        .lock()
        .ok()
        .and_then(|mut queue| queue.pop_front());
    next.unwrap_or(Outcome::Failed(error(ErrorClass::Permanent)))
}

fn error(class: ErrorClass) -> JobError {
    JobError {
        class,
        code: "boom".to_owned(),
        retry_after: None,
        jitter: Duration::ZERO,
    }
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

static NEXT: AtomicU64 = AtomicU64::new(5000);

struct Harness {
    worker: Worker,
    clock: Arc<FakeClock>,
    pool: PgPool,
}

async fn seed_request(pool: &PgPool) -> Result<(), Failure> {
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
    let now = Instant::from_unix_seconds(START).ok_or("time")?;
    create(&mut *pool.acquire().await?, now, &request).await?;
    Ok(())
}

async fn harness(script: Option<(Vec<Outcome>, bool)>) -> Result<Harness, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    seed_request(&pool).await?;
    let clock = Arc::new(FakeClock::at_unix_seconds(START));
    let mut executors: HashMap<Kind, Arc<dyn Executor>> = HashMap::new();
    if let Some((outcomes, flag_first)) = script {
        let pool = pool.clone();
        let scripted = Scripted {
            outcomes: Mutex::new(outcomes.into()),
            pool,
            flag_first,
        };
        executors.insert(Kind::Scrape, Arc::new(scripted));
    }
    let worker = Worker {
        pool: pool.clone(),
        name: "w1".to_owned(),
        lease: Duration::from_secs(120),
        clock: clock.clone(),
        ids: Arc::new(|| Uuid::from_u128(u128::from(NEXT.fetch_add(1, Ordering::Relaxed)))),
        executors,
    };
    Ok(Harness {
        worker,
        clock,
        pool,
    })
}

async fn attempt(pool: &PgPool) -> Result<(String, Option<String>), Failure> {
    Ok(
        sqlx::query_as("select status, error_code from request_attempts where request_id = $1")
            .bind(id(1))
            .fetch_one(pool)
            .await?,
    )
}

async fn status(pool: &PgPool) -> Result<String, Failure> {
    Ok(
        sqlx::query_scalar("select status from requests where id = $1")
            .bind(id(1))
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_empty_queue_is_idle() -> Result<(), Failure> {
    let h = harness(None).await?;
    work_once(&h.worker).await?;
    assert_eq!(work_once(&h.worker).await?, Worked::Idle);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_finished_step_settles_job_request_and_attempt() -> Result<(), Failure> {
    let h = harness(Some((
        vec![Outcome::Finished(Advance::Next(Kind::Curate))],
        false,
    )))
    .await?;
    let worked = work_once(&h.worker).await?;
    assert_eq!(
        worked,
        Worked::Ran {
            kind: Kind::Scrape,
            settled: Settled::Applied
        }
    );
    assert_eq!(status(&h.pool).await?, "queued");
    assert_eq!(attempt(&h.pool).await?, ("succeeded".to_owned(), None));
    let kind: String = sqlx::query_scalar("select kind from jobs where state = 'queued'")
        .fetch_one(&h.pool)
        .await?;
    assert_eq!(kind, "curate");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_kind_without_an_executor_fails_permanently() -> Result<(), Failure> {
    let h = harness(None).await?;
    work_once(&h.worker).await?;
    assert_eq!(status(&h.pool).await?, "failed");
    assert_eq!(
        attempt(&h.pool).await?,
        ("failed".to_owned(), Some("no_executor".to_owned()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retryable_failure_is_recorded_as_requeued() -> Result<(), Failure> {
    let h = harness(Some((
        vec![Outcome::Failed(error(ErrorClass::Retryable))],
        false,
    )))
    .await?;
    work_once(&h.worker).await?;
    assert_eq!(status(&h.pool).await?, "queued");
    assert_eq!(
        attempt(&h.pool).await?,
        ("requeued".to_owned(), Some("boom".to_owned()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_executor_that_sees_the_flag_cancels_job_and_request() -> Result<(), Failure> {
    let h = harness(Some((vec![], true))).await?;
    work_once(&h.worker).await?;
    assert_eq!(status(&h.pool).await?, "cancelled");
    assert_eq!(attempt(&h.pool).await?.0, "cancelled");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_expired_lease_is_reaped_and_its_attempt_marked_lost() -> Result<(), Failure> {
    let h = harness(Some((vec![], false))).await?;
    // Claim by hand and never settle: the worker "died" mid-run.
    let now = Instant::from_unix_seconds(START).ok_or("time")?;
    let mut tx = h.pool.begin().await?;
    let request = svc_ingestion::queue::ClaimRequest {
        worker: "dead",
        now,
        lease: Duration::from_secs(120),
    };
    let job = svc_ingestion::queue::claim(&mut *tx, request)
        .await?
        .ok_or("no job")?;
    let settle = svc_ingestion::steps::Settle {
        job: &job,
        actor: "dead",
        now,
    };
    svc_ingestion::steps::start(&mut tx, &settle).await?;
    svc_ingestion::attempts::open(&mut tx, &job, now).await?;
    tx.commit().await?;
    h.clock.advance(Duration::from_secs(500));
    let outcome = reap_once(&h.worker).await?;
    assert_eq!(outcome.reaped.requeued, 1);
    assert_eq!(status(&h.pool).await?, "queued");
    assert_eq!(
        attempt(&h.pool).await?,
        ("lost".to_owned(), Some("lease_expired".to_owned()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_round_runs_jobs_back_to_back_up_to_its_limit() -> Result<(), Failure> {
    let h = harness(Some((
        vec![Outcome::Finished(Advance::Next(Kind::Curate))],
        false,
    )))
    .await?;
    assert_eq!(svc_ingestion::runner::run_jobs(&h.worker, 1).await, 1);
    assert_eq!(status(&h.pool).await?, "queued");
    // The curate job has no executor: it runs, fails, and the queue is then empty.
    assert_eq!(svc_ingestion::runner::run_jobs(&h.worker, 5).await, 1);
    assert_eq!(status(&h.pool).await?, "failed");
    assert_eq!(svc_ingestion::runner::run_jobs(&h.worker, 5).await, 0);
    Ok(())
}
