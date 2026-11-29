//! Progress and bookmarks against a real Postgres: the store rules (stale revisions, duplicate
//! bookmarks, the quota), row-level security with a restricted role, and the session-only routes
//! (INV-RDR-012, 013, 016). Ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::http::StatusCode;
use common::{BOOK, Failure, SIGNED_IN, USER, V1, package_dir, send, stub_identity, world};
use platform_testkit::TestDatabase;
use platform_time::Instant;
use serde_json::json;
use sqlx::PgPool;
use svc_reader::MIGRATIONS;
use svc_reader::personal::{
    Anchor, BookmarkError, MAX_BOOKMARKS, NewBookmark, NewProgress, bookmarks, create_bookmark,
    delete_bookmark, progress, put_progress, scoped,
};
use uuid::Uuid;

const OTHER: &str = "00000000-0000-7000-8000-0000000000a2";
const SECTION: &str = "00000000-0000-7000-8000-0000000000e1";

fn id(text: &str) -> Result<Uuid, Failure> {
    Ok(Uuid::parse_str(text)?)
}

fn now() -> Result<Instant, Failure> {
    Instant::from_unix_seconds(1_800_000_000).ok_or_else(|| "bad instant".into())
}

fn position(revision: i64, offset: i32) -> Result<NewProgress, Failure> {
    Ok(NewProgress {
        section_id: id(SECTION)?,
        offset,
        percent: 12.5,
        locator: "loc".to_owned(),
        revision,
    })
}

async fn pool() -> Result<PgPool, Failure> {
    Ok(TestDatabase::create(&MIGRATIONS).await?.pool)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_stale_or_repeated_revision_never_overwrites_progress() -> Result<(), Failure> {
    let pool = pool().await?;
    let ids = (id(USER)?, id(BOOK)?, id(V1)?);
    let mut tx = scoped(&pool, ids.0).await?;
    let first = put_progress(&mut tx, ids, (&position(5, 100)?, now()?)).await?;
    assert_eq!((first.revision, first.offset), (5, 100));
    let stale = put_progress(&mut tx, ids, (&position(4, 900)?, now()?)).await?;
    assert_eq!((stale.revision, stale.offset), (5, 100));
    let same = put_progress(&mut tx, ids, (&position(5, 900)?, now()?)).await?;
    assert_eq!(same.offset, 100);
    let newer = put_progress(&mut tx, ids, (&position(6, 200)?, now()?)).await?;
    assert_eq!((newer.revision, newer.offset), (6, 200));
    assert_eq!(progress(&mut tx, (ids.0, ids.1)).await?, Some(newer));
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_database_bounds_percent_and_locator() -> Result<(), Failure> {
    let pool = pool().await?;
    let ids = (id(USER)?, id(BOOK)?, id(V1)?);
    let mut tx = scoped(&pool, ids.0).await?;
    let mut over = position(1, 0)?;
    over.percent = 100.5;
    assert!(put_progress(&mut tx, ids, (&over, now()?)).await.is_err());
    assert!(position(1, 0)?.valid());
    assert!(!over.valid());
    let mut long = position(1, 0)?;
    long.locator = "x".repeat(2049);
    assert!(!long.valid());
    Ok(())
}

fn anchor(offset: i32) -> Result<Anchor, Failure> {
    Ok(Anchor {
        section_id: id(SECTION)?,
        offset,
        quote: None,
    })
}

fn new_bookmark(anchor: &Anchor) -> Result<NewBookmark<'_>, Failure> {
    Ok(NewBookmark {
        id: Uuid::from_u128(0xb000 + u128::from(anchor.offset.unsigned_abs())),
        anchor,
        version: id(V1)?,
        label: Some("here"),
        now: now()?,
    })
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_same_place_twice_is_one_bookmark_and_delete_is_per_owner() -> Result<(), Failure> {
    let pool = pool().await?;
    let (user, book) = (id(USER)?, id(BOOK)?);
    let mut tx = scoped(&pool, user).await?;
    let place = anchor(40)?;
    let (first, created) = create_bookmark(&mut tx, (user, book), &new_bookmark(&place)?).await?;
    let (again, repeated) = create_bookmark(&mut tx, (user, book), &new_bookmark(&place)?).await?;
    assert_eq!((created, repeated, first.id), (true, false, again.id));
    assert_eq!(bookmarks(&mut tx, (user, book)).await?.len(), 1);
    assert!(!delete_bookmark(&mut tx, (id(OTHER)?, first.id)).await?);
    assert!(delete_bookmark(&mut tx, (user, first.id)).await?);
    assert!(!delete_bookmark(&mut tx, (user, first.id)).await?);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_bookmark_quota_refuses_new_places_but_returns_existing_ones() -> Result<(), Failure> {
    let pool = pool().await?;
    let (user, book) = (id(USER)?, id(BOOK)?);
    sqlx::query(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, created_at)
         select gen_random_uuid(), $1, $2,
                jsonb_build_object('section_id', $3::text, 'offset', n), $4, 'placed', now()
         from generate_series(1, $5) n",
    )
    .bind(user)
    .bind(book)
    .bind(SECTION)
    .bind(id(V1)?)
    .bind(i32::try_from(MAX_BOOKMARKS)?)
    .execute(&pool)
    .await?;
    let mut tx = scoped(&pool, user).await?;
    let fresh = anchor(5000)?;
    let refused = create_bookmark(&mut tx, (user, book), &new_bookmark(&fresh)?).await;
    assert!(matches!(refused, Err(BookmarkError::LimitExceeded)));
    let known = anchor(7)?;
    let (_, created) = create_bookmark(&mut tx, (user, book), &new_bookmark(&known)?).await?;
    assert!(!created);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn row_level_security_hides_other_accounts_even_without_a_user_filter() -> Result<(), Failure>
{
    let pool = pool().await?;
    seed_progress(&pool, USER).await?;
    seed_progress(&pool, OTHER).await?;
    sqlx::query(
        "do $$ begin create role rls_probe; exception when duplicate_object then null; end $$",
    )
    .execute(&pool)
    .await?;
    sqlx::query("grant select, insert, update, delete on progress, bookmarks to rls_probe")
        .execute(&pool)
        .await?;
    assert_eq!(visible(&pool, Some(USER)).await?, 1);
    assert_eq!(visible(&pool, Some(OTHER)).await?, 1);
    assert_eq!(visible(&pool, None).await?, 0);
    assert!(foreign_insert(&pool).await.is_err());
    Ok(())
}

async fn seed_progress(pool: &PgPool, who: &str) -> Result<(), Failure> {
    sqlx::query(
        "insert into progress (user_id, book_id, version_id, section_id, \"offset\", percent, locator, revision, updated_at)
         values ($1, $2, $3, $4, 1, 1, 'l', 1, now())",
    )
    .bind(id(who)?)
    .bind(id(BOOK)?)
    .bind(id(V1)?)
    .bind(id(SECTION)?)
    .execute(pool)
    .await?;
    Ok(())
}

/// Rows of `progress` the restricted role sees when the request is scoped to `user`.
async fn visible(pool: &PgPool, user: Option<&str>) -> Result<i64, Failure> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local role rls_probe")
        .execute(&mut *tx)
        .await?;
    if let Some(user) = user {
        sqlx::query("select set_config('app.user_id', $1, true)")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    Ok(sqlx::query_scalar("select count(*) from progress")
        .fetch_one(&mut *tx)
        .await?)
}

/// An insert for another account, made as the restricted role scoped to `USER`.
async fn foreign_insert(pool: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local role rls_probe")
        .execute(&mut *tx)
        .await?;
    sqlx::query("select set_config('app.user_id', $1, true)")
        .bind(USER)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "insert into progress (user_id, book_id, version_id, section_id, \"offset\", percent, locator, revision, updated_at)
         values ($1, gen_random_uuid(), $2, $3, 1, 1, 'l', 1, now())",
    )
    .bind(Uuid::parse_str(OTHER).unwrap_or_default())
    .bind(Uuid::parse_str(V1).unwrap_or_default())
    .bind(Uuid::parse_str(SECTION).unwrap_or_default())
    .execute(&mut *tx)
    .await
    .map(drop)
}

fn offsets_of(body: &serde_json::Value) -> Vec<i64> {
    let items = body["items"].as_array().cloned().unwrap_or_default();
    items
        .iter()
        .filter_map(|item| item["offset"].as_i64())
        .collect()
}

async fn app(pool: &PgPool) -> Result<(axum::Router, common::Stub), Failure> {
    let (base, stub) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    Ok((world(pool.clone(), base, package_dir()?.0)?, stub))
}

/// A Ready copy of book `n` and a position in it, `n` minutes in the future.
async fn seed_recent(pool: &PgPool, n: i32) -> Result<(), Failure> {
    let book = Uuid::from_u128(u128::try_from(n)?);
    let text = book.to_string();
    common::copy(pool, (&text, &text, "ready"), (0, Some(("p.json", "h")))).await?;
    sqlx::query(
        "insert into progress (user_id, book_id, version_id, section_id, \"offset\", percent, locator, revision, updated_at)
         values ($1, $2, $2, $3, $4, 10, 'l', 1, now() + ($4 || ' minutes')::interval)",
    )
    .bind(id(USER)?)
    .bind(book)
    .bind(id(SECTION)?)
    .bind(n)
    .execute(pool)
    .await?;
    Ok(())
}

async fn list(app: &axum::Router, query: &str) -> Result<common::Answered, Failure> {
    let path = format!("/api/reader/me/progress{query}");
    send(app, ("GET", &path), SIGNED_IN).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_continue_reading_list_pages_newest_first() -> Result<(), Failure> {
    let pool = pool().await?;
    seed_recent(&pool, 1).await?;
    seed_recent(&pool, 2).await?;
    seed_recent(&pool, 3).await?;
    let (app, _) = app(&pool).await?;
    let first = list(&app, "?limit=2").await?;
    let body = first.json();
    assert_eq!(
        (first.status, offsets_of(&body)),
        (StatusCode::OK, vec![3, 2])
    );
    let next = body
        .get("next")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let second = list(&app, &format!("?limit=2&after={next}")).await?.json();
    assert_eq!(offsets_of(&second), vec![1]);
    assert!(second.get("next").is_some_and(serde_json::Value::is_null));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_list_is_private_and_needs_no_identity_decision() -> Result<(), Failure> {
    let pool = pool().await?;
    let (app, stub) = app(&pool).await?;
    let answered = list(&app, "").await?;
    let cache = answered
        .headers
        .get("cache-control")
        .and_then(|value| value.to_str().ok());
    assert_eq!(
        (answered.status, cache),
        (StatusCode::OK, Some("private, no-store"))
    );
    assert_eq!(stub.asked("check").len(), 0);
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_paging_is_a_validation_failure() -> Result<(), Failure> {
    let pool = pool().await?;
    let (app, _) = app(&pool).await?;
    let bad = send(&app, ("GET", "/api/reader/me/progress?limit=0"), SIGNED_IN).await?;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad.code().as_deref(), Some("validation_failed"));
    assert_eq!(bad.retry_after(), None);
    Ok(())
}

async fn seed_bookmark(pool: &PgPool, mark: Uuid, owner: &str) -> Result<(), Failure> {
    sqlx::query(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, created_at)
         values ($1, $2, $3, jsonb_build_object('section_id', $4::text, 'offset', 1), $5, 'placed', now())",
    )
    .bind(mark)
    .bind(id(owner)?)
    .bind(id(BOOK)?)
    .bind(SECTION)
    .bind(id(V1)?)
    .execute(pool)
    .await?;
    Ok(())
}

async fn delete_as(
    app: &axum::Router,
    mark: Uuid,
    who: common::Asker<'_>,
) -> Result<StatusCode, Failure> {
    let path = format!("/api/reader/bookmarks/{mark}");
    Ok(send(app, ("DELETE", &path), who).await?.status)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn deleting_a_bookmark_needs_only_the_session_and_only_the_owner() -> Result<(), Failure> {
    let pool = pool().await?;
    let mark = Uuid::from_u128(0xdead);
    seed_bookmark(&pool, mark, OTHER).await?;
    let (app, stub) = app(&pool).await?;
    assert_eq!(
        delete_as(&app, mark, SIGNED_IN).await?,
        StatusCode::NOT_FOUND
    );
    let owner = common::Asker {
        user: Some(OTHER),
        ..SIGNED_IN
    };
    assert_eq!(delete_as(&app, mark, owner).await?, StatusCode::NO_CONTENT);
    assert_eq!(delete_as(&app, mark, owner).await?, StatusCode::NOT_FOUND);
    assert_eq!(stub.asked("check").len(), 0);
    Ok(())
}

const PREFERENCES: (&str, &str) = ("GET", "/api/reader/me/preferences");

const GOOD: &str =
    r#"{"theme":"sepia","font_family":"serif","size":20,"line_height":1.5,"margins":"wide"}"#;

fn text_at<'a>(body: &'a serde_json::Value, pointer: &str) -> Option<&'a str> {
    body.pointer(pointer).and_then(serde_json::Value::as_str)
}

fn number_at(body: &serde_json::Value, pointer: &str) -> Option<i64> {
    body.pointer(pointer).and_then(serde_json::Value::as_i64)
}

fn length_at(body: &serde_json::Value, pointer: &str) -> Option<usize> {
    body.pointer(pointer)
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
}

async fn save_preferences(app: &axum::Router, body: &str) -> Result<common::Answered, Failure> {
    let who = common::Asker { body, ..SIGNED_IN };
    send(app, ("PUT", "/api/reader/me/preferences"), who).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn preferences_default_then_replace_with_a_rising_revision() -> Result<(), Failure> {
    let pool = pool().await?;
    let (app, _) = app(&pool).await?;
    let defaults = send(&app, PREFERENCES, SIGNED_IN).await?.json();
    assert_eq!(number_at(&defaults, "/revision"), Some(0));
    assert_eq!(
        number_at(&save_preferences(&app, GOOD).await?.json(), "/revision"),
        Some(1)
    );
    assert_eq!(
        number_at(&save_preferences(&app, GOOD).await?.json(), "/revision"),
        Some(2)
    );
    let stored = send(&app, PREFERENCES, SIGNED_IN).await?.json();
    assert_eq!(text_at(&stored, "/theme"), Some("sepia"));
    assert_eq!(
        stored
            .pointer("/line_height")
            .and_then(serde_json::Value::as_f64),
        Some(1.5)
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_preferences_name_the_field_and_save_nothing() -> Result<(), Failure> {
    let pool = pool().await?;
    let (app, _) = app(&pool).await?;
    let answered = save_preferences(&app, &GOOD.replace("sepia", "neon")).await?;
    assert_eq!(answered.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answered.json().pointer("/error/details/fields"),
        Some(&json!(["theme"]))
    );
    let extra = GOOD.replace("\"size\"", "\"zoom\":1,\"size\"");
    assert_eq!(
        save_preferences(&app, &extra).await?.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        save_preferences(&app, "not json").await?.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let stored = send(&app, PREFERENCES, SIGNED_IN).await?.json();
    assert_eq!(number_at(&stored, "/revision"), Some(0));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_export_holds_all_and_only_the_owners_data() -> Result<(), Failure> {
    let pool = pool().await?;
    seed_progress(&pool, USER).await?;
    seed_progress(&pool, OTHER).await?;
    seed_bookmark(&pool, Uuid::from_u128(1), USER).await?;
    seed_bookmark(&pool, Uuid::from_u128(2), OTHER).await?;
    let (app, _) = app(&pool).await?;
    save_preferences(&app, GOOD).await?;
    let export = send(&app, ("GET", "/api/reader/me/export"), SIGNED_IN)
        .await?
        .json();
    assert_eq!(length_at(&export, "/progress"), Some(1));
    assert_eq!(length_at(&export, "/bookmarks"), Some(1));
    let mark = Uuid::from_u128(1).to_string();
    assert_eq!(text_at(&export, "/bookmarks/0/id"), Some(mark.as_str()));
    assert_eq!(text_at(&export, "/preferences/theme"), Some("sepia"));
    Ok(())
}

async fn copies_as(
    app: &axum::Router,
    from: &str,
    query: &str,
) -> Result<common::Answered, Failure> {
    let who = common::Asker {
        from,
        user: None,
        ..SIGNED_IN
    };
    send(app, ("GET", &format!("/internal/copies{query}")), who).await
}

async fn seed_copy(pool: &PgPool, n: u128, state: &str) -> Result<(), Failure> {
    let text = Uuid::from_u128(n).to_string();
    common::copy(pool, (&text, &text, state), (0, Some(("p.json", "h")))).await
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn catalog_lists_every_copy_in_key_order() -> Result<(), Failure> {
    let pool = pool().await?;
    seed_copy(&pool, 1, "ready").await?;
    seed_copy(&pool, 2, "building").await?;
    seed_copy(&pool, 3, "withdrawn").await?;
    let (app, _) = app(&pool).await?;
    let first = copies_as(&app, "catalog", "?limit=2").await?;
    let body = first.json();
    assert_eq!(first.status, StatusCode::OK);
    assert_eq!(text_at(&body, "/items/0/state"), Some("ready"));
    assert_eq!(text_at(&body, "/items/1/state"), Some("building"));
    let next = text_at(&body, "/next").unwrap_or_default();
    let rest = copies_as(&app, "catalog", &format!("?limit=2&after={next}"))
        .await?
        .json();
    assert_eq!(text_at(&rest, "/items/0/state"), Some("withdrawn"));
    assert_eq!(length_at(&rest, "/items"), Some(1));
    assert!(rest.get("next").is_some_and(serde_json::Value::is_null));
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn only_catalog_may_list_copies() -> Result<(), Failure> {
    let pool = pool().await?;
    let (app, _) = app(&pool).await?;
    assert_eq!(
        copies_as(&app, "gateway", "").await?.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        copies_as(&app, "notify", "").await?.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(copies_as(&app, "catalog", "").await?.status, StatusCode::OK);
    assert_eq!(
        copies_as(&app, "catalog", "?limit=501").await?.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    Ok(())
}
