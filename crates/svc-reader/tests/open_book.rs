//! `POST /api/reader/books/{slug}/open` and `GET /api/reader/tickets/{id}/book` through the
//! router against a real Postgres and a stub identity on a real socket (INV-RDR-011): the ticket
//! flow, the audit rows, the open limit and the package response. Ignored in a plain
//! `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{
    Answered, Asker, BOOK, Failure, SIGNED_IN, Stub, USER, V1, copy, package_dir, send,
    stub_identity, world,
};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::hash::sha256_hex;

const OPEN: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/open");
const TICKET: &str = "00000000-0000-7000-8000-0000000000d1";
const BOOK_PATH: &str = "/api/reader/tickets/00000000-0000-7000-8000-0000000000d1/book";
const PACKAGE: &[u8] =
    "{\"chapters\":[{\"id\":\"x\",\"title\":\"\",\"html\":\"<p>আমি</p>\"}]}".as_bytes();

/// The world with a Ready copy whose package file is stored, an allowing stub identity.
struct Setup {
    app: Router,
    pool: PgPool,
    stub: Stub,
    dir: std::path::PathBuf,
}

async fn setup() -> Result<Setup, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let (packages, dir) = package_dir()?;
    let book = uuid::Uuid::parse_str(BOOK)?;
    let version = uuid::Uuid::parse_str(V1)?;
    let path = packages.write((book, version), PACKAGE)?;
    copy(
        &pool,
        (BOOK, V1, "ready"),
        (0, Some((&path, &sha256_hex(PACKAGE)))),
    )
    .await?;
    let (base, stub) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    stub.set("mint", (StatusCode::OK, minted()));
    stub.set("verify", (StatusCode::OK, json!({"user_id": USER})));
    Ok(Setup {
        app: world(pool.clone(), base, packages)?,
        pool,
        stub,
        dir,
    })
}

fn minted() -> Value {
    json!({"ticket": "secret-ticket", "ticket_id": TICKET, "expires_at": 1_800_000_900_i64})
}

fn text(body: &Value, pointer: &str) -> Option<String> {
    body.pointer(pointer)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn refusal(status: StatusCode, code: &str, reason: Option<&str>) -> (StatusCode, Value) {
    let details = reason.map(|text| json!({"reason": text}));
    let body =
        json!({"error": {"code": code, "message": "m", "request_id": "", "details": details}});
    (status, body)
}

fn with_ticket() -> Asker<'static> {
    Asker {
        extra: &[(
            "x-reader-ticket",
            "00000000-0000-7000-8000-0000000000d1.secret-ticket",
        )],
        ..SIGNED_IN
    }
}

async fn rows(pool: &PgPool) -> Result<Vec<(String, Option<String>)>, Failure> {
    Ok(
        sqlx::query_as("select outcome, reason from opens order by id")
            .fetch_all(pool)
            .await?,
    )
}

fn row(outcome: &str, reason: Option<&str>) -> (String, Option<String>) {
    (outcome.to_owned(), reason.map(str::to_owned))
}

fn assert_refused(answered: &Answered, (status, code): (StatusCode, &str)) {
    assert_eq!(
        (answered.status, answered.code().as_deref()),
        (status, Some(code))
    );
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn open_mints_a_ticket_for_the_ready_copy() -> Result<(), Failure> {
    let world = setup().await?;
    let answered = send(&world.app, OPEN, SIGNED_IN).await?;
    assert_eq!(answered.status, StatusCode::OK);
    let body = answered.json();
    assert_eq!(
        text(&body, "/ticket").as_deref(),
        Some("00000000-0000-7000-8000-0000000000d1.secret-ticket")
    );
    assert_eq!(text(&body, "/ticket_id").as_deref(), Some(TICKET));
    assert_eq!(
        text(&body, "/expires_at").as_deref(),
        Some("2027-01-15T08:15:00Z")
    );
    assert_eq!(text(&body, "/version_id").as_deref(), Some(V1));
    assert_eq!(text(&body, "/book/id").as_deref(), Some(BOOK));
    assert_eq!(
        text(&body, "/book/slug").as_deref(),
        Some("pather-panchali")
    );
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn open_audits_the_ticket_and_asks_identity_for_this_user() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    assert_eq!(rows(&world.pool).await?, [row("ticket_issued", None)]);
    let asked = world.stub.asked("mint");
    let first = asked.first().cloned().unwrap_or(Value::Null);
    assert_eq!(first.get("user_id").and_then(Value::as_str), Some(USER));
    assert_eq!(first.get("book_id").and_then(Value::as_str), Some(BOOK));
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn refused_mints_map_to_the_catalog_codes_and_are_audited() -> Result<(), Failure> {
    let world = setup().await?;
    let consumed = (StatusCode::FORBIDDEN, "read_once_consumed");
    mint_refused(&world, "read_once_consumed", consumed).await?;
    mint_refused(
        &world,
        "book_not_published",
        (StatusCode::NOT_FOUND, "not_found"),
    )
    .await?;
    mint_refused(&world, "no_scope", (StatusCode::FORBIDDEN, "forbidden")).await?;
    let denied = [
        row("denied", Some("read_once_consumed")),
        row("denied", Some("book_not_published")),
        row("denied", Some("no_scope")),
    ];
    assert_eq!(rows(&world.pool).await?, denied);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

async fn mint_refused(
    world: &Setup,
    reason: &str,
    expected: (StatusCode, &str),
) -> Result<(), Failure> {
    world.stub.set(
        "mint",
        refusal(StatusCode::FORBIDDEN, "forbidden", Some(reason)),
    );
    assert_refused(&send(&world.app, OPEN, SIGNED_IN).await?, expected);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_unanswered_mint_is_a_503_with_retry_after() -> Result<(), Failure> {
    let world = setup().await?;
    world
        .stub
        .set("mint", (StatusCode::SERVICE_UNAVAILABLE, json!({})));
    let down = send(&world.app, OPEN, SIGNED_IN).await?;
    assert_refused(&down, (StatusCode::SERVICE_UNAVAILABLE, "peer_unavailable"));
    assert!(down.retry_after().is_some());
    assert_eq!(rows(&world.pool).await?.len(), 0);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_copy_that_is_not_ready_is_unavailable_but_only_to_users_identity_allows()
-> Result<(), Failure> {
    let world = setup().await?;
    sqlx::query("update reading_copies set state = 'building', package_path = null, content_hash = null, title = null, language = null")
        .execute(&world.pool)
        .await?;
    let answered = send(&world.app, OPEN, SIGNED_IN).await?;
    assert_refused(
        &answered,
        (StatusCode::SERVICE_UNAVAILABLE, "copy_unavailable"),
    );
    assert!(answered.retry_after().is_some());
    assert_eq!(
        rows(&world.pool).await?,
        [row("copy_unavailable", Some("building"))]
    );
    world.stub.set(
        "check",
        (
            StatusCode::OK,
            json!({"decision": "deny", "reason": "no_scope"}),
        ),
    );
    assert_refused(
        &send(&world.app, OPEN, SIGNED_IN).await?,
        (StatusCode::FORBIDDEN, "forbidden"),
    );
    assert_eq!(rows(&world.pool).await?.len(), 1);
    assert_eq!(world.stub.asked("mint").len(), 0);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

/// Thirty opens in the last minute, as earlier requests would have left them.
async fn thirty_recent_opens(pool: &PgPool) -> Result<(), Failure> {
    sqlx::query(
        "insert into opens (at, user_id, book_id, version_id, ticket_id, outcome)
         select now() - interval '1 minute', $1, $2, $3, gen_random_uuid(), 'ticket_issued'
         from generate_series(1, 30)",
    )
    .bind(uuid::Uuid::parse_str(USER)?)
    .bind(uuid::Uuid::parse_str(BOOK)?)
    .bind(uuid::Uuid::parse_str(V1)?)
    .execute(pool)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_thirty_first_open_in_an_hour_is_rate_limited() -> Result<(), Failure> {
    let world = setup().await?;
    thirty_recent_opens(&world.pool).await?;
    let answered = send(&world.app, OPEN, SIGNED_IN).await?;
    assert_refused(&answered, (StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    let wait: u64 = answered
        .retry_after()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0);
    assert!((3530..=3545).contains(&wait), "{wait}");
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_book_is_served_whole_with_restrictive_headers() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    let answered = send(&world.app, ("GET", BOOK_PATH), with_ticket()).await?;
    assert_eq!(
        (answered.status, answered.bytes.as_slice()),
        (StatusCode::OK, PACKAGE)
    );
    let header = |name: &str| answered.headers.get(name).and_then(|v| v.to_str().ok());
    assert_eq!(header("cache-control"), Some("private, no-store"));
    assert_eq!(header("x-content-type-options"), Some("nosniff"));
    assert_eq!(header("content-type"), Some("application/json"));
    assert!(
        header("content-security-policy").is_some_and(|csp| csp.contains("default-src 'none'"))
    );
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_ticket_is_verified_with_redeem_and_the_redemption_audited() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    assert_eq!(
        send(&world.app, ("GET", BOOK_PATH), with_ticket())
            .await?
            .status,
        StatusCode::OK
    );
    let asked = world.stub.asked("verify");
    let first = asked.first().cloned().unwrap_or(Value::Null);
    assert_eq!(first.get("redeem").and_then(Value::as_bool), Some(true));
    assert_eq!(
        first.get("ticket").and_then(Value::as_str),
        Some("secret-ticket")
    );
    assert_eq!(first.get("book_id").and_then(Value::as_str), Some(BOOK));
    assert_eq!(
        rows(&world.pool).await?,
        [row("ticket_issued", None), row("redeemed", None)]
    );
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_tickets_never_reach_the_file() -> Result<(), Failure> {
    let world = setup().await?;
    let book = ("GET", BOOK_PATH);
    assert_refused(
        &send(&world.app, book, with_ticket()).await?,
        (StatusCode::FORBIDDEN, "ticket_invalid"),
    );
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    assert_refused(
        &send(&world.app, book, SIGNED_IN).await?,
        (StatusCode::FORBIDDEN, "ticket_invalid"),
    );
    let other = Asker {
        user: Some("00000000-0000-7000-8000-0000000000a2"),
        ..with_ticket()
    };
    assert_refused(
        &send(&world.app, book, other).await?,
        (StatusCode::FORBIDDEN, "ticket_invalid"),
    );
    assert_eq!(world.stub.asked("verify").len(), 0);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_refusals_of_the_ticket_are_returned_and_audited() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    let expired = refusal(StatusCode::GONE, "ticket_expired", None);
    ticket_refused(&world, expired, (StatusCode::GONE, "ticket_expired")).await?;
    let consumed = refusal(StatusCode::FORBIDDEN, "read_once_consumed", None);
    ticket_refused(
        &world,
        consumed,
        (StatusCode::FORBIDDEN, "read_once_consumed"),
    )
    .await?;
    let audit = [
        row("ticket_issued", None),
        row("expired", Some("ticket_expired")),
        row("denied", Some("read_once_consumed")),
    ];
    assert_eq!(rows(&world.pool).await?, audit);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

async fn ticket_refused(
    world: &Setup,
    answer: (StatusCode, Value),
    expected: (StatusCode, &str),
) -> Result<(), Failure> {
    world.stub.set("verify", answer);
    assert_refused(
        &send(&world.app, ("GET", BOOK_PATH), with_ticket()).await?,
        expected,
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_ticket_for_another_user_or_an_unanswered_verify_is_refused() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    let stranger = json!({"user_id": "00000000-0000-7000-8000-0000000000a2"});
    let invalid = (StatusCode::FORBIDDEN, "ticket_invalid");
    ticket_refused(&world, (StatusCode::OK, stranger), invalid).await?;
    let down = (StatusCode::INTERNAL_SERVER_ERROR, json!({}));
    ticket_refused(
        &world,
        down,
        (StatusCode::SERVICE_UNAVAILABLE, "peer_unavailable"),
    )
    .await?;
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_or_altered_package_is_unavailable_and_a_withdrawn_copy_is_not_served()
-> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    let book = ("GET", BOOK_PATH);
    let path: String = sqlx::query_scalar("select package_path from reading_copies")
        .fetch_one(&world.pool)
        .await?;
    std::fs::write(world.dir.join(&path), b"tampered")?;
    assert_refused(
        &send(&world.app, book, with_ticket()).await?,
        (StatusCode::SERVICE_UNAVAILABLE, "copy_unavailable"),
    );
    std::fs::remove_file(world.dir.join(&path))?;
    assert_refused(
        &send(&world.app, book, with_ticket()).await?,
        (StatusCode::SERVICE_UNAVAILABLE, "copy_unavailable"),
    );
    sqlx::query("update reading_copies set state = 'withdrawn', withdrawn_at = created_at")
        .execute(&world.pool)
        .await?;
    let verifies = world.stub.asked("verify").len();
    assert_refused(
        &send(&world.app, book, with_ticket()).await?,
        (StatusCode::SERVICE_UNAVAILABLE, "copy_unavailable"),
    );
    assert_eq!(world.stub.asked("verify").len(), verifies);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_audit_table_is_insert_only() -> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        send(&world.app, OPEN, SIGNED_IN).await?.status,
        StatusCode::OK
    );
    let update = sqlx::query("update opens set outcome = 'denied'")
        .execute(&world.pool)
        .await;
    let delete = sqlx::query("delete from opens").execute(&world.pool).await;
    assert!(update.is_err() && delete.is_err());
    assert_eq!(rows(&world.pool).await?.len(), 1);
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}

type Header = &'static [(&'static str, &'static str)];

async fn assert_invalid_ticket(world: &Setup, extra: Header) -> Result<(), Failure> {
    let asker = Asker { extra, ..SIGNED_IN };
    let answered = send(&world.app, ("GET", BOOK_PATH), asker).await?;
    assert_refused(&answered, (StatusCode::FORBIDDEN, "ticket_invalid"));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_header_that_is_not_id_dot_secret_or_names_another_ticket_is_invalid()
-> Result<(), Failure> {
    let world = setup().await?;
    send(&world.app, OPEN, SIGNED_IN).await?;
    assert_invalid_ticket(&world, &[("x-reader-ticket", "secret-ticket")]).await?;
    assert_invalid_ticket(
        &world,
        &[("x-reader-ticket", "00000000-0000-7000-8000-0000000000d1.")],
    )
    .await?;
    assert_invalid_ticket(&world, &[("x-reader-ticket", "x.y")]).await?;
    assert_invalid_ticket(
        &world,
        &[(
            "x-reader-ticket",
            "00000000-0000-7000-8000-0000000000d2.secret-ticket",
        )],
    )
    .await?;
    assert!(
        world.stub.asked("verify").is_empty(),
        "identity is never asked"
    );
    std::fs::remove_dir_all(world.dir)?;
    Ok(())
}
