//! The startup resync against a stub catalog on a real socket and a real Postgres (reader state
//! machine "Startup resync", D-137). Ignored in a plain `cargo test`; run by `cargo xtask check`
//! (gate Q4).

use std::sync::Arc;

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::events::{Hub, PullError};
use svc_reader::resync::{ResyncReport, resync};

type Failure = Box<dyn std::error::Error>;

const B1: &str = "00000000-0000-7000-8000-0000000000b1";
const B2: &str = "00000000-0000-7000-8000-0000000000b2";
const B3: &str = "00000000-0000-7000-8000-0000000000b3";
const V1: &str = "00000000-0000-7000-8000-0000000000c1";
const V2: &str = "00000000-0000-7000-8000-0000000000c2";
const V3: &str = "00000000-0000-7000-8000-0000000000c3";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// One listed book: (book, version).
type Listed = (&'static str, &'static str);

fn item((book, version): Listed) -> String {
    format!(
        r#"{{"id":"{book}","slug":"slug-{book}","version_id":"{version}","epub_sha256":"{SHA}"}}"#
    )
}

/// A stub catalog serving `books` one per page, by `after`, or a fixed failure.
#[derive(Clone)]
enum Stub {
    Books(Arc<Vec<Listed>>),
    Fixed(StatusCode, &'static str),
    /// Every page says another follows.
    Endless,
}

async fn listing(State(stub): State<Stub>, RawQuery(raw): RawQuery) -> Response {
    match stub {
        Stub::Fixed(status, body) => (status, body).into_response(),
        Stub::Endless => {
            let page = format!(r#"{{"items":[{}],"next":"{B1}"}}"#, item((B1, V1)));
            ([("content-type", "application/json")], page).into_response()
        }
        Stub::Books(books) => paged(&books, after_of(raw.as_deref())),
    }
}

fn after_of(raw: Option<&str>) -> Option<&str> {
    raw?.split('&').find_map(|pair| pair.strip_prefix("after="))
}

fn paged(books: &[Listed], after: Option<&str>) -> Response {
    let rest: Vec<&Listed> = books
        .iter()
        .filter(|b| after.is_none_or(|a| b.0 > a))
        .collect();
    let first = rest
        .first()
        .map(|b| item(**b))
        .into_iter()
        .collect::<Vec<_>>();
    let next = (rest.len() > 1)
        .then(|| rest.first().map(|b| format!("\"{}\"", b.0)))
        .flatten()
        .unwrap_or_else(|| "null".to_owned());
    let body = format!(r#"{{"items":[{}],"next":{next}}}"#, first.join(","));
    ([("content-type", "application/json")], body).into_response()
}

async fn serve(stub: Stub) -> Result<String, Failure> {
    let app = Router::new()
        .route("/internal/books", get(listing))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

async fn run(pool: &PgPool, stub: Stub) -> Result<Result<ResyncReport, PullError>, Failure> {
    let base = serve(stub).await?;
    let issuer = TokenIssuer::new(
        ServiceName::parse("reader")?,
        KeyId(1),
        SigningKey::new(vec![9; 32])?,
    );
    let caller = Caller::new(issuer);
    let hub = Hub {
        pool,
        caller: &caller,
        catalog_base: &base,
    };
    let now = Instant::from_unix_seconds(1_800_000_000).ok_or("bad instant")?;
    Ok(resync(hub, now).await)
}

fn books(list: &[Listed]) -> Stub {
    Stub::Books(Arc::new(list.to_vec()))
}

/// A resync that must succeed.
async fn sync(pool: &PgPool, stub: Stub) -> Result<ResyncReport, Failure> {
    run(pool, stub).await?.map_err(|e| e.to_string().into())
}

async fn pool() -> Result<PgPool, Failure> {
    Ok(TestDatabase::create(&MIGRATIONS).await?.pool)
}

async fn states(pool: &PgPool) -> Result<Vec<(String, String)>, Failure> {
    Ok(sqlx::query_as(
        "select version_id::text, state from reading_copies order by version_id::text",
    )
    .fetch_all(pool)
    .await?)
}

fn state(version: &str, state: &str) -> (String, String) {
    (version.to_owned(), state.to_owned())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn listed_books_get_building_copies_across_pages_and_a_rerun_changes_nothing()
-> Result<(), Failure> {
    let pool = pool().await?;
    let stub = books(&[(B1, V1), (B2, V2)]);
    let first = run(&pool, stub.clone()).await?.map_err(|e| e.to_string())?;
    assert_eq!(
        first,
        ResyncReport {
            listed: 2,
            queued: 2,
            withdrawn: 0
        }
    );
    assert_eq!(
        states(&pool).await?,
        [state(V1, "building"), state(V2, "building")]
    );
    let jobs: i64 = sqlx::query_scalar("select count(*) from copy_jobs")
        .fetch_one(&pool)
        .await?;
    assert_eq!(jobs, 2);
    let again = run(&pool, stub).await?.map_err(|e| e.to_string())?;
    assert_eq!(
        again,
        ResyncReport {
            listed: 2,
            queued: 0,
            withdrawn: 0
        }
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn copies_catalog_no_longer_lists_are_withdrawn_and_a_replaced_version_is_queued()
-> Result<(), Failure> {
    let pool = pool().await?;
    sync(&pool, books(&[(B1, V1), (B3, V3)])).await?;
    let now = sync(&pool, books(&[(B1, V2)])).await?;
    assert_eq!(
        now,
        ResyncReport {
            listed: 1,
            queued: 1,
            withdrawn: 2
        }
    );
    let expected = [
        state(V1, "withdrawn"),
        state(V2, "building"),
        state(V3, "withdrawn"),
    ];
    assert_eq!(states(&pool).await?, expected);
    let none = sync(&pool, books(&[])).await?;
    assert_eq!(
        none,
        ResyncReport {
            listed: 0,
            queued: 0,
            withdrawn: 1
        }
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_withdrawn_copy_that_is_listed_again_is_revived() -> Result<(), Failure> {
    let pool = pool().await?;
    run(&pool, books(&[(B1, V1)]))
        .await?
        .map_err(|e| e.to_string())?;
    run(&pool, books(&[])).await?.map_err(|e| e.to_string())?;
    assert_eq!(states(&pool).await?, [state(V1, "withdrawn")]);
    let back = run(&pool, books(&[(B1, V1)]))
        .await?
        .map_err(|e| e.to_string())?;
    assert_eq!(back.queued, 1);
    assert_eq!(states(&pool).await?, [state(V1, "building")]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_failing_or_endless_listing_withdraws_nothing() -> Result<(), Failure> {
    let pool = pool().await?;
    run(&pool, books(&[(B1, V1)]))
        .await?
        .map_err(|e| e.to_string())?;
    let down = run(&pool, Stub::Fixed(StatusCode::INTERNAL_SERVER_ERROR, "no")).await?;
    assert!(matches!(down, Err(PullError::Status(500))));
    let bad = run(&pool, Stub::Fixed(StatusCode::OK, "not json")).await?;
    assert!(matches!(bad, Err(PullError::Malformed)));
    let endless = run(&pool, Stub::Endless).await?;
    assert!(matches!(endless, Err(PullError::Malformed)));
    assert_eq!(states(&pool).await?, [state(V1, "building")]);
    Ok(())
}
