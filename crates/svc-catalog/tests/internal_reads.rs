//! The internal reads end to end against a real Postgres (catalog contract, "Internal routes"):
//! book facts, the resync listing, the EPUB stream (whole, `Range`, refused when a file is
//! missing, altered or blocked: never a partial body) and the event pull in cursor order.
//! Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_RANGE, CONTENT_TYPE, ETAG, RANGE};
use axum::http::{HeaderMap, Request, StatusCode};
use common::{
    BOOK, Failure, OTHER_BOOK, Parts, at, epub, number, parts, publish, send, sha, staged_build,
    token_for,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_catalog::EVENT_ORDER_LOCK;
use tower::ServiceExt;

/// A raw reply: status, headers and body bytes.
struct Raw {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Raw {
    fn header(&self, name: axum::http::HeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// `GET path` as `caller` with an optional `Range`, keeping the raw body.
async fn fetch(
    app: &Router,
    (caller, path): (&str, &str),
    range: Option<&str>,
) -> Result<Raw, Failure> {
    let mut builder = Request::builder()
        .uri(path)
        .header(AUTHORIZATION, format!("Service {}", token_for(caller)?));
    if let Some(range) = range {
        builder = builder.header(RANGE, range);
    }
    let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
    let (status, headers) = (response.status(), response.headers().clone());
    let body = axum::body::to_bytes(response.into_body(), 64 << 20).await?;
    Ok(Raw {
        status,
        headers,
        body: body.to_vec(),
    })
}

async fn get_as(app: &Router, caller: &str, path: &str) -> Result<(StatusCode, Value), Failure> {
    send(app, Some(caller), ("GET", path, Vec::new())).await
}

/// Publishes the build `tag` of `book` under `slug`; returns the new version id.
async fn published(app: &Router, (book, slug, tag): (&str, &str, &str)) -> Result<String, Failure> {
    let mut body = staged_build(app, book, tag).await?;
    body.as_object_mut()
        .map(|map| map.insert("slug".to_owned(), json!(slug)));
    let (status, made) = publish(app, book, &body).await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok(at(&made, "/version_id").ok_or("no version id")?.to_owned())
}

fn epub_path(book: &str, version: &str) -> String {
    format!("/internal/books/{book}/versions/{version}/epub")
}

async fn execute(pool: &PgPool, sql: &'static str) -> Result<(), Failure> {
    sqlx::query(sql).execute(pool).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn book_facts_follow_the_current_version() -> Result<(), Failure> {
    let parts = parts().await?;
    let version = published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    let path = format!("/internal/books/{BOOK}");
    let (status, facts) = get_as(&parts.app, "identity", &path).await?;
    assert_eq!(status, StatusCode::OK);
    let seen = (
        at(&facts, "/state"),
        at(&facts, "/current_version_id"),
        facts.pointer("/deleted"),
    );
    assert_eq!(
        seen,
        (
            Some("published"),
            Some(version.as_str()),
            Some(&json!(false))
        )
    );
    assert_eq!(at(&facts, "/title"), Some("পথের পাঁচালী"));
    let unknown = format!("/internal/books/{OTHER_BOOK}");
    assert_eq!(
        get_as(&parts.app, "notify", &unknown).await?.0,
        StatusCode::NOT_FOUND
    );
    let bad = get_as(&parts.app, "reader", "/internal/books/x").await?.0;
    assert_eq!(bad, StatusCode::UNPROCESSABLE_ENTITY);
    let wrong_caller = get_as(&parts.app, "ingestion", &path).await?.0;
    assert_eq!(wrong_caller, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_deleted_book_is_flagged_and_neither_listed_nor_streamed() -> Result<(), Failure> {
    let parts = parts().await?;
    let version = published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    let delete = "update books set deleted_at = now(), deleted_by = gen_random_uuid()";
    execute(&parts.stores.pool, delete).await?;
    let (_, facts) = get_as(&parts.app, "reader", &format!("/internal/books/{BOOK}")).await?;
    assert_eq!(facts.pointer("/deleted"), Some(&json!(true)));
    let (_, page) = get_as(&parts.app, "reader", "/internal/books").await?;
    assert_eq!(page.pointer("/items"), Some(&json!([])));
    let stream = fetch(&parts.app, ("reader", &epub_path(BOOK, &version)), None).await?;
    assert_eq!(stream.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn the_resync_listing_pages_published_books_by_id() -> Result<(), Failure> {
    let parts = parts().await?;
    let first = published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    published(&parts.app, (OTHER_BOOK, "aparajito", "build-2")).await?;
    let (status, page) = get_as(&parts.app, "ingestion", "/internal/books?limit=1").await?;
    assert_eq!(status, StatusCode::OK);
    let item = (at(&page, "/items/0/id"), at(&page, "/items/0/version_id"));
    assert_eq!(item, (Some(BOOK), Some(first.as_str())));
    assert_eq!(
        at(&page, "/items/0/epub_sha256"),
        Some(sha(&epub("build-1")?).as_str())
    );
    assert_eq!(at(&page, "/next"), Some(BOOK));
    let rest = format!("/internal/books?limit=1&after={BOOK}");
    let (_, page) = get_as(&parts.app, "reader", &rest).await?;
    assert_eq!(
        (at(&page, "/items/0/id"), page.pointer("/next")),
        (Some(OTHER_BOOK), Some(&Value::Null))
    );
    let refused = get_as(&parts.app, "reader", "/internal/books?limit=501")
        .await?
        .0;
    assert_eq!(refused, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        get_as(&parts.app, "notify", "/internal/books").await?.0,
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}

/// A published build-1 of `BOOK`: the router, its EPUB bytes and the stream path.
async fn streamable() -> Result<(Parts, Vec<u8>, String), Failure> {
    let parts = parts().await?;
    let version = published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    Ok((parts, epub("build-1")?, epub_path(BOOK, &version)))
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn the_whole_epub_is_streamed_with_its_hash() -> Result<(), Failure> {
    let (parts, bytes, path) = streamable().await?;
    let whole = fetch(&parts.app, ("reader", &path), None).await?;
    assert_eq!(
        (whole.status, whole.body.as_slice()),
        (StatusCode::OK, bytes.as_slice())
    );
    assert_eq!(whole.header(CONTENT_TYPE), Some("application/epub+zip"));
    let etag = format!("\"{}\"", sha(&bytes));
    assert_eq!(whole.header(ETAG), Some(etag.as_str()));
    let wrong_caller = fetch(&parts.app, ("ingestion", &path), None).await?;
    assert_eq!(wrong_caller.status, StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn one_range_is_served_and_one_past_the_end_refused() -> Result<(), Failure> {
    let (parts, bytes, path) = streamable().await?;
    let head = fetch(&parts.app, ("notify", &path), Some("bytes=0-9")).await?;
    let want = bytes.get(..10).unwrap_or_default();
    assert_eq!(
        (head.status, head.body.as_slice()),
        (StatusCode::PARTIAL_CONTENT, want)
    );
    let len = bytes.len();
    let range = format!("bytes 0-9/{len}");
    assert_eq!(head.header(CONTENT_RANGE), Some(range.as_str()));
    let beyond = format!("bytes={len}-");
    let refused = fetch(&parts.app, ("reader", &path), Some(&beyond)).await?;
    assert_eq!(
        (refused.status, refused.body.len()),
        (StatusCode::RANGE_NOT_SATISFIABLE, 0)
    );
    let range = format!("bytes */{len}");
    assert_eq!(refused.header(CONTENT_RANGE), Some(range.as_str()));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_version_is_streamed_only_under_its_own_book() -> Result<(), Failure> {
    let (parts, _, path) = streamable().await?;
    let elsewhere = path.replace(BOOK, OTHER_BOOK);
    let found = fetch(&parts.app, ("reader", &elsewhere), None).await?;
    assert_eq!(found.status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_superseded_version_is_no_longer_streamed() -> Result<(), Failure> {
    let parts = parts().await?;
    let old = published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    let new = published(&parts.app, (BOOK, "pather-panchali", "build-2")).await?;
    let gone = fetch(&parts.app, ("reader", &epub_path(BOOK, &old)), None).await?;
    let served = fetch(&parts.app, ("reader", &epub_path(BOOK, &new)), None).await?;
    assert_eq!(
        (gone.status, served.status),
        (StatusCode::NOT_FOUND, StatusCode::OK)
    );
    Ok(())
}

fn blob_file(parts: &Parts, bytes: &[u8]) -> std::path::PathBuf {
    let hex = sha(bytes);
    let (top, next) = (
        hex.get(..2).unwrap_or_default(),
        hex.get(2..4).unwrap_or_default(),
    );
    parts.dir.join(top).join(next).join(&hex)
}

/// The reply is the internal error envelope, with no EPUB byte in it.
fn refused_whole(raw: &Raw) -> Result<(), Failure> {
    let error: Value = serde_json::from_slice(&raw.body)?;
    let seen = (raw.status, at(&error, "/error/code"));
    assert_eq!(
        seen,
        (StatusCode::INTERNAL_SERVER_ERROR, Some("internal_error"))
    );
    assert_ne!(raw.header(CONTENT_TYPE), Some("application/epub+zip"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_damaged_or_blocked_epub_is_an_error_never_a_body() -> Result<(), Failure> {
    let (parts, bytes, path) = streamable().await?;
    let file = blob_file(&parts, &bytes);
    let mut altered = bytes.clone();
    altered.push(0);
    std::fs::write(&file, &altered)?;
    refused_whole(&fetch(&parts.app, ("reader", &path), Some("bytes=0-9")).await?)?;
    std::fs::remove_file(&file)?;
    refused_whole(&fetch(&parts.app, ("reader", &path), None).await?)?;
    std::fs::write(&file, &bytes)?;
    let block = "insert into asset_checks (asset_id, checked_at, outcome)
                 select id, now(), 'altered' from assets where kind = 'epub'";
    execute(&parts.stores.pool, block).await?;
    refused_whole(&fetch(&parts.app, ("notify", &path), None).await?)?;
    Ok(())
}

/// Two builds of `BOOK`: three events (published, published, version changed).
async fn three_events() -> Result<Parts, Failure> {
    let parts = parts().await?;
    published(&parts.app, (BOOK, "pather-panchali", "build-1")).await?;
    published(&parts.app, (BOOK, "pather-panchali", "build-2")).await?;
    Ok(parts)
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn events_carry_the_contract_envelope() -> Result<(), Failure> {
    let parts = three_events().await?;
    let (status, page) = get_as(&parts.app, "reader", "/internal/events?limit=2").await?;
    assert_eq!(status, StatusCode::OK);
    let types = (at(&page, "/events/0/type"), at(&page, "/events/1/type"));
    assert_eq!(types, (Some("book.published"), Some("book.published")));
    let first = page.pointer("/events/0").ok_or("no event")?;
    let envelope = (
        number(first, "/v"),
        at(first, "/subject_id"),
        at(first, "/request_id"),
    );
    assert_eq!(envelope, (Some(1), Some(BOOK), Some("req-1")));
    let stamp = at(first, "/at").unwrap_or_default();
    assert!(stamp.len() == 24 && stamp.ends_with('Z'), "{stamp}");
    assert_eq!(number(first, "/payload/version_no"), Some(1));
    Ok(())
}

async fn page_after(app: &Router, caller: &str, cursor: i64) -> Result<Value, Failure> {
    let path = format!("/internal/events?after={cursor}");
    Ok(get_as(app, caller, &path).await?.1)
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn events_resume_after_the_cursor_and_end_empty() -> Result<(), Failure> {
    let parts = three_events().await?;
    let (_, page) = get_as(&parts.app, "reader", "/internal/events?limit=2").await?;
    let second = number(&page, "/next").ok_or("no next")?;
    let rest = page_after(&parts.app, "ingestion", second).await?;
    assert_eq!(at(&rest, "/events/0/type"), Some("book.version_changed"));
    let last = number(&rest, "/next").ok_or("no next")?;
    let empty = page_after(&parts.app, "notify", last).await?;
    assert_eq!(
        (empty.pointer("/events"), number(&empty, "/next")),
        (Some(&json!([])), Some(last))
    );
    let bad = get_as(&parts.app, "reader", "/internal/events?after=-1").await?;
    assert_eq!(bad.0, StatusCode::UNPROCESSABLE_ENTITY);
    let stranger = get_as(&parts.app, "identity", "/internal/events").await?;
    assert_eq!(stranger.0, StatusCode::UNAUTHORIZED);
    Ok(())
}

/// Polls until some advisory lock request waits, for at most 5 s.
async fn poll_waiter(pool: &PgPool) -> Result<(), sqlx::Error> {
    let sql = "select count(*) from pg_locks where locktype = 'advisory' and not granted";
    while sqlx::query_scalar::<_, i64>(sql).fetch_one(pool).await? == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

async fn until_lock_waiter(pool: &PgPool) -> Result<(), Failure> {
    Ok(tokio::time::timeout(Duration::from_secs(5), poll_waiter(pool)).await??)
}

async fn publish_task(app: Router, body: Value) -> Result<StatusCode, String> {
    let made = publish(&app, BOOK, &body).await;
    made.map(|(status, _)| status)
        .map_err(|error| error.to_string())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_publish_writes_its_events_only_under_the_order_lock() -> Result<(), Failure> {
    let parts = parts().await?;
    let body = staged_build(&parts.app, BOOK, "build-1").await?;
    let mut writer = parts.stores.pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(EVENT_ORDER_LOCK)
        .execute(&mut *writer)
        .await?;
    let publishing = tokio::spawn(publish_task(parts.app.clone(), body));
    until_lock_waiter(&parts.stores.pool).await?;
    assert!(!publishing.is_finished());
    writer.commit().await?;
    assert_eq!(publishing.await??, StatusCode::CREATED);
    Ok(())
}
