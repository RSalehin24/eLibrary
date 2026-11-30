//! The Files tab and the EPUB download end to end against a real Postgres and a stub identity on
//! a real socket (TST-CAT-023, TST-CAT-031; INV-CAT-023, 031): identity's `download` and `kindle`
//! decisions, the stream with its byte ranges and file name, and the `download_log` and audit
//! rows that a served download writes and a refused one never does.
//! Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;
#[path = "common/signed_in.rs"]
mod signed_in;

use axum::Router;
use axum::body::Body;
use axum::http::header::{
    AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_RANGE, RANGE, RETRY_AFTER,
};
use axum::http::{HeaderMap, Request, StatusCode};
use common::{BOOK, Failure, OTHER_BOOK, at, epub, number, publish, sha, staged_build, token_for};
use serde_json::{Value, json};
use signed_in::{Stub, World, stub_identity, world_at};
use sqlx::PgPool;
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";
const FILES: &str = "/api/catalog/books/pather-panchali/files";
const EPUB: &str = "/api/catalog/books/pather-panchali/files/epub";

struct Answered {
    status: StatusCode,
    headers: HeaderMap,
    bytes: Vec<u8>,
}

impl Answered {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }

    fn code(&self) -> Option<String> {
        at(&self.json(), "/error/code").map(str::to_owned)
    }

    fn header(&self, name: impl axum::http::header::AsHeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

/// A GET as the gateway forwards it for `USER`, with extra headers.
async fn get(app: &Router, path: &str, extra: &[(&str, &str)]) -> Result<Answered, Failure> {
    let token = format!("Service {}", token_for("gateway")?);
    let builder = Request::builder()
        .uri(path)
        .header(AUTHORIZATION, token)
        .header("x-user-id", USER);
    let builder = extra.iter().fold(builder, |builder, (name, value)| {
        builder.header(*name, *value)
    });
    let response = app.clone().oneshot(builder.body(Body::empty())?).await?;
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok(Answered {
        status,
        headers,
        bytes: bytes.to_vec(),
    })
}

/// Rows written by downloads: the log and the audit rows.
async fn written(pool: &PgPool) -> Result<[i64; 2], Failure> {
    let log: i64 = sqlx::query_scalar("select count(*) from download_log")
        .fetch_one(pool)
        .await?;
    let audit: i64 =
        sqlx::query_scalar("select count(*) from audit_log where action = 'epub.download'")
            .fetch_one(pool)
            .await?;
    Ok([log, audit])
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_files_tab_shows_size_decisions_and_own_requests() -> Result<(), Failure> {
    let (base, stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let tab = get(&world.app, FILES, &[]).await?;
    assert_eq!(tab.status, StatusCode::OK);
    assert_eq!(tab.header(CACHE_CONTROL), Some("private, no-store"));
    let body = tab.json();
    let size = i64::try_from(epub("build-1")?.len())?;
    assert_eq!(at(&body, "/formats/0/format"), Some("epub"));
    assert_eq!(number(&body, "/formats/0/size_bytes"), Some(size));
    assert_eq!(body.pointer("/may_download"), Some(&json!(true)));
    assert_eq!(body.pointer("/may_send_to_kindle"), Some(&json!(true)));
    assert_eq!(body.pointer("/kindle_requests"), Some(&json!([])));
    let scopes: Vec<String> = stub
        .checks()
        .iter()
        .filter_map(|seen| at(seen, "/scope").map(str::to_owned))
        .collect();
    assert!(scopes.iter().any(|s| s == "download") && scopes.iter().any(|s| s == "kindle"));
    assert_denied_tab(&world, &stub).await?;
    assert_eq!(
        written(&world.pool).await?,
        [0, 0],
        "the tab writes nothing"
    );
    world.clean()
}

/// A scope denial shows `false`; a book reason hides the book.
async fn assert_denied_tab(world: &World, stub: &Stub) -> Result<(), Failure> {
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), Some(2));
    let denied = get(&world.app, FILES, &[]).await?.json();
    assert_eq!(denied.pointer("/may_download"), Some(&json!(false)));
    assert_eq!(denied.pointer("/may_send_to_kindle"), Some(&json!(false)));
    stub.set(
        json!({"decision": "deny", "reason": "book_deleted"}),
        Some(2),
    );
    let hidden = get(&world.app, FILES, &[]).await?;
    assert_eq!(hidden.code().as_deref(), Some("not_found"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_download_streams_the_file_named_by_slug_and_is_logged_and_audited() -> Result<(), Failure>
{
    let (base, _stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let whole = get(&world.app, EPUB, &[]).await?;
    assert_eq!(whole.status, StatusCode::OK);
    assert_eq!(whole.bytes, epub("build-1")?);
    assert_eq!(whole.header(CACHE_CONTROL), Some("private, no-store"));
    assert_eq!(
        whole.header(CONTENT_DISPOSITION),
        Some(
            "attachment; filename=\"pather-panchali.epub\"; filename*=UTF-8''pather-panchali.epub"
        )
    );
    assert_eq!(written(&world.pool).await?, [1, 1]);
    assert_rows_name_the_user(&world.pool).await?;
    world.clean()
}

/// The audit row's actor and the log row's user are the caller; both name the same version.
async fn assert_rows_name_the_user(pool: &PgPool) -> Result<(), Failure> {
    let audit: (String, String) = sqlx::query_as(
        "select actor, details->>'version_id' from audit_log where action = 'epub.download'",
    )
    .fetch_one(pool)
    .await?;
    let logged: (String, String) =
        sqlx::query_as("select user_id::text, version_id::text from download_log")
            .fetch_one(pool)
            .await?;
    assert_eq!(audit.0, format!("user:{USER}"));
    assert_eq!((logged.0.as_str(), &logged.1), (USER, &audit.1));
    let target: String =
        sqlx::query_scalar("select target from audit_log where action = 'epub.download'")
            .fetch_one(pool)
            .await?;
    assert_eq!(target, BOOK);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn ranges_concatenate_to_the_file_and_past_the_end_records_nothing() -> Result<(), Failure> {
    let (base, _stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let file = epub("build-1")?;
    let len = file.len();
    let served = joined_each(&world.app, &file).await?;
    assert_eq!(written(&world.pool).await?, [served, served]);
    let past = format!("bytes={len}-");
    let answered = get(&world.app, EPUB, &[(RANGE.as_str(), &past)]).await?;
    assert_eq!(answered.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(written(&world.pool).await?, [served, served]);
    world.clean()
}

/// Every cut set's parts joined back into the file; the number of parts served.
async fn joined_each(app: &Router, file: &[u8]) -> Result<i64, Failure> {
    let mut served = 0_i64;
    for cuts in cut_sets(file.len()) {
        assert_eq!(joined(app, &cuts, file.len()).await?, file, "cuts {cuts:?}");
        served = served.saturating_add(i64::try_from(cuts.len())?.saturating_sub(1));
    }
    Ok(served)
}

/// Split points from 0 to `len`: single bytes at both ends, thirds, and a spread of uneven cuts.
fn cut_sets(len: usize) -> Vec<Vec<usize>> {
    let uneven = (1..7).map(|step| step * step * len / 50);
    let sets = [
        vec![1, len.saturating_sub(1)],
        vec![len / 3, len * 2 / 3],
        uneven.collect(),
    ];
    sets.into_iter()
        .map(|mut cuts| {
            cuts.extend([0, len]);
            cuts.retain(|&cut| cut <= len);
            cuts.sort_unstable();
            cuts.dedup();
            cuts
        })
        .collect()
}

/// The parts `first..next` between consecutive cuts, fetched as ranges and joined.
async fn joined(app: &Router, cuts: &[usize], len: usize) -> Result<Vec<u8>, Failure> {
    let mut joined = Vec::new();
    for (&first, &next) in cuts.iter().zip(cuts.iter().skip(1)) {
        let last = next.saturating_sub(1);
        let part = get(
            app,
            EPUB,
            &[(RANGE.as_str(), &format!("bytes={first}-{last}"))],
        )
        .await?;
        assert_eq!(part.status, StatusCode::PARTIAL_CONTENT);
        let content_range = format!("bytes {first}-{last}/{len}");
        assert_eq!(part.header(CONTENT_RANGE), Some(content_range.as_str()));
        joined.extend(part.bytes);
    }
    Ok(joined)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn refused_downloads_write_nothing() -> Result<(), Failure> {
    let (base, stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let unknown = get(&world.app, "/api/catalog/books/unknown/files/epub", &[]).await?;
    assert_eq!(unknown.code().as_deref(), Some("not_found"));
    let cases = [
        (
            json!({"decision": "deny", "reason": "no_scope"}),
            "forbidden",
        ),
        (
            json!({"decision": "deny", "reason": "book_not_published"}),
            "not_found",
        ),
        (json!({"decision": "maybe"}), "peer_unavailable"),
    ];
    assert_all_refused(&world.app, &stub, cases).await?;
    let untokened = Request::builder()
        .uri(EPUB)
        .header("x-user-id", USER)
        .body(Body::empty())?;
    let response = world.app.clone().oneshot(untokened).await?;
    assert_ne!(response.status(), StatusCode::OK);
    assert_eq!(written(&world.pool).await?, [0, 0]);
    world.clean()
}

/// For each identity answer, the download answers its code and sends no file.
async fn assert_all_refused(
    app: &Router,
    stub: &Stub,
    cases: [(Value, &str); 3],
) -> Result<(), Failure> {
    for (decision, code) in cases {
        stub.set(decision, Some(2));
        let answered = get(app, EPUB, &[]).await?;
        assert_eq!(answered.code().as_deref(), Some(code));
        assert!(answered.bytes.len() < 1024, "no file body on a refusal");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_file_is_500_and_records_nothing() -> Result<(), Failure> {
    let (base, _stub) = stub_identity().await?;
    let World { app, pool, dir } = world_at(base).await?;
    let hash = sha(&epub("build-1")?);
    let (top, next) = (
        hash.get(..2).ok_or("short")?,
        hash.get(2..4).ok_or("short")?,
    );
    std::fs::remove_file(dir.join(top).join(next).join(&hash))?;
    let answered = get(&app, EPUB, &[]).await?;
    assert_eq!(answered.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(written(&pool).await?, [0, 0]);
    Ok(std::fs::remove_dir_all(&dir)?)
}

/// An address where something listens but never answers: it accepts each connection and drops
/// it. The port stays held for the life of the test, so no parallel test can take it (a freed
/// port could be taken by one, which then answers).
async fn identity_that_hangs_up() -> Result<String, Failure> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(hang_up(listener));
    Ok(base)
}

async fn hang_up(listener: tokio::net::TcpListener) {
    while let Ok(connection) = listener.accept().await {
        drop(connection);
    }
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_down_is_503_with_retry_after_on_both_routes() -> Result<(), Failure> {
    let base = identity_that_hangs_up().await?;
    let world = world_at(base).await?;
    assert_unavailable(&world.app, FILES).await?;
    assert_unavailable(&world.app, EPUB).await?;
    assert_eq!(written(&world.pool).await?, [0, 0]);
    world.clean()
}

async fn assert_unavailable(app: &Router, path: &str) -> Result<(), Failure> {
    let answered = get(app, path, &[]).await?;
    assert_eq!(
        answered.code().as_deref(),
        Some("peer_unavailable"),
        "{path}"
    );
    assert!(answered.headers.contains_key(RETRY_AFTER));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_download_is_audited_under_its_own_book() -> Result<(), Failure> {
    let (base, _stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let build = renamed(staged_build(&world.app, OTHER_BOOK, "build-2").await?);
    assert_eq!(
        publish(&world.app, OTHER_BOOK, &build).await?.0,
        StatusCode::CREATED
    );
    let path = "/api/catalog/books/aparajito/files/epub";
    let answered = get(&world.app, path, &[]).await?;
    assert_eq!(answered.bytes, epub("build-2")?);
    let targets: Vec<String> =
        sqlx::query_scalar("select target from audit_log where action = 'epub.download'")
            .fetch_all(&world.pool)
            .await?;
    assert_eq!(targets, [OTHER_BOOK]);
    world.clean()
}

/// The build under the slug `aparajito`.
fn renamed(mut build: Value) -> Value {
    let fields = [("slug", json!("aparajito")), ("title", json!("অপরাজিত"))];
    if let Some(map) = build.as_object_mut() {
        map.extend(fields.map(|(name, value)| (name.to_owned(), value)));
    }
    build
}
