//! `GET /requests/{id}/document` and `/review` through the router against a real Postgres and a
//! stub identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::http::StatusCode;
use common::{Failure, get, stub_identity, world};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::curated_store::{Finding, NewDocument, store};
use svc_ingestion::requests::{NewRequest, Source, create};
use uuid::Uuid;

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

fn at() -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000).ok_or_else(|| "time".into())
}

async fn make(pool: &PgPool) -> Result<(), Failure> {
    let new = NewRequest {
        id: id(1),
        source: Source::Url,
        url_key: "https://books.example/books/a/".to_owned(),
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
    create(&mut conn, at()?, &new).await?;
    Ok(())
}

async fn document(pool: &PgPool) -> Result<(), Failure> {
    let findings = [Finding {
        code: "locked_chapter".to_owned(),
        kind: "LockedSource".to_owned(),
        subject: "/lessons/b/".to_owned(),
    }];
    let hash = "a".repeat(64);
    let new = NewDocument {
        id: id(3000),
        request_id: id(1),
        path: "docs/1/1.json",
        hash: &hash,
        ruleset_hash: &"b".repeat(64),
        status: "needs_review",
        findings: &findings,
        at: at()?,
    };
    store(pool, &new, &|| id(4000)).await?;
    Ok(())
}

async fn app(pool: &PgPool) -> Result<axum::Router, Failure> {
    let allow = (StatusCode::OK, json!({"decision": "allow"}));
    world(pool.clone(), stub_identity(allow).await?, Vec::new())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_document_row_is_shown_once_curation_stored_one() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    let app = app(&pool).await?;
    let path = format!("/api/ingestion/requests/{}/document", id(1));
    let none = get(&app, &path, true).await?;
    assert_eq!(
        (none.status, none.code()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    document(&pool).await?;
    let found = get(&app, &path, true).await?;
    assert_eq!(found.status, StatusCode::OK);
    assert_eq!(found.json.get("version_no"), Some(&json!(1)));
    assert_eq!(
        found.json.get("validation_status"),
        Some(&json!("needs_review"))
    );
    assert_eq!(
        found.json.pointer("/issues/0/code"),
        Some(&json!("locked_chapter"))
    );
    assert!(
        found.json.get("doc_path").is_none(),
        "the file path stays inside"
    );
    Ok(())
}

async fn refused(app: &axum::Router, base: &str) -> Result<(), Failure> {
    for bad in ["?state=x", "?sort=1"] {
        let answered = get(app, &format!("{base}{bad}"), true).await?;
        assert_eq!(answered.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn open_review_items_are_listed_and_filtered_by_state() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool).await?;
    document(&pool).await?;
    let app = app(&pool).await?;
    let base = format!("/api/ingestion/requests/{}/review", id(1));
    let open = get(&app, &base, true).await?;
    assert_eq!(open.status, StatusCode::OK);
    assert_eq!(
        open.json.pointer("/items/0/kind"),
        Some(&json!("LockedSource"))
    );
    assert_eq!(open.json.pointer("/items/0/state"), Some(&json!("open")));
    let resolved = get(&app, &format!("{base}?state=resolved"), true).await?;
    assert_eq!(
        resolved
            .json
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    refused(&app, &base).await?;
    let missing = get(
        &app,
        &format!("/api/ingestion/requests/{}/review", id(9)),
        true,
    )
    .await?;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    Ok(())
}
