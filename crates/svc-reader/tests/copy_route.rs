//! `GET /api/reader/books/{slug}/copy` through the router against a real Postgres and a stub
//! identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, RETRY_AFTER};
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use platform_internal_http::Caller;
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_testkit::TestDatabase;
use platform_time::{Clock, SystemClock};
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::identity_link::IdentityLink;
use svc_reader::signed_in::{SignedIn, routes};
use tower::ServiceExt;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";
const USER: &str = "00000000-0000-7000-8000-0000000000a1";
const V1: &str = "00000000-0000-7000-8000-0000000000c1";
const V2: &str = "00000000-0000-7000-8000-0000000000c2";
const PATH: &str = "/api/reader/books/pather-panchali/copy";

#[derive(Clone)]
struct Stub {
    answer: Arc<Mutex<(StatusCode, Value)>>,
    asked: Arc<Mutex<Vec<Value>>>,
}

async fn check(State(stub): State<Stub>, body: String) -> Response {
    if let Ok(mut asked) = stub.asked.lock() {
        asked.push(serde_json::from_str(&body).unwrap_or(Value::Null));
    }
    let (status, body) = stub
        .answer
        .lock()
        .map_or((StatusCode::INTERNAL_SERVER_ERROR, Value::Null), |a| {
            a.clone()
        });
    (status, axum::Json(body)).into_response()
}

async fn stub_identity(answer: (StatusCode, Value)) -> Result<(String, Stub), Failure> {
    let stub = Stub {
        answer: Arc::new(Mutex::new(answer)),
        asked: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/internal/check", post(check))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((base, stub))
}

fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

fn world(pool: PgPool, base: String) -> Result<Router, Failure> {
    let owner = KeyOwner {
        service: ServiceName::parse("gateway")?,
        id: KeyId(1),
    };
    let ring = KeyRing::default().with(owner, key()?);
    let issuer = TokenIssuer::new(ServiceName::parse("reader")?, KeyId(1), key()?);
    Ok(routes(SignedIn {
        pool,
        verifier: Verifier::new(ServiceName::parse("reader")?, ring),
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
    }))
}

fn gateway_token() -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse("gateway")?, KeyId(1), key()?);
    let reader = ServiceName::parse("reader")?;
    let token = issuer
        .issue(IssueRequest {
            callee: &reader,
            now: SystemClock.now(),
            lifetime: Duration::from_secs(30),
        })
        .ok_or("no token")?;
    Ok(token.as_str().to_owned())
}

async fn get(
    app: &Router,
    token: bool,
    user: bool,
) -> Result<(StatusCode, Value, Option<String>), Failure> {
    let mut request = Request::builder().uri(PATH);
    if token {
        request = request.header(AUTHORIZATION, format!("Service {}", gateway_token()?));
    }
    if user {
        request = request.header("x-user-id", USER);
    }
    let response = app.clone().oneshot(request.body(Body::empty())?).await?;
    let status = response.status();
    let retry = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        retry,
    ))
}

async fn copy(pool: &PgPool, (version, state): (&str, &str), created: i64) -> Result<(), Failure> {
    let at = platform_time::Instant::from_unix_seconds(1_800_000_000 + created)
        .ok_or("bad instant")?
        .to_offset_date_time();
    sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, title, language,
             package_path, content_hash, error_code, withdrawn_at, created_at, updated_at)
         values ($1, $2, 'pather-panchali', $3, $4,
             case when $4 = 'ready' then 't' end, case when $4 = 'ready' then 'bn' end,
             case when $4 = 'ready' then 'p.json' end, case when $4 = 'ready' then 'h' end,
             case when $4 = 'failed' then 'parse_error' end,
             case when $4 = 'withdrawn' then $5 end, $5, $5)",
    )
    .bind(Uuid::parse_str(BOOK)?)
    .bind(Uuid::parse_str(version)?)
    .bind("a".repeat(64))
    .bind(state)
    .bind(at)
    .execute(pool)
    .await?;
    Ok(())
}

fn field<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body.get(name).and_then(Value::as_str)
}

fn code(body: &Value) -> Option<&str> {
    body.pointer("/error/code").and_then(Value::as_str)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_route_needs_the_gateway_token_and_a_stamped_user() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let (base, _) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    let app = world(pool, base)?;
    let (status, body, _) = get(&app, false, true).await?;
    assert_eq!(
        (status, code(&body)),
        (StatusCode::UNAUTHORIZED, Some("service_token_invalid"))
    );
    let (status, body, _) = get(&app, true, false).await?;
    assert_eq!(
        (status, code(&body)),
        (StatusCode::UNAUTHORIZED, Some("unauthenticated"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn withdrawn_and_unknown_copies_are_404_and_a_building_one_is_reported() -> Result<(), Failure>
{
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let (base, _) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    let app = world(pool.clone(), base)?;
    assert_eq!(get(&app, true, true).await?.0, StatusCode::NOT_FOUND);
    copy(&pool, (V1, "withdrawn"), 0).await?;
    assert_eq!(get(&app, true, true).await?.0, StatusCode::NOT_FOUND);
    copy(&pool, (V2, "building"), 20).await?;
    let (status, body, _) = get(&app, true, true).await?;
    assert_eq!(
        (status, field(&body, "state"), field(&body, "version_id")),
        (StatusCode::OK, Some("building"), Some(V2))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_decides_and_an_unanswered_check_never_allows() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (V1, "ready"), 0).await?;
    identity_case(
        &pool,
        deny("no_scope"),
        (StatusCode::FORBIDDEN, "forbidden"),
    )
    .await?;
    let hidden = deny("book_not_published");
    identity_case(&pool, hidden, (StatusCode::NOT_FOUND, "not_found")).await?;
    let unavailable = (StatusCode::SERVICE_UNAVAILABLE, "peer_unavailable");
    let failing = (StatusCode::INTERNAL_SERVER_ERROR, json!({}));
    identity_case(&pool, failing, unavailable).await?;
    let nonsense = (StatusCode::OK, json!({"decision": "maybe"}));
    identity_case(&pool, nonsense, unavailable).await
}

fn deny(reason: &str) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({"decision": "deny", "reason": reason}),
    )
}

async fn identity_case(
    pool: &PgPool,
    answer: (StatusCode, Value),
    (status, expected): (StatusCode, &str),
) -> Result<(), Failure> {
    let (base, _) = stub_identity(answer).await?;
    let (got, body, retry) = get(&world(pool.clone(), base)?, true, true).await?;
    assert_eq!((got, code(&body)), (status, Some(expected)));
    assert_eq!(retry.is_some(), status == StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_ready_copy_reports_ready_with_its_version() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (V1, "ready"), 0).await?;
    copy(&pool, (V2, "building"), 50).await?;
    let (base, _) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    let (status, body, _) = get(&world(pool, base)?, true, true).await?;
    assert_eq!(
        (status, field(&body, "state"), field(&body, "version_id")),
        (StatusCode::OK, Some("ready"), Some(V1))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_is_asked_for_read_on_this_book_and_user() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    copy(&pool, (V1, "ready"), 0).await?;
    let (base, stub) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    assert_eq!(
        get(&world(pool, base)?, true, true).await?.0,
        StatusCode::OK
    );
    let asked = stub.asked.lock().map_or_else(|_| Vec::new(), |a| a.clone());
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked
            .first()
            .and_then(|a| a.get("scope").and_then(Value::as_str)),
        Some("read")
    );
    assert_eq!(
        asked
            .first()
            .and_then(|a| a.get("book_id").and_then(Value::as_str)),
        Some(BOOK)
    );
    assert_eq!(
        asked
            .first()
            .and_then(|a| a.get("user_id").and_then(Value::as_str)),
        Some(USER)
    );
    Ok(())
}
