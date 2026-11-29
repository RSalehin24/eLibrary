//! The build worker (fetch, hash check, parse; retry and failure) against a stub catalog on a
//! real socket and a real Postgres: ignored in a plain `cargo test`; run by gate Q4.

use std::io::{Cursor, Write};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::build::{Claim, Outcome, claim, work_once};
use svc_reader::epub::Structure;
use svc_reader::events::Hub;
use svc_reader::hash::sha256_hex;
use uuid::Uuid;
use zip::CompressionMethod::{Deflated, Stored};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

type Failure = Box<dyn std::error::Error>;

const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";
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

/// A Building copy with its job, as the event pull leaves it.
async fn seed(pool: &PgPool, sha: &str, attempts: i32) -> Result<(), Failure> {
    let (book, version) = (Uuid::parse_str(BOOK)?, Uuid::parse_str(V1)?);
    let queued = at(0)?.to_offset_date_time();
    sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, created_at, updated_at)
         values ($1, $2, 'pather-panchali', $3, 'building', $4, $4)",
    )
    .bind(book)
    .bind(version)
    .bind(sha)
    .bind(queued)
    .execute(pool)
    .await?;
    sqlx::query(
        "insert into copy_jobs (book_id, version_id, reason, queued_at, attempts)
         values ($1, $2, 'published', $3, $4)",
    )
    .bind(book)
    .bind(version)
    .bind(queued)
    .bind(attempts)
    .execute(pool)
    .await?;
    Ok(())
}

fn parsed(outcome: Outcome) -> Result<(Claim, Box<Structure>), Failure> {
    if let Outcome::Parsed(claimed, structure) = outcome {
        return Ok((claimed, structure));
    }
    Err("expected Parsed".into())
}

async fn work(pool: &PgPool, base: &str, now: Instant) -> Result<Outcome, Failure> {
    let caller = caller()?;
    let hub = Hub {
        pool,
        caller: &caller,
        catalog_base: base,
    };
    Ok(work_once(hub, now).await?)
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
async fn a_good_epub_is_parsed_and_its_job_stays_leased() -> Result<(), Failure> {
    let pool = pool().await?;
    let bytes = epub()?;
    seed(&pool, &sha256_hex(&bytes), 0).await?;
    let base = stub(StatusCode::OK, bytes).await?;
    let (claimed, structure) = parsed(work(&pool, &base, at(0)?).await?)?;
    assert_eq!(claimed.attempt, 1);
    assert_eq!(structure.title, "Pather Panchali");
    assert_eq!(structure.spine, ["c1.xhtml"]);
    assert_eq!(copy_state(&pool).await?, ("building".to_owned(), None, 1));
    assert_eq!(job(&pool).await?, Some((1, START + 300)));
    assert_eq!(work(&pool, &base, at(10)?).await?, Outcome::Idle);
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
