//! The source link end to end against a real Postgres and a stub identity: publish stores it,
//! `books/match` finds a book by it (rule 1), `/manage/books/{id}/source` is the only place it
//! shows (catalog state machines, "As built: source links"). Ignored in a plain `cargo test`;
//! run by `cargo xtask check` (gate Q4).

mod common;
#[path = "common/signed_in.rs"]
mod signed_in;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use common::{BOOK, Failure, OTHER_BOOK, at, number, publish, send, sha, staged_build, token_for};
use serde_json::{Value, json};
use signed_in::{World, stub_identity, world_at};
use sqlx::PgPool;
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";
const URL: &str = "https://source.example/book/pather-panchali";

fn key() -> String {
    sha(URL.as_bytes())
}

async fn world() -> Result<(World, signed_in::Stub), Failure> {
    let (base, stub) = stub_identity().await?;
    Ok((world_at(base).await?, stub))
}

/// Publishes `book` (build `tag`) with the source link, under its own slug.
async fn publish_with_source(
    app: &Router,
    (book, slug, tag): (&str, &str, &str),
    source: &[(&str, Value)],
) -> Result<(StatusCode, Value), Failure> {
    let mut body = staged_build(app, book, tag).await?;
    if let Some(map) = body.as_object_mut() {
        map.insert("slug".to_owned(), json!(slug));
        map.extend(source.iter().map(|(n, v)| ((*n).to_owned(), v.clone())));
    }
    publish(app, book, &body).await
}

fn link() -> [(&'static str, Value); 2] {
    [("source_url", json!(URL)), ("source_key", json!(key()))]
}

async fn manage_source(app: &Router, book: &str) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .uri(format!("/api/catalog/manage/books/{book}/source"))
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

async fn matched(app: &Router, probe: &Value) -> Result<(StatusCode, Value), Failure> {
    let body = serde_json::to_vec(probe)?;
    send(
        app,
        Some("ingestion"),
        ("POST", "/internal/books/match", body),
    )
    .await
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

/// The route shows the link to the user the gateway names, asks identity for the scope, and the
/// public detail of the same book says nothing about a source.
async fn assert_shown_only_to_the_operator(
    world: &World,
    stub: &signed_in::Stub,
) -> Result<(), Failure> {
    let shown = manage_source(&world.app, OTHER_BOOK).await?;
    assert_eq!(shown.0, StatusCode::OK);
    assert_eq!(at(&shown.1, "/items/0/source_url"), Some(URL));
    assert_eq!(at(&shown.1, "/items/0/source_key"), Some(key().as_str()));
    let scope = stub
        .checks()
        .last()
        .and_then(|c| at(c, "/scope").map(str::to_owned));
    assert_eq!(scope.as_deref(), Some("manage_catalog"));
    let public = send(
        &world.app,
        None,
        ("GET", "/api/catalog/books/aparajito", vec![]),
    )
    .await?;
    assert!(
        !public.1.to_string().contains("source"),
        "never on reader routes"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_publish_links_the_source_and_only_the_manage_route_shows_it() -> Result<(), Failure> {
    let (world, stub) = world().await?;
    let made = publish_with_source(&world.app, (OTHER_BOOK, "aparajito", "b2"), &link()).await?;
    assert_eq!(made.0, StatusCode::CREATED);
    assert_shown_only_to_the_operator(&world, &stub).await?;
    let none = manage_source(&world.app, BOOK).await?;
    assert_eq!(
        none.1
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(number(&none.1, "/missing"), None);
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    let denied = manage_source(&world.app, OTHER_BOOK).await?;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_same_link_again_changes_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let first = publish_with_source(&world.app, (OTHER_BOOK, "aparajito", "b2"), &link()).await?;
    assert_eq!(first.0, StatusCode::CREATED);
    let again = publish_with_source(&world.app, (OTHER_BOOK, "aparajito", "b3"), &link()).await?;
    assert_eq!(
        again.0,
        StatusCode::CREATED,
        "a new version of the same book"
    );
    assert_eq!(
        count(&world.pool, "select count(*) from book_sources").await?,
        1
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_key_of_another_book_is_refused_and_commits_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    publish_with_source(&world.app, (OTHER_BOOK, "aparajito", "b2"), &link()).await?;
    let books = count(&world.pool, "select count(*) from books").await?;
    let versions = count(&world.pool, "select count(*) from book_versions").await?;
    let clash = publish_with_source(&world.app, (BOOK, "pather-panchali", "b4"), &link()).await?;
    assert_eq!(
        (clash.0, at(&clash.1, "/error/code")),
        (StatusCode::CONFLICT, Some("conflict"))
    );
    assert_eq!(
        count(&world.pool, "select count(*) from books").await?,
        books
    );
    assert_eq!(
        count(&world.pool, "select count(*) from book_versions").await?,
        versions
    );
    world.clean()
}

/// One refused source: the publish is `validation_failed`.
async fn assert_refused(
    app: &Router,
    (field, source): (&str, &[(&str, Value)]),
) -> Result<(), Failure> {
    let refused = publish_with_source(app, (OTHER_BOOK, "aparajito", "b2"), source).await?;
    assert_eq!(refused.0, StatusCode::UNPROCESSABLE_ENTITY, "{field}");
    assert_eq!(
        at(&refused.1, "/error/code"),
        Some("validation_failed"),
        "{field}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_source_fields_are_validation_failed() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let app = &world.app;
    assert_refused(app, ("source_key", &[("source_url", json!(URL))])).await?;
    assert_refused(app, ("source_url", &[("source_key", json!(key()))])).await?;
    let ftp = [
        ("source_url", json!("ftp://x/y")),
        ("source_key", json!(key())),
    ];
    assert_refused(app, ("source_url", &ftp)).await?;
    let short = [("source_url", json!(URL)), ("source_key", json!("abc"))];
    assert_refused(app, ("source_key", &short)).await?;
    assert_eq!(
        count(&world.pool, "select count(*) from book_sources").await?,
        0
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn matching_finds_a_book_by_its_source_whatever_its_title() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    publish_with_source(&world.app, (OTHER_BOOK, "aparajito", "b2"), &link()).await?;
    let probe = json!({"exact_key": "অন্য নাম", "source_key": key()});
    let found = matched(&world.app, &probe).await?;
    assert_eq!(found.0, StatusCode::OK);
    assert_eq!(at(&found.1, "/source/book_id"), Some(OTHER_BOOK));
    assert_eq!(found.1.pointer("/source/deleted"), Some(&json!(false)));
    sqlx::query(
        "update books set deleted_at = now(), deleted_by = gen_random_uuid() where id = $1::uuid",
    )
    .bind(OTHER_BOOK)
    .execute(&world.pool)
    .await?;
    let deleted = matched(&world.app, &probe).await?;
    assert_eq!(deleted.1.pointer("/source/deleted"), Some(&json!(true)));
    let unknown = json!({"exact_key": "অন্য নাম", "source_key": sha(b"other")});
    assert_eq!(
        matched(&world.app, &unknown).await?.1.get("source"),
        Some(&Value::Null)
    );
    let bad = json!({"exact_key": "অন্য নাম", "source_key": "nope"});
    let refused = matched(&world.app, &bad).await?;
    assert_eq!(refused.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.1.pointer("/error/details/fields/0"),
        Some(&json!("source_key"))
    );
    world.clean()
}
