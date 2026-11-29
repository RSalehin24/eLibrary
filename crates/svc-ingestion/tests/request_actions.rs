//! `POST /requests/{id}/actions/{action}` through the router against a real Postgres and a stub
//! identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{Answered, Call, Failure, get, send, stub_identity, world};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use uuid::Uuid;

const HOST: &str = "books.example";

async fn app(pool: &PgPool) -> Result<Router, Failure> {
    let allow = (StatusCode::OK, json!({"decision": "allow"}));
    world(
        pool.clone(),
        stub_identity(allow).await?,
        vec![HOST.to_owned()],
    )
}

async fn post(app: &Router, (path, body): (&str, &str), key: &str) -> Result<Answered, Failure> {
    let headers = [("Idempotency-Key", key)];
    let call = Call {
        method: "POST",
        path,
        signed_in: true,
        body,
        extra: &headers,
    };
    send(app, call).await
}

/// Creates a request for `slug` through the API and returns its id.
async fn made(app: &Router, (slug, key): (&str, &str)) -> Result<String, Failure> {
    let body = json!({"source_url": format!("https://{HOST}/books/{slug}/")}).to_string();
    let answered = post(app, ("/api/ingestion/requests", &body), key).await?;
    assert_eq!(answered.status, StatusCode::CREATED);
    Ok(answered
        .json
        .get("id")
        .and_then(Value::as_str)
        .ok_or("id")?
        .to_owned())
}

async fn act(app: &Router, (id, action): (&str, &str), body: &str) -> Result<Answered, Failure> {
    let path = format!("/api/ingestion/requests/{id}/actions/{action}");
    post(app, (&path, body), "unused").await
}

fn text<'a>(answered: &'a Answered, name: &str) -> Option<&'a str> {
    answered.json.get(name).and_then(Value::as_str)
}

async fn jobs(pool: &PgPool, id: &str) -> Result<Vec<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "select kind, state from jobs where request_id = $1::uuid order by created_at, id",
    )
    .bind(id)
    .fetch_all(pool)
    .await?)
}

/// Makes the request's only job look claimed by a worker.
async fn running(pool: &PgPool, id: &str) -> Result<(), Failure> {
    sqlx::query(
        "update jobs set state = 'running', lease_owner = 'w', attempt = 1,
            lease_expires_at = now() + interval '5 minutes', started_at = now()
          where request_id = $1::uuid",
    )
    .bind(id)
    .execute(pool)
    .await?;
    sqlx::query("update requests set status = 'running' where id = $1::uuid")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Makes the request failed, with its job failed and a cursor to resume from.
async fn failed(pool: &PgPool, id: &str) -> Result<(), Failure> {
    sqlx::query(
        "update jobs set state = 'failed', finished_at = now(), error_class = 'permanent',
            error_code = 'x', cursor = '{\"page\": 4}'::jsonb where request_id = $1::uuid",
    )
    .bind(id)
    .execute(pool)
    .await?;
    sqlx::query("update requests set status = 'failed', outcome = 'failed' where id = $1::uuid")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn cancelling_a_queued_request_cancels_its_job() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    let answered = act(&app, (&id, "cancel"), "").await?;
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(text(&answered, "status"), Some("cancelled"));
    let shown = get(&app, &format!("/api/ingestion/requests/{id}"), true).await?;
    assert_eq!(text(&shown, "status"), Some("cancelled"));
    assert_eq!(
        jobs(&pool, &id).await?,
        vec![("scrape".to_owned(), "cancelled".to_owned())]
    );
    let audit: i64 = sqlx::query_scalar(
        "select count(*) from audit_log where target_id = $1::uuid and action like 'request.%'",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await?;
    assert!(audit >= 2, "create and cancel are both audited");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn cancelling_a_running_request_only_sets_the_flags() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    running(&pool, &id).await?;
    let answered = act(&app, (&id, "cancel"), "").await?;
    assert_eq!(text(&answered, "status"), Some("running"));
    assert_eq!(answered.json.get("cancel_requested"), Some(&json!(true)));
    let flagged: bool =
        sqlx::query_scalar("select cancel_requested from jobs where request_id = $1::uuid")
            .bind(&id)
            .fetch_one(&pool)
            .await?;
    assert!(flagged);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn retrying_a_failed_request_starts_its_step_again_from_the_cursor() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    failed(&pool, &id).await?;
    let answered = act(&app, (&id, "retry"), r#"{"force_generate": false}"#).await?;
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(text(&answered, "status"), Some("queued"));
    assert_eq!(text(&answered, "step"), Some("scrape"));
    let all = jobs(&pool, &id).await?;
    assert_eq!(all.len(), 2);
    assert_eq!(
        all.last(),
        Some(&("scrape".to_owned(), "queued".to_owned()))
    );
    let cursor: Value = sqlx::query_scalar(
        "select cursor from jobs where request_id = $1::uuid and state = 'queued'",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(cursor, json!({"page": 4}));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_retry_whose_source_is_taken_again_is_a_conflict() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let first = made(&app, ("a", "k1")).await?;
    failed(&pool, &first).await?;
    let second = made(&app, ("a", "k2")).await?;
    let answered = act(&app, (&first, "retry"), "").await?;
    assert_eq!(
        (answered.status, answered.code()),
        (StatusCode::CONFLICT, Some("conflict"))
    );
    assert_eq!(jobs(&pool, &first).await?.len(), 1);
    assert_eq!(jobs(&pool, &second).await?.len(), 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_discarded_request_cannot_be_retried() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    failed(&pool, &id).await?;
    let discarded = act(&app, (&id, "discard"), "").await?;
    assert_eq!(text(&discarded, "status"), Some("cancelled"));
    let again = act(&app, (&id, "retry"), "").await?;
    assert_eq!(
        (again.status, again.code()),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_forbidden_action_lists_what_the_state_allows() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    let answered = act(&app, (&id, "retry"), "").await?;
    assert_eq!(
        (answered.status, answered.code()),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    let allowed = answered
        .json
        .pointer("/error/details/allowed")
        .and_then(Value::as_array);
    assert!(
        allowed.is_some_and(|list| list.contains(&json!("cancel_requested"))),
        "{allowed:?}"
    );
    assert_eq!(jobs(&pool, &id).await?.len(), 1);
    Ok(())
}

async fn refused(app: &Router, id: &str, cases: &[(&str, &str)]) -> Result<(), Failure> {
    for (action, body) in cases {
        let answered = act(app, (id, action), body).await?;
        assert_eq!(
            (answered.status, answered.code()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
            "{action} {body}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unknown_or_unbuilt_actions_and_options_are_refused() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    failed(&pool, &id).await?;
    let cases = [
        ("explode", ""),
        ("retry", "not json"),
        ("retry", r#"{"force_generate": true}"#),
        ("retry", r#"{"other": 1}"#),
    ];
    refused(&app, &id, &cases).await?;
    let missing = act(&app, ("00000000-0000-7000-8000-000000000999", "cancel"), "").await?;
    assert_eq!(
        (missing.status, missing.code()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    Ok(())
}

async fn job_post(app: &Router, job: &str, action: &str) -> Result<Answered, Failure> {
    post(
        app,
        (&format!("/api/ingestion/jobs/{job}/{action}"), ""),
        "unused",
    )
    .await
}

async fn only_job(pool: &PgPool, id: &str) -> Result<String, Failure> {
    Ok(
        sqlx::query_scalar("select id::text from jobs where request_id = $1::uuid")
            .bind(id)
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn cancelling_a_job_cancels_its_request() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    let job = only_job(&pool, &id).await?;
    let answered = job_post(&app, &job, "cancel").await?;
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(text(&answered, "state"), Some("cancelled"));
    let shown = get(&app, &format!("/api/ingestion/requests/{id}"), true).await?;
    assert_eq!(text(&shown, "status"), Some("cancelled"));
    let again = job_post(&app, &job, "cancel").await?;
    assert_eq!(
        (again.status, again.code()),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn retrying_a_failed_job_shows_the_new_job() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    let old = only_job(&pool, &id).await?;
    failed(&pool, &id).await?;
    let answered = job_post(&app, &old, "retry").await?;
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(text(&answered, "state"), Some("queued"));
    assert_ne!(text(&answered, "id"), Some(old.as_str()));
    let stale = job_post(&app, &old, "retry").await?;
    assert_eq!(
        (stale.status, stale.code()),
        (StatusCode::CONFLICT, Some("invalid_transition")),
        "the old job is history now"
    );
    let missing = job_post(&app, "00000000-0000-7000-8000-000000000999", "cancel").await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}

async fn cached_page(pool: &PgPool, id: &str) -> Result<(), Failure> {
    sqlx::query(
        "insert into scrape_pages (request_id, url_key, kind, http_status, sha256, size_bytes, path,
             leaf_state, fetched_at)
         values ($1::uuid, '/books/a/', 'landing', 200, $2, 1, 'scrape/x', 'text', now())",
    )
    .bind(id)
    .bind("a".repeat(64))
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn reprocessing_with_a_cache_starts_at_curate() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    cached_page(&pool, &id).await?;
    failed(&pool, &id).await?;
    let answered = act(&app, (&id, "reprocess"), "").await?;
    assert_eq!(answered.status, StatusCode::OK);
    assert_eq!(text(&answered, "status"), Some("queued"));
    assert_eq!(text(&answered, "step"), Some("curate"));
    let all = jobs(&pool, &id).await?;
    assert_eq!(
        all.last(),
        Some(&("curate".to_owned(), "queued".to_owned()))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn reprocessing_without_a_cache_scrapes_again() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let id = made(&app, ("a", "k1")).await?;
    failed(&pool, &id).await?;
    let answered = act(&app, (&id, "reprocess"), "").await?;
    assert_eq!(text(&answered, "step"), Some("scrape"));
    let all = jobs(&pool, &id).await?;
    assert_eq!(
        all.last(),
        Some(&("scrape".to_owned(), "queued".to_owned()))
    );
    let queued = act(&app, (&id, "reprocess"), "").await?;
    assert_eq!(
        queued.code(),
        Some("invalid_transition"),
        "a queued request cannot be reprocessed"
    );
    Ok(())
}

async fn bulk(app: &Router, body: &str) -> Result<Answered, Failure> {
    post(
        app,
        ("/api/ingestion/requests/bulk-actions", body),
        "unused",
    )
    .await
}

fn result_of<'a>(answered: &'a Answered, id: &str) -> Option<&'a Value> {
    let all = answered.json.get("results").and_then(Value::as_array)?;
    all.iter()
        .find(|r| r.get("request_id").and_then(Value::as_str) == Some(id))
}

async fn two_requests(pool: &PgPool, app: &Router) -> Result<(String, String), Failure> {
    let queued = made(app, ("a", "k1")).await?;
    let done = made(app, ("b", "k2")).await?;
    sqlx::query("update requests set status = 'done', outcome = 'built' where id = $1::uuid")
        .bind(&done)
        .execute(pool)
        .await?;
    Ok((queued, done))
}

fn code_in<'a>(answered: &'a Answered, id: &str) -> Option<&'a Value> {
    result_of(answered, id).and_then(|r| r.get("code"))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_bulk_cancel_reports_each_item_and_one_refusal_undoes_nothing() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    let (queued, done) = two_requests(&pool, &app).await?;
    let unknown = "00000000-0000-7000-8000-000000000999";
    let ids = [&queued, &done, unknown, &queued];
    let body = json!({"action": "cancel", "request_ids": ids}).to_string();
    let answered = bulk(&app, &body).await?;
    assert_eq!(answered.status, StatusCode::OK);
    let count = answered
        .json
        .get("results")
        .and_then(Value::as_array)
        .map(Vec::len);
    assert_eq!(count, Some(3), "a repeated id is one item");
    assert_eq!(
        result_of(&answered, &queued),
        Some(&json!({"request_id": queued, "ok": true}))
    );
    assert_eq!(
        code_in(&answered, &done),
        Some(&json!("invalid_transition"))
    );
    assert_eq!(code_in(&answered, unknown), Some(&json!("not_found")));
    let cancelled = vec![("scrape".to_owned(), "cancelled".to_owned())];
    assert_eq!(jobs(&pool, &queued).await?, cancelled);
    let again = bulk(&app, &body).await?;
    assert_eq!(code_in(&again, &queued), Some(&json!("invalid_transition")));
    Ok(())
}

async fn bulk_refused(app: &Router, cases: &[(String, StatusCode, &str)]) -> Result<(), Failure> {
    for (body, status, code) in cases {
        let answered = bulk(app, body).await?;
        assert_eq!(
            (answered.status, answered.code()),
            (*status, Some(*code)),
            "{body}"
        );
    }
    Ok(())
}

fn bad_bulk_bodies() -> Vec<(String, StatusCode, &'static str)> {
    let many: Vec<String> = (1..=101_u128)
        .map(|n| Uuid::from_u128(n).to_string())
        .collect();
    let one = "00000000-0000-7000-8000-000000000001";
    let bodies = [
        json!({"action": "cancel", "request_ids": many}),
        json!({"action": "cancel", "request_ids": []}),
        json!({"action": "explode", "request_ids": [one]}),
        json!({"action": "cancel"}),
        json!({"action": "cancel", "request_ids": ["x"]}),
        json!("not an object"),
    ];
    let codes = [
        "limit_exceeded",
        "validation_failed",
        "validation_failed",
        "validation_failed",
        "validation_failed",
        "validation_failed",
    ];
    let invalid = StatusCode::UNPROCESSABLE_ENTITY;
    bodies
        .iter()
        .zip(codes)
        .map(|(body, code)| (body.to_string(), invalid, code))
        .collect()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_bulk_action_is_bounded_and_validated() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app(&pool).await?;
    bulk_refused(&app, &bad_bulk_bodies()).await
}
