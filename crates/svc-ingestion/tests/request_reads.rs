//! `GET /api/ingestion/requests` and `/{id}` through the router against a real Postgres and a
//! stub identity on a real socket: ignored in a plain `cargo test`; run by gate Q4.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use platform_internal_http::Caller;
use platform_service_token::{
    IssueRequest, KeyId, KeyOwner, KeyRing, ServiceName, SigningKey, TokenIssuer, Verifier,
};
use platform_testkit::TestDatabase;
use platform_time::{Clock, Instant, SystemClock};
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_ingestion::MIGRATIONS;
use svc_ingestion::identity_link::IdentityLink;
use svc_ingestion::requests::{NewRequest, Source, create};
use svc_ingestion::signed_in::{SignedIn, routes};
use tower::ServiceExt;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";

fn key() -> Result<SigningKey, Failure> {
    Ok(SigningKey::new(vec![7; 32])?)
}

async fn check(State(answer): State<(StatusCode, Value)>) -> axum::response::Response {
    (answer.0, axum::Json(answer.1)).into_response()
}

async fn stub_identity(answer: (StatusCode, Value)) -> Result<String, Failure> {
    let app = Router::new()
        .route("/internal/check", post(check))
        .with_state(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

fn world(pool: PgPool, base: String) -> Result<Router, Failure> {
    let owner = KeyOwner {
        service: ServiceName::parse("gateway")?,
        id: KeyId(1),
    };
    let ring = KeyRing::default().with(owner, key()?);
    let issuer = TokenIssuer::new(ServiceName::parse("ingestion")?, KeyId(1), key()?);
    Ok(routes(SignedIn {
        pool,
        verifier: Verifier::new(ServiceName::parse("ingestion")?, ring),
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
    }))
}

fn token() -> Result<String, Failure> {
    let issuer = TokenIssuer::new(ServiceName::parse("gateway")?, KeyId(1), key()?);
    let callee = ServiceName::parse("ingestion")?;
    let token = issuer
        .issue(IssueRequest {
            callee: &callee,
            now: SystemClock.now(),
            lifetime: Duration::from_secs(30),
        })
        .ok_or("no token")?;
    Ok(token.as_str().to_owned())
}

struct Answered {
    status: StatusCode,
    json: Value,
}

impl Answered {
    fn code(&self) -> Option<&str> {
        self.json.pointer("/error/code").and_then(Value::as_str)
    }
}

async fn get(app: &Router, path: &str, signed_in: bool) -> Result<Answered, Failure> {
    let mut request = Request::builder().method("GET").uri(path);
    if signed_in {
        request = request
            .header(AUTHORIZATION, format!("Service {}", token()?))
            .header("x-user-id", USER);
    }
    let response = app.clone().oneshot(request.body(Body::empty())?).await?;
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20).await?;
    Ok(Answered {
        status: parts.status,
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    })
}

fn allow() -> (StatusCode, Value) {
    (StatusCode::OK, json!({"decision": "allow"}))
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn make(pool: &PgPool, n: u128, url: &str) -> Result<(), Failure> {
    let at = Instant::from_unix_seconds(1_800_000_000 + i64::try_from(n)?).ok_or("time")?;
    let new = NewRequest {
        id: id(n),
        source: Source::Url,
        url_key: url.to_owned(),
        origin: "operator",
        requested_by: "user:1".to_owned(),
        intent: "create",
        book_id: id(n + 1000),
        parent_request_id: None,
        edition_label: None,
        target_book_id: None,
        scrape_job: (id(n + 2000), 3),
    };
    let mut conn = pool.acquire().await?;
    create(&mut conn, at, &new).await?;
    Ok(())
}

async fn app_with(pool: &PgPool, answer: (StatusCode, Value)) -> Result<Router, Failure> {
    world(pool.clone(), stub_identity(answer).await?)
}

fn ids(page: &Value) -> Vec<String> {
    let items = page.get("items").and_then(Value::as_array);
    let ids = items.into_iter().flatten();
    ids.filter_map(|i| i.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

async fn make_many(pool: &PgPool, count: u128) -> Result<(), Failure> {
    for n in 1..=count {
        make(pool, n, &format!("/books/b{n}/")).await?;
    }
    Ok(())
}

async fn page_ids(app: &Router, query: &str) -> Result<(Vec<String>, Option<String>), Failure> {
    let answered = get(app, &format!("/api/ingestion/requests?{query}"), true).await?;
    assert_eq!(answered.status, StatusCode::OK);
    let next = answered.json.get("next").and_then(Value::as_str);
    Ok((ids(&answered.json), next.map(str::to_owned)))
}

async fn refused(app: &Router, queries: &[&str]) -> Result<(), Failure> {
    for bad in queries {
        let answered = get(app, &format!("/api/ingestion/requests?{bad}"), true).await?;
        assert_eq!(
            (answered.status, answered.code()),
            (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
            "{bad}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_routes_need_the_gateway_token_and_the_operate_scope() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let app = app_with(&pool, allow()).await?;
    let anonymous = get(&app, "/api/ingestion/requests", false).await?;
    assert_eq!(
        (anonymous.status, anonymous.code()),
        (StatusCode::UNAUTHORIZED, Some("service_token_invalid"))
    );
    let denied = json!({"decision": "deny", "reason": "no_scope"});
    let app = app_with(&pool, (StatusCode::OK, denied)).await?;
    let refused = get(&app, "/api/ingestion/requests", true).await?;
    assert_eq!(
        (refused.status, refused.code()),
        (StatusCode::FORBIDDEN, Some("forbidden"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_down_is_503_never_an_allow() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "/books/a/").await?;
    let broken = (StatusCode::INTERNAL_SERVER_ERROR, Value::Null);
    let app = app_with(&pool, broken).await?;
    let answered = get(&app, "/api/ingestion/requests", true).await?;
    assert_eq!(
        (answered.status, answered.code()),
        (StatusCode::SERVICE_UNAVAILABLE, Some("peer_unavailable"))
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_list_is_newest_first_and_pages_by_keyset() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make_many(&pool, 5).await?;
    let app = app_with(&pool, allow()).await?;
    let (first, next) = page_ids(&app, "limit=2").await?;
    assert_eq!(first, vec![id(5).to_string(), id(4).to_string()]);
    let (second, next) = page_ids(&app, &format!("limit=2&after={}", next.ok_or("next")?)).await?;
    assert_eq!(second, vec![id(3).to_string(), id(2).to_string()]);
    let (third, next) = page_ids(&app, &format!("limit=2&after={}", next.ok_or("next")?)).await?;
    assert_eq!(third, vec![id(1).to_string()]);
    assert_eq!(next, None);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn filters_narrow_the_list_and_bad_ones_are_refused() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 1, "/books/Alpha/").await?;
    make(&pool, 2, "/books/beta/").await?;
    sqlx::query("update requests set status = 'cancelled' where id = $1")
        .bind(id(2))
        .execute(&pool)
        .await?;
    let app = app_with(&pool, allow()).await?;
    assert_eq!(
        page_ids(&app, "status=cancelled").await?.0,
        vec![id(2).to_string()]
    );
    assert_eq!(page_ids(&app, "q=ALPHA").await?.0, vec![id(1).to_string()]);
    let bad = [
        "status=nope",
        "outcome=nope",
        "limit=0",
        "limit=101",
        "after=x",
        "sort=id",
        "q=",
    ];
    refused(&app, &bad).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn one_request_is_shown_with_its_typed_fields_or_not_found() -> Result<(), Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    make(&pool, 7, "/books/seven/").await?;
    let app = app_with(&pool, allow()).await?;
    let found = get(&app, &format!("/api/ingestion/requests/{}", id(7)), true).await?;
    assert_eq!(found.status, StatusCode::OK);
    let body = &found.json;
    assert_eq!(body.get("status"), Some(&json!("queued")));
    assert_eq!(body.get("step"), Some(&json!("scrape")));
    assert_eq!(body.get("outcome"), Some(&Value::Null));
    assert_eq!(body.get("url_key"), Some(&json!("/books/seven/")));
    assert_eq!(body.get("state_version"), Some(&json!(0)));
    let created = body
        .get("created_at")
        .and_then(Value::as_str)
        .ok_or("created_at")?;
    assert!(created.ends_with('Z') && created.contains('T'), "{created}");
    assert!(body.get("created_micros").is_none());
    let missing = get(&app, &format!("/api/ingestion/requests/{}", id(8)), true).await?;
    assert_eq!(
        (missing.status, missing.code()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    Ok(())
}
