//! Request creation and status changes against a real Postgres (gate Q4).

use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::requests::{
    Change, NewRequest, RequestError, Revision, Source, Stamp, apply, create,
};
use svc_ingestion::retry::ErrorClass;
use svc_ingestion::transition::{Event, Status};
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

fn t(seconds: i64) -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000 + seconds).ok_or_else(|| "time".into())
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn new_request(n: u128, url: &str) -> NewRequest {
    NewRequest {
        id: id(n),
        source: Source::Url,
        url_key: url.to_owned(),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: id(n + 1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (id(n + 2000), 3),
    }
}

async fn make(pool: &PgPool, n: u128, url: &str) -> Result<(), Failure> {
    let mut conn = pool.acquire().await?;
    create(&mut conn, t(0)?, &new_request(n, url)).await?;
    Ok(())
}

fn moving(n: u128, version: i64, event: Event) -> Result<Change<'static>, Failure> {
    let revision = Revision {
        id: id(n),
        state_version: version,
    };
    let now = t(version)?;
    Ok(Change::new(
        revision,
        event,
        Stamp {
            actor: "worker",
            now,
        },
    ))
}

async fn count(pool: &PgPool, table: &str) -> Result<i64, Failure> {
    let query = match table {
        "audit_log" => "select count(*) from audit_log",
        "events" => "select count(*) from events",
        "jobs" => "select count(*) from jobs",
        "requests" => "select count(*) from requests",
        other => return Err(format!("unknown table {other}").into()),
    };
    Ok(sqlx::query_scalar(query).fetch_one(pool).await?)
}

/// Applies the events in order, each at the version the last one produced.
async fn run(pool: &PgPool, n: u128, events: &[Event]) -> Result<i64, Failure> {
    let mut version = 0;
    for event in events {
        version = step(pool, (n, version), *event).await?;
    }
    Ok(version)
}

async fn step(pool: &PgPool, (n, version): (u128, i64), event: Event) -> Result<i64, Failure> {
    let mut conn = pool.acquire().await?;
    let change = moving(n, version, event)?;
    Ok(apply(&mut conn, &change).await?.state_version)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn creating_a_request_queues_its_scrape_job_and_writes_audit_and_event() -> Result<(), Failure>
{
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let job: String = sqlx::query_scalar("select kind from jobs where request_id = $1")
        .bind(id(1))
        .fetch_one(&pool)
        .await?;
    assert_eq!(job, "scrape");
    assert_eq!(count(&pool, "audit_log").await?, 1);
    assert_eq!(count(&pool, "events").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_second_active_request_for_a_url_writes_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let mut tx = pool.begin().await?;
    let again = create(&mut tx, t(1)?, &new_request(2, "https://s/a")).await;
    assert!(matches!(again, Err(RequestError::ActiveRequestExists)));
    drop(tx);
    assert_eq!(count(&pool, "requests").await?, 1);
    assert_eq!(count(&pool, "jobs").await?, 1);
    assert_eq!(count(&pool, "audit_log").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_pipeline_to_published_bumps_the_version_and_logs_every_step() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let version = run(
        &pool,
        1,
        &[
            Event::Claimed,
            Event::StepDone,
            Event::Claimed,
            Event::Built,
        ],
    )
    .await?;
    let mut conn = pool.acquire().await?;
    let mut publish = moving(1, version, Event::Published)?;
    publish.version_id = Some(id(77));
    let moved = apply(&mut conn, &publish).await?;
    assert_eq!(moved.status, Status::Done);
    assert_eq!(moved.state_version, 5);
    assert_eq!(count(&pool, "audit_log").await?, 6);
    assert_eq!(count(&pool, "events").await?, 6);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_stale_version_and_an_illegal_event_change_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    step(&pool, (1, 0), Event::Claimed).await?;
    let mut conn = pool.acquire().await?;
    let stale = moving(1, 0, Event::StepDone)?;
    assert!(matches!(
        apply(&mut conn, &stale).await,
        Err(RequestError::Stale {
            expected: 0,
            current: 1
        })
    ));
    let bad = moving(1, 1, Event::Claimed)?;
    let result = apply(&mut conn, &bad).await;
    assert!(matches!(
        &result,
        Err(RequestError::NotAllowed { status: "running", allowed, .. })
            if allowed.contains(&"step_done")
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn published_without_a_version_is_refused_and_leaves_no_trace() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let version = step(&pool, (1, 0), Event::Claimed).await?;
    let audits = count(&pool, "audit_log").await?;
    let mut tx = pool.begin().await?;
    let change = moving(1, version, Event::Published)?;
    assert!(apply(&mut tx, &change).await.is_err());
    drop(tx);
    assert_eq!(count(&pool, "audit_log").await?, audits);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_rolled_back_change_leaves_neither_audit_nor_event() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let mut tx = pool.begin().await?;
    let change = moving(1, 0, Event::Claimed)?;
    apply(&mut tx, &change).await?;
    tx.rollback().await?;
    assert_eq!(count(&pool, "audit_log").await?, 1);
    assert_eq!(count(&pool, "events").await?, 1);
    let status: String = sqlx::query_scalar("select status from requests where id = $1")
        .bind(id(1))
        .fetch_one(&pool)
        .await?;
    assert_eq!(status, "queued");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn failed_then_retry_clears_the_error_unless_the_url_is_taken() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let mut version = step(&pool, (1, 0), Event::Claimed).await?;
    let mut conn = pool.acquire().await?;
    let mut fail = moving(1, version, Event::Failed)?;
    fail.error = Some((ErrorClass::Permanent, "parse_failed"));
    version = apply(&mut conn, &fail).await?.state_version;
    let code: Option<String> =
        sqlx::query_scalar("select last_error_code from requests where id = $1")
            .bind(id(1))
            .fetch_one(&pool)
            .await?;
    assert_eq!(code.as_deref(), Some("parse_failed"));
    // The failed request no longer counts as active, so a new one may take the URL.
    make(&pool, 2, "https://s/a").await?;
    let retry = moving(1, version, Event::Retry)?;
    assert!(matches!(
        apply(&mut conn, &retry).await,
        Err(RequestError::ActiveRequestExists)
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_discarded_request_cannot_be_retried() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let version = run(&pool, 1, &[Event::Claimed, Event::Failed, Event::Discard]).await?;
    let mut conn = pool.acquire().await?;
    let retry = moving(1, version, Event::Retry)?;
    assert!(matches!(
        apply(&mut conn, &retry).await,
        Err(RequestError::NotAllowed { .. })
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn two_writers_with_one_version_give_one_winner() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let a = step(&pool, (1, 0), Event::Claimed);
    let b = step(&pool, (1, 0), Event::Claimed);
    let (first, second) = tokio::join!(a, b);
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_audit_log_cannot_be_changed() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "https://s/a").await?;
    let update = sqlx::query("update audit_log set actor = 'x'")
        .execute(&pool)
        .await;
    assert!(update.is_err());
    let delete = sqlx::query("delete from audit_log").execute(&pool).await;
    assert!(delete.is_err());
    Ok(())
}
