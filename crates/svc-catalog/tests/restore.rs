//! Restore and undelete end to end against a real Postgres and a stub identity (catalog state
//! machines, "As built: restore and undelete"). Ignored in a plain `cargo test`; run by
//! `cargo xtask check` (gate Q4).

mod common;
#[path = "common/signed_in.rs"]
mod signed_in;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use common::{BOOK, Failure, at, number, token_for};
use serde_json::{Value, json};
use signed_in::{Stub, World, stub_identity, world_at};
use sqlx::PgPool;
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";
const PUBLISHED_EVENTS: &str = "select count(*) from events where type = 'book.published'";

async fn call(
    app: &Router,
    (method, path): (&str, String),
) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", USER)
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn manage(action: &str) -> String {
    format!("/api/catalog/manage/books/{BOOK}{action}")
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

async fn world() -> Result<World, Failure> {
    Ok(world_with_identity().await?.0)
}

async fn world_with_identity() -> Result<(World, Stub), Failure> {
    let (base, stub) = stub_identity().await?;
    Ok((world_at(base).await?, stub))
}

async fn public_status(world: &World) -> Result<StatusCode, Failure> {
    let path = "/api/catalog/books/pather-panchali".to_owned();
    Ok(call(&world.app, ("GET", path)).await?.0)
}

/// The audit row and the `book.published` payload the restore wrote.
async fn assert_restore_announced(pool: &PgPool) -> Result<(), Failure> {
    let audit = "select count(*) from audit_log where action = 'book.restore'";
    assert_eq!(count(pool, audit).await?, 1);
    let payload: Value = sqlx::query_scalar(
        "select payload from events where type = 'book.published' order by cursor desc limit 1",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(at(&payload, "/slug"), Some("pather-panchali"));
    assert!(at(&payload, "/epub_sha256").is_some_and(|hash| hash.len() == 64));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn restore_brings_an_unpublished_book_back_and_tells_everyone() -> Result<(), Failure> {
    let (world, stub) = world_with_identity().await?;
    let archived = call(&world.app, ("POST", manage("/archive"))).await?;
    assert_eq!(public_status(&world).await?, StatusCode::NOT_FOUND);
    let before = count(&world.pool, PUBLISHED_EVENTS).await?;
    let done = call(&world.app, ("POST", manage("/restore"))).await?;
    assert_eq!(
        (done.0, at(&done.1, "/state")),
        (StatusCode::OK, Some("published"))
    );
    assert_eq!(
        number(&done.1, "/revision"),
        number(&archived.1, "/revision").map(|r| r + 1),
        "the restore is one more change of the book row"
    );
    let scope = stub
        .checks()
        .last()
        .and_then(|c| at(c, "/scope").map(str::to_owned));
    assert_eq!(scope.as_deref(), Some("manage_catalog"));
    assert_eq!(public_status(&world).await?, StatusCode::OK);
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        1
    );
    assert_eq!(count(&world.pool, PUBLISHED_EVENTS).await?, before + 1);
    assert_restore_announced(&world.pool).await?;
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn restore_is_refused_for_a_published_or_deleted_book_and_writes_nothing()
-> Result<(), Failure> {
    let world = world().await?;
    let published = call(&world.app, ("POST", manage("/restore"))).await?;
    assert_eq!(
        (published.0, at(&published.1, "/error/code")),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    call(&world.app, ("POST", manage("/archive"))).await?;
    call(&world.app, ("DELETE", manage(""))).await?;
    let deleted = call(&world.app, ("POST", manage("/restore"))).await?;
    assert_eq!(deleted.0, StatusCode::CONFLICT);
    let unknown = format!("/api/catalog/manage/books/{}/restore", common::OTHER_BOOK);
    assert_eq!(
        call(&world.app, ("POST", unknown)).await?.0,
        StatusCode::NOT_FOUND
    );
    let audit = "select count(*) from audit_log where action = 'book.restore'";
    assert_eq!(count(&world.pool, audit).await?, 0);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_version_with_a_failed_file_check_is_not_restored() -> Result<(), Failure> {
    let world = world().await?;
    call(&world.app, ("POST", manage("/archive"))).await?;
    sqlx::query(
        "insert into asset_checks (asset_id, checked_at, outcome)
         select id, now(), 'altered' from assets limit 1",
    )
    .execute(&world.pool)
    .await?;
    let before = count(&world.pool, PUBLISHED_EVENTS).await?;
    let refused = call(&world.app, ("POST", manage("/restore"))).await?;
    assert_eq!(
        (refused.0, at(&refused.1, "/error/code")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_artifact"))
    );
    assert_eq!(public_status(&world).await?, StatusCode::NOT_FOUND);
    assert_eq!(count(&world.pool, PUBLISHED_EVENTS).await?, before);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn undelete_makes_a_published_book_visible_again() -> Result<(), Failure> {
    let (world, stub) = world_with_identity().await?;
    call(&world.app, ("DELETE", manage(""))).await?;
    assert_eq!(public_status(&world).await?, StatusCode::NOT_FOUND);
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    let denied = call(&world.app, ("POST", manage("/undelete"))).await?;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    assert_eq!(public_status(&world).await?, StatusCode::NOT_FOUND);
    stub.set(json!({"decision": "allow"}), None);
    let before = count(&world.pool, PUBLISHED_EVENTS).await?;
    let done = call(&world.app, ("POST", manage("/undelete"))).await?;
    assert_eq!(
        (done.0, at(&done.1, "/state")),
        (StatusCode::OK, Some("published"))
    );
    assert_eq!(public_status(&world).await?, StatusCode::OK);
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        1
    );
    assert_eq!(count(&world.pool, PUBLISHED_EVENTS).await?, before + 1);
    let again = call(&world.app, ("POST", manage("/undelete"))).await?;
    assert_eq!(
        (again.0, at(&again.1, "/error/code")),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn undelete_of_an_archived_book_leaves_it_hidden_and_silent() -> Result<(), Failure> {
    let world = world().await?;
    call(&world.app, ("POST", manage("/archive"))).await?;
    call(&world.app, ("DELETE", manage(""))).await?;
    let before = count(&world.pool, PUBLISHED_EVENTS).await?;
    let done = call(&world.app, ("POST", manage("/undelete"))).await?;
    assert_eq!(
        (done.0, at(&done.1, "/state")),
        (StatusCode::OK, Some("archived"))
    );
    assert_eq!(public_status(&world).await?, StatusCode::NOT_FOUND);
    assert_eq!(count(&world.pool, PUBLISHED_EVENTS).await?, before);
    let restored = call(&world.app, ("POST", manage("/restore"))).await?;
    assert_eq!(at(&restored.1, "/state"), Some("published"));
    world.clean()
}
