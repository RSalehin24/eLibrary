//! The Kindle send and the user's own requests end to end against a real Postgres and a stub
//! identity on a real socket (TST-CAT-029, INV-CAT-029): the gateway's token and stamped user,
//! identity's decision and address count, the request row with its audit row and event in one
//! transaction, the idempotency key, the per-user rate limit and the status notify reports back.
//! Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, RETRY_AFTER};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use common::{
    BOOK, Failure, OTHER_BOOK, Parts, at, number, parts, publish, send, staged_build, token_for,
};
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, TokenIssuer};
use platform_time::SystemClock;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_catalog::IdentityLink;
use svc_catalog::http::{self, SignedIn};
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";
const SLUG: &str = "pather-panchali";

/// What the stub identity answers and what it was asked.
#[derive(Clone)]
struct Stub {
    answer: Arc<Mutex<Answer>>,
    checks: Arc<Mutex<Vec<Value>>>,
}

#[derive(Clone)]
struct Answer {
    decision: Value,
    /// `None`: identity does not know the user.
    addresses: Option<usize>,
}

impl Stub {
    fn set(&self, decision: Value, addresses: Option<usize>) {
        let new = Answer {
            decision,
            addresses,
        };
        drop(self.answer.lock().map(|mut answer| *answer = new));
    }

    fn answer(&self) -> Option<Answer> {
        self.answer.lock().ok().map(|answer| answer.clone())
    }

    fn checks(&self) -> Vec<Value> {
        self.checks
            .lock()
            .map_or_else(|_| Vec::new(), |seen| seen.clone())
    }
}

fn signed(headers: &HeaderMap) -> bool {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("Service "))
}

async fn check(State(stub): State<Stub>, headers: HeaderMap, body: String) -> Response {
    let asked: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if let Ok(mut seen) = stub.checks.lock() {
        seen.push(asked);
    }
    match stub.answer() {
        Some(answer) if signed(&headers) => axum::Json(answer.decision).into_response(),
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn user(State(stub): State<Stub>) -> Response {
    let addresses = stub.answer().and_then(|answer| answer.addresses);
    addresses.map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        |count| {
            let list: Vec<String> = (0..count).map(|n| format!("r{n}@kindle.com")).collect();
            let body = json!({"status": "active", "language": "bn", "kindle_addresses": list});
            axum::Json(body).into_response()
        },
    )
}

async fn stub_identity() -> Result<(String, Stub), Failure> {
    let stub = Stub {
        answer: Arc::new(Mutex::new(Answer {
            decision: json!({"decision": "allow"}),
            addresses: Some(2),
        })),
        checks: Arc::new(Mutex::new(Vec::new())),
    };
    let app = Router::new()
        .route("/internal/check", post(check))
        .route("/internal/users/{id}", get(user))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((base, stub))
}

/// The catalog routes with the signed-in ones, the database and the blob directory.
struct World {
    app: Router,
    pool: PgPool,
    dir: std::path::PathBuf,
}

impl World {
    fn clean(self) -> Result<(), Failure> {
        Ok(std::fs::remove_dir_all(&self.dir)?)
    }
}

/// The world with identity at `base` and one published book.
async fn world_at(base: String) -> Result<World, Failure> {
    let Parts { app, stores, dir } = parts().await?;
    let issuer = TokenIssuer::new(ServiceName::parse("catalog")?, KeyId(1), common::key()?);
    let signed = SignedIn {
        pool: stores.pool.clone(),
        verifier: common::verifier()?,
        clock: Box::new(SystemClock),
        identity: IdentityLink {
            caller: Caller::new(issuer),
            base,
        },
    };
    let app = app.merge(http::signed_in_routes_with(signed));
    let build = staged_build(&app, BOOK, "build-1").await?;
    assert_eq!(publish(&app, BOOK, &build).await?.0, StatusCode::CREATED);
    Ok(World {
        app,
        pool: stores.pool,
        dir,
    })
}

/// A gateway-forwarded request: `who` is the stamped user (`None`: no stamp), `caller` the token's
/// service (`None`: no token).
struct Call<'a> {
    method: &'a str,
    path: String,
    caller: Option<&'a str>,
    who: Option<&'a str>,
    key: Option<&'a str>,
    body: Value,
}

impl<'a> Call<'a> {
    fn send(key: &'a str, index: i64) -> Self {
        Self {
            method: "POST",
            path: format!("/api/catalog/books/{SLUG}/kindle"),
            caller: Some("gateway"),
            who: Some(USER),
            key: Some(key),
            body: json!({"address_index": index}),
        }
    }

    fn list() -> Self {
        Self {
            method: "GET",
            path: format!("/api/catalog/books/{SLUG}/kindle-requests"),
            caller: Some("gateway"),
            who: Some(USER),
            key: None,
            body: Value::Null,
        }
    }
}

struct Answered {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

impl Answered {
    fn code(&self) -> Option<&str> {
        at(&self.body, "/error/code")
    }
}

async fn call(app: &Router, call: Call<'_>) -> Result<Answered, Failure> {
    let mut builder = Request::builder().method(call.method).uri(&call.path);
    if let Some(caller) = call.caller {
        builder = builder.header(AUTHORIZATION, format!("Service {}", token_for(caller)?));
    }
    let stamps = [("x-user-id", call.who), ("idempotency-key", call.key)];
    let builder = stamps
        .into_iter()
        .filter_map(|(name, value)| value.map(|value| (name, value)))
        .fold(builder, |builder, (name, value)| {
            builder.header(name, value)
        });
    let body = if call.body.is_null() {
        Body::empty()
    } else {
        Body::from(serde_json::to_vec(&call.body)?)
    };
    let response = app.clone().oneshot(builder.body(body)?).await?;
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok(Answered {
        status,
        headers,
        body,
    })
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

/// Rows written by sends: requests, their audit rows and their events.
async fn written(pool: &PgPool) -> Result<[i64; 3], Failure> {
    Ok([
        count(pool, "select count(*) from kindle_requests").await?,
        count(
            pool,
            "select count(*) from audit_log where action = 'kindle.request'",
        )
        .await?,
        count(
            pool,
            "select count(*) from events where type = 'kindle.requested'",
        )
        .await?,
    ])
}

/// The first send: `202` with the request id, never cached.
async fn first_send(app: &Router) -> Result<String, Failure> {
    let first = call(app, Call::send("key-1", 1)).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    let cache = first
        .headers
        .get(CACHE_CONTROL)
        .and_then(|v| v.to_str().ok());
    assert_eq!(cache, Some("private, no-store"));
    Ok(at(&first.body, "/request_id")
        .ok_or("no request id")?
        .to_owned())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_send_writes_row_audit_and_event_once_and_a_replay_answers_the_same_id()
-> Result<(), Failure> {
    let (base, stub) = stub_identity().await?;
    let World { app, pool, dir } = world_at(base).await?;
    let id = first_send(&app).await?;
    let again = call(&app, Call::send("key-1", 1)).await?;
    assert_eq!(
        (again.status, at(&again.body, "/request_id")),
        (StatusCode::ACCEPTED, Some(id.as_str()))
    );
    let other = call(&app, Call::send("key-1", 0)).await?;
    assert_eq!(other.code(), Some("idempotency_conflict"));
    assert_eq!(written(&pool).await?, [1, 1, 1]);
    assert_event(&pool, &id).await?;
    let asked = stub.checks();
    let expected = json!({"user_id": USER, "scope": "kindle", "book_id": BOOK,
                          "book_state": {"published": true, "deleted": false}});
    assert!(
        asked.iter().all(|seen| *seen == expected),
        "asked: {asked:?}"
    );
    assert_listed(&app, &id).await?;
    assert_other_book_lists_nothing(&app).await?;
    Ok(std::fs::remove_dir_all(&dir)?)
}

/// The list is per book: a second book shows none of the first book's requests.
async fn assert_other_book_lists_nothing(app: &Router) -> Result<(), Failure> {
    let mut build = staged_build(app, OTHER_BOOK, "build-2").await?;
    let fields = [("slug", json!("aparajito")), ("title", json!("অপরাজিত"))];
    if let Some(map) = build.as_object_mut() {
        map.extend(fields.map(|(name, value)| (name.to_owned(), value)));
    }
    assert_eq!(
        publish(app, OTHER_BOOK, &build).await?.0,
        StatusCode::CREATED
    );
    let list = Call {
        path: "/api/catalog/books/aparajito/kindle-requests".to_owned(),
        ..Call::list()
    };
    let listed = call(app, list).await?;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body.pointer("/items"), Some(&json!([])));
    Ok(())
}

async fn assert_event(pool: &PgPool, id: &str) -> Result<(), Failure> {
    let payload: String =
        sqlx::query_scalar("select payload::text from events where type = 'kindle.requested'")
            .fetch_one(pool)
            .await?;
    let payload: Value = serde_json::from_str(&payload)?;
    assert_eq!(at(&payload, "/request_id"), Some(id));
    assert_eq!(at(&payload, "/user_id"), Some(USER));
    assert_eq!(at(&payload, "/book_id"), Some(BOOK));
    assert_eq!(number(&payload, "/address_index"), Some(1));
    assert!(
        !payload.to_string().contains("kindle.com"),
        "no address in the event"
    );
    Ok(())
}

/// Listed `queued`, then `sent` once notify reports it.
async fn assert_listed(app: &Router, id: &str) -> Result<(), Failure> {
    let listed = call(app, Call::list()).await?;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(at(&listed.body, "/items/0/request_id"), Some(id));
    assert_eq!(at(&listed.body, "/items/0/status"), Some("queued"));
    let path = format!("/internal/kindle-requests/{id}/status");
    let report = serde_json::to_vec(&json!({"status": "sent"}))?;
    assert_eq!(
        send(app, Some("notify"), ("POST", &path, report)).await?.0,
        StatusCode::OK
    );
    let listed = call(app, Call::list()).await?;
    assert_eq!(at(&listed.body, "/items/0/status"), Some("sent"));
    Ok(())
}

/// What each call answered instead of its code; empty when all answered as expected.
async fn mismatches(app: &Router, cases: Vec<(Call<'_>, &str)>) -> Result<Vec<String>, Failure> {
    let mut wrong = Vec::new();
    for (case, code) in cases {
        wrong.extend(mismatch(app, case, code).await?);
    }
    Ok(wrong)
}

/// A plain send under each identity answer, with what it answered instead of its code.
async fn denied_mismatches(
    app: &Router,
    stub: &Stub,
    denials: Vec<(Value, Option<usize>, &str)>,
) -> Result<Vec<String>, Failure> {
    let mut wrong = Vec::new();
    for (decision, addresses, code) in denials {
        stub.set(decision, addresses);
        wrong.extend(mismatch(app, Call::send("k", 0), code).await?);
    }
    Ok(wrong)
}

fn unavailable(answered: &Answered) -> bool {
    answered.code() == Some("peer_unavailable") && answered.headers.contains_key(RETRY_AFTER)
}

async fn send_each(app: &Router, keys: &[String]) -> Result<Vec<StatusCode>, Failure> {
    let mut statuses = Vec::new();
    for key in keys {
        statuses.push(call(app, Call::send(key, 0)).await?.status);
    }
    Ok(statuses)
}

/// `None` when the call answers `code`, else what it answered instead.
async fn mismatch(app: &Router, case: Call<'_>, code: &str) -> Result<Option<String>, Failure> {
    let path = case.path.clone();
    let answered = call(app, case).await?;
    Ok((answered.code() != Some(code))
        .then(|| format!("{path}: {:?}, not {code}", answered.code())))
}

/// Requests refused before identity is asked about the book or the addresses.
fn request_refusals() -> Vec<(Call<'static>, &'static str)> {
    let unknown = "/api/catalog/books/unknown/kindle".to_owned();
    vec![
        (edited(|call| call.caller = None), "service_token_invalid"),
        (
            edited(|call| call.caller = Some("ingestion")),
            "service_token_invalid",
        ),
        (edited(|call| call.who = None), "unauthenticated"),
        (
            edited(|call| call.who = Some("not-a-uuid")),
            "unauthenticated",
        ),
        (edited(|call| call.key = None), "validation_failed"),
        (
            edited(|call| call.body = json!({"address_index": 5})),
            "validation_failed",
        ),
        (edited(|call| call.path = unknown), "not_found"),
        (Call::send("k", 2), "kindle_not_available"),
    ]
}

/// A plain send with one thing changed.
fn edited(change: impl FnOnce(&mut Call<'static>)) -> Call<'static> {
    let mut call = Call::send("k", 0);
    change(&mut call);
    call
}

/// Identity's answers (decision, address count) and the refusal each gives.
fn identity_refusals() -> Vec<(Value, Option<usize>, &'static str)> {
    vec![
        (
            json!({"decision": "deny", "reason": "no_scope"}),
            Some(2),
            "forbidden",
        ),
        (
            json!({"decision": "deny", "reason": "book_deleted"}),
            Some(2),
            "not_found",
        ),
        (json!({"decision": "maybe"}), Some(2), "peer_unavailable"),
        (json!({"decision": "allow"}), None, "forbidden"),
        (
            json!({"decision": "allow"}),
            Some(0),
            "kindle_not_available",
        ),
    ]
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn refused_requests_write_nothing() -> Result<(), Failure> {
    let (base, _stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let wrong = mismatches(&world.app, request_refusals()).await?;
    assert!(wrong.is_empty(), "wrong answers: {wrong:?}");
    assert_eq!(written(&world.pool).await?, [0, 0, 0]);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_refusals_write_nothing() -> Result<(), Failure> {
    let (base, stub) = stub_identity().await?;
    let world = world_at(base).await?;
    let wrong = denied_mismatches(&world.app, &stub, identity_refusals()).await?;
    assert!(wrong.is_empty(), "wrong answers: {wrong:?}");
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), Some(2));
    assert_eq!(
        call(&world.app, Call::list()).await?.code(),
        Some("forbidden")
    );
    assert_eq!(written(&world.pool).await?, [0, 0, 0]);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_down_is_503_with_retry_after_and_never_allows() -> Result<(), Failure> {
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", closed.local_addr()?);
    drop(closed);
    let World { app, pool, dir } = world_at(base).await?;
    let answers = [
        call(&app, Call::send("k", 0)).await?,
        call(&app, Call::list()).await?,
    ];
    assert!(answers.iter().all(unavailable));
    assert_eq!(written(&pool).await?, [0, 0, 0]);
    Ok(std::fs::remove_dir_all(&dir)?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_eleventh_send_in_an_hour_is_429_and_writes_nothing() -> Result<(), Failure> {
    let (base, _stub) = stub_identity().await?;
    let World { app, pool, dir } = world_at(base).await?;
    let keys: Vec<String> = (0..11).map(|n| format!("key-{n}")).collect();
    let (allowed, over) = keys.split_at(10);
    let statuses = send_each(&app, allowed).await?;
    assert!(
        statuses
            .iter()
            .all(|status| *status == StatusCode::ACCEPTED)
    );
    let refused = call(&app, Call::send(over.first().ok_or("no key")?, 0)).await?;
    assert_eq!(refused.code(), Some("rate_limited"));
    let wait: u64 = refused
        .headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .ok_or("no Retry-After")?;
    assert!((3500..=3600).contains(&wait), "wait {wait}");
    assert_eq!(written(&pool).await?, [10, 10, 10]);
    let replay = call(&app, Call::send(allowed.first().ok_or("no key")?, 0)).await?;
    assert_eq!(
        replay.status,
        StatusCode::ACCEPTED,
        "a replay is not a new request"
    );
    Ok(std::fs::remove_dir_all(&dir)?)
}
