//! `GET /api/reader/books/{slug}/copy` through the router against a real Postgres and a stub
//! identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::http::StatusCode;
use common::{
    Answered, Asker, BOOK, Failure, SIGNED_IN, USER, V1, copy, package_dir, send, stub_identity,
    world,
};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;

const V2: &str = "00000000-0000-7000-8000-0000000000c2";
const COPY: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/copy");

fn allow() -> (StatusCode, Value) {
    (StatusCode::OK, json!({"decision": "allow"}))
}

fn deny(reason: &str) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({"decision": "deny", "reason": reason}),
    )
}

async fn ask(
    pool: &PgPool,
    answer: (StatusCode, Value),
    who: Asker<'_>,
) -> Result<Answered, Failure> {
    let (base, _) = stub_identity(answer).await?;
    let app = world(pool.clone(), base, package_dir()?.0)?;
    send(&app, COPY, who).await
}

fn field<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name).and_then(Value::as_str)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_route_needs_the_gateway_token_and_a_stamped_user() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let no_token = Asker {
        token: false,
        ..SIGNED_IN
    };
    let answered = ask(&pool, allow(), no_token).await?;
    assert_eq!(
        (answered.status, answered.code().as_deref()),
        (StatusCode::UNAUTHORIZED, Some("service_token_invalid"))
    );
    let no_user = Asker {
        user: None,
        ..SIGNED_IN
    };
    let answered = ask(&pool, allow(), no_user).await?;
    assert_eq!(
        (answered.status, answered.code().as_deref()),
        (StatusCode::UNAUTHORIZED, Some("unauthenticated"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn withdrawn_and_unknown_copies_are_404_and_a_building_one_is_reported() -> Result<(), Failure>
{
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    assert_eq!(
        ask(&pool, allow(), SIGNED_IN).await?.status,
        StatusCode::NOT_FOUND
    );
    copy(&pool, (BOOK, V1, "withdrawn"), (0, None)).await?;
    assert_eq!(
        ask(&pool, allow(), SIGNED_IN).await?.status,
        StatusCode::NOT_FOUND
    );
    copy(&pool, (BOOK, V2, "building"), (20, None)).await?;
    let answered = ask(&pool, allow(), SIGNED_IN).await?;
    let body = answered.json();
    assert_eq!(
        (
            answered.status,
            field(&body, "state"),
            field(&body, "version_id")
        ),
        (StatusCode::OK, Some("building"), Some(V2))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_decides_and_an_unanswered_check_never_allows() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (BOOK, V1, "ready"), (0, Some(("p.json", "h")))).await?;
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "peer_unavailable");
    refused(
        &pool,
        deny("no_scope"),
        (StatusCode::FORBIDDEN, "forbidden"),
    )
    .await?;
    let hidden = deny("book_not_published");
    refused(&pool, hidden, (StatusCode::NOT_FOUND, "not_found")).await?;
    let failing = (StatusCode::INTERNAL_SERVER_ERROR, json!({}));
    refused(&pool, failing, unavailable).await?;
    let nonsense = (StatusCode::OK, json!({"decision": "maybe"}));
    refused(&pool, nonsense, unavailable).await
}

async fn refused(
    pool: &PgPool,
    answer: (StatusCode, Value),
    (status, code): (StatusCode, &str),
) -> Result<(), Failure> {
    let answered = ask(pool, answer, SIGNED_IN).await?;
    assert_eq!(
        (answered.status, answered.code().as_deref()),
        (status, Some(code))
    );
    assert_eq!(
        answered.retry_after().is_some(),
        status == StatusCode::SERVICE_UNAVAILABLE
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_ready_copy_is_reported_over_a_newer_building_one() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (BOOK, V1, "ready"), (0, Some(("p.json", "h")))).await?;
    copy(&pool, (BOOK, V2, "building"), (50, None)).await?;
    let answered = ask(&pool, allow(), SIGNED_IN).await?;
    let body = answered.json();
    assert_eq!(
        (
            answered.status,
            field(&body, "state"),
            field(&body, "version_id")
        ),
        (StatusCode::OK, Some("ready"), Some(V1))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_is_asked_for_read_on_this_book_and_user() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (BOOK, V1, "ready"), (0, Some(("p.json", "h")))).await?;
    let (base, stub) = stub_identity(allow()).await?;
    let app = world(pool, base, package_dir()?.0)?;
    assert_eq!(send(&app, COPY, SIGNED_IN).await?.status, StatusCode::OK);
    let asked = stub.asked("check");
    assert_eq!(asked.len(), 1);
    let first = asked.first().cloned().unwrap_or(Value::Null);
    assert_eq!(field(&first, "scope"), Some("read"));
    assert_eq!(field(&first, "book_id"), Some(BOOK));
    assert_eq!(field(&first, "user_id"), Some(USER));
    Ok(())
}
