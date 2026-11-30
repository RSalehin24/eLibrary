//! Restore and undelete (catalog state machines, "restore" and "undelete"): the two ways a book
//! becomes visible again. Each commits the state, the search row, `book.published` and the
//! audit row together or not at all.
//!
//! Restore brings back the book's latest archived version when the book has no published one
//! and is not deleted; a version with a failed file check (`blocked_versions`) is refused.
//! Undelete clears the tombstone; the pointer was kept, so a published version is visible
//! again at once.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use platform_time::Instant;
use serde_json::json;
use sqlx::{PgConnection, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::manage::{Change, insert_audit, insert_event, one, operator};
use crate::outbox::hold_order;
use crate::reply::{CatalogCode, Failure};
use crate::search_index::reindex;
use crate::signed_in::SignedIn;

/// The book row as a restore or undelete sees it, locked.
struct Locked {
    slug: String,
    current: Option<Uuid>,
    latest: Option<Uuid>,
    deleted: bool,
}

async fn lock(tx: &mut PgConnection, book: Uuid) -> Result<Locked, Failure> {
    let row = sqlx::query(
        "select slug, current_version_id, latest_version_id, deleted_at is not null as deleted
           from books where id = $1 for update",
    )
    .bind(book)
    .fetch_optional(tx)
    .await?
    .ok_or(Failure::NotFound)?;
    Ok(Locked {
        slug: row.try_get("slug")?,
        current: row.try_get("current_version_id")?,
        latest: row.try_get("latest_version_id")?,
        deleted: row.try_get("deleted")?,
    })
}

/// Whether the version is archived and has no file that failed its check.
async fn restorable(
    conn: &mut PgConnection,
    version: Uuid,
) -> Result<Result<(), Failure>, Failure> {
    let row = sqlx::query(
        "select v.state = 'archived' as archived,
                exists (select 1 from blocked_versions b where b.version_id = v.id) as blocked
           from book_versions v where v.id = $1",
    )
    .bind(version)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(Err(Failure::InvalidTransition));
    };
    let archived: bool = row.try_get("archived")?;
    let blocked: bool = row.try_get("blocked")?;
    Ok(match (archived, blocked) {
        (false, _) => Err(Failure::InvalidTransition),
        (true, true) => Err(Failure::Catalog(CatalogCode::InvalidArtifact)),
        (true, false) => Ok(()),
    })
}

/// `book.published` for the version now visible, as publish writes it.
async fn announce(
    tx: &mut Transaction<'_, Postgres>,
    (book, slug, version): (Uuid, &str, Uuid),
    now: Instant,
) -> Result<(), sqlx::Error> {
    let row = sqlx::query(
        "select v.version_no,
                (select a.sha256 from assets a where a.version_id = v.id and a.kind = 'epub') as epub
           from book_versions v where v.id = $1",
    )
    .bind(version)
    .fetch_one(&mut **tx)
    .await?;
    let version_no: i32 = row.try_get("version_no")?;
    let epub: Option<String> = row.try_get("epub")?;
    let payload = json!({
        "book_id": book, "slug": slug, "version_id": version, "version_no": version_no,
        "epub_sha256": epub,
    });
    hold_order(tx).await?;
    insert_event(tx, ("book.published", book, &payload), now).await
}

/// The version becomes published again and the book points at it.
async fn switch_on(
    tx: &mut PgConnection,
    (book, version): (Uuid, Uuid),
    now: Instant,
) -> Result<(), sqlx::Error> {
    let at = now.to_offset_date_time();
    sqlx::query(
        "update book_versions set state = 'published', archived_reason = null,
                state_changed_at = $2 where id = $1",
    )
    .bind(version)
    .bind(at)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "update books set current_version_id = $1, updated_at = $2, revision = revision + 1
          where id = $3",
    )
    .bind(version)
    .bind(at)
    .bind(book)
    .execute(tx)
    .await
    .map(drop)
}

async fn restore(pool: &PgPool, book: Uuid, (actor, now): (&str, Instant)) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let before = lock(&mut tx, book).await?;
    let (false, None, Some(version)) = (before.deleted, before.current, before.latest) else {
        return Err(Failure::InvalidTransition);
    };
    restorable(&mut tx, version).await??;
    switch_on(&mut tx, (book, version), now).await?;
    reindex(&mut tx, book).await?;
    announce(&mut tx, (book, &before.slug, version), now).await?;
    let change = Change {
        kind: "book.published",
        action: "book.restore",
        book,
        version: Some(version),
        reason: "restored",
    };
    insert_audit(&mut tx, &change, (actor, now)).await?;
    tx.commit().await?;
    Ok(())
}

async fn undelete(pool: &PgPool, book: Uuid, (actor, now): (&str, Instant)) -> Result<(), Failure> {
    let mut tx = pool.begin().await?;
    let before = lock(&mut tx, book).await?;
    if !before.deleted {
        return Err(Failure::InvalidTransition);
    }
    sqlx::query(
        "update books set deleted_at = null, deleted_by = null, updated_at = $2,
                revision = revision + 1 where id = $1",
    )
    .bind(book)
    .bind(now.to_offset_date_time())
    .execute(&mut *tx)
    .await?;
    reindex(&mut tx, book).await?;
    if let Some(version) = before.current {
        announce(&mut tx, (book, &before.slug, version), now).await?;
    }
    let change = Change {
        kind: "book.published",
        action: "book.undelete",
        book,
        version: before.current,
        reason: "undeleted",
    };
    insert_audit(&mut tx, &change, (actor, now)).await?;
    tx.commit().await?;
    Ok(())
}

/// `POST /api/catalog/manage/books/{id}/restore`: publishes the latest archived version again;
/// `409 invalid_transition` unless the book is archived and not deleted, `422 invalid_artifact`
/// when a file of that version failed its check.
pub(crate) async fn restore_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = operator(&headers, &signed).await?;
    let actor = format!("user:{user}");
    restore(&signed.pool, id, (&actor, signed.clock.now())).await?;
    one(&signed.pool, id).await
}

/// `POST /api/catalog/manage/books/{id}/undelete`: clears the tombstone; `409 invalid_transition`
/// for a book that is not deleted.
pub(crate) async fn undelete_route(
    State(signed): State<Arc<SignedIn>>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let user = operator(&headers, &signed).await?;
    let actor = format!("user:{user}");
    undelete(&signed.pool, id, (&actor, signed.clock.now())).await?;
    one(&signed.pool, id).await
}
