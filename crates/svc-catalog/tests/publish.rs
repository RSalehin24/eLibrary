//! The publish intake end to end against a real Postgres (REQ-CAT-022, INV-CAT-021, 022, D-121):
//! staged upload, publish born `published`, replay, supersede and refusals that commit nothing;
//! then the jobs that keep its files: the orphan sweep and the verify job (files.md, TST-CAT-020).
//! Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_testkit::TestDatabase;
use platform_time::{Clock, Instant, SystemClock};
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_catalog::http::{self, Internal};
use svc_catalog::jobs::{self, SWEEP_LOCK, Stores, SweepReport};
use svc_catalog::{BlobId, BlobStore, MIGRATIONS};
use tower::ServiceExt;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const BOOK: &str = "00000000-0000-7000-8000-00000000b001";
const OTHER_BOOK: &str = "00000000-0000-7000-8000-00000000b002";

fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

/// Both callers are known to catalog; only ingestion is served by the intake routes.
fn verifier() -> Result<Verifier, Failure> {
    let mut ring = KeyRing::default();
    for service in ["ingestion", "reader"] {
        let owner = KeyOwner {
            service: ServiceName::parse(service)?,
            id: KeyId(1),
        };
        ring = ring.with(owner, key()?);
    }
    Ok(Verifier::new(ServiceName::parse("catalog")?, ring))
}

/// The router, the stores behind it and the blob store's directory.
struct Parts {
    app: Router,
    stores: Stores,
    dir: std::path::PathBuf,
}

async fn app() -> Result<(Router, PgPool), Failure> {
    let parts = parts().await?;
    Ok((parts.app, parts.stores.pool))
}

async fn parts() -> Result<Parts, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let dir = std::env::temp_dir().join(format!("catalog-publish-{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;
    let blobs = BlobStore::open(&dir)?;
    let internal = Internal {
        pool: pool.clone(),
        blobs: blobs.clone(),
        verifier: verifier()?,
        clock: Box::new(SystemClock),
    };
    let app =
        http::routes_with(pool.clone(), blobs.clone()).merge(http::internal_routes_with(internal));
    let stores = Stores { pool, blobs };
    Ok(Parts { app, stores, dir })
}

fn token_for(caller: &str) -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse(caller)?, KeyId(1), key()?);
    let request = IssueRequest {
        callee: &ServiceName::parse("catalog")?,
        now: SystemClock.now(),
        lifetime: Duration::from_secs(30),
    };
    Ok(issuer.issue(request).ok_or("no token")?.as_str().to_owned())
}

fn sha(bytes: &[u8]) -> String {
    BlobId::of(bytes).as_str().to_owned()
}

/// Sends a request as `caller` (`None`: no token) and returns the status and the JSON body.
async fn send(
    app: &Router,
    caller: Option<&str>,
    (method, path, body): (&str, &str, Vec<u8>),
) -> Result<(StatusCode, Value), Failure> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(caller) = caller {
        builder = builder.header(AUTHORIZATION, format!("Service {}", token_for(caller)?));
    }
    let response = app.clone().oneshot(builder.body(Body::from(body))?).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

async fn stage(app: &Router, book: &str, bytes: &[u8]) -> Result<StatusCode, Failure> {
    let path = format!("/internal/books/{book}/staged/{}", sha(bytes));
    Ok(send(app, Some("ingestion"), ("PUT", &path, bytes.to_vec()))
        .await?
        .0)
}

async fn publish(app: &Router, book: &str, body: &Value) -> Result<(StatusCode, Value), Failure> {
    let path = format!("/internal/books/{book}/versions");
    send(
        app,
        Some("ingestion"),
        ("POST", &path, serde_json::to_vec(body)?),
    )
    .await
}

/// One stored ZIP entry: local header plus data, and its central directory record.
fn stored_entry(name: &str, data: &[u8], offset: usize) -> Result<(Vec<u8>, Vec<u8>), Failure> {
    let (name_len, size) = (u16::try_from(name.len())?, u32::try_from(data.len())?);
    let mut local = 0x0403_4b50_u32.to_le_bytes().to_vec();
    local.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    local.extend_from_slice(&size.to_le_bytes());
    local.extend_from_slice(&size.to_le_bytes());
    local.extend_from_slice(&name_len.to_le_bytes());
    local.extend_from_slice(&[0, 0]);
    local.extend_from_slice(name.as_bytes());
    local.extend_from_slice(data);
    let mut central = 0x0201_4b50_u32.to_le_bytes().to_vec();
    central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&size.to_le_bytes());
    central.extend_from_slice(&name_len.to_le_bytes());
    central.extend_from_slice(&[0; 12]);
    central.extend_from_slice(&u32::try_from(offset)?.to_le_bytes());
    central.extend_from_slice(name.as_bytes());
    Ok((local, central))
}

/// A minimal EPUB container that passes intake; `tag` makes each build's bytes distinct.
fn epub(tag: &str) -> Result<Vec<u8>, Failure> {
    let parts = [
        ("mimetype", b"application/epub+zip".to_vec()),
        (
            "META-INF/container.xml",
            format!("<container id='{tag}'/>").into_bytes(),
        ),
    ];
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let (local, central) = stored_entry(name, data, out.len())?;
        out.extend(local);
        directory.extend(central);
    }
    let at = u32::try_from(out.len())?;
    let directory_len = u32::try_from(directory.len())?;
    out.extend(directory);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
    out.extend_from_slice(&directory_len.to_le_bytes());
    out.extend_from_slice(&at.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    Ok(out)
}

/// A PNG header of 600 by 900 pixels; intake reads headers only.
fn cover() -> Vec<u8> {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&600_u32.to_be_bytes());
    png.extend_from_slice(&900_u32.to_be_bytes());
    png.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    png
}

const PREVIEW: &[u8] = b"<p>First page</p><script>alert(1)</script>";

/// The artifacts of one build, staged, and the publish body naming them.
async fn staged_build(app: &Router, book: &str, tag: &str) -> Result<Value, Failure> {
    let (book_bytes, cover_bytes) = (epub(tag)?, cover());
    for bytes in [book_bytes.as_slice(), cover_bytes.as_slice(), PREVIEW] {
        assert_eq!(stage(app, book, bytes).await?, StatusCode::NO_CONTENT);
    }
    Ok(json!({
        "build_hash": sha(tag.as_bytes()), "source_hash": sha(b"source"),
        "builder_version": "builder-1", "ingestion_request_id": "req-1",
        "slug": "pather-panchali", "title": "পথের পাঁচালী", "language": "bn",
        "summary": "A village childhood.", "preview_chars": 120,
        "credits": [{"role": "writer", "name": "বিভূতিভূষণ বন্দ্যোপাধ্যায়"}],
        "epub_sha256": sha(&book_bytes), "cover_sha256": sha(&cover_bytes),
        "preview_sha256": sha(PREVIEW),
    }))
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

/// The text at a JSON pointer; missing and `null` read as `None`.
fn at<'a>(body: &'a Value, pointer: &str) -> Option<&'a str> {
    body.pointer(pointer).and_then(Value::as_str)
}

fn number(body: &Value, pointer: &str) -> Option<i64> {
    body.pointer(pointer).and_then(Value::as_i64)
}

/// `body` with one field replaced.
fn with(body: &Value, field: &str, value: Value) -> Value {
    let mut changed = body.clone();
    changed
        .as_object_mut()
        .map(|map| map.insert(field.to_owned(), value));
    changed
}

async fn get(app: &Router, path: &str) -> Result<(StatusCode, Value), Failure> {
    send(app, None, ("GET", path, Vec::new())).await
}

/// Publishes `body` and expects the refusal `(status, code)`.
async fn refused(
    app: &Router,
    body: Value,
    (status, code): (StatusCode, &str),
) -> Result<(), Failure> {
    let (got, error) = publish(app, BOOK, &body).await?;
    assert_eq!((got, at(&error, "/error/code")), (status, Some(code)));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_build_is_born_published() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    let (status, made) = publish(&app, BOOK, &body).await?;
    assert_eq!(status, StatusCode::CREATED);
    let made = (number(&made, "/version_no"), at(&made, "/state"));
    assert_eq!(made, (Some(1), Some("published")));
    let written = "select concat_ws(',',
        (select count(*) from events where type = 'book.published'),
        (select count(*) from audit_log where action = 'book.publish'),
        (select count(*) from credits where agent_id is not null))";
    let written: String = sqlx::query_scalar(written).fetch_one(&pool).await?;
    assert_eq!(written, "1,1,1");
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_published_build_is_publicly_visible_with_its_cover() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    publish(&app, BOOK, &body).await?;
    let (status, detail) = get(&app, "/api/catalog/books/pather-panchali").await?;
    assert_eq!(
        (status, at(&detail, "/title")),
        (StatusCode::OK, Some("পথের পাঁচালী"))
    );
    let (status, _) = get(&app, "/api/catalog/books/pather-panchali/cover").await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_replay_returns_the_same_version_and_writes_nothing() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    let (_, first) = publish(&app, BOOK, &body).await?;
    let (status, again) = publish(&app, BOOK, &body).await?;
    assert_eq!((status, &again), (StatusCode::OK, &first));
    assert_eq!(count(&pool, "select count(*) from book_versions").await?, 1);
    assert_eq!(count(&pool, "select count(*) from events").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_newer_build_supersedes_the_published_version() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let first = staged_build(&app, BOOK, "build-1").await?;
    publish(&app, BOOK, &first).await?;
    let second = staged_build(&app, BOOK, "build-2").await?;
    let (status, made) = publish(&app, BOOK, &second).await?;
    assert_eq!(
        (status, number(&made, "/version_no")),
        (StatusCode::CREATED, Some(2))
    );
    let archived = "select count(*) from book_versions where state = 'archived' and archived_reason = 'superseded'";
    assert_eq!(count(&pool, archived).await?, 1);
    let replaced = "select count(*) from events where type = 'book.version_changed' and payload->>'change' = 'replaced'";
    assert_eq!(count(&pool, replaced).await?, 1);
    assert_eq!(count(&pool, "select count(*) from agents").await?, 1);
    let current = "select count(*) from books b join book_versions v on v.id = b.current_version_id where v.version_no = 2";
    assert_eq!(count(&pool, current).await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn the_stored_preview_is_the_sanitized_one() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    publish(&app, BOOK, &body).await?;
    let stored: String = sqlx::query_scalar("select sha256 from assets where kind = 'preview'")
        .fetch_one(&pool)
        .await?;
    assert_ne!(stored, sha(PREVIEW));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn refused_publishes_commit_nothing() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    let invalid = (StatusCode::UNPROCESSABLE_ENTITY, "validation_failed");
    let artifact = (StatusCode::UNPROCESSABLE_ENTITY, "invalid_artifact");
    let credit = json!([{"role": "illustrator", "name": "A"}]);
    refused(
        &app,
        with(&body, "credits", credit),
        (StatusCode::UNPROCESSABLE_ENTITY, "no_credit"),
    )
    .await?;
    refused(
        &app,
        with(&body, "epub_sha256", json!(sha(b"never staged"))),
        artifact,
    )
    .await?;
    refused(
        &app,
        with(&body, "cover_sha256", json!(sha(PREVIEW))),
        artifact,
    )
    .await?;
    refused(&app, with(&body, "language", json!("fr")), invalid).await?;
    assert_eq!(count(&pool, "select count(*) from books").await?, 0);
    assert_eq!(count(&pool, "select count(*) from events").await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_slug_held_by_another_book_is_slug_taken() -> Result<(), Failure> {
    let (app, pool) = app().await?;
    let body = staged_build(&app, BOOK, "build-1").await?;
    publish(&app, BOOK, &body).await?;
    let other = with(&body, "build_hash", json!(sha(b"other build")));
    let (status, error) = publish(&app, OTHER_BOOK, &other).await?;
    assert_eq!(
        (status, at(&error, "/error/code")),
        (StatusCode::CONFLICT, Some("slug_taken"))
    );
    assert_eq!(count(&pool, "select count(*) from books").await?, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn staging_checks_the_token_the_caller_and_the_hash() -> Result<(), Failure> {
    let (app, _pool) = app().await?;
    let path = format!("/internal/books/{BOOK}/staged/{}", sha(b"bytes"));
    let (status, _) = send(&app, None, ("PUT", &path, b"bytes".to_vec())).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&app, Some("reader"), ("PUT", &path, b"bytes".to_vec())).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, error) = send(&app, Some("ingestion"), ("PUT", &path, b"other".to_vec())).await?;
    let refusal = (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_artifact"));
    assert_eq!((status, at(&error, "/error/code")), refusal);
    assert_eq!(stage(&app, BOOK, b"bytes").await?, StatusCode::NO_CONTENT);
    assert_eq!(stage(&app, BOOK, b"bytes").await?, StatusCode::NO_CONTENT);
    Ok(())
}

/// Where the blob store keeps `bytes` under `dir`.
fn blob_path(dir: &std::path::Path, bytes: &[u8]) -> std::path::PathBuf {
    let hex = sha(bytes);
    let (top, sub) = (hex.get(..2).unwrap_or(""), hex.get(2..4).unwrap_or(""));
    dir.join(top).join(sub).join(&hex)
}

fn hours_later(hours: u64) -> Result<Instant, Failure> {
    let later = SystemClock.now().checked_add(Duration::from_hours(hours));
    Ok(later.ok_or("time out of range")?)
}

/// The parts after build `build-1` was staged and published.
async fn published_parts() -> Result<Parts, Failure> {
    let parts = parts().await?;
    let body = staged_build(&parts.app, BOOK, "build-1").await?;
    let (status, _) = publish(&parts.app, BOOK, &body).await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok(parts)
}

/// The asset hashes the database names.
async fn asset_hashes(pool: &PgPool) -> Result<Vec<BlobId>, Failure> {
    let hashes: Vec<String> = sqlx::query_scalar("select sha256 from assets")
        .fetch_all(pool)
        .await?;
    Ok(hashes
        .iter()
        .filter_map(|hash| BlobId::parse(hash))
        .collect())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn the_sweep_removes_only_old_files_no_row_names() -> Result<(), Failure> {
    let parts = published_parts().await?;
    assert_eq!(
        stage(&parts.app, BOOK, b"never published").await?,
        StatusCode::NO_CONTENT
    );
    std::fs::write(parts.dir.join("tmp").join("interrupted"), b"half")?;
    let stray = parts.dir.join("00").join("00").join("not-a-blob");
    std::fs::create_dir_all(stray.parent().ok_or("no parent")?)?;
    std::fs::write(&stray, b"left alone")?;
    let young = jobs::sweep(&parts.stores, SystemClock.now()).await?;
    assert_eq!(young, SweepReport::default());
    let old = jobs::sweep(&parts.stores, hours_later(25)?).await?;
    // why: the raw preview (stored sanitized under its own hash) and the unpublished file.
    let expected = SweepReport {
        removed_blobs: 2,
        removed_temp: 1,
    };
    assert_eq!(old, expected);
    let named = asset_hashes(&parts.stores.pool).await?;
    assert_eq!(named.len(), 3);
    assert!(parts.stores.blobs.contains_all(named).await?);
    assert!(!blob_path(&parts.dir, PREVIEW).exists() && stray.exists());
    Ok(())
}

/// Alters the stored cover and removes the stored EPUB of build `build-1`.
fn damage(dir: &std::path::Path) -> Result<(), Failure> {
    std::fs::write(blob_path(dir, &cover()), b"altered")?;
    Ok(std::fs::remove_file(blob_path(dir, &epub("build-1")?))?)
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn the_verify_job_records_missing_and_altered_files() -> Result<(), Failure> {
    let parts = published_parts().await?;
    let clean = jobs::verify(&parts.stores, SystemClock.now()).await?;
    assert_eq!((clean.checked, clean.failed), (3, 0));
    let blocked = "select count(*) from blocked_versions";
    assert_eq!(count(&parts.stores.pool, blocked).await?, 0);
    damage(&parts.dir)?;
    let found = jobs::verify(&parts.stores, hours_later(1)?).await?;
    assert_eq!((found.checked, found.failed), (3, 2));
    let outcomes = "select string_agg(outcome, ',' order by outcome) from asset_checks";
    let outcomes: String = sqlx::query_scalar(outcomes)
        .fetch_one(&parts.stores.pool)
        .await?;
    assert_eq!(outcomes, "altered,intact,missing");
    assert_eq!(count(&parts.stores.pool, blocked).await?, 1);
    // why: the job reports and changes nothing else (REQ-CAT-032).
    let published = "select count(*) from book_versions where state = 'published'";
    assert_eq!(count(&parts.stores.pool, published).await?, 1);
    Ok(())
}

/// Waits until some session waits for an advisory lock, or gives up after five seconds.
async fn until_lock_waiter(pool: &PgPool) -> Result<(), Failure> {
    tokio::time::timeout(Duration::from_secs(5), poll_lock_waiter(pool)).await?
}

async fn poll_lock_waiter(pool: &PgPool) -> Result<(), Failure> {
    let sql = "select count(*) from pg_locks where locktype = 'advisory' and not granted";
    while count(pool, sql).await? == 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

/// `publish` with owned inputs, to run as its own task.
async fn publish_task(app: Router, body: Value) -> Result<(StatusCode, Value), String> {
    publish(&app, BOOK, &body)
        .await
        .map_err(|error| error.to_string())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_publish_waits_for_the_sweep_and_refuses_a_removed_file() -> Result<(), Failure> {
    let parts = parts().await?;
    let body = staged_build(&parts.app, BOOK, "build-1").await?;
    let mut sweep = parts.stores.pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(SWEEP_LOCK)
        .execute(&mut *sweep)
        .await?;
    let app = parts.app.clone();
    let publishing = tokio::spawn(publish_task(app, body));
    until_lock_waiter(&parts.stores.pool).await?;
    std::fs::remove_file(blob_path(&parts.dir, &epub("build-1")?))?;
    sweep.commit().await?;
    let (status, error) = publishing.await??;
    assert_eq!(
        (status, at(&error, "/error/code")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("invalid_artifact"))
    );
    assert_eq!(
        count(&parts.stores.pool, "select count(*) from book_versions").await?,
        0
    );
    Ok(())
}
