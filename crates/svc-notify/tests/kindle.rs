//! Kindle deliveries against a real Postgres and one stub standing in for catalog and identity:
//! the event pull, every preflight refusal, the retry classes, and the status report back to
//! catalog. Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_notify::MIGRATIONS;
use svc_notify::kindle_peers::Peers;
use svc_notify::kindle_report::{self, report_due};
use svc_notify::kindle_send::{Deps, send_due};
use svc_notify::puller::{Hub, Source, pull_all};
use svc_notify::transport::{SendError, SinkTransport};

type Failure = Box<dyn std::error::Error>;

const BASE: i64 = 1_800_000_000;
const REQUEST: &str = "00000000-0000-7000-8000-0000000000a1";
const USER: &str = "00000000-0000-7000-8000-0000000000b1";
const BOOK: &str = "00000000-0000-7000-8000-0000000000c1";
const VERSION: &str = "00000000-0000-7000-8000-0000000000d1";
const EVENT: &str = "00000000-0000-7000-8000-0000000000e1";
const ADDRESS: &str = "reader@kindle.com";

/// What the stub answers, changed by each test.
struct Stub {
    deny: Mutex<Option<String>>,
    addresses: Mutex<Vec<String>>,
    epub: Mutex<Option<Vec<u8>>>,
    identity_status: AtomicU16,
    report_status: AtomicU16,
    reports: Mutex<Vec<Value>>,
}

type Shared = Arc<Stub>;

fn lock<T: Clone>(slot: &Mutex<T>) -> T {
    slot.lock()
        .map_or_else(|poisoned| poisoned.into_inner().clone(), |g| g.clone())
}

fn put<T>(slot: &Mutex<T>, value: T) {
    match slot.lock() {
        Ok(mut guard) => *guard = value,
        Err(poisoned) => *poisoned.into_inner() = value,
    }
}

fn json_ok(body: &Value) -> Response {
    (StatusCode::OK, axum::Json(body.clone())).into_response()
}

async fn book() -> Response {
    json_ok(
        &json!({"id": BOOK, "slug": "a-book", "title": "T", "state": "published",
                    "current_version_id": VERSION, "deleted": false}),
    )
}

async fn check(State(stub): State<Shared>) -> Response {
    if stub.identity_status.load(Ordering::SeqCst) != 200 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    match lock(&stub.deny) {
        Some(reason) => json_ok(&json!({"decision": "deny", "reason": reason})),
        None => json_ok(&json!({"decision": "allow"})),
    }
}

async fn user(State(stub): State<Shared>) -> Response {
    json_ok(
        &json!({"status": "active", "language": "bn", "kindle_addresses": lock(&stub.addresses)}),
    )
}

async fn epub(State(stub): State<Shared>) -> Response {
    match lock(&stub.epub) {
        Some(bytes) => (StatusCode::OK, bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn status(State(stub): State<Shared>, body: String) -> Response {
    let code = stub.report_status.load(Ordering::SeqCst);
    let parsed = serde_json::from_str::<Value>(&body).ok();
    if let (200, Some(value)) = (code, parsed) {
        let mut reports = lock(&stub.reports);
        reports.push(value);
        put(&stub.reports, reports);
    }
    StatusCode::from_u16(code)
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        .into_response()
}

async fn events() -> Response {
    let payload = json!({"request_id": REQUEST, "user_id": USER, "book_id": BOOK,
                         "version_id": VERSION, "address_index": 0});
    json_ok(
        &json!({"events": [{"cursor": 1, "id": EVENT, "type": "kindle.requested", "v": 1,
        "subject_id": USER, "request_id": null, "payload": payload, "at": "2026-11-29T08:30:00.000Z"}],
        "next": 1}),
    )
}

struct World {
    pool: PgPool,
    caller: Caller,
    base: String,
    stub: Shared,
    sink: SinkTransport,
}

fn new_stub() -> Shared {
    Arc::new(Stub {
        deny: Mutex::new(None),
        addresses: Mutex::new(vec![ADDRESS.to_owned()]),
        epub: Mutex::new(Some(b"PK\x03\x04 pretend epub".to_vec())),
        identity_status: AtomicU16::new(200),
        report_status: AtomicU16::new(200),
        reports: Mutex::new(Vec::new()),
    })
}

async fn serve(stub: &Shared) -> Result<String, Failure> {
    let app = Router::new()
        .route("/internal/books/{id}", get(book))
        .route("/internal/books/{id}/versions/{version}/epub", get(epub))
        .route("/internal/check", post(check))
        .route("/internal/users/{id}", get(user))
        .route("/internal/kindle-requests/{id}/status", post(status))
        .route("/internal/events", get(events))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

async fn world() -> Result<World, Failure> {
    let stub = new_stub();
    let base = serve(&stub).await?;
    let key = SigningKey::new(vec![9; 32])?;
    let issuer = TokenIssuer::new(ServiceName::parse("notify")?, KeyId(1), key);
    Ok(World {
        pool: TestDatabase::create(&MIGRATIONS).await?.pool,
        caller: Caller::new(issuer),
        base,
        stub,
        sink: SinkTransport::default(),
    })
}

fn at(offset: i64) -> Result<Instant, Failure> {
    Instant::from_unix_seconds(BASE + offset).ok_or_else(|| "bad instant".into())
}

fn peers(world: &World) -> Peers<'_> {
    Peers {
        caller: &world.caller,
        identity: &world.base,
        catalog: &world.base,
    }
}

async fn pull(world: &World) -> Result<usize, Failure> {
    let hub = Hub {
        pool: &world.pool,
        caller: &world.caller,
    };
    let source = Source {
        name: "catalog",
        base: &world.base,
    };
    Ok(pull_all(hub, source, at(0)?).await?)
}

async fn send(world: &World, approved: bool, offset: i64) -> Result<usize, Failure> {
    let deps = Deps {
        pool: &world.pool,
        peers: peers(world),
        transport: &world.sink,
        sender_approved: approved,
    };
    Ok(send_due(&deps, at(offset)?).await?)
}

async fn report(world: &World, offset: i64) -> Result<usize, Failure> {
    let deps = kindle_report::Deps {
        pool: &world.pool,
        peers: peers(world),
    };
    Ok(report_due(deps, at(offset)?).await?)
}

/// `(state, reason, error_class, attempts)` of the one delivery.
async fn row(pool: &PgPool) -> Result<(String, Option<String>, Option<String>, i32), Failure> {
    let found =
        sqlx::query_as("select state, reason, error_class, attempts from kindle_deliveries")
            .fetch_one(pool)
            .await?;
    Ok(found)
}

async fn expect(
    world: &World,
    state: &str,
    (reason, class): (Option<&str>, Option<&str>),
) -> Result<(), Failure> {
    let want = (
        state.to_owned(),
        reason.map(str::to_owned),
        class.map(str::to_owned),
    );
    let got = row(&world.pool).await?;
    assert_eq!((got.0, got.1, got.2), want);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_request_is_pulled_once_sent_with_the_epub_and_reported_sent() -> Result<(), Failure> {
    let world = world().await?;
    assert_eq!(pull(&world).await?, 1);
    assert_eq!(send(&world, true, 0).await?, 1);
    let mails = world.sink.sent_kindle();
    assert_eq!(mails.len(), 1);
    let mail = mails.first().ok_or("no mail")?;
    assert_eq!(
        (mail.to.as_str(), mail.filename.as_str()),
        (ADDRESS, "a-book.epub")
    );
    assert_eq!(mail.epub, b"PK\x03\x04 pretend epub");
    expect(&world, "sent", (None, None)).await?;
    assert_eq!(report(&world, 0).await?, 1);
    assert_eq!(
        lock(&world.stub.reports),
        vec![json!({"status": "sent", "error_class": null, "reason": null})]
    );
    assert_eq!(report(&world, 1).await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_same_event_twice_makes_one_delivery_and_the_log_holds_only_a_masked_address()
-> Result<(), Failure> {
    let world = world().await?;
    pull(&world).await?;
    sqlx::query("update cursors set cursor = 0")
        .execute(&world.pool)
        .await?;
    assert_eq!(pull(&world).await?, 0);
    send(&world, true, 0).await?;
    let count: i64 = sqlx::query_scalar("select count(*) from kindle_deliveries")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(count, 1);
    let masked: Option<String> = sqlx::query_scalar("select masked_address from delivery_log")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(masked.as_deref(), Some("r***@kindle.com"));
    Ok(())
}

async fn refused(case: &str, reason: Option<&str>) -> Result<(), Failure> {
    let world = world().await?;
    arrange(&world, case);
    pull(&world).await?;
    send(&world, case != "unapproved", 0).await?;
    expect(&world, "rejected", (reason, Some("permanent"))).await?;
    assert_eq!(world.sink.sent_kindle().len(), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn each_preflight_refusal_is_rejected_with_its_reason_and_nothing_is_sent()
-> Result<(), Failure> {
    refused("unapproved", Some("sender_not_approved")).await?;
    refused("no_address", Some("no_address")).await?;
    refused("not_epub", Some("unsupported_format")).await?;
    refused("denied", None).await
}

fn arrange(world: &World, case: &str) {
    match case {
        "no_address" => put(&world.stub.addresses, Vec::new()),
        "not_epub" => put(&world.stub.epub, Some(b"%PDF-1.7".to_vec())),
        "denied" => put(&world.stub.deny, Some("no_scope".to_owned())),
        _ => {}
    }
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_file_and_a_book_denial_are_unsupported_format() -> Result<(), Failure> {
    let world = world().await?;
    put(&world.stub.epub, None);
    pull(&world).await?;
    send(&world, true, 0).await?;
    expect(
        &world,
        "rejected",
        (Some("unsupported_format"), Some("permanent")),
    )
    .await?;
    let other = self::world().await?;
    put(&other.stub.deny, Some("book_deleted".to_owned()));
    pull(&other).await?;
    send(&other, true, 0).await?;
    expect(
        &other,
        "rejected",
        (Some("unsupported_format"), Some("permanent")),
    )
    .await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_rejection_is_reported_failed_with_class_and_reason() -> Result<(), Failure> {
    let world = world().await?;
    pull(&world).await?;
    send(&world, false, 0).await?;
    assert_eq!(report(&world, 0).await?, 1);
    let expected =
        json!({"status": "failed", "error_class": "permanent", "reason": "sender_not_approved"});
    assert_eq!(lock(&world.stub.reports), vec![expected]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_relay_failure_follows_its_class() -> Result<(), Failure> {
    let world = world().await?;
    pull(&world).await?;
    world.sink.fail_with(Some(SendError::Retryable));
    send(&world, true, 0).await?;
    expect(&world, "queued", (Some("smtp_failed"), Some("retryable"))).await?;
    assert_eq!(
        send(&world, true, 30).await?,
        0,
        "not due before the backoff has passed"
    );
    world.sink.fail_with(Some(SendError::Permanent));
    assert_eq!(send(&world, true, 61).await?, 1);
    expect(&world, "failed", (Some("smtp_failed"), Some("permanent"))).await?;
    let statuses: Vec<String> =
        sqlx::query_scalar("select status from delivery_log order by attempt")
            .fetch_all(&world.pool)
            .await?;
    assert_eq!(statuses, ["retry", "failed"]);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_identity_outage_retries_and_never_allows() -> Result<(), Failure> {
    let world = world().await?;
    world.stub.identity_status.store(503, Ordering::SeqCst);
    pull(&world).await?;
    send(&world, true, 0).await?;
    expect(&world, "queued", (None, Some("retryable"))).await?;
    assert_eq!(world.sink.sent_kindle().len(), 0);
    world.stub.identity_status.store(200, Ordering::SeqCst);
    assert_eq!(send(&world, true, 61).await?, 1);
    expect(&world, "sent", (None, None)).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_unacknowledged_report_is_sent_again_after_a_minute() -> Result<(), Failure> {
    let world = world().await?;
    world.stub.report_status.store(503, Ordering::SeqCst);
    pull(&world).await?;
    send(&world, true, 0).await?;
    assert_eq!(report(&world, 0).await?, 0);
    world.stub.report_status.store(200, Ordering::SeqCst);
    assert_eq!(report(&world, 30).await?, 0, "not due yet");
    assert_eq!(report(&world, 61).await?, 1);
    assert_eq!(lock(&world.stub.reports).len(), 1);
    Ok(())
}
