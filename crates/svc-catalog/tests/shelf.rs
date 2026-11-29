//! "My Books", saved filters and the catalog export end to end against a real Postgres and a
//! stub identity on a real socket (INV-CAT-025, 026): each user sees only their own rows, a
//! shelf entry for a book that is no longer visible is hidden, and a saved filter must have been a
//! valid list query. Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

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
use tower::ServiceExt;

const ALICE: &str = "00000000-0000-7000-8000-0000000000a1";
const BOB: &str = "00000000-0000-7000-8000-0000000000a2";

/// A call as the gateway forwards it for `user`.
async fn call(
    app: &Router,
    user: &str,
    (method, path, body): (&str, &str, Option<&Value>),
) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", user)
        .body(Body::from(body.map_or_else(String::new, Value::to_string)))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

async fn world() -> Result<(World, signed_in::Stub), Failure> {
    let (base, stub) = stub_identity().await?;
    Ok((world_at(base).await?, stub))
}

fn slugs(page: &Value) -> Vec<String> {
    let items = page.get("items").and_then(Value::as_array);
    let all = items.into_iter().flatten();
    all.filter_map(|i| at(i, "/slug").map(str::to_owned))
        .collect()
}

/// The statuses of the same call made `times` times.
async fn repeated(
    app: &Router,
    who: &str,
    (method, path, times): (&str, &str, usize),
) -> Result<Vec<StatusCode>, Failure> {
    let mut all = Vec::new();
    for _ in 0..times {
        all.push(call(app, who, (method, path, None)).await?.0);
    }
    Ok(all)
}

const SHELF: &str = "/api/catalog/shelf";
const ENTRY: &str = "/api/catalog/shelf/pather-panchali";

async fn shelf_of(app: &Router, who: &str) -> Result<Vec<String>, Failure> {
    Ok(slugs(&call(app, who, ("GET", SHELF, None)).await?.1))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_shelf_holds_visible_books_per_user() -> Result<(), Failure> {
    let (world, stub) = world().await?;
    let added = repeated(&world.app, ALICE, ("PUT", ENTRY, 2)).await?;
    assert_eq!(added, [StatusCode::NO_CONTENT; 2]);
    assert_eq!(shelf_of(&world.app, ALICE).await?, ["pather-panchali"]);
    assert_eq!(shelf_of(&world.app, BOB).await?.len(), 0);
    let missing = ("PUT", "/api/catalog/shelf/nothing", None);
    assert_eq!(
        call(&world.app, ALICE, missing).await?.0,
        StatusCode::NOT_FOUND
    );
    assert!(
        stub.checks()
            .iter()
            .all(|c| at(c, "/scope") == Some("browse"))
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn removing_from_the_shelf_is_idempotent() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    call(&world.app, ALICE, ("PUT", ENTRY, None)).await?;
    let removed = repeated(&world.app, ALICE, ("DELETE", ENTRY, 2)).await?;
    assert_eq!(removed, [StatusCode::NO_CONTENT; 2]);
    assert_eq!(shelf_of(&world.app, ALICE).await?.len(), 0);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_unpublished_book_leaves_the_shelf_view_but_the_entry_stays() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    call(&world.app, ALICE, ("PUT", ENTRY, None)).await?;
    let archive = format!("/api/catalog/manage/books/{BOOK}/archive");
    assert_eq!(
        call(&world.app, ALICE, ("POST", &archive, None)).await?.0,
        StatusCode::OK
    );
    assert_eq!(
        slugs(&call(&world.app, ALICE, ("GET", SHELF, None)).await?.1).len(),
        0
    );
    let kept: i64 = sqlx::query_scalar("select count(*) from shelf_entries")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(kept, 1, "hidden on read, never deleted");
    let exported = call(&world.app, ALICE, ("GET", "/api/catalog/me/export", None)).await?;
    assert_eq!(
        exported
            .1
            .pointer("/shelf")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    world.clean()
}

const FILTERS: &str = "/api/catalog/saved-filters";

const BODY: &str = r#"{"name": "বাংলা বই", "query": {"language": ["bn"], "sort": "title"}}"#;

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn saved_filters_are_private_and_unique_per_user() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let body: Value = serde_json::from_str(BODY)?;
    let made = call(&world.app, ALICE, ("POST", FILTERS, Some(&body))).await?;
    assert_eq!(
        (made.0, at(&made.1, "/name")),
        (StatusCode::CREATED, Some("বাংলা বই"))
    );
    let again = call(&world.app, ALICE, ("POST", FILTERS, Some(&body))).await?;
    let code = at(&again.1, "/error/code");
    assert_eq!(
        (again.0, code),
        (StatusCode::CONFLICT, Some("duplicate_saved_filter"))
    );
    let bobs = call(&world.app, BOB, ("POST", FILTERS, Some(&body))).await?;
    assert_eq!(bobs.0, StatusCode::CREATED, "names are per user");
    let mine = call(&world.app, ALICE, ("GET", FILTERS, None)).await?;
    let listed = mine.1.pointer("/items").and_then(Value::as_array);
    assert_eq!(listed.map(Vec::len), Some(1));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn only_the_owner_deletes_a_saved_filter() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let body: Value = serde_json::from_str(BODY)?;
    let made = call(&world.app, ALICE, ("POST", FILTERS, Some(&body))).await?;
    let path = format!("{FILTERS}/{}", at(&made.1, "/id").ok_or("id")?);
    assert_eq!(
        call(&world.app, BOB, ("DELETE", &path, None)).await?.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&world.app, ALICE, ("DELETE", &path, None)).await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&world.app, ALICE, ("DELETE", &path, None)).await?.0,
        StatusCode::NOT_FOUND
    );
    world.clean()
}

async fn all_invalid(app: &Router, bodies: &[Value]) -> Result<bool, Failure> {
    let mut all = true;
    for body in bodies {
        all &= call(app, ALICE, ("POST", FILTERS, Some(body))).await?.0
            == StatusCode::UNPROCESSABLE_ENTITY;
    }
    Ok(all)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_saved_filter_must_have_been_a_valid_list_query() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let bad = [
        json!({"name": "x", "query": {"nope": "1"}}),
        json!({"name": "x", "query": {"writer": "not-a-uuid"}}),
        json!({"name": "x", "query": {"sort": "relevance"}}),
        json!({"name": "x", "query": {"limit": "5"}}),
        json!({"name": "x", "query": "q=abc"}),
        json!({"name": "", "query": {}}),
        json!({"query": {}}),
    ];
    assert!(all_invalid(&world.app, &bad).await?);
    let ok = json!({"name": "ok", "query": {"q": "পথের", "writer": [OTHER_BOOK]}});
    assert_eq!(
        call(&world.app, ALICE, ("POST", FILTERS, Some(&ok)))
            .await?
            .0,
        StatusCode::CREATED
    );
    let count: i64 = sqlx::query_scalar("select count(*) from saved_filters")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(count, 1);
    assert_eq!(number(&json!({"n": count}), "/n"), Some(1));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_browse_scope_decides() -> Result<(), Failure> {
    let (world, stub) = world().await?;
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    let shelf = call(&world.app, ALICE, ("GET", SHELF, None)).await?.0;
    let filters = call(&world.app, ALICE, ("GET", FILTERS, None)).await?.0;
    assert_eq!([shelf, filters], [StatusCode::FORBIDDEN; 2]);
    world.clean()
}

const PREVIEW_PATH: &str = "/api/catalog/books/pather-panchali/preview";

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_preview_is_the_sanitized_artifact_marked_noindex() -> Result<(), Failure> {
    let (world, stub) = world().await?;
    let request = Request::builder()
        .uri(PREVIEW_PATH)
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", ALICE)
        .body(Body::empty())?;
    let response = world.app.clone().oneshot(request).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let robots = response
        .headers()
        .get("x-robots-tag")
        .and_then(|v| v.to_str().ok());
    assert_eq!(robots, Some("noindex"));
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(at(&body, "/title"), Some("পথের পাঁচালী"));
    let html = at(&body, "/preview/html").ok_or("preview")?;
    assert!(
        html.contains("First page") && !html.contains("script"),
        "{html}"
    );
    let scope = stub
        .checks()
        .last()
        .and_then(|c| at(c, "/scope").map(str::to_owned));
    assert_eq!(scope.as_deref(), Some("preview"));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_preview_needs_the_scope_and_a_visible_book() -> Result<(), Failure> {
    let (world, stub) = world().await?;
    let archive = format!("/api/catalog/manage/books/{BOOK}/archive");
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    assert_eq!(
        call(&world.app, ALICE, ("GET", PREVIEW_PATH, None))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    stub.set(json!({"decision": "allow"}), None);
    call(&world.app, ALICE, ("POST", &archive, None)).await?;
    assert_eq!(
        call(&world.app, ALICE, ("GET", PREVIEW_PATH, None))
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    world.clean()
}
