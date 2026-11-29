//! Duplicate matching and the Kindle status report end to end against a real Postgres (catalog
//! contract, "Internal routes"; ingestion domain model section 9; INV-CAT-029).
//! Ignored in a plain `cargo test`; run by `cargo xtask check` (gate Q4).

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{BOOK, Failure, OTHER_BOOK, Parts, at, number, parts, publish, send, staged_build};
use domain_text::{ExactKey, NORMALIZER_VERSION};
use serde_json::{Value, json};

const WRITER: &str = "বিভূতিভূষণ বন্দ্যোপাধ্যায়";
const TITLE: &str = "পথের পাঁচালী";
const REQUEST: &str = "00000000-0000-7000-8000-0000000000c1";

fn key(text: &str) -> String {
    ExactKey::new(text).as_str().to_owned()
}

/// Publishes the build `tag` of `book` with the given slug and title; returns the version id.
async fn published(
    app: &Router,
    (book, slug, tag): (&str, &str, &str),
    title: &str,
) -> Result<String, Failure> {
    let mut body = staged_build(app, book, tag).await?;
    let fields = [("slug", json!(slug)), ("title", json!(title))];
    if let Some(map) = body.as_object_mut() {
        map.extend(fields.map(|(name, value)| (name.to_owned(), value)));
    }
    let (status, made) = publish(app, book, &body).await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok(at(&made, "/version_id").ok_or("no version id")?.to_owned())
}

async fn match_as(
    app: &Router,
    caller: &str,
    probe: &Value,
) -> Result<(StatusCode, Value), Failure> {
    let body = serde_json::to_vec(probe)?;
    send(app, Some(caller), ("POST", "/internal/books/match", body)).await
}

fn probe() -> Value {
    json!({"exact_key": key(TITLE), "authors": [key(WRITER)], "translators": []})
}

fn ids(reply: &Value, list: &str) -> Vec<String> {
    let items = reply.get(list).and_then(Value::as_array);
    items.map_or_else(Vec::new, |items| {
        items
            .iter()
            .filter_map(|item| at(item, "/book_id").map(str::to_owned))
            .collect()
    })
}

/// The exact-title book and a deleted book whose title differs only by a spelling variant.
async fn two_books(parts: &Parts) -> Result<(), Failure> {
    published(&parts.app, (BOOK, "pather-panchali", "b1"), TITLE).await?;
    // why: ী and ি fold to one loose key, so this title is a near match only.
    published(
        &parts.app,
        (OTHER_BOOK, "pather-panchali-2", "b2"),
        "পথের পাঁচালি",
    )
    .await?;
    sqlx::query(
        "update books set deleted_at = now(), deleted_by = gen_random_uuid() where id = $1::uuid",
    )
    .bind(OTHER_BOOK)
    .execute(&parts.stores.pool)
    .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn matching_lists_exact_titles_then_loose_ones_with_evidence() -> Result<(), Failure> {
    let parts = parts().await?;
    two_books(&parts).await?;
    let (status, reply) = match_as(&parts.app, "ingestion", &probe()).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ids(&reply, "exact"), vec![BOOK.to_owned()]);
    assert_eq!(ids(&reply, "near"), vec![OTHER_BOOK.to_owned()]);
    let evidence = reply
        .pointer("/exact/0/evidence")
        .ok_or("no exact candidate")?;
    let expected = json!({"title": "exact", "shared_authors": [key(WRITER)], "category_shared": false,
        "same_edition": true, "same_translators": true});
    assert_eq!(evidence, &expected);
    let flags = [
        "/exact/0/deleted",
        "/near/0/deleted",
        "/near/0/evidence/title",
        "/truncated",
    ];
    let seen: Vec<Option<&Value>> = flags.iter().map(|flag| reply.pointer(flag)).collect();
    let wanted = [json!(false), json!(true), json!("loose"), json!(false)];
    assert_eq!(seen, wanted.iter().map(Some).collect::<Vec<_>>());
    let version = number(&reply, "/normalizer_version");
    assert_eq!(version, Some(i64::from(NORMALIZER_VERSION)));
    std::fs::remove_dir_all(&parts.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn matching_refuses_other_callers_and_keys_the_normalizer_would_change() -> Result<(), Failure>
{
    let parts = parts().await?;
    let (status, _) = match_as(&parts.app, "reader", &probe()).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let raw = json!({"exact_key": "Pather Panchali!"});
    let (status, reply) = match_as(&parts.app, "ingestion", &raw).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        reply.pointer("/error/details/fields/0"),
        Some(&json!("exact_key"))
    );
    let (status, reply) = match_as(&parts.app, "ingestion", &json!({"exact_key": "x"})).await?;
    assert_eq!(
        (status, reply.pointer("/exact")),
        (StatusCode::OK, Some(&json!([])))
    );
    std::fs::remove_dir_all(&parts.dir)?;
    Ok(())
}

/// A published book with one queued Kindle request `REQUEST` for it.
async fn queued_request(tag: &str) -> Result<Parts, Failure> {
    let parts = parts().await?;
    let version = published(&parts.app, (BOOK, "pather-panchali", tag), TITLE).await?;
    sqlx::query(
        "insert into kindle_requests (id, user_id, book_id, version_id, address_index, requested_at,
             status_at, idempotency_key)
         values ($1::uuid, gen_random_uuid(), $2::uuid, $3::uuid, 0, now(), now(), 'k-1')",
    )
    .bind(REQUEST)
    .bind(BOOK)
    .bind(version)
    .execute(&parts.stores.pool)
    .await?;
    Ok(parts)
}

/// Reports `body` for `request` as `caller`; the status and the reply's `pointer` field.
async fn report(
    app: &Router,
    (caller, request): (&str, &str),
    (body, pointer): (Value, &str),
) -> Result<(StatusCode, Option<String>), Failure> {
    let path = format!("/internal/kindle-requests/{request}/status");
    let (status, reply) = send(
        app,
        Some(caller),
        ("POST", &path, serde_json::to_vec(&body)?),
    )
    .await?;
    Ok((status, at(&reply, pointer).map(str::to_owned)))
}

/// Notify reports a bare `status` for `REQUEST`; the stored status after it.
async fn reported(app: &Router, status: &str) -> Result<(StatusCode, Option<String>), Failure> {
    let body = (json!({ "status": status }), "/status");
    report(app, ("notify", REQUEST), body).await
}

fn shown(status: StatusCode, text: &str) -> (StatusCode, Option<String>) {
    (status, Some(text.to_owned()))
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn kindle_status_refuses_unknown_requests_other_callers_and_bad_reports()
-> Result<(), Failure> {
    let parts = queued_request("k0").await?;
    let sent = || (json!({"status": "sent"}), "/error/code");
    let unknown = ("notify", "00000000-0000-7000-8000-0000000000c2");
    let missing = report(&parts.app, unknown, sent()).await?;
    assert_eq!(missing, shown(StatusCode::NOT_FOUND, "not_found"));
    let wrong_caller = report(&parts.app, ("ingestion", REQUEST), sent()).await?;
    assert_eq!(wrong_caller.0, StatusCode::UNAUTHORIZED);
    let classless = (json!({"status": "failed"}), "/error/code");
    let refused = report(&parts.app, ("notify", REQUEST), classless).await?;
    assert_eq!(
        refused,
        shown(StatusCode::UNPROCESSABLE_ENTITY, "validation_failed")
    );
    std::fs::remove_dir_all(&parts.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn kindle_status_moves_forward_once_and_repeats_are_no_ops() -> Result<(), Failure> {
    let parts = queued_request("k1").await?;
    let status_of = |status: &'static str| reported(&parts.app, status);
    assert_eq!(status_of("queued").await?, shown(StatusCode::OK, "queued"));
    assert_eq!(status_of("sent").await?, shown(StatusCode::OK, "sent"));
    assert_eq!(status_of("sent").await?, shown(StatusCode::OK, "sent"));
    assert_eq!(status_of("queued").await?, shown(StatusCode::OK, "sent"));
    let failed = json!({"status": "failed", "error_class": "permanent", "reason": "too_large"});
    let late = report(&parts.app, ("notify", REQUEST), (failed, "/error/code")).await?;
    assert_eq!(late, shown(StatusCode::CONFLICT, "invalid_transition"));
    let stored: String =
        sqlx::query_scalar("select status from kindle_requests where id = $1::uuid")
            .bind(REQUEST)
            .fetch_one(&parts.stores.pool)
            .await?;
    assert_eq!(stored, "sent");
    std::fs::remove_dir_all(&parts.dir)?;
    Ok(())
}

#[tokio::test]
#[ignore = "needs the test postgres: run `cargo xtask check`"]
async fn a_failed_delivery_keeps_its_class_and_reason() -> Result<(), Failure> {
    let parts = queued_request("k2").await?;
    let notify = ("notify", REQUEST);
    let failed =
        json!({"status": "failed", "error_class": "permanent", "reason": "sender_not_approved"});
    let reason = report(&parts.app, notify, (failed.clone(), "/reason")).await?;
    assert_eq!(reason, shown(StatusCode::OK, "sender_not_approved"));
    let class = report(&parts.app, notify, (failed, "/error_class")).await?;
    assert_eq!(class, shown(StatusCode::OK, "permanent"));
    let sent = report(
        &parts.app,
        notify,
        (json!({"status": "sent"}), "/error/code"),
    )
    .await?;
    assert_eq!(sent, shown(StatusCode::CONFLICT, "invalid_transition"));
    std::fs::remove_dir_all(&parts.dir)?;
    Ok(())
}
