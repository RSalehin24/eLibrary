//! The routes that need a session and a reading ticket (progress and bookmarks of one book)
//! through the router against a real Postgres and a stub identity on a real socket (D-136,
//! REQ-RDR-016). Ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{
    Answered, Asker, BOOK, Failure, SIGNED_IN, Stub, V1, copy, package_dir, send, stub_identity,
    world,
};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;

const OPEN: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/open");
const PROGRESS: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/progress");
const PUT_PROGRESS: (&str, &str) = ("PUT", "/api/reader/books/pather-panchali/progress");
const BOOKMARKS: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/bookmarks");
const ADD_BOOKMARK: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/bookmarks");
const TICKET: &str = "00000000-0000-7000-8000-0000000000d1";
const SECTION: &str = "00000000-0000-7000-8000-0000000000e1";
const OTHER_USER: &str = "00000000-0000-7000-8000-0000000000a2";

struct Setup {
    app: Router,
    pool: PgPool,
    stub: Stub,
    dir: std::path::PathBuf,
}

/// A Ready copy, an allowing identity, and a ticket the user opened.
async fn setup() -> Result<Setup, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let (packages, dir) = package_dir()?;
    copy(&pool, (BOOK, V1, "ready"), (0, Some(("p/x.json", "ab")))).await?;
    let (base, stub) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    let minted =
        json!({"ticket": "secret-ticket", "ticket_id": TICKET, "expires_at": 1_800_000_900_i64});
    stub.set("mint", (StatusCode::OK, minted));
    stub.set("verify", (StatusCode::OK, json!({"user_id": common::USER})));
    let app = world(pool.clone(), base, packages)?;
    assert_eq!(send(&app, OPEN, SIGNED_IN).await?.status, StatusCode::OK);
    Ok(Setup {
        app,
        pool,
        stub,
        dir,
    })
}

fn ticket(body: &str) -> Asker<'_> {
    Asker {
        extra: &[(
            "x-reader-ticket",
            "00000000-0000-7000-8000-0000000000d1.secret-ticket",
        )],
        body,
        ..SIGNED_IN
    }
}

fn position(revision: i64, percent: f64) -> String {
    json!({"section_id": SECTION, "offset": 10, "percent": percent, "locator": "l", "revision": revision}).to_string()
}

fn mark(offset: i64) -> String {
    json!({"anchor": {"section_id": SECTION, "offset": offset}, "label": "x"}).to_string()
}

async fn call(world: &Setup, route: (&str, &str), body: &str) -> Result<Answered, Failure> {
    send(&world.app, route, ticket(body)).await
}

/// A call that must be `validation_failed`.
async fn assert_invalid(world: &Setup, route: (&str, &str), body: &str) -> Result<(), Failure> {
    let answered = call(world, route, body).await?;
    assert_eq!(
        answered.code().as_deref(),
        Some("validation_failed"),
        "{body}"
    );
    Ok(())
}

fn finish(world: Setup) -> Result<(), Failure> {
    Ok(std::fs::remove_dir_all(world.dir)?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn progress_is_stored_with_a_ticket_and_a_stale_write_returns_what_is_stored()
-> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        call(&world, PROGRESS, "").await?.status,
        StatusCode::NOT_FOUND
    );
    let first = call(&world, PUT_PROGRESS, &position(2, 40.0)).await?;
    assert_eq!(first.status, StatusCode::OK);
    let stale = call(&world, PUT_PROGRESS, &position(1, 90.0)).await?;
    assert_eq!(stale.json().get("revision"), Some(&json!(2)));
    assert_eq!(stale.json().get("percent"), Some(&json!(40.0)));
    let read = call(&world, PROGRESS, "").await?;
    assert_eq!(read.json().get("revision"), Some(&json!(2)));
    let asked = world.stub.asked("verify");
    assert!(
        asked.iter().all(|a| a.get("redeem") == Some(&json!(false))),
        "no read-once is consumed"
    );
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_progress_bodies_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    assert_invalid(&world, PUT_PROGRESS, &position(0, 10.0)).await?;
    assert_invalid(&world, PUT_PROGRESS, &position(1, 101.0)).await?;
    assert_invalid(&world, PUT_PROGRESS, "{}").await?;
    assert_invalid(&world, PUT_PROGRESS, "nope").await?;
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_bookmark_is_created_once_and_listed() -> Result<(), Failure> {
    let world = setup().await?;
    let made = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(made.status, StatusCode::CREATED);
    assert_eq!(made.json().get("created"), Some(&json!(true)));
    let again = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json().get("created"), Some(&json!(false)));
    assert_eq!(again.json().get("id"), made.json().get("id"));
    let listed = call(&world, BOOKMARKS, "").await?;
    assert_eq!(
        listed
            .json()
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_bookmarks_and_the_book_limit_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    let long = json!({"anchor": {"section_id": SECTION, "offset": 1}, "label": "x".repeat(201)})
        .to_string();
    assert_invalid(&world, ADD_BOOKMARK, &long).await?;
    assert_invalid(&world, ADD_BOOKMARK, &mark(-1)).await?;
    assert_invalid(&world, ADD_BOOKMARK, "{\"anchor\":{}}").await?;
    sqlx::query(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, created_at)
         select gen_random_uuid(), $1::uuid, $2::uuid,
                jsonb_build_object('section_id', $3::text, 'offset', n + 100), $4::uuid, 'placed', now()
         from generate_series(1, 1000) n",
    )
    .bind(common::USER)
    .bind(BOOK)
    .bind(SECTION)
    .bind(V1)
    .execute(&world.pool)
    .await?;
    let over = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(over.code().as_deref(), Some("limit_exceeded"));
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_wrong_or_foreign_ticket_is_refused_and_nothing_is_written() -> Result<(), Failure>
{
    let world = setup().await?;
    let none = send(
        &world.app,
        PUT_PROGRESS,
        Asker {
            body: &position(1, 1.0),
            ..SIGNED_IN
        },
    )
    .await?;
    assert_eq!(none.code().as_deref(), Some("ticket_invalid"));
    let other_book = ("GET", "/api/reader/books/aparajito/progress");
    assert_eq!(
        call(&world, other_book, "").await?.code().as_deref(),
        Some("ticket_invalid")
    );
    let stranger = Asker {
        user: Some(OTHER_USER),
        ..ticket("")
    };
    let foreign = send(&world.app, PROGRESS, stranger).await?;
    assert_eq!(foreign.code().as_deref(), Some("ticket_invalid"));
    let rows: i64 = sqlx::query_scalar("select count(*) from progress")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(rows, 0);
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_decides_expiry_and_a_silent_identity_is_503() -> Result<(), Failure> {
    let world = setup().await?;
    let gone = json!({"error": {"code": "ticket_expired", "message": "m", "request_id": "", "details": null}});
    world.stub.set("verify", (StatusCode::GONE, gone));
    let expired = call(&world, PUT_PROGRESS, &position(1, 1.0)).await?;
    assert_eq!(
        (expired.status, expired.code().as_deref()),
        (StatusCode::GONE, Some("ticket_expired"))
    );
    world
        .stub
        .set("verify", (StatusCode::INTERNAL_SERVER_ERROR, json!({})));
    let down = call(&world, PROGRESS, "").await?;
    assert_eq!(down.code().as_deref(), Some("peer_unavailable"));
    assert!(down.retry_after().is_some());
    let rows: i64 = sqlx::query_scalar("select count(*) from progress")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(rows, 0);
    finish(world)
}
