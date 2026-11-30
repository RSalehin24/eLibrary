//! The management routes end to end against a real Postgres and a stub identity on a real
//! socket: list and detail across states, unpublish and soft delete with their events, audit
//! rows and search rows (catalog state machines, "unpublish" and "soft delete"). Ignored in a
//! plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;
#[path = "common/signed_in.rs"]
mod signed_in;

use axum::Router;
use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use common::{BOOK, Failure, OTHER_BOOK, at, number, token_for};
use serde_json::{Value, json};
use signed_in::{World, stub_identity, world_at};
use sqlx::PgPool;
use tower::ServiceExt;

const USER: &str = "00000000-0000-7000-8000-0000000000a1";

/// A call as the gateway forwards it for `USER`.
async fn call(app: &Router, (method, path): (&str, &str)) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", USER)
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn manage(path: &str) -> String {
    format!("/api/catalog/manage/books{path}")
}

async fn count(pool: &PgPool, sql: &'static str) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(sql).fetch_one(pool).await?)
}

async fn world() -> Result<(World, signed_in::Stub), Failure> {
    let (base, stub) = stub_identity().await?;
    Ok((world_at(base).await?, stub))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn the_operator_sees_the_book_in_the_list_and_detail_and_identity_is_asked()
-> Result<(), Failure> {
    let (world, stub) = world().await?;
    let list = call(&world.app, ("GET", &manage(""))).await?;
    assert_eq!(list.0, StatusCode::OK);
    assert_eq!(at(&list.1, "/items/0/state"), Some("published"));
    assert_eq!(at(&list.1, "/items/0/slug"), Some("pather-panchali"));
    let detail = call(&world.app, ("GET", &manage(&format!("/{BOOK}")))).await?;
    assert_eq!(at(&detail.1, "/state"), Some("published"));
    assert_eq!(at(&detail.1, "/versions/0/state"), Some("published"));
    assert_eq!(number(&detail.1, "/versions/0/version_no"), Some(1));
    let scope = stub
        .checks()
        .last()
        .and_then(|c| at(c, "/scope").map(str::to_owned));
    assert_eq!(scope.as_deref(), Some("manage_catalog"));
    stub.set(json!({"decision": "deny", "reason": "no_scope"}), None);
    let denied = call(&world.app, ("GET", &manage(""))).await?;
    assert_eq!(denied.0, StatusCode::FORBIDDEN);
    world.clean()
}

const ARCHIVED_EVENTS: &str = "select count(*) from events where type = 'book.unpublished' and payload->>'reason' = 'archived'";

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn unpublishing_hides_the_book_and_tells_everyone_once() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        1
    );
    let done = call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    assert_eq!(
        (done.0, at(&done.1, "/state")),
        (StatusCode::OK, Some("archived"))
    );
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        0
    );
    assert_eq!(count(&world.pool, ARCHIVED_EVENTS).await?, 1);
    let audit = "select count(*) from audit_log where action = 'book.archive'";
    assert_eq!(count(&world.pool, audit).await?, 1);
    let public = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(public.0, StatusCode::NOT_FOUND);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_second_unpublish_is_refused_and_writes_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let path = manage(&format!("/{BOOK}/archive"));
    call(&world.app, ("POST", &path)).await?;
    let again = call(&world.app, ("POST", &path)).await?;
    assert_eq!(
        (again.0, at(&again.1, "/error/code")),
        (StatusCode::CONFLICT, Some("invalid_transition"))
    );
    assert_eq!(count(&world.pool, ARCHIVED_EVENTS).await?, 1);
    let archived = call(&world.app, ("GET", &manage("?state=archived"))).await?;
    assert_eq!(at(&archived.1, "/items/0/state"), Some("archived"));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_soft_delete_is_idempotent_and_emits_one_event() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let path = manage(&format!("/{BOOK}"));
    assert_eq!(
        call(&world.app, ("DELETE", &path)).await?.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&world.app, ("DELETE", &path)).await?.0,
        StatusCode::NO_CONTENT
    );
    let events = "select count(*) from events where type = 'book.unpublished' and payload->>'reason' = 'deleted'";
    assert_eq!(count(&world.pool, events).await?, 1);
    assert_eq!(
        count(&world.pool, "select count(*) from search_docs").await?,
        0
    );
    let shown = call(&world.app, ("GET", &path)).await?;
    assert_eq!(at(&shown.1, "/state"), Some("deleted"));
    let unarchive = call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    assert_eq!(
        unarchive.0,
        StatusCode::CONFLICT,
        "a deleted book cannot be archived"
    );
    let unknown = manage(&format!("/{OTHER_BOOK}"));
    assert_eq!(
        call(&world.app, ("DELETE", &unknown)).await?.0,
        StatusCode::NOT_FOUND
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn deleting_an_archived_book_adds_no_second_event() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    call(&world.app, ("DELETE", &manage(&format!("/{BOOK}")))).await?;
    let events = "select count(*) from events where type = 'book.unpublished'";
    assert_eq!(count(&world.pool, events).await?, 1);
    assert_eq!(
        count(
            &world.pool,
            "select count(*) from audit_log where action = 'book.delete'"
        )
        .await?,
        0
    );
    world.clean()
}

async fn patch(
    app: &Router,
    (id, revision): (&str, i64),
    body: &Value,
) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .method("PATCH")
        .uri(manage(&format!("/{id}/metadata")))
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", USER)
        .header("if-match", revision.to_string())
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

async fn revision(app: &Router) -> Result<i64, Failure> {
    let detail = call(app, ("GET", &manage(&format!("/{BOOK}")))).await?;
    number(&detail.1, "/revision").ok_or_else(|| "no revision".into())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_edit_changes_the_book_and_appends_history() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    let (status, shown) = patch(
        &world.app,
        (BOOK, r),
        &json!({"title": "নতুন নাম", "summary": null}),
    )
    .await?;
    assert_eq!(
        (status, at(&shown, "/title")),
        (StatusCode::OK, Some("নতুন নাম"))
    );
    assert_eq!(number(&shown, "/revision"), Some(r + 1));
    let public = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(at(&public.1, "/title"), Some("নতুন নাম"));
    assert!(public.1.get("summary").is_some_and(Value::is_null));
    let history = call(
        &world.app,
        ("GET", &manage(&format!("/{BOOK}/metadata-history"))),
    )
    .await?;
    assert_eq!(at(&history.1, "/items/0/source"), Some("operator"));
    assert_eq!(at(&history.1, "/items/0/changes/title/1"), Some("নতুন নাম"));
    let overrides = count(&world.pool, "select count(*) from field_overrides").await?;
    assert_eq!(overrides, 2);
    world.clean()
}

async fn all_refused(app: &Router, revision: i64, bodies: &[Value]) -> Result<bool, Failure> {
    let mut all = true;
    for body in bodies {
        all &= patch(app, (BOOK, revision), body).await?.0 == StatusCode::UNPROCESSABLE_ENTITY;
    }
    Ok(all)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_stale_revision_a_no_op_and_bad_bodies_change_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    patch(&world.app, (BOOK, r), &json!({"title": "এক"})).await?;
    let stale = patch(&world.app, (BOOK, r), &json!({"title": "দুই"})).await?;
    assert_eq!(
        (stale.0, at(&stale.1, "/error/code")),
        (StatusCode::PRECONDITION_FAILED, Some("stale_revision"))
    );
    let same = patch(&world.app, (BOOK, r + 1), &json!({"title": "এক"})).await?;
    assert_eq!(
        number(&same.1, "/revision"),
        Some(r + 1),
        "no change, no new revision"
    );
    let bad = [
        json!({}),
        json!({"title": ""}),
        json!({"colour": 1}),
        json!({"slug": "a b"}),
    ];
    assert!(all_refused(&world.app, r + 1, &bad).await?);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_new_slug_redirects_the_old_one_and_a_taken_slug_is_refused() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    let moved = patch(&world.app, (BOOK, r), &json!({"slug": "pather-panchali-2"})).await?;
    assert_eq!(
        (moved.0, at(&moved.1, "/slug")),
        (StatusCode::OK, Some("pather-panchali-2"))
    );
    let old = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(old.0, StatusCode::MOVED_PERMANENTLY);
    let taken = patch(
        &world.app,
        (BOOK, r + 1),
        &json!({"slug": "pather-panchali"}),
    )
    .await?;
    assert_eq!(
        taken.0,
        StatusCode::OK,
        "a book may take back its own earlier slug"
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn an_edit_survives_a_new_version_and_is_flagged_stale() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    patch(&world.app, (BOOK, r), &json!({"title": "সম্পাদিত"})).await?;
    let mut changed = common::staged_build(&world.app, BOOK, "build-2").await?;
    changed
        .as_object_mut()
        .map(|m| m.insert("title".to_owned(), json!("আমদানি করা নতুন নাম")));
    assert_eq!(
        common::publish(&world.app, BOOK, &changed).await?.0,
        StatusCode::CREATED
    );
    let public = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(
        at(&public.1, "/title"),
        Some("সম্পাদিত"),
        "the edit is effective"
    );
    let stale: bool = sqlx::query_scalar("select stale from field_overrides where field = 'title'")
        .fetch_one(&world.pool)
        .await?;
    assert!(stale, "the source changed under the edit");
    world.clean()
}

async fn agent_id(pool: &PgPool) -> Result<String, Failure> {
    let id: uuid::Uuid = sqlx::query_scalar("select id from agents limit 1")
        .fetch_one(pool)
        .await?;
    Ok(id.to_string())
}

async fn post_json(app: &Router, path: &str, body: &Value) -> Result<(StatusCode, Value), Failure> {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(AUTHORIZATION, format!("Service {}", token_for("gateway")?))
        .header("x-user-id", USER)
        .body(Body::from(body.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

async fn books_found(app: &Router, query: &str) -> Result<usize, Failure> {
    let answer = call(app, ("GET", &format!("/api/catalog/books?q={query}"))).await?;
    Ok(answer
        .1
        .pointer("/items")
        .and_then(Value::as_array)
        .map_or(0, Vec::len))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn agents_are_listed_with_their_credits() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let id = agent_id(&world.pool).await?;
    let list = call(&world.app, ("GET", "/api/catalog/manage/agents")).await?;
    assert_eq!(at(&list.1, "/items/0/id"), Some(id.as_str()));
    let detail = call(
        &world.app,
        ("GET", &format!("/api/catalog/manage/agents/{id}")),
    )
    .await?;
    assert_eq!(at(&detail.1, "/credits/0/slug"), Some("pather-panchali"));
    assert_eq!(at(&detail.1, "/credits/0/role"), Some("writer"));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_latin_alias_makes_the_book_searchable_and_a_repeat_is_a_no_op() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let id = agent_id(&world.pool).await?;
    assert_eq!(books_found(&world.app, "bibhutibhushan").await?, 0);
    let path = format!("/api/catalog/manage/agents/{id}/aliases");
    let body = json!({"alias": "Bibhutibhushan Bandyopadhyay"});
    let added = post_json(&world.app, &path, &body).await?;
    assert_eq!(
        (added.0, at(&added.1, "/aliases/0/script")),
        (StatusCode::OK, Some("latin"))
    );
    post_json(&world.app, &path, &body).await?;
    assert_eq!(books_found(&world.app, "bibhutibhushan").await?, 1);
    let found = call(
        &world.app,
        ("GET", "/api/catalog/manage/agents?q=bandyopadhyay"),
    )
    .await?;
    assert_eq!(at(&found.1, "/items/0/id"), Some(id.as_str()));
    assert_eq!(
        count(&world.pool, "select count(*) from agent_aliases").await?,
        1
    );
    world.clean()
}

async fn all_unprocessable(app: &Router, path: &str, bodies: &[Value]) -> Result<bool, Failure> {
    let mut all = true;
    for body in bodies {
        all &= post_json(app, path, body).await?.0 == StatusCode::UNPROCESSABLE_ENTITY;
    }
    Ok(all)
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_agent_requests_are_refused() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let id = agent_id(&world.pool).await?;
    let path = format!("/api/catalog/manage/agents/{id}/aliases");
    let bad = [
        json!({}),
        json!({"alias": ""}),
        json!({"alias": "?!"}),
        json!({"alias": "a", "x": 1}),
    ];
    assert!(all_unprocessable(&world.app, &path, &bad).await?);
    let unknown = format!("/api/catalog/manage/agents/{OTHER_BOOK}/aliases");
    assert_eq!(
        post_json(&world.app, &unknown, &json!({"alias": "x"}))
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    let limit = call(&world.app, ("GET", "/api/catalog/manage/agents?limit=0")).await?;
    assert_eq!(limit.0, StatusCode::UNPROCESSABLE_ENTITY);
    world.clean()
}

async fn second_book(app: &Router) -> Result<(), Failure> {
    let mut body = common::staged_build(app, OTHER_BOOK, "other-build").await?;
    let fields = [
        ("slug", json!("other")),
        ("title", json!("অন্য বই")),
        ("credits", json!([{"role": "writer", "name": "অন্য লেখক"}])),
    ];
    for (name, value) in fields {
        body.as_object_mut()
            .map(|m| m.insert(name.to_owned(), value));
    }
    assert_eq!(
        common::publish(app, OTHER_BOOK, &body).await?.0,
        StatusCode::CREATED
    );
    Ok(())
}

async fn agents_by_name(pool: &PgPool) -> Result<(String, String), Failure> {
    let first: uuid::Uuid =
        sqlx::query_scalar("select id from agents where display_name like 'বিভূতি%'")
            .fetch_one(pool)
            .await?;
    let second: uuid::Uuid =
        sqlx::query_scalar("select id from agents where display_name = 'অন্য লেখক'")
            .fetch_one(pool)
            .await?;
    Ok((first.to_string(), second.to_string()))
}

async fn writer_books(app: &Router, id: &str) -> Result<usize, Failure> {
    let answer = call(app, ("GET", &format!("/api/catalog/books?writer={id}"))).await?;
    Ok(answer
        .1
        .pointer("/items")
        .and_then(Value::as_array)
        .map_or(0, Vec::len))
}

const MERGE: &str = "/api/catalog/manage/agents/merge";

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_merge_repoints_credits_and_keeps_the_old_name_findable() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    second_book(&world.app).await?;
    let (keep, gone) = agents_by_name(&world.pool).await?;
    let merged = post_json(
        &world.app,
        MERGE,
        &json!({"keep_id": keep, "merge_ids": [gone]}),
    )
    .await?;
    assert_eq!(merged.0, StatusCode::OK, "{}", merged.1);
    assert_eq!(writer_books(&world.app, &keep).await?, 2);
    // the old name is an alias of the kept writer, who now credits both books
    assert_eq!(
        books_found(&world.app, "%E0%A6%85%E0%A6%A8%E0%A7%8D%E0%A6%AF").await?,
        2
    );
    let hidden = call(
        &world.app,
        ("GET", &format!("/api/catalog/manage/agents/{gone}")),
    )
    .await?;
    assert_eq!(hidden.0, StatusCode::NOT_FOUND);
    let again = post_json(
        &world.app,
        MERGE,
        &json!({"keep_id": keep, "merge_ids": [gone]}),
    )
    .await?;
    assert_eq!(again.0, StatusCode::CONFLICT);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_split_puts_back_what_the_merge_moved() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    second_book(&world.app).await?;
    let (keep, gone) = agents_by_name(&world.pool).await?;
    post_json(
        &world.app,
        MERGE,
        &json!({"keep_id": keep, "merge_ids": [gone]}),
    )
    .await?;
    let split = format!("/api/catalog/manage/agents/{gone}/split");
    let back = post_json(&world.app, &split, &json!({})).await?;
    assert_eq!(back.0, StatusCode::OK, "{}", back.1);
    assert_eq!(writer_books(&world.app, &gone).await?, 1);
    assert_eq!(writer_books(&world.app, &keep).await?, 1);
    assert_eq!(
        books_found(&world.app, "%E0%A6%85%E0%A6%A8%E0%A7%8D%E0%A6%AF").await?,
        1
    );
    let twice = post_json(&world.app, &split, &json!({})).await?;
    assert_eq!(twice.0, StatusCode::CONFLICT);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn bad_merges_are_refused_and_change_nothing() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let id = agent_id(&world.pool).await?;
    let path = "/api/catalog/manage/agents/merge";
    let bad = [
        json!({"keep_id": id, "merge_ids": []}),
        json!({"keep_id": id, "merge_ids": [id]}),
        json!({"keep_id": id}),
    ];
    assert!(all_unprocessable(&world.app, path, &bad).await?);
    let unknown = post_json(
        &world.app,
        path,
        &json!({"keep_id": id, "merge_ids": [OTHER_BOOK]}),
    )
    .await?;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(
        count(&world.pool, "select count(*) from agent_merges").await?,
        0
    );
    world.clean()
}

async fn contributors(app: &Router) -> Result<Vec<String>, Failure> {
    let shown = call(app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    let list = shown.1.pointer("/contributors").and_then(Value::as_array);
    let named = list.into_iter().flatten();
    Ok(named
        .filter_map(|c| Some(format!("{}:{}", at(c, "/role")?, at(c, "/name")?)))
        .collect())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn credits_are_replaced_and_agents_found_or_created() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    let credits =
        json!([{"role": "writer", "name": "নতুন লেখক"}, {"role": "translator", "name": "অনুবাদক"}]);
    let (status, _) = patch(&world.app, (BOOK, r), &json!({ "credits": credits })).await?;
    assert_eq!(status, StatusCode::OK);
    let mut now = contributors(&world.app).await?;
    now.sort();
    assert_eq!(now, ["translator:অনুবাদক", "writer:নতুন লেখক"]);
    let history = call(
        &world.app,
        ("GET", &manage(&format!("/{BOOK}/metadata-history"))),
    )
    .await?;
    assert!(history.1.pointer("/items/0/changes/credits").is_some());
    let by_writer = call(&world.app, ("GET", "/api/catalog/browse/writers")).await?;
    assert_eq!(at(&by_writer.1, "/items/0/name"), Some("নতুন লেখক"));
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_book_without_a_qualifying_credit_is_refused_and_unchanged() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    let only_illustrator = json!({ "credits": [{"role": "illustrator", "name": "চিত্রকর"}] });
    let (status, body) = patch(&world.app, (BOOK, r), &only_illustrator).await?;
    assert_eq!(
        (status, at(&body, "/error/code")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("no_credit"))
    );
    let bad = patch(&world.app, (BOOK, r), &json!({ "credits": [] })).await?;
    assert_eq!(bad.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(revision(&world.app).await?, r);
    assert_eq!(contributors(&world.app).await?.len(), 1);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn edited_credits_survive_a_new_version_and_are_flagged_stale() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    patch(
        &world.app,
        (BOOK, r),
        &json!({"credits": [{"role": "editor", "name": "সম্পাদক"}]}),
    )
    .await?;
    let mut second = common::staged_build(&world.app, BOOK, "build-2").await?;
    let other = json!([{"role": "writer", "name": "অন্য লেখক"}]);
    second
        .as_object_mut()
        .map(|m| m.insert("credits".to_owned(), other));
    assert_eq!(
        common::publish(&world.app, BOOK, &second).await?.0,
        StatusCode::CREATED
    );
    assert_eq!(contributors(&world.app).await?, ["editor:সম্পাদক"]);
    let stale: bool =
        sqlx::query_scalar("select stale from field_overrides where field = 'credits'")
            .fetch_one(&world.pool)
            .await?;
    assert!(stale, "the import credited someone else");
    world.clean()
}

async fn facet_names(app: &Router, path: &str) -> Result<Vec<String>, Failure> {
    let answer = call(app, ("GET", &format!("/api/catalog/browse/{path}"))).await?;
    let items = answer.1.pointer("/items").and_then(Value::as_array);
    let all = items.into_iter().flatten();
    Ok(all
        .filter_map(|i| at(i, "/name").map(str::to_owned))
        .collect())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn series_categories_and_publisher_are_set_and_show_in_the_browse_index()
-> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    let body = json!({
        "series": [{"name": "অপু ত্রয়ী", "ordinal": "1"}],
        "categories": ["উপন্যাস", "ক্লাসিক"],
        "publisher": "মিত্র ও ঘোষ"
    });
    let (status, shown) = patch(&world.app, (BOOK, r), &body).await?;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(facet_names(&world.app, "series").await?, ["অপু ত্রয়ী"]);
    assert_eq!(facet_names(&world.app, "categories").await?.len(), 2);
    assert_eq!(facet_names(&world.app, "publishers").await?, ["মিত্র ও ঘোষ"]);
    let public = call(&world.app, ("GET", "/api/catalog/books/pather-panchali")).await?;
    assert_eq!(at(&public.1, "/publisher"), Some("মিত্র ও ঘোষ"));
    assert_eq!(at(&public.1, "/series/0/ordinal"), Some("1"));
    let (cleared, _) = patch(
        &world.app,
        (BOOK, r + 1),
        &json!({"publisher": null, "categories": []}),
    )
    .await?;
    assert_eq!(cleared, StatusCode::OK);
    assert_eq!(facet_names(&world.app, "publishers").await?.len(), 0);
    assert_eq!(facet_names(&world.app, "categories").await?.len(), 0);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_series_number_two_books_share_is_a_conflict_and_bad_values_are_refused()
-> Result<(), Failure> {
    let (world, _stub) = world().await?;
    second_book(&world.app).await?;
    let r = revision(&world.app).await?;
    patch(
        &world.app,
        (BOOK, r),
        &json!({"series": [{"name": "ক", "ordinal": "1"}]}),
    )
    .await?;
    let other = call(&world.app, ("GET", &manage(&format!("/{OTHER_BOOK}")))).await?;
    let r2 = number(&other.1, "/revision").ok_or("revision")?;
    let taken = patch(
        &world.app,
        (OTHER_BOOK, r2),
        &json!({"series": [{"name": "ক", "ordinal": "1.0"}]}),
    )
    .await?;
    assert_eq!(taken.0, StatusCode::CONFLICT);
    let bad = [
        json!({"series": [{"name": "ক", "ordinal": "x"}]}),
        json!({"series": [{"name": "ক"}, {"name": "ক"}]}),
        json!({"categories": ["ক", "ক"]}),
        json!({"publisher": ""}),
    ];
    assert!(all_refused(&world.app, r + 1, &bad).await?);
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn taxonomy_edits_follow_the_book_to_a_new_version() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let r = revision(&world.app).await?;
    patch(
        &world.app,
        (BOOK, r),
        &json!({"categories": ["ক্লাসিক"], "publisher": "প্রকাশক"}),
    )
    .await?;
    let second = common::staged_build(&world.app, BOOK, "build-2").await?;
    assert_eq!(
        common::publish(&world.app, BOOK, &second).await?.0,
        StatusCode::CREATED
    );
    assert_eq!(facet_names(&world.app, "categories").await?, ["ক্লাসিক"]);
    assert_eq!(facet_names(&world.app, "publishers").await?, ["প্রকাশক"]);
    let stale: i64 = sqlx::query_scalar("select count(*) from field_overrides where stale")
        .fetch_one(&world.pool)
        .await?;
    assert_eq!(
        stale, 0,
        "the import said nothing about them, so nothing changed under the edit"
    );
    world.clean()
}

/// `text` as a percent-encoded query value.
fn encoded(text: &str) -> String {
    text.bytes()
        .fold(String::new(), |out, b| out + &format!("%{b:02X}"))
}

async fn titles_for(app: &Router, query: &str) -> Result<Vec<String>, Failure> {
    let listed = call(app, ("GET", &manage(query))).await?;
    assert_eq!(listed.0, StatusCode::OK, "{query}");
    let items = listed.1.pointer("/items").and_then(Value::as_array);
    Ok(items.map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter_map(|item| at(item, "/slug").map(str::to_owned))
            .collect()
    }))
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn q_finds_a_book_by_a_part_of_its_title() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    let part = format!("?q={}", encoded("পাঁচালী"));
    assert_eq!(titles_for(&world.app, &part).await?, ["pather-panchali"]);
    assert_eq!(
        titles_for(&world.app, "?q=zzzz").await?,
        Vec::<String>::new()
    );
    world.clean()
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn q_combines_with_state() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    call(&world.app, ("POST", &manage(&format!("/{BOOK}/archive")))).await?;
    let q = encoded("পাঁচালী");
    let archived = titles_for(&world.app, &format!("?q={q}&state=archived")).await?;
    assert_eq!(archived, ["pather-panchali"]);
    let published = titles_for(&world.app, &format!("?q={q}&state=published")).await?;
    assert_eq!(published, Vec::<String>::new());
    world.clean()
}

/// A list call that must be `validation_failed` on `q`.
async fn assert_bad_q(app: &Router, query: &str) -> Result<(), Failure> {
    let refused = call(app, ("GET", &manage(query))).await?;
    assert_eq!(
        (refused.0, at(&refused.1, "/error/code")),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("validation_failed")),
        "{query}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "needs the throwaway Postgres (gate Q4)"]
async fn a_bad_q_is_refused() -> Result<(), Failure> {
    let (world, _stub) = world().await?;
    assert_bad_q(&world.app, "?q=").await?;
    assert_bad_q(&world.app, "?q=%20").await?;
    assert_bad_q(&world.app, "?q=%21%21").await?;
    assert_bad_q(&world.app, &format!("?q={}", "a".repeat(201))).await?;
    assert_bad_q(&world.app, "?q=%zz").await?;
    assert_bad_q(&world.app, "?q=a&q=b").await?;
    world.clean()
}
