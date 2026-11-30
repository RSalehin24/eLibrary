//! Identity's events against a stub identity on a real socket and a real Postgres (D-138): the
//! account flag, the erasure of a deleted account's reading data and the tombstone. Ignored in a
//! plain `cargo test`; run by `cargo xtask check` (gate Q4).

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
use svc_reader::events::PullError;
use svc_reader::identity_events::{IdentityHub, PERSONAL_TABLES, pull_all};
use svc_reader::personal::scoped;
use uuid::Uuid;

type Failure = Box<dyn std::error::Error>;

const ALICE: &str = "00000000-0000-7000-8000-0000000000a1";
const BOB: &str = "00000000-0000-7000-8000-0000000000a2";
const BOOK: &str = "00000000-0000-7000-8000-0000000000b1";

fn event(cursor: i64, kind: &str, payload: &str) -> String {
    format!(
        r#"{{"cursor":{cursor},"id":"00000000-0000-7000-8000-0000000003{cursor:02}","type":"{kind}","v":1,"subject_id":null,"request_id":null,"payload":{payload},"at":"2026-11-29T08:30:00.000Z"}}"#
    )
}

fn disabled(cursor: i64, user: &str, version: i64) -> String {
    event(
        cursor,
        "user.disabled",
        &format!(r#"{{"user_id":"{user}","grant_version":{version}}}"#),
    )
}

fn granted(cursor: i64, user: &str, version: i64) -> String {
    event(
        cursor,
        "grant.changed",
        &format!(r#"{{"user_id":"{user}","grant_version":{version}}}"#),
    )
}

fn deleted(cursor: i64, user: &str) -> String {
    event(
        cursor,
        "user.deleted",
        &format!(r#"{{"user_id":"{user}"}}"#),
    )
}

fn page(events: &[String], next: i64) -> String {
    format!(r#"{{"events":[{}],"next":{next}}}"#, events.join(","))
}

async fn stub(status: StatusCode, body: String) -> Result<String, Failure> {
    let app = Router::new().route(
        "/internal/events",
        get(move || {
            std::future::ready(
                (status, [("content-type", "application/json")], body.clone()).into_response(),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

async fn pull(
    pool: &PgPool,
    status: StatusCode,
    body: String,
) -> Result<Result<usize, PullError>, Failure> {
    let base = stub(status, body).await?;
    let issuer = TokenIssuer::new(
        ServiceName::parse("reader")?,
        KeyId(1),
        SigningKey::new(vec![9; 32])?,
    );
    let caller = Caller::new(issuer);
    let hub = IdentityHub {
        pool,
        caller: &caller,
        identity_base: &base,
    };
    let now = Instant::from_unix_seconds(1_800_000_000).ok_or("bad instant")?;
    Ok(pull_all(hub, now).await)
}

async fn apply(pool: &PgPool, events: &[String], next: i64) -> Result<usize, Failure> {
    pull(pool, StatusCode::OK, page(events, next))
        .await?
        .map_err(|e| e.to_string().into())
}

/// A database with the restricted role the personal tables' row-level security binds (the test
/// role is a superuser, which no policy binds).
async fn pool() -> Result<PgPool, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    sqlx::query(
        "do $$ begin create role rls_probe; exception when duplicate_object or unique_violation then null; end $$",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "grant select, insert, update, delete on progress, bookmarks, preferences, highlights to rls_probe",
    )
    .execute(&pool)
    .await?;
    Ok(pool)
}

/// A request transaction for `user` as the restricted role.
async fn as_user(
    pool: &PgPool,
    user: &str,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Failure> {
    let mut tx = scoped(pool, Uuid::parse_str(user)?).await?;
    sqlx::query("set local role rls_probe")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn flag(pool: &PgPool, user: &str) -> Result<Option<(bool, i64, bool)>, Failure> {
    Ok(sqlx::query_as(
        "select active, grant_version, deleted_at is not null from reader_users where user_id = $1::uuid",
    )
    .bind(user)
    .fetch_optional(pool)
    .await?)
}

/// One row in every personal table for `user`.
async fn keep_reading_data(pool: &PgPool, user: &str) -> Result<(), Failure> {
    let mut tx = as_user(pool, user).await?;
    let id = Uuid::parse_str(user)?;
    sqlx::query(
        r#"insert into progress (user_id, book_id, version_id, section_id, "offset", percent, locator, revision, updated_at)
           values ($1, $2::uuid, $2::uuid, $2::uuid, 0, 10, 'l', 1, now())"#,
    )
    .bind(id)
    .bind(BOOK)
    .execute(&mut *tx)
    .await?;
    keep_marks(&mut tx, id).await?;
    sqlx::query(
        "insert into preferences (user_id, theme, font_family, size, line_height, margins, revision, updated_at)
         values ($1, 'dark', 'serif', 16, 1.5, 'normal', 1, now())",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    Ok(tx.commit().await?)
}

/// A bookmark and a highlight of `user`.
async fn keep_marks(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    id: Uuid,
) -> Result<(), Failure> {
    sqlx::query(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, created_at)
         values (gen_random_uuid(), $1, $2::uuid, jsonb_build_object('section_id', $2::text, 'offset', 0), $2::uuid, 'placed', now())",
    )
    .bind(id)
    .bind(BOOK)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "insert into highlights (id, user_id, book_id, anchor, anchored_version, anchor_state, color, kind, revision, created_at, updated_at)
         values (gen_random_uuid(), $1, $2::uuid, jsonb_build_object('section_id', $2::text, 'offset', 0, 'quote', jsonb_build_object('exact', 'x')), $2::uuid, 'placed', 'blue', 'highlight', 1, now(), now())",
    )
    .bind(id)
    .bind(BOOK)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn rows_of(pool: &PgPool, user: &str) -> Result<i64, Failure> {
    let mut tx = as_user(pool, user).await?;
    let mut total = 0;
    for table in PERSONAL_TABLES {
        let sql = format!("select count(*) from {table}");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&mut *tx)
            .await?;
        total += count;
    }
    Ok(total)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_flag_follows_disable_and_a_later_grant_and_ignores_stale_events() -> Result<(), Failure>
{
    let pool = pool().await?;
    assert_eq!(apply(&pool, &[disabled(1, ALICE, 5)], 1).await?, 1);
    assert_eq!(flag(&pool, ALICE).await?, Some((false, 5, false)));
    assert_eq!(
        apply(&pool, &[granted(2, ALICE, 4)], 2).await?,
        0,
        "an older grant version is stale"
    );
    assert_eq!(apply(&pool, &[granted(3, ALICE, 6)], 3).await?, 1);
    assert_eq!(flag(&pool, ALICE).await?, Some((true, 6, false)));
    let cursor: i64 =
        sqlx::query_scalar("select cursor from event_cursors where source = 'identity'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(cursor, 3);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_deleted_account_loses_its_reading_data_and_nobody_elses() -> Result<(), Failure> {
    let pool = pool().await?;
    keep_reading_data(&pool, ALICE).await?;
    keep_reading_data(&pool, BOB).await?;
    assert_eq!(rows_of(&pool, ALICE).await?, 4);
    assert_eq!(apply(&pool, &[deleted(1, ALICE)], 1).await?, 1);
    assert_eq!(rows_of(&pool, ALICE).await?, 0);
    assert_eq!(rows_of(&pool, BOB).await?, 4);
    assert_eq!(flag(&pool, ALICE).await?, Some((false, 0, true)));
    assert_eq!(flag(&pool, BOB).await?, None);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_tombstone_stays_a_replay_changes_nothing_and_no_row_can_be_written()
-> Result<(), Failure> {
    let pool = pool().await?;
    apply(&pool, &[deleted(1, ALICE)], 1).await?;
    assert_eq!(apply(&pool, &[deleted(2, ALICE)], 2).await?, 0);
    assert_eq!(
        apply(&pool, &[disabled(3, ALICE, 9), granted(4, ALICE, 10)], 4).await?,
        0
    );
    assert_eq!(flag(&pool, ALICE).await?, Some((false, 0, true)));
    assert!(
        keep_reading_data(&pool, ALICE).await.is_err(),
        "a write for a deleted account is refused"
    );
    assert_eq!(rows_of(&pool, ALICE).await?, 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn every_table_with_a_user_id_is_erased_or_named_as_kept() -> Result<(), Failure> {
    let pool = pool().await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "select table_name::text from information_schema.columns
          where table_schema = 'public' and column_name = 'user_id' order by 1",
    )
    .fetch_all(&pool)
    .await?;
    let kept = ["opens", "reader_users"];
    let unknown: Vec<&String> = tables
        .iter()
        .filter(|t| !PERSONAL_TABLES.contains(&t.as_str()) && !kept.contains(&t.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "personal tables the erase does not know: {unknown:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unusable_events_and_a_failing_identity_change_nothing() -> Result<(), Failure> {
    let pool = pool().await?;
    let junk = [
        event(
            1,
            "user.disabled",
            r#"{"user_id":"not-a-uuid","grant_version":1}"#,
        ),
        event(2, "user.disabled", &format!(r#"{{"user_id":"{ALICE}"}}"#)),
        event(3, "session.revoked", &format!(r#"{{"user_id":"{ALICE}"}}"#)),
    ];
    assert_eq!(apply(&pool, &junk, 3).await?, 0);
    assert_eq!(flag(&pool, ALICE).await?, None);
    let down = pull(&pool, StatusCode::BAD_GATEWAY, String::new()).await?;
    assert!(matches!(down, Err(PullError::Status(502))));
    let bad = pull(&pool, StatusCode::OK, "nope".to_owned()).await?;
    assert!(matches!(bad, Err(PullError::Malformed)));
    let cursor: i64 =
        sqlx::query_scalar("select cursor from event_cursors where source = 'identity'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(cursor, 3);
    Ok(())
}
