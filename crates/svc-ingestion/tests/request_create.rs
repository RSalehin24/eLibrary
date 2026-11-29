//! `POST /api/ingestion/requests` through the router against a real Postgres and a stub identity
//! on a real socket: ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Answered, Call, Failure, send, stub_identity, world};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;

const PATH: &str = "/api/ingestion/requests";
const HOST: &str = "books.example";

async fn app(pool: &PgPool) -> Result<Router, Failure> {
    let allow = (StatusCode::OK, json!({"decision": "allow"}));
    world(
        pool.clone(),
        stub_identity(allow).await?,
        vec![HOST.to_owned()],
    )
}

async fn post(app: &Router, key: Option<&str>, body: &str) -> Result<Answered, Failure> {
    let headers: Vec<(&str, &str)> = key.map(|k| ("Idempotency-Key", k)).into_iter().collect();
    let call = Call {
        method: "POST",
        path: PATH,
        signed_in: true,
        body,
        extra: &headers,
    };
    send(app, call).await
}

fn source(slug: &str) -> String {
    json!({"source_url": format!("https://{HOST}/books/{slug}/")}).to_string()
}

async fn count(pool: &PgPool, table: &str) -> Result<i64, Failure> {
    let sql = match table {
        "requests" => "select count(*) from requests",
        "jobs" => "select count(*) from jobs where kind = 'scrape'",
        "audit" => "select count(*) from audit_log where action = 'request.create'",
        _ => "select count(*) from request_idempotency",
    };
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

fn text<'a>(answered: &'a Answered, name: &str) -> Option<&'a str> {
    answered.json.get(name).and_then(Value::as_str)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_source_address_creates_a_queued_request_with_its_scrape_job() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let created = post(&app, Some("k1"), &source("pather-panchali")).await?;
    assert_eq!(created.status, StatusCode::CREATED);
    assert_eq!(text(&created, "status"), Some("queued"));
    assert_eq!(text(&created, "step"), Some("scrape"));
    assert_eq!(text(&created, "intent"), Some("create"));
    assert_eq!(text(&created, "origin"), Some("operator"));
    assert_eq!(
        text(&created, "url_key"),
        Some("https://books.example/books/pather-panchali/")
    );
    let counts = [
        count(&pool, "requests").await?,
        count(&pool, "jobs").await?,
        count(&pool, "audit").await?,
        count(&pool, "keys").await?,
    ];
    assert_eq!(counts, [1, 1, 1, 1]);
    let id = text(&created, "id").ok_or("id")?;
    let shown = common::get(&app, &format!("{PATH}/{id}"), true).await?;
    assert_eq!(shown.status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_repeat_with_the_same_key_returns_the_first_request() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let first = post(&app, Some("k1"), &source("a")).await?;
    let again = post(&app, Some("k1"), &source("a")).await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(text(&first, "id"), text(&again, "id"));
    assert_eq!(count(&pool, "requests").await?, 1);
    let other = post(&app, Some("k1"), &source("b")).await?;
    assert_eq!(
        (other.status, other.code()),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("idempotency_conflict")
        )
    );
    assert_eq!(count(&pool, "requests").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_active_request_for_the_source_blocks_a_second_one() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let first = post(&app, Some("k1"), &source("a")).await?;
    let spelled = json!({"source_url": "https://BOOKS.example/books/a?x=1"}).to_string();
    let second = post(&app, Some("k2"), &spelled).await?;
    assert_eq!(
        (second.status, second.code()),
        (StatusCode::CONFLICT, Some("conflict"))
    );
    let existing = second
        .json
        .pointer("/error/details/request_id")
        .and_then(Value::as_str);
    assert_eq!(existing, text(&first, "id"));
    assert_eq!(count(&pool, "requests").await?, 1);
    assert_eq!(count(&pool, "keys").await?, 1);
    Ok(())
}

async fn refused(app: &Router, key: Option<&str>, bodies: &[&str]) -> Result<(), Failure> {
    for body in bodies {
        let answered = post(app, key, body).await?;
        assert_eq!(
            (answered.status, answered.code()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
            "{body}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_bodies_and_keys_are_refused_and_write_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let bodies = [
        "not json",
        "{}",
        r#"{"source_url": 5}"#,
        r#"{"source_url": "http://books.example/books/a/"}"#,
        r#"{"source_url": "https://other.example/books/a/"}"#,
        r#"{"source_url": "https://books.example/lessons/a/"}"#,
        r#"{"title": "পথের পাঁচালী"}"#,
        r#"{"source_url": "https://books.example/books/a/", "title": "x"}"#,
        r#"{"source_url": "https://books.example/books/a/", "extra": 1}"#,
    ];
    refused(&app, Some("k"), &bodies).await?;
    refused(&app, None, &[&source("a")]).await?;
    refused(&app, Some(&"k".repeat(201)), &[&source("a")]).await?;
    refused(&app, Some("has space"), &[&source("a")]).await?;
    assert_eq!(count(&pool, "requests").await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn no_configured_host_accepts_no_address() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let allow = (StatusCode::OK, json!({"decision": "allow"}));
    let app = world(pool.clone(), stub_identity(allow).await?, Vec::new())?;
    refused(&app, Some("k"), &[&source("a")]).await?;
    assert_eq!(count(&pool, "requests").await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn creating_needs_the_operate_scope() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let deny = (
        StatusCode::OK,
        json!({"decision": "deny", "reason": "no_scope"}),
    );
    let app = world(
        pool.clone(),
        stub_identity(deny).await?,
        vec![HOST.to_owned()],
    )?;
    let answered = post(&app, Some("k"), &source("a")).await?;
    assert_eq!(
        (answered.status, answered.code()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    assert_eq!(count(&pool, "requests").await?, 0);
    Ok(())
}
