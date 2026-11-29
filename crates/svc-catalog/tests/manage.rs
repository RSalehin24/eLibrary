//! The management routes end to end against a real Postgres and a stub identity on a real
//! socket: list and detail across states, unpublish and soft delete with their events, audit
//! rows and search rows (catalog state machines, "unpublish" and "soft delete"). Ignored in a
//! plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;
#[path = "common/signed_in.rs"]
mod signed_in;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use common::{BOOK, Failure, OTHER_BOOK, at, number, token_for};
use serde_json::{Value, json};
use signed_in::{World, stub_identity, world_at};
use sqlx::PgPool;
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";

/// A call as the gateway forwards it for `USER`.
async fn call(app: &Router, (method, path): (&str, &str)) -> Result<(StatusCode, Value), Failure> {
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

fn manage(path: &str) -> String {
    format!("/api/catalog/manage/books{path}")
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

async fn world() -> Result<(World, signed_in::Stub), Failure> {
    let (base, stub) = stub_identity().await?;
    Ok((world_at(base).await?, stub))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_operator_sees_the_book_in_the_list_and_detail_and_identity_is_asked()
-> Result<(), Failure> {
    let (world, stub) = world().await?;
    let list = call(&world.app, ("GET", &manage(""))).await?;
    assert_eq!(list.0, StatusCode::OK);
    assert_eq!(at(&list.1, "/items/0/state"), Some("published"));
    assert_eq!(at(&list.1, "/items/0/slug"), Some("pather-panchali"));
    let detail = call(&world.app, ("GET", &manage(&format!("/{BOOK}")))).await?;
    assert_eq!(at(&detail.1, "/state"), Some("published"));
    assert_eq!(at(&detail.1, "/versions/0/state"), Some("published"));
    assert_eq!(number(&detail.1, "/versions/0/version_no"), Some(1));
    let scope = stub
        .checks()
        .last()
        .and_then(|c| at(c, "/scope").map(str::to_owned));
    assert_eq!(scope.as_deref(), Some("manage_catalog"));
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    let denied = call(&world.app, ("GET", &manage(""))).await?;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    world.clean()
}

const ARCHIVED_EVENTS: &str = "select count(*) from events where type = 'book.unpublished' and payload->>'reason' = 'archived'";

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unpublishing_hides_the_book_and_tells_everyone_once() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        1
    );
    let done = call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    assert_eq!(
        (done.0, at(&done.1, "/state")),
        (StatusCode::OK, Some("archived"))
    );
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        0
    );
    assert_eq!(count(&world.pool, ARCHIVED_EVENTS).await?, 1);
    let audit = "select count(*) from audit_log where action = 'book.archive'";
    assert_eq!(count(&world.pool, audit).await?, 1);
    let public = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(public.0, StatusCode::NOT_FOUND);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_second_unpublish_is_refused_and_writes_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let path = manage(&format!("/{BOOK}/archive"));
    call(&world.app, ("POST", &path)).await?;
    let again = call(&world.app, ("POST", &path)).await?;
    assert_eq!(
        (again.0, at(&again.1, "/error/code")),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    assert_eq!(count(&world.pool, ARCHIVED_EVENTS).await?, 1);
    let archived = call(&world.app, ("GET", &manage("?state=archived"))).await?;
    assert_eq!(at(&archived.1, "/items/0/state"), Some("archived"));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_soft_delete_is_idempotent_and_emits_one_event() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let path = manage(&format!("/{BOOK}"));
    assert_eq!(
        call(&world.app, ("DELETE", &path)).await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&world.app, ("DELETE", &path)).await?.0,
        StatusCode::NO_CONTENT
    );
    let events = "select count(*) from events where type = 'book.unpublished' and payload->>'reason' = 'deleted'";
    assert_eq!(count(&world.pool, events).await?, 1);
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        0
    );
    let shown = call(&world.app, ("GET", &path)).await?;
    assert_eq!(at(&shown.1, "/state"), Some("deleted"));
    let unarchive = call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    assert_eq!(
        unarchive.0,
        StatusCode::CONFLICT,
        "a deleted book cannot be archived"
    );
    let unknown = manage(&format!("/{OTHER_BOOK}"));
    assert_eq!(
        call(&world.app, ("DELETE", &unknown)).await?.0,
        StatusCode::NOT_FOUND
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn deleting_an_archived_book_adds_no_second_event() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    call(&world.app, ("DELETE", &manage(&format!("/{BOOK}")))).await?;
    let events = "select count(*) from events where type = 'book.unpublished'";
    assert_eq!(count(&world.pool, events).await?, 1);
    assert_eq!(
        count(
            &world.pool,
            "select count(*) from audit_log where action = 'book.delete'"
        )
        .await?,
        0
    );
    world.clean()
}
