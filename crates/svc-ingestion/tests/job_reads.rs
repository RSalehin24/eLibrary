//! The job, request-log and audit reads through the router against a real Postgres and a stub
//! identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Answered, Failure, get, stub_identity, world};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::requests::{NewRequest, Source, create};
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn app(pool: &PgPool) -> Result<Router, Failure> {
    let allow = (StatusCode::OK, json!({"decision": "allow"}));
    world(pool.clone(), stub_identity(allow).await?, Vec::new())
}

async fn make(pool: &PgPool, n: u128) -> Result<(), Failure> {
    let at = Instant::from_unix_seconds(1_800_000_000 + i64::try_from(n)?).ok_or("time")?;
    let new = NewRequest {
        id: id(n),
        source: Source::Url,
        url_key: format!("https://books.example/books/b{n}/"),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: id(n + 1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (id(n + 2000), 3),
    };
    let mut conn = pool.acquire().await?;
    create(&mut conn, at, &new).await?;
    Ok(())
}

async fn make_many(pool: &PgPool, count: u128) -> Result<(), Failure> {
    for n in 1..=count {
        make(pool, n).await?;
    }
    Ok(())
}

fn ids(page: &Answered) -> Vec<String> {
    let items = page.json.get("items").and_then(Value::as_array);
    let ids = items.into_iter().flatten();
    ids.filter_map(|i| i.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

async fn refused(app: &Router, paths: &[&str]) -> Result<(), Failure> {
    for path in paths {
        let answered = get(app, path, true).await?;
        assert_eq!(
            (answered.status, answered.code()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
            "{path}"
        );
    }
    Ok(())
}

async fn page(app: &Router, query: &str) -> Result<Answered, Failure> {
    get(app, &format!("/api/ingestion/jobs{query}"), true).await
}

fn next_of(page: &Answered) -> Result<String, Failure> {
    Ok(page
        .json
        .get("next")
        .and_then(Value::as_str)
        .ok_or("next")?
        .to_owned())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn jobs_list_newest_first_and_page_by_keyset() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 3).await?;
    let app = app(&pool).await?;
    let first = page(&app, "?limit=2").await?;
    assert_eq!(
        ids(&first),
        vec![id(2003).to_string(), id(2002).to_string()]
    );
    let rest = page(&app, &format!("?limit=2&after={}", next_of(&first)?)).await?;
    assert_eq!(ids(&rest), vec![id(2001).to_string()]);
    assert_eq!(rest.json.get("next"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn jobs_filter_by_state_and_request_and_refuse_bad_queries() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 3).await?;
    sqlx::query("update jobs set state = 'cancelled', finished_at = now() where id = $1")
        .bind(id(2002))
        .execute(&pool)
        .await?;
    let app = app(&pool).await?;
    assert_eq!(
        ids(&page(&app, "?state=cancelled").await?),
        vec![id(2002).to_string()]
    );
    let by_request = page(&app, &format!("?request_id={}", id(3))).await?;
    assert_eq!(ids(&by_request), vec![id(2003).to_string()]);
    let bad = ["?state=x", "?request_id=x", "?limit=0", "?sort=1"];
    let paths: Vec<String> = bad
        .iter()
        .map(|q| format!("/api/ingestion/jobs{q}"))
        .collect();
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    refused(&app, &refs).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn one_job_shows_its_typed_fields_and_hides_the_cursor() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1).await?;
    let app = app(&pool).await?;
    let found = page(&app, &format!("/{}", id(2001))).await?;
    assert_eq!(found.status, StatusCode::OK);
    let body = &found.json;
    assert_eq!(body.get("kind"), Some(&json!("scrape")));
    assert_eq!(body.get("state"), Some(&json!("queued")));
    assert_eq!(body.get("request_id"), Some(&json!(id(1).to_string())));
    assert!(body.get("cursor").is_none() && body.get("created_micros").is_none());
    let missing = page(&app, &format!("/{}", id(9))).await?;
    assert_eq!(
        (missing.status, missing.code()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    Ok(())
}

async fn add_attempt_and_log(pool: &PgPool) -> Result<(), Failure> {
    sqlx::query(
        "insert into request_attempts (job_id, attempt_no, request_id, started_at, finished_at,
             status, error_class, error_code)
         values ($1, 1, $2, now(), now(), 'failed', 'retryable', 'timeout')",
    )
    .bind(id(2001))
    .bind(id(1))
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into job_log (job_id, at, level, message, fields)
         select $1, now() + (n || ' seconds')::interval, 'info', 'line ' || n, '{}'::jsonb
           from generate_series(1, 205) n",
    )
    .bind(id(2001))
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn attempts_and_the_newest_log_lines_of_a_job_are_bounded() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1).await?;
    add_attempt_and_log(&pool).await?;
    let app = app(&pool).await?;
    let found = page(&app, &format!("/{}/attempts", id(2001))).await?;
    let attempts = found
        .json
        .get("attempts")
        .and_then(Value::as_array)
        .ok_or("attempts")?;
    assert_eq!(
        attempts.first().and_then(|a| a.get("error_code")),
        Some(&json!("timeout"))
    );
    let log = found
        .json
        .get("log")
        .and_then(Value::as_array)
        .ok_or("log")?;
    assert_eq!(log.len(), 200);
    assert_eq!(
        log.first().and_then(|l| l.get("message")),
        Some(&json!("line 6"))
    );
    assert_eq!(
        log.last().and_then(|l| l.get("message")),
        Some(&json!("line 205"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_attempts_of_an_unknown_job_are_not_found() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let missing = page(&app, &format!("/{}/attempts", id(9))).await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_request_log_shows_the_audit_rows_of_one_request() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 2).await?;
    let app = app(&pool).await?;
    let log = get(
        &app,
        &format!("/api/ingestion/requests/{}/log", id(1)),
        true,
    )
    .await?;
    let items = log
        .json
        .get("items")
        .and_then(Value::as_array)
        .ok_or("items")?;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items.first().and_then(|i| i.get("action")),
        Some(&json!("request.create"))
    );
    let missing = get(
        &app,
        &format!("/api/ingestion/requests/{}/log", id(9)),
        true,
    )
    .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_audit_list_pages_newest_first_and_filters_by_target() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 2).await?;
    let app = app(&pool).await?;
    let first = get(&app, "/api/ingestion/audit?limit=1", true).await?;
    assert_eq!(
        first.json.pointer("/items/0/target_id"),
        Some(&json!(id(2).to_string()))
    );
    let query = format!("/api/ingestion/audit?limit=1&after={}", next_of(&first)?);
    let second = get(&app, &query, true).await?;
    assert_eq!(
        second.json.pointer("/items/0/target_id"),
        Some(&json!(id(1).to_string()))
    );
    let by_target = get(
        &app,
        &format!("/api/ingestion/audit?target_id={}", id(1)),
        true,
    )
    .await?;
    assert_eq!(
        by_target
            .json
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_audit_list_refuses_bad_filters() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let bad = [
        "/api/ingestion/audit?actor=",
        "/api/ingestion/audit?target_id=x",
        "/api/ingestion/audit?after=x",
        "/api/ingestion/audit?sort=1",
    ];
    refused(&app, &bad).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_summary_counts_requests_the_queue_and_the_backlog() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 3).await?;
    sqlx::query("update jobs set run_after = now() - interval '1 hour'")
        .execute(&pool)
        .await?;
    sqlx::query(
        "update requests set status = 'needs_review', outcome = 'needs_review' where id = $1",
    )
    .bind(id(3))
    .execute(&pool)
    .await?;
    let app = app(&pool).await?;
    let shown = get(&app, "/api/ingestion/console/summary", true).await?;
    assert_eq!(shown.status, StatusCode::OK);
    let body = &shown.json;
    assert_eq!(body.pointer("/requests/queued"), Some(&json!(2)));
    assert_eq!(body.pointer("/requests/needs_review"), Some(&json!(1)));
    assert_eq!(body.pointer("/requests/failed"), Some(&json!(0)));
    assert_eq!(body.get("review_backlog"), Some(&json!(1)));
    assert_eq!(body.pointer("/queue/queued"), Some(&json!(3)));
    assert_eq!(body.pointer("/queue/due"), Some(&json!(3)), "{body}");
    assert_eq!(body.pointer("/queue/running"), Some(&json!(0)));
    assert!(
        body.pointer("/queue/oldest_due_age_seconds")
            .and_then(Value::as_i64)
            > Some(0)
    );
    assert!(body.get("snapshot_version").and_then(Value::as_i64) > Some(0));
    Ok(())
}
