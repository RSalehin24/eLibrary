//! The catalog event pull against a stub catalog on a real socket and a real Postgres: ignored in
//! a plain `cargo test`; run by `cargo xtask check` (gate Q4).

use axum::Router;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::events::{Hub, PullError, pull_all, pull_once};

type Failure = Box<dyn std::error::Error>;

const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";
const V1: &str = "00000000-0000-7000-8000-0000000000c1";
const V2: &str = "00000000-0000-7000-8000-0000000000c2";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn published(cursor: i64, version: &str) -> String {
    format!(
        r#"{{"cursor":{cursor},"id":"00000000-0000-7000-8000-0000000002{cursor:02}","type":"book.published","v":1,"subject_id":"{BOOK}","payload":{{"book_id":"{BOOK}","slug":"pather-panchali","version_id":"{version}","version_no":{cursor},"epub_sha256":"{SHA}"}},"at":"2026-11-29T08:30:00.000Z"}}"#
    )
}

fn unpublished(cursor: i64, version: Option<&str>) -> String {
    let version = version.map_or_else(String::new, |v| format!(r#""version_id":"{v}","#));
    format!(
        r#"{{"cursor":{cursor},"id":"00000000-0000-7000-8000-0000000002{cursor:02}","type":"book.unpublished","v":1,"subject_id":"{BOOK}","payload":{{"book_id":"{BOOK}",{version}"reason":"archived"}},"at":"2026-11-29T08:30:00.000Z"}}"#
    )
}

fn page(events: &[String], next: i64) -> String {
    format!(r#"{{"events":[{}],"next":{next}}}"#, events.join(","))
}

/// A stub catalog answering every `/internal/events` call with the given status and body.
async fn stub(status: StatusCode, body: String) -> Result<String, Failure> {
    let app = Router::new().route(
        "/internal/events",
        get(move || std::future::ready(answer(status, body.clone()))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

fn answer(status: StatusCode, body: String) -> Response {
    (status, [("content-type", "application/json")], body).into_response()
}

fn caller() -> Result<Caller, Failure> {
    let issuer = TokenIssuer::new(
        ServiceName::parse("reader")?,
        KeyId(1),
        SigningKey::new(vec![9; 32])?,
    );
    Ok(Caller::new(issuer))
}

fn now() -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000).ok_or_else(|| "bad instant".into())
}

async fn pull(pool: &PgPool, status: StatusCode, body: String) -> Result<usize, Failure> {
    let base = stub(status, body).await?;
    let caller = caller()?;
    let hub = Hub {
        pool,
        caller: &caller,
        catalog_base: &base,
    };
    Ok(pull_all(hub, now()?).await?)
}

async fn pool() -> Result<PgPool, Failure> {
    Ok(TestDatabase::create(&MIGRATIONS).await?.pool)
}

async fn states(pool: &PgPool) -> Result<Vec<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "select version_id::text, state from reading_copies order by version_id::text",
    )
    .fetch_all(pool)
    .await?)
}

async fn jobs(pool: &PgPool) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar("select count(*) from copy_jobs")
        .fetch_one(pool)
        .await?)
}

async fn cursor(pool: &PgPool) -> Result<i64, Failure> {
    let found: Option<i64> =
        sqlx::query_scalar("select cursor from event_cursors where source = 'catalog'")
            .fetch_optional(pool)
            .await?;
    Ok(found.unwrap_or(0))
}

fn building(version: &str) -> (String, String) {
    (version.to_owned(), "building".to_owned())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_published_book_gets_a_building_copy_and_one_job_and_a_replay_changes_nothing()
-> Result<(), Failure> {
    let pool = pool().await?;
    let body = page(&[published(1, V1)], 1);
    assert_eq!(pull(&pool, StatusCode::OK, body.clone()).await?, 1);
    assert_eq!(states(&pool).await?, [building(V1)]);
    assert_eq!((jobs(&pool).await?, cursor(&pool).await?), (1, 1));
    assert_eq!(pull(&pool, StatusCode::OK, body).await?, 0);
    assert_eq!((jobs(&pool).await?, cursor(&pool).await?), (1, 1));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unpublishing_withdraws_the_copies_drops_their_jobs_and_republishing_revives_one()
-> Result<(), Failure> {
    let pool = pool().await?;
    pull(&pool, StatusCode::OK, page(&[published(1, V1)], 1)).await?;
    let gone = page(&[unpublished(2, None)], 2);
    assert_eq!(pull(&pool, StatusCode::OK, gone).await?, 1);
    assert_eq!(
        states(&pool).await?,
        [(V1.to_owned(), "withdrawn".to_owned())]
    );
    assert_eq!(jobs(&pool).await?, 0);
    let back = page(&[published(3, V1)], 3);
    assert_eq!(pull(&pool, StatusCode::OK, back).await?, 1);
    assert_eq!(states(&pool).await?, [building(V1)]);
    assert_eq!(jobs(&pool).await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unpublishing_one_version_leaves_the_other_and_an_unknown_book_is_a_no_op()
-> Result<(), Failure> {
    let pool = pool().await?;
    pull(
        &pool,
        StatusCode::OK,
        page(&[published(1, V1), published(2, V2)], 2),
    )
    .await?;
    let one = page(&[unpublished(3, Some(V1))], 3);
    assert_eq!(pull(&pool, StatusCode::OK, one).await?, 1);
    let expected = [(V1.to_owned(), "withdrawn".to_owned()), building(V2)];
    assert_eq!(states(&pool).await?, expected);
    let other = unpublished(4, None).replace(BOOK, "00000000-0000-7000-8000-0000000000ff");
    assert_eq!(pull(&pool, StatusCode::OK, page(&[other], 4)).await?, 0);
    assert_eq!(cursor(&pool).await?, 4);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_ready_copy_is_not_touched_by_a_second_publish_event() -> Result<(), Failure> {
    let pool = pool().await?;
    pull(&pool, StatusCode::OK, page(&[published(1, V1)], 1)).await?;
    sqlx::query(
        "update reading_copies set state = 'ready', title = 't', language = 'bn',
                package_path = 'p', content_hash = 'h', package_bytes = 1, built_at = now()",
    )
    .execute(&pool)
    .await?;
    sqlx::query("delete from copy_jobs").execute(&pool).await?;
    assert_eq!(
        pull(&pool, StatusCode::OK, page(&[published(2, V1)], 2)).await?,
        0
    );
    assert_eq!(states(&pool).await?, [(V1.to_owned(), "ready".to_owned())]);
    assert_eq!(jobs(&pool).await?, 0);
    Ok(())
}

/// The error of one pull against a stub answering `status` and `body`.
async fn failed_pull(pool: &PgPool, status: StatusCode, body: &str) -> Result<PullError, Failure> {
    let base = stub(status, body.to_owned()).await?;
    pull_error(pool, &base).await
}

async fn pull_error(pool: &PgPool, base: &str) -> Result<PullError, Failure> {
    let caller = caller()?;
    let hub = Hub {
        pool,
        caller: &caller,
        catalog_base: base,
    };
    pull_once(hub, now()?)
        .await
        .err()
        .ok_or_else(|| "the pull should have failed".into())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_failing_or_malformed_source_changes_nothing_and_keeps_the_cursor() -> Result<(), Failure>
{
    let pool = pool().await?;
    let error = failed_pull(&pool, StatusCode::INTERNAL_SERVER_ERROR, "").await?;
    assert!(matches!(error, PullError::Status(500)));
    let error = failed_pull(&pool, StatusCode::OK, "not json").await?;
    assert!(matches!(error, PullError::Malformed));
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", closed.local_addr()?);
    drop(closed);
    assert!(matches!(
        pull_error(&pool, &base).await?,
        PullError::Unreachable
    ));
    assert_eq!((cursor(&pool).await?, states(&pool).await?.len()), (0, 0));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_database_allows_one_ready_copy_per_book() -> Result<(), Failure> {
    let pool = pool().await?;
    pull(
        &pool,
        StatusCode::OK,
        page(&[published(1, V1), published(2, V2)], 2),
    )
    .await?;
    let ready = "update reading_copies set state = 'ready', title = 't', language = 'bn',
                 package_path = 'p', content_hash = 'h', package_bytes = 1, built_at = now()
                 where version_id = $1::uuid";
    sqlx::query(ready).bind(V1).execute(&pool).await?;
    assert!(sqlx::query(ready).bind(V2).execute(&pool).await.is_err());
    Ok(())
}
