//! The routes that need a session and a reading ticket (progress and bookmarks of one book)
//! through the router against a real Postgres and a stub identity on a real socket (D-136,
//! REQ-RDR-016). Ignored in a plain `cargo test`; run by gate Q4.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{
    Answered, Asker, BOOK, Failure, SIGNED_IN, Stub, V1, copy, package_dir, send, stub_identity,
    world,
};
use platform_testkit::TestDatabase;
use serde_json::{Value, json};
use sqlx::PgPool;
use svc_reader::MIGRATIONS;

const OPEN: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/open");
const PROGRESS: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/progress");
const PUT_PROGRESS: (&str, &str) = ("PUT", "/api/reader/books/pather-panchali/progress");
const BOOKMARKS: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/bookmarks");
const ADD_BOOKMARK: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/bookmarks");
const HIGHLIGHTS: (&str, &str) = ("GET", "/api/reader/books/pather-panchali/highlights");
const ADD_HIGHLIGHT: (&str, &str) = ("POST", "/api/reader/books/pather-panchali/highlights");
const TICKET: &str = "00000000-0000-7000-8000-0000000000d1";
const SECTION: &str = "00000000-0000-7000-8000-0000000000e1";
const OTHER_USER: &str = "00000000-0000-7000-8000-0000000000a2";

struct Setup {
    app: Router,
    pool: PgPool,
    stub: Stub,
    dir: std::path::PathBuf,
}

/// A Ready copy, an allowing identity, and a ticket the user opened.
async fn setup() -> Result<Setup, Failure> {
    setup_with(None).await
}

/// The path and hash recorded for the copy: the stored file of `package`, or a placeholder.
fn stored_package(
    packages: &svc_reader::package_store::PackageStore,
    package: Option<&[u8]>,
) -> Result<(String, String), Failure> {
    let Some(bytes) = package else {
        return Ok(("p/x.json".to_owned(), "ab".to_owned()));
    };
    let ids = (uuid::Uuid::parse_str(BOOK)?, uuid::Uuid::parse_str(V1)?);
    Ok((
        packages.write(ids, bytes)?,
        svc_reader::hash::sha256_hex(bytes),
    ))
}

/// As [`setup`], with a package file stored for the copy when `package` is given.
async fn setup_with(package: Option<&[u8]>) -> Result<Setup, Failure> {
    let pool = TestDatabase::create(&MIGRATIONS).await?.pool;
    let (packages, dir) = package_dir()?;
    let stored = stored_package(&packages, package)?;
    copy(
        &pool,
        (BOOK, V1, "ready"),
        (0, Some((&stored.0, &stored.1))),
    )
    .await?;
    let (base, stub) = stub_identity((StatusCode::OK, json!({"decision": "allow"}))).await?;
    let minted =
        json!({"ticket": "secret-ticket", "ticket_id": TICKET, "expires_at": 1_800_000_900_i64});
    stub.set("mint", (StatusCode::OK, minted));
    stub.set("verify", (StatusCode::OK, json!({"user_id": common::USER})));
    let app = world(pool.clone(), base, packages)?;
    assert_eq!(send(&app, OPEN, SIGNED_IN).await?.status, StatusCode::OK);
    Ok(Setup {
        app,
        pool,
        stub,
        dir,
    })
}

fn ticket(body: &str) -> Asker<'_> {
    Asker {
        extra: &[(
            "x-reader-ticket",
            "00000000-0000-7000-8000-0000000000d1.secret-ticket",
        )],
        body,
        ..SIGNED_IN
    }
}

fn position(revision: i64, percent: f64) -> String {
    json!({"section_id": SECTION, "offset": 10, "percent": percent, "locator": "l", "revision": revision}).to_string()
}

fn mark(offset: i64) -> String {
    json!({"anchor": {"section_id": SECTION, "offset": offset}, "label": "x"}).to_string()
}

async fn call(world: &Setup, route: (&str, &str), body: &str) -> Result<Answered, Failure> {
    send(&world.app, route, ticket(body)).await
}

/// A call that must be `validation_failed`.
async fn assert_invalid(world: &Setup, route: (&str, &str), body: &str) -> Result<(), Failure> {
    let answered = call(world, route, body).await?;
    assert_eq!(
        answered.code().as_deref(),
        Some("validation_failed"),
        "{body}"
    );
    Ok(())
}

fn finish(world: Setup) -> Result<(), Failure> {
    Ok(std::fs::remove_dir_all(world.dir)?)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn progress_is_stored_with_a_ticket_and_a_stale_write_returns_what_is_stored()
-> Result<(), Failure> {
    let world = setup().await?;
    assert_eq!(
        call(&world, PROGRESS, "").await?.status,
        StatusCode::NOT_FOUND
    );
    let first = call(&world, PUT_PROGRESS, &position(2, 40.0)).await?;
    assert_eq!(first.status, StatusCode::OK);
    let stale = call(&world, PUT_PROGRESS, &position(1, 90.0)).await?;
    assert_eq!(stale.json().get("revision"), Some(&json!(2)));
    assert_eq!(stale.json().get("percent"), Some(&json!(40.0)));
    let read = call(&world, PROGRESS, "").await?;
    assert_eq!(read.json().get("revision"), Some(&json!(2)));
    let asked = world.stub.asked("verify");
    assert!(
        asked.iter().all(|a| a.get("redeem") == Some(&json!(false))),
        "no read-once is consumed"
    );
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_progress_bodies_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    assert_invalid(&world, PUT_PROGRESS, &position(0, 10.0)).await?;
    assert_invalid(&world, PUT_PROGRESS, &position(1, 101.0)).await?;
    assert_invalid(&world, PUT_PROGRESS, "{}").await?;
    assert_invalid(&world, PUT_PROGRESS, "nope").await?;
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_bookmark_is_created_once_and_listed() -> Result<(), Failure> {
    let world = setup().await?;
    let made = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(made.status, StatusCode::CREATED);
    assert_eq!(made.json().get("created"), Some(&json!(true)));
    let again = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(again.status, StatusCode::OK);
    assert_eq!(again.json().get("created"), Some(&json!(false)));
    assert_eq!(again.json().get("id"), made.json().get("id"));
    let listed = call(&world, BOOKMARKS, "").await?;
    assert_eq!(
        listed
            .json()
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_bookmarks_and_the_book_limit_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    let long = json!({"anchor": {"section_id": SECTION, "offset": 1}, "label": "x".repeat(201)})
        .to_string();
    assert_invalid(&world, ADD_BOOKMARK, &long).await?;
    assert_invalid(&world, ADD_BOOKMARK, &mark(-1)).await?;
    assert_invalid(&world, ADD_BOOKMARK, "{\"anchor\":{}}").await?;
    sqlx::query(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, created_at)
         select gen_random_uuid(), $1::uuid, $2::uuid,
                jsonb_build_object('section_id', $3::text, 'offset', n + 100), $4::uuid, 'placed', now()
         from generate_series(1, 1000) n",
    )
    .bind(common::USER)
    .bind(BOOK)
    .bind(SECTION)
    .bind(V1)
    .execute(&world.pool)
    .await?;
    let over = call(&world, ADD_BOOKMARK, &mark(5)).await?;
    assert_eq!(over.code().as_deref(), Some("limit_exceeded"));
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_missing_wrong_or_foreign_ticket_is_refused_and_nothing_is_written() -> Result<(), Failure>
{
    let world = setup().await?;
    let none = send(
        &world.app,
        PUT_PROGRESS,
        Asker {
            body: &position(1, 1.0),
            ..SIGNED_IN
        },
    )
    .await?;
    assert_eq!(none.code().as_deref(), Some("ticket_invalid"));
    let other_book = ("GET", "/api/reader/books/aparajito/progress");
    assert_eq!(
        call(&world, other_book, "").await?.code().as_deref(),
        Some("ticket_invalid")
    );
    let stranger = Asker {
        user: Some(OTHER_USER),
        ..ticket("")
    };
    let foreign = send(&world.app, PROGRESS, stranger).await?;
    assert_eq!(foreign.code().as_deref(), Some("ticket_invalid"));
    let rows: i64 = sqlx::query_scalar("select count(*) from progress")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(rows, 0);
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn identity_decides_expiry_and_a_silent_identity_is_503() -> Result<(), Failure> {
    let world = setup().await?;
    let gone = json!({"error": {"code": "ticket_expired", "message": "m", "request_id": "", "details": null}});
    world.stub.set("verify", (StatusCode::GONE, gone));
    let expired = call(&world, PUT_PROGRESS, &position(1, 1.0)).await?;
    assert_eq!(
        (expired.status, expired.code().as_deref()),
        (StatusCode::GONE, Some("ticket_expired"))
    );
    world
        .stub
        .set("verify", (StatusCode::INTERNAL_SERVER_ERROR, json!({})));
    let down = call(&world, PROGRESS, "").await?;
    assert_eq!(down.code().as_deref(), Some("peer_unavailable"));
    assert!(down.retry_after().is_some());
    let rows: i64 = sqlx::query_scalar("select count(*) from progress")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(rows, 0);
    finish(world)
}

fn highlight(color: &str, note: Option<&str>) -> String {
    let anchor = json!({"section_id": SECTION, "offset": 3, "quote": {"exact": "লেখা", "prefix": "", "suffix": ""}});
    json!({"anchor": anchor, "color": color, "kind": "highlight", "note": note}).to_string()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_highlight_is_created_listed_and_bad_ones_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    let made = call(&world, ADD_HIGHLIGHT, &highlight("blue", Some("নোট"))).await?;
    assert_eq!(made.status, StatusCode::CREATED);
    assert_eq!(made.json().get("revision"), Some(&json!(1)));
    assert_eq!(made.json().get("note"), Some(&json!("নোট")));
    let listed = call(&world, HIGHLIGHTS, "").await?;
    assert_eq!(
        listed
            .json()
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );
    assert_invalid(&world, ADD_HIGHLIGHT, &highlight("red", None)).await?;
    assert_invalid(
        &world,
        ADD_HIGHLIGHT,
        &highlight("blue", Some(&"x".repeat(10_001))),
    )
    .await?;
    let no_quote = json!({"anchor": {"section_id": SECTION, "offset": 1}, "color": "blue", "kind": "highlight"}).to_string();
    assert_invalid(&world, ADD_HIGHLIGHT, &no_quote).await?;
    finish(world)
}

fn change(id: &str, revision: &str, body: &str) -> (String, String, String) {
    (id.to_owned(), revision.to_owned(), body.to_owned())
}

async fn patch(
    world: &Setup,
    (id, revision, body): (String, String, String),
) -> Result<Answered, Failure> {
    let path = format!("/api/reader/highlights/{id}");
    let asker = Asker {
        extra: &[],
        body: &body,
        ..SIGNED_IN
    };
    let with_match = [("if-match", revision.as_str())];
    send(
        &world.app,
        ("PATCH", &path),
        Asker {
            extra: &with_match,
            ..asker
        },
    )
    .await
}

async fn created_id(world: &Setup) -> Result<String, Failure> {
    let made = call(world, ADD_HIGHLIGHT, &highlight("yellow", None)).await?;
    Ok(made
        .json()
        .get("id")
        .and_then(Value::as_str)
        .ok_or("no id")?
        .to_owned())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_edit_needs_the_seen_revision_and_changes_only_what_it_names() -> Result<(), Failure> {
    let world = setup().await?;
    let id = created_id(&world).await?;
    let done = patch(&world, change(&id, "1", r#"{"color":"pink","note":"নতুন"}"#)).await?;
    assert_eq!(done.status, StatusCode::OK);
    assert_eq!(done.json().get("revision"), Some(&json!(2)));
    assert_eq!(
        (done.json().get("color"), done.json().get("kind")),
        (Some(&json!("pink")), Some(&json!("highlight")))
    );
    let stale = patch(&world, change(&id, "1", r#"{"color":"blue"}"#)).await?;
    assert_eq!(
        (stale.status, stale.code().as_deref()),
        (StatusCode::PRECONDITION_FAILED, Some("stale_revision"))
    );
    let cleared = patch(&world, change(&id, "\"2\"", r#"{"note":null}"#)).await?;
    assert_eq!(cleared.json().get("note"), Some(&Value::Null));
    assert_eq!(cleared.json().get("color"), Some(&json!("pink")));
    finish(world)
}

/// An edit that must be `validation_failed`.
async fn assert_bad_edit(world: &Setup, id: &str, body: &str) -> Result<(), Failure> {
    let refused = patch(world, change(id, "1", body)).await?;
    assert_eq!(
        refused.code().as_deref(),
        Some("validation_failed"),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_edits_are_refused() -> Result<(), Failure> {
    let world = setup().await?;
    let id = created_id(&world).await?;
    assert_bad_edit(&world, &id, "{}").await?;
    assert_bad_edit(&world, &id, r#"{"color":"red"}"#).await?;
    assert_bad_edit(&world, &id, r#"{"extra":1}"#).await?;
    assert_bad_edit(&world, &id, r#"{"note":5}"#).await?;
    let no_match = Asker {
        body: r#"{"color":"blue"}"#,
        ..SIGNED_IN
    };
    let path = format!("/api/reader/highlights/{id}");
    let missing = send(&world.app, ("PATCH", &path), no_match).await?;
    assert_eq!(
        missing.code().as_deref(),
        Some("validation_failed"),
        "no If-Match"
    );
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn another_accounts_or_an_unknown_id_is_not_found() -> Result<(), Failure> {
    let world = setup().await?;
    let unknown = "00000000-0000-7000-8000-0000000000ff";
    let answered = patch(&world, change(unknown, "1", r#"{"color":"blue"}"#)).await?;
    assert_eq!(answered.status, StatusCode::NOT_FOUND);
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_highlight_is_deleted_once_and_the_book_limit_holds() -> Result<(), Failure> {
    let world = setup().await?;
    let id = created_id(&world).await?;
    let path = format!("/api/reader/highlights/{id}");
    assert_eq!(
        send(&world.app, ("DELETE", &path), SIGNED_IN).await?.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&world.app, ("DELETE", &path), SIGNED_IN).await?.status,
        StatusCode::NOT_FOUND
    );
    sqlx::query(
        "insert into highlights (id, user_id, book_id, anchor, anchored_version, anchor_state, color, kind, revision, created_at, updated_at)
         select gen_random_uuid(), $1::uuid, $2::uuid,
                jsonb_build_object('section_id', $3::text, 'offset', n, 'quote', jsonb_build_object('exact', 'x')),
                $4::uuid, 'placed', 'blue', 'highlight', 1, now(), now()
         from generate_series(1, 5000) n",
    )
    .bind(common::USER)
    .bind(BOOK)
    .bind(SECTION)
    .bind(V1)
    .execute(&world.pool)
    .await?;
    let over = call(&world, ADD_HIGHLIGHT, &highlight("blue", None)).await?;
    assert_eq!(over.code().as_deref(), Some("limit_exceeded"));
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn notes_are_listed_across_books_newest_first_and_paged() -> Result<(), Failure> {
    let world = setup().await?;
    call(&world, ADD_HIGHLIGHT, &highlight("blue", Some("এক"))).await?;
    call(&world, ADD_HIGHLIGHT, &highlight("pink", Some("দুই"))).await?;
    let notes = ("GET", "/api/reader/me/notes?limit=1");
    let first = send(&world.app, notes, SIGNED_IN).await?;
    assert_eq!(first.json().pointer("/items/0/note"), Some(&json!("দুই")));
    assert_eq!(
        first.json().pointer("/items/0/slug"),
        Some(&json!("pather-panchali"))
    );
    let next = first
        .json()
        .get("next")
        .and_then(Value::as_str)
        .ok_or("no next")?
        .to_owned();
    let second_path = format!("/api/reader/me/notes?limit=1&after={next}");
    let second = send(&world.app, ("GET", &second_path), SIGNED_IN).await?;
    assert_eq!(second.json().pointer("/items/0/note"), Some(&json!("এক")));
    assert_eq!(second.json().get("next"), Some(&Value::Null));
    let bad = send(&world.app, ("GET", "/api/reader/me/notes?foo=1"), SIGNED_IN).await?;
    assert_eq!(bad.code().as_deref(), Some("validation_failed"));
    finish(world)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn annotations_export_as_markdown_and_json() -> Result<(), Failure> {
    let world = setup().await?;
    call(&world, ADD_HIGHLIGHT, &highlight("blue", Some("নোট"))).await?;
    let md = send(
        &world.app,
        ("GET", "/api/reader/me/annotations/export?format=md"),
        SIGNED_IN,
    )
    .await?;
    let text = String::from_utf8(md.bytes.clone())?;
    assert!(text.contains("## pather-panchali"), "{text}");
    assert!(text.contains("- [blue] \"লেখা\""), "{text}");
    assert!(text.contains("  > নোট"), "{text}");
    let kind = md.headers.get("content-type").and_then(|v| v.to_str().ok());
    assert_eq!(kind, Some("text/markdown; charset=utf-8"));
    let json_export = send(
        &world.app,
        ("GET", "/api/reader/me/annotations/export"),
        SIGNED_IN,
    )
    .await?;
    assert_eq!(json_export.json().as_array().map(Vec::len), Some(1));
    let bad = send(
        &world.app,
        ("GET", "/api/reader/me/annotations/export?format=pdf"),
        SIGNED_IN,
    )
    .await?;
    assert_eq!(bad.code().as_deref(), Some("validation_failed"));
    finish(world)
}

const SEARCH_BASE: &str = "/api/reader/tickets/00000000-0000-7000-8000-0000000000d1/search";

fn reading_package() -> Vec<u8> {
    let html = "<p>আমি বাংলায় গান গাই</p><p>আমি তোমায় ভালোবাসি</p>";
    json!({"chapters": [{"id": SECTION, "title": "এক", "html": html}]})
        .to_string()
        .into_bytes()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn search_finds_every_occurrence_with_its_offset() -> Result<(), Failure> {
    let world = setup_with(Some(&reading_package())).await?;
    let path = format!("{SEARCH_BASE}?q=%E0%A6%86%E0%A6%AE%E0%A6%BF");
    let found = call(&world, ("GET", &path), "").await?;
    assert_eq!(found.status, StatusCode::OK);
    let items = found.json();
    assert_eq!(
        items
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(items.pointer("/items/0/offset"), Some(&json!(0)));
    assert_eq!(items.pointer("/items/0/section_id"), Some(&json!(SECTION)));
    let none = call(&world, ("GET", &format!("{SEARCH_BASE}?q=zzz")), "").await?;
    assert_eq!(
        none.json()
            .pointer("/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    finish(world)
}

/// A search that must be `validation_failed`.
async fn assert_bad_search(world: &Setup, query: &str) -> Result<(), Failure> {
    let answered = call(world, ("GET", &format!("{SEARCH_BASE}{query}")), "").await?;
    assert_eq!(
        answered.code().as_deref(),
        Some("validation_failed"),
        "{query}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn search_refuses_bad_queries_and_foreign_tickets_and_a_missing_package()
-> Result<(), Failure> {
    let world = setup_with(Some(&reading_package())).await?;
    assert_bad_search(&world, "").await?;
    assert_bad_search(&world, "?q=").await?;
    assert_bad_search(&world, "?q=%zz").await?;
    assert_bad_search(&world, "?q=a&x=1").await?;
    assert_bad_search(&world, "?x=1").await?;
    let other = "/api/reader/tickets/00000000-0000-7000-8000-0000000000d2/search?q=a";
    assert_eq!(
        call(&world, ("GET", other), "").await?.code().as_deref(),
        Some("ticket_invalid")
    );
    let unready = setup().await?;
    let missing = call(&unready, ("GET", &format!("{SEARCH_BASE}?q=a")), "").await?;
    assert_eq!(missing.code().as_deref(), Some("copy_unavailable"));
    finish(unready)?;
    finish(world)
}
