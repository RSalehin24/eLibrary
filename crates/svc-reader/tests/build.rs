//! The build worker (fetch, hash check, parse; retry and failure) against a stub catalog on a
//! real socket and a real Postgres: ignored in a plain `cargo test`; run by gate Q4.

use std::io::{Cursor, Write};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::build::{Outcome, Worker, claim, work_once};
use svc_reader::events::Hub;
use svc_reader::hash::sha256_hex;
use svc_reader::package_store::PackageStore;
use uuid::Uuid;
use zip::CompressionMethod::{Deflated, Stored};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

type Failure = Box<dyn std::error::Error>;

const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";
const V0: &str = "00000000-0000-7000-8000-0000000000c0";
const V1: &str = "00000000-0000-7000-8000-0000000000c1";
const START: i64 = 1_800_000_000;

const CONTAINER: &str = r#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
 <rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

const OPF: &str = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
 <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Pather Panchali</dc:title><dc:language>bn</dc:language></metadata>
 <manifest><item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest>
 <spine><itemref idref="c1"/></spine>
</package>"#;

fn epub() -> Result<Vec<u8>, Failure> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "mimetype",
        SimpleFileOptions::default().compression_method(Stored),
    )?;
    zip.write_all(b"application/epub+zip")?;
    let packed = SimpleFileOptions::default().compression_method(Deflated);
    for (name, body) in [
        ("META-INF/container.xml", CONTAINER),
        ("content.opf", OPF),
        ("c1.xhtml", "<html/>"),
    ] {
        zip.start_file(name, packed)?;
        zip.write_all(body.as_bytes())?;
    }
    Ok(zip.finish()?.into_inner())
}

/// A stub catalog answering the EPUB route with a fixed status and body.
async fn stub(status: StatusCode, body: Vec<u8>) -> Result<String, Failure> {
    let app = Router::new().route(
        "/internal/books/{book}/versions/{version}/epub",
        get(move || std::future::ready((status, body.clone()).into_response())),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

fn caller() -> Result<Caller, Failure> {
    let issuer = TokenIssuer::new(
        ServiceName::parse("reader")?,
        KeyId(1),
        SigningKey::new(vec![9; 32])?,
    );
    Ok(Caller::new(issuer))
}

fn at(offset: i64) -> Result<Instant, Failure> {
    Instant::from_unix_seconds(START + offset).ok_or_else(|| "bad instant".into())
}

async fn pool() -> Result<PgPool, Failure> {
    Ok(TestDatabase::create(&MIGRATIONS).await?.pool)
}

/// A Building copy of V1 with its job, as the event pull leaves it.
async fn seed(pool: &PgPool, sha: &str, attempts: i32) -> Result<(), Failure> {
    seed_at(pool, (V1, 0), (sha, attempts)).await
}

/// A Building copy of `version`, created `offset` seconds after the start, with its job.
async fn seed_at(
    pool: &PgPool,
    (version, offset): (&str, i64),
    (sha, attempts): (&str, i32),
) -> Result<(), Failure> {
    let (book, version) = (Uuid::parse_str(BOOK)?, Uuid::parse_str(version)?);
    let created = at(offset)?.to_offset_date_time();
    sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, created_at, updated_at)
         values ($1, $2, 'pather-panchali', $3, 'building', $4, $4)",
    )
    .bind(book)
    .bind(version)
    .bind(sha)
    .bind(created)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into copy_jobs (book_id, version_id, reason, queued_at, attempts)
         values ($1, $2, 'published', $3, $4)",
    )
    .bind(book)
    .bind(version)
    .bind(created)
    .bind(attempts)
    .execute(pool)
    .await?;
    Ok(())
}

/// A Ready copy of `version` created `offset` seconds after the start, without a job.
async fn seed_ready(pool: &PgPool, (version, offset): (&str, i64)) -> Result<(), Failure> {
    let created = at(offset)?.to_offset_date_time();
    sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, title, language,
             package_path, content_hash, created_at, updated_at)
         values ($1, $2, 'pather-panchali', $3, 'ready', 't', 'bn', 'p.json', 'h', $4, $4)",
    )
    .bind(Uuid::parse_str(BOOK)?)
    .bind(Uuid::parse_str(version)?)
    .bind("9".repeat(64))
    .bind(created)
    .execute(pool)
    .await?;
    Ok(())
}

static STORES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// An empty package directory of its own.
fn store() -> Result<(PackageStore, std::path::PathBuf), Failure> {
    let count = STORES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("reader-build-{}-{count}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok((PackageStore::open(&dir)?, dir))
}

async fn work(pool: &PgPool, base: &str, now: Instant) -> Result<Outcome, Failure> {
    let (packages, _dir) = store()?;
    work_in(pool, base, (now, &packages)).await
}

async fn work_in(
    pool: &PgPool,
    base: &str,
    (now, packages): (Instant, &PackageStore),
) -> Result<Outcome, Failure> {
    let caller = caller()?;
    let hub = Hub {
        pool,
        caller: &caller,
        catalog_base: base,
    };
    Ok(work_once(Worker { hub, packages }, now).await?)
}

/// `(version, state)` of every copy, by version.
async fn states(pool: &PgPool) -> Result<Vec<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "select right(version_id::text, 2), state from reading_copies order by version_id",
    )
    .fetch_all(pool)
    .await?)
}

fn pair(version: &str, state: &str) -> (String, String) {
    (version.to_owned(), state.to_owned())
}

async fn copy_state(pool: &PgPool) -> Result<(String, Option<String>, i32), Failure> {
    Ok(
        sqlx::query_as("select state, error_code, attempts from reading_copies")
            .fetch_one(pool)
            .await?,
    )
}

/// `(jobs, unix seconds the single job is held until)`.
async fn job(pool: &PgPool) -> Result<Option<(i32, i64)>, Failure> {
    Ok(
        sqlx::query_as("select attempts, extract(epoch from claimed_until)::bigint from copy_jobs")
            .fetch_optional(pool)
            .await?,
    )
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_good_epub_becomes_a_ready_copy_with_its_package_on_disk() -> Result<(), Failure> {
    let pool = pool().await?;
    let bytes = epub()?;
    seed(&pool, &sha256_hex(&bytes), 0).await?;
    let base = stub(StatusCode::OK, bytes).await?;
    let (packages, dir) = store()?;
    let outcome = work_in(&pool, &base, (at(5)?, &packages)).await?;
    assert!(matches!(outcome, Outcome::Ready(claimed) if claimed.attempt == 1));
    let (state, title, language, path, size, hash, count, parser): Row = sqlx::query_as(
        "select state, title, language, package_path, package_bytes, content_hash, section_count, parser_version
         from reading_copies",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        (state.as_str(), title.as_str(), language.as_str()),
        ("ready", "Pather Panchali", "bn")
    );
    assert_eq!((count, parser), (1, 1));
    let file = std::fs::read(dir.join(&path))?;
    assert_eq!(
        (i64::try_from(file.len())?, sha256_hex(&file)),
        (size, hash)
    );
    assert!(String::from_utf8(file)?.contains("\"chapters\""));
    assert_eq!(job(&pool).await?, None);
    assert_eq!(work(&pool, &base, at(10)?).await?, Outcome::Idle);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

type Row = (String, String, String, String, i64, String, i32, i32);

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_new_ready_copy_withdraws_the_older_one_of_the_same_book() -> Result<(), Failure> {
    let pool = pool().await?;
    seed_ready(&pool, (V0, -100)).await?;
    let bytes = epub()?;
    seed(&pool, &sha256_hex(&bytes), 0).await?;
    let base = stub(StatusCode::OK, bytes).await?;
    assert!(matches!(
        work(&pool, &base, at(5)?).await?,
        Outcome::Ready(_)
    ));
    assert_eq!(
        states(&pool).await?,
        [pair("c0", "withdrawn"), pair("c1", "ready")]
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_build_that_finishes_after_a_newer_copy_is_ready_is_withdrawn_instead()
-> Result<(), Failure> {
    let pool = pool().await?;
    seed_ready(&pool, (V1, 100)).await?;
    let bytes = epub()?;
    seed_at(&pool, (V0, 0), (&sha256_hex(&bytes), 0)).await?;
    let base = stub(StatusCode::OK, bytes).await?;
    assert!(matches!(
        work(&pool, &base, at(5)?).await?,
        Outcome::Superseded(_)
    ));
    assert_eq!(
        states(&pool).await?,
        [pair("c0", "withdrawn"), pair("c1", "ready")]
    );
    assert_eq!(job(&pool).await?, None);
    Ok(())
}

/// A catalog that withdraws every copy while it answers, as an unpublish event would.
async fn stub_withdrawing(body: Vec<u8>, pool: PgPool) -> Result<String, Failure> {
    let app = Router::new()
        .route(
            "/internal/books/{book}/versions/{version}/epub",
            get(withdraw_then_answer),
        )
        .with_state((body, pool));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

async fn withdraw_then_answer(State((body, pool)): State<(Vec<u8>, PgPool)>) -> Response {
    let withdrawn =
        sqlx::query("update reading_copies set state = 'withdrawn', withdrawn_at = created_at")
            .execute(&pool)
            .await;
    if withdrawn.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (StatusCode::OK, body).into_response()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_copy_withdrawn_during_its_build_stays_withdrawn() -> Result<(), Failure> {
    let pool = pool().await?;
    let bytes = epub()?;
    seed(&pool, &sha256_hex(&bytes), 0).await?;
    let base = stub_withdrawing(bytes, pool.clone()).await?;
    assert!(matches!(
        work(&pool, &base, at(5)?).await?,
        Outcome::Abandoned(_)
    ));
    assert_eq!(states(&pool).await?, [pair("c1", "withdrawn")]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn permanent_errors_end_the_copy_failed_with_a_typed_code_and_drop_the_job()
-> Result<(), Failure> {
    let garbage = b"this is not an archive".to_vec();
    let wrong = "0".repeat(64);
    permanent_case((StatusCode::OK, epub()?), (&wrong, "hash_mismatch")).await?;
    let right = sha256_hex(&garbage);
    permanent_case((StatusCode::OK, garbage), (&right, "not_an_epub")).await?;
    let any = "1".repeat(64);
    permanent_case(
        (StatusCode::NOT_FOUND, Vec::new()),
        (&any, "source_missing"),
    )
    .await
}

async fn permanent_case(
    (status, body): (StatusCode, Vec<u8>),
    (sha, code): (&str, &str),
) -> Result<(), Failure> {
    let pool = pool().await?;
    seed(&pool, sha, 0).await?;
    let base = stub(status, body).await?;
    let outcome = work(&pool, &base, at(0)?).await?;
    assert!(
        matches!(outcome, Outcome::Failed(_, found) if found == code),
        "{code}"
    );
    assert_eq!(
        copy_state(&pool).await?,
        ("failed".to_owned(), Some(code.to_owned()), 1)
    );
    assert_eq!(job(&pool).await?, None);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_catalog_outage_backs_off_then_fails_the_copy_when_attempts_run_out()
-> Result<(), Failure> {
    let pool = pool().await?;
    seed(&pool, &"2".repeat(64), 0).await?;
    let base = stub(StatusCode::SERVICE_UNAVAILABLE, Vec::new()).await?;
    assert!(matches!(work(&pool, &base, at(0)?).await?, Outcome::Retry(c) if c.attempt == 1));
    assert_eq!(job(&pool).await?, Some((1, START + 60)));
    // Not due yet: nothing runs until the backoff has passed.
    assert_eq!(work(&pool, &base, at(59)?).await?, Outcome::Idle);
    assert!(matches!(work(&pool, &base, at(60)?).await?, Outcome::Retry(c) if c.attempt == 2));
    assert_eq!(job(&pool).await?, Some((2, START + 60 + 300)));
    assert_eq!(copy_state(&pool).await?, ("building".to_owned(), None, 2));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_sixth_failed_attempt_ends_the_copy_failed() -> Result<(), Failure> {
    let pool = pool().await?;
    seed(&pool, &"3".repeat(64), 5).await?;
    let base = stub(StatusCode::INTERNAL_SERVER_ERROR, Vec::new()).await?;
    let outcome = work(&pool, &base, at(0)?).await?;
    assert!(matches!(outcome, Outcome::Failed(c, "fetch_failed") if c.attempt == 6));
    assert_eq!(
        copy_state(&pool).await?,
        ("failed".to_owned(), Some("fetch_failed".to_owned()), 6)
    );
    assert_eq!(job(&pool).await?, None);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn withdrawn_copies_are_not_claimed_and_two_claims_never_share_a_job() -> Result<(), Failure>
{
    let pool = pool().await?;
    seed(&pool, &"4".repeat(64), 0).await?;
    let (first, second) = tokio::join!(claim(&pool, at(0)?), claim(&pool, at(0)?));
    let taken = [first?, second?];
    assert_eq!(taken.iter().filter(|claimed| claimed.is_some()).count(), 1);

    let other = pool_with_withdrawn().await?;
    assert!(claim(&other, at(0)?).await?.is_none());
    Ok(())
}

async fn pool_with_withdrawn() -> Result<PgPool, Failure> {
    let pool = pool().await?;
    seed(&pool, &"5".repeat(64), 0).await?;
    sqlx::query("update reading_copies set state = 'withdrawn', withdrawn_at = created_at")
        .execute(&pool)
        .await?;
    Ok(pool)
}
