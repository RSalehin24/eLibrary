//! Identity's `user.deleted` against a stub identity on a real socket and a real Postgres (D-138):
//! the deleted account's shelf, saved filters and Kindle requests go, nobody else's do. Ignored in
//! a plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use common::{BOOK, Failure, OTHER_BOOK, Parts, at, number, parts, publish, staged_build};
use platform_internal_http::Caller;
use platform_service_token::{KeyId, ServiceName, SigningKey, TokenIssuer};
use platform_time::Instant;
use sqlx::PgPool;
use svc_catalog::account_events::{ERASED_TABLES, Feed, KEPT_TABLES, PullError, pull_all};

const ALICE: &str = "00000000-0000-7000-8000-0000000000a1";
const BOB: &str = "00000000-0000-7000-8000-0000000000a2";

fn event(cursor: i64, kind: &str, payload: &str) -> String {
    format!(
        r#"{{"cursor":{cursor},"id":"00000000-0000-7000-8000-0000000003{cursor:02}","type":"{kind}","v":1,"subject_id":null,"request_id":null,"payload":{payload},"at":"2026-11-29T08:30:00.000Z"}}"#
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
        ServiceName::parse("catalog")?,
        KeyId(1),
        SigningKey::new(vec![9; 32])?,
    );
    let caller = Caller::new(issuer);
    let feed = Feed {
        pool,
        caller: &caller,
        identity_base: &base,
    };
    let now = Instant::from_unix_seconds(1_800_000_000).ok_or("bad instant")?;
    Ok(pull_all(feed, now).await)
}

async fn apply(pool: &PgPool, events: &[String], next: i64) -> Result<usize, Failure> {
    pull(pool, StatusCode::OK, page(events, next))
        .await?
        .map_err(|e| e.to_string().into())
}

/// A catalog with one published book and one row of each user-owned table for both users.
async fn world() -> Result<Parts, Failure> {
    let parts = parts().await?;
    let build = staged_build(&parts.app, BOOK, "b1").await?;
    let (status, made) = publish(&parts.app, BOOK, &build).await?;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        (at(&made, "/state"), number(&made, "/version_no")),
        (Some("published"), Some(1))
    );
    let pool = &parts.stores.pool;
    for user in [ALICE, BOB] {
        own_rows(pool, user).await?;
    }
    // why: Bob also keeps a second book, which a deleted Alice has nothing to do with.
    let mut other = staged_build(&parts.app, OTHER_BOOK, "b2").await?;
    if let Some(map) = other.as_object_mut() {
        map.insert("slug".to_owned(), "aparajito".into());
    }
    assert_eq!(
        publish(&parts.app, OTHER_BOOK, &other).await?.0,
        StatusCode::CREATED
    );
    sqlx::query(
        "insert into shelf_entries (user_id, book_id, added_at) values ($1::uuid, $2::uuid, now())",
    )
    .bind(BOB)
    .bind(OTHER_BOOK)
    .execute(pool)
    .await?;
    Ok(parts)
}

async fn own_rows(pool: &PgPool, user: &str) -> Result<(), Failure> {
    sqlx::query(
        "insert into shelf_entries (user_id, book_id, added_at) values ($1::uuid, $2::uuid, now())",
    )
    .bind(user)
    .bind(BOOK)
    .execute(pool)
    .await?;
    sqlx::query("insert into saved_filters (id, user_id, name, query, created_at) values (gen_random_uuid(), $1::uuid, 'mine', '{}', now())")
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query(
        "insert into kindle_requests (id, user_id, book_id, version_id, address_index, requested_at, status_at, idempotency_key)
         select gen_random_uuid(), $1::uuid, book_id, id, 0, now(), now(), 'k' from book_versions limit 1",
    )
    .bind(user)
    .execute(pool)
    .await?;
    Ok(())
}

async fn owned_by(pool: &PgPool, user: &str) -> Result<i64, Failure> {
    let mut total = 0;
    for table in ERASED_TABLES {
        let sql = format!("select count(*) from {table} where user_id = $1::uuid");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(user)
            .fetch_one(pool)
            .await?;
        total += count;
    }
    Ok(total)
}

async fn cursor(pool: &PgPool) -> Result<i64, Failure> {
    let found: Option<i64> =
        sqlx::query_scalar("select cursor from account_event_cursor where source = 'identity'")
            .fetch_optional(pool)
            .await?;
    Ok(found.unwrap_or(0))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_deleted_account_loses_its_rows_and_nobody_elses_and_a_replay_changes_nothing()
-> Result<(), Failure> {
    let parts = world().await?;
    let pool = &parts.stores.pool;
    assert_eq!(
        (owned_by(pool, ALICE).await?, owned_by(pool, BOB).await?),
        (3, 4)
    );
    assert_eq!(apply(pool, &[deleted(1, ALICE)], 1).await?, 1);
    assert_eq!(
        (owned_by(pool, ALICE).await?, owned_by(pool, BOB).await?),
        (0, 4)
    );
    assert_eq!(apply(pool, &[deleted(2, ALICE)], 2).await?, 0);
    assert_eq!(cursor(pool).await?, 2);
    Ok(std::fs::remove_dir_all(parts.dir)?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unusable_events_and_a_failing_identity_change_nothing() -> Result<(), Failure> {
    let parts = world().await?;
    let pool = &parts.stores.pool;
    let junk = [
        event(1, "user.deleted", r#"{"user_id":"nope"}"#),
        event(2, "user.deleted", "{}"),
        event(
            3,
            "user.disabled",
            &format!(r#"{{"user_id":"{ALICE}","grant_version":1}}"#),
        ),
    ];
    assert_eq!(apply(pool, &junk, 3).await?, 0);
    assert_eq!(owned_by(pool, ALICE).await?, 3);
    let down = pull(pool, StatusCode::BAD_GATEWAY, String::new()).await?;
    assert!(matches!(down, Err(PullError::Status(502))));
    let bad = pull(pool, StatusCode::OK, "nope".to_owned()).await?;
    assert!(matches!(bad, Err(PullError::Malformed)));
    assert_eq!(cursor(pool).await?, 3);
    Ok(std::fs::remove_dir_all(parts.dir)?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn every_table_with_a_user_id_is_erased_or_named_as_kept() -> Result<(), Failure> {
    let parts = parts().await?;
    let tables: Vec<String> = sqlx::query_scalar(
        "select table_name::text from information_schema.columns
          where table_schema = 'public' and column_name = 'user_id' order by 1",
    )
    .fetch_all(&parts.stores.pool)
    .await?;
    let unknown: Vec<&String> = tables
        .iter()
        .filter(|t| !ERASED_TABLES.contains(&t.as_str()) && !KEPT_TABLES.contains(&t.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "user tables the erase does not know: {unknown:?}"
    );
    Ok(std::fs::remove_dir_all(parts.dir)?)
}
