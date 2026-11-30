//! Publish (intake) in one transaction (planning/05-services/catalog/versions.md, INV-CAT-021,
//! 022): book shell if absent, version born `published`, assets, credits, history, the pointer
//! switch, the events and the audit row commit together or not at all. Idempotent on
//! `(book_id, build_hash)`: a replay returns the version the first call made.

use domain_text::DisplayText;
use platform_time::Instant;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgExecutor, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use crate::blobs::{BlobId, BlobStore};
use crate::intake::{Credit, Intake};
use crate::jobs::SWEEP_LOCK;
use crate::outbox;

const ACTOR: &str = "service:ingestion";
/// The normalizer version the stored title keys were made with (`domain_text::NORMALIZER_VERSION`,
/// checked by a test).
pub(crate) const KEY_VERSION: i32 = 1;

type Tx<'t> = Transaction<'t, Postgres>;

/// The version a publish call made, or found on a replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Published {
    pub(crate) book_id: Uuid,
    pub(crate) version_id: Uuid,
    pub(crate) version_no: i32,
    pub(crate) state: String,
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Created(Published),
    Replayed(Published),
}

#[derive(Debug)]
pub(crate) enum PublishError {
    SlugTaken,
    BookDeleted,
    /// The source key is linked to another book.
    SourceTaken,
    /// A verified file was removed before the transaction began; ingestion stages it again.
    ArtifactGone,
    Database(sqlx::Error),
    Disk(std::io::Error),
}

impl From<sqlx::Error> for PublishError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<std::io::Error> for PublishError {
    fn from(error: std::io::Error) -> Self {
        Self::Disk(error)
    }
}

/// One verified file of the new version.
#[derive(Debug, Clone)]
pub(crate) struct Asset {
    pub(crate) kind: &'static str,
    pub(crate) sha256: BlobId,
    pub(crate) size_bytes: i64,
    pub(crate) media_type: &'static str,
}

/// A publish call: the book ingestion named, the checked metadata and the verified, stored files.
pub(crate) struct Call<'a> {
    pub(crate) book_id: Uuid,
    pub(crate) intake: &'a Intake,
    pub(crate) assets: &'a [Asset],
    pub(crate) blobs: &'a BlobStore,
    pub(crate) now: Instant,
}

/// The new version while its rows are written.
struct Draft<'a> {
    call: &'a Call<'a>,
    version_id: Uuid,
    version_no: i32,
}

/// The per-book counters, numbered under the book row lock.
#[derive(Clone, Copy)]
enum Counter {
    Version,
    Revision,
}

/// The version an earlier call made for this build, if any.
pub(crate) async fn existing<'e>(
    executor: impl PgExecutor<'e>,
    book_id: Uuid,
    build_hash: &BlobId,
) -> Result<Option<Published>, sqlx::Error> {
    let row = sqlx::query(
        "select id, version_no, state from book_versions where book_id = $1 and build_hash = $2",
    )
    .bind(book_id)
    .bind(build_hash.as_str())
    .fetch_optional(executor)
    .await?;
    row.map(|row| published(book_id, &row)).transpose()
}

fn published(book_id: Uuid, row: &sqlx::postgres::PgRow) -> Result<Published, sqlx::Error> {
    Ok(Published {
        book_id,
        version_id: row.try_get("id")?,
        version_no: row.try_get("version_no")?,
        state: row.try_get("state")?,
    })
}

/// Publishes the build; the call's assets are already verified and stored in the blob store.
pub(crate) async fn publish(pool: &PgPool, call: &Call<'_>) -> Result<Outcome, PublishError> {
    let mut tx = pool.begin().await?;
    hold_off_sweep(&mut tx, call).await?;
    ensure_book(&mut tx, call).await?;
    let slug = lock_book(&mut tx, call.book_id).await?;
    // why: a concurrent call for the same build may have committed between the pre-check and the lock.
    if let Some(found) = existing(&mut *tx, call.book_id, &call.intake.build_hash).await? {
        return Ok(Outcome::Replayed(found));
    }
    link_source(&mut tx, call).await?;
    let draft = Draft {
        call,
        version_id: Uuid::now_v7(),
        version_no: next_number(&mut tx, Counter::Version, call.book_id).await?,
    };
    let superseded = archive_published(&mut tx, call).await?;
    write_version(&mut tx, &draft).await?;
    write_events(&mut tx, &draft, (&slug, superseded)).await?;
    tx.commit().await?;
    Ok(Outcome::Created(Published {
        book_id: call.book_id,
        version_id: draft.version_id,
        version_no: draft.version_no,
        state: "published".to_owned(),
    }))
}

/// Links the book to its source; the same link again changes nothing, a key another book
/// holds refuses.
async fn link_source(tx: &mut Tx<'_>, call: &Call<'_>) -> Result<(), PublishError> {
    let Some(source) = &call.intake.source else {
        return Ok(());
    };
    sqlx::query(
        "insert into book_sources (book_id, source_url, source_key, first_linked_at)
         values ($1, $2, $3, $4) on conflict (source_key) do nothing",
    )
    .bind(call.book_id)
    .bind(&source.url)
    .bind(source.key.as_str())
    .bind(call.now.to_offset_date_time())
    .execute(&mut **tx)
    .await?;
    let owner: Uuid = sqlx::query_scalar("select book_id from book_sources where source_key = $1")
        .bind(source.key.as_str())
        .fetch_one(&mut **tx)
        .await?;
    if owner == call.book_id {
        Ok(())
    } else {
        Err(PublishError::SourceTaken)
    }
}

/// Takes the sweep lock shared until commit, then confirms every file is still stored: the sweep
/// removes an unnamed blob only under the exclusive lock, so none can go between this check and
/// the commit that names it.
async fn hold_off_sweep(tx: &mut Tx<'_>, call: &Call<'_>) -> Result<(), PublishError> {
    sqlx::query("select pg_advisory_xact_lock_shared($1)")
        .bind(SWEEP_LOCK)
        .execute(&mut **tx)
        .await?;
    let ids = call
        .assets
        .iter()
        .map(|asset| asset.sha256.clone())
        .collect();
    if !call.blobs.contains_all(ids).await? {
        return Err(PublishError::ArtifactGone);
    }
    Ok(())
}

/// The version row and everything that hangs off it, then the pointer switch.
async fn write_version(tx: &mut Tx<'_>, draft: &Draft<'_>) -> Result<(), sqlx::Error> {
    insert_version(tx, draft).await?;
    insert_assets(tx, draft).await?;
    insert_credits(tx, draft.version_id, &draft.call.intake.credits).await?;
    crate::metadata::apply_overrides(tx, (draft.call.book_id, draft.version_id)).await?;
    insert_history(tx, draft).await?;
    switch_pointer(tx, draft).await?;
    // why: a book is searchable exactly when it is visible, so the row follows the pointer.
    crate::search_index::reindex(tx, draft.call.book_id).await
}

/// `book.published`, `book.version_changed` (`replaced`) when an older version was superseded,
/// and the audit row; under the outbox order lock, the last lock this transaction takes.
async fn write_events(
    tx: &mut Tx<'_>,
    draft: &Draft<'_>,
    (slug, superseded): (&str, Option<Uuid>),
) -> Result<(), sqlx::Error> {
    let call = draft.call;
    outbox::hold_order(tx).await?;
    let epub = call.assets.iter().find(|asset| asset.kind == "epub");
    let payload = json!({
        "book_id": call.book_id, "slug": slug, "version_id": draft.version_id,
        "version_no": draft.version_no, "epub_sha256": epub.map(|asset| asset.sha256.as_str()),
    });
    insert_event(tx, draft, ("book.published", payload)).await?;
    if superseded.is_some() {
        let payload = json!({
            "book_id": call.book_id, "version_id": draft.version_id, "change": "replaced",
        });
        insert_event(tx, draft, ("book.version_changed", payload)).await?;
    }
    insert_audit(tx, draft, superseded).await
}

/// Creates the book with ingestion's id (D-85) unless it exists; a slug of another book refuses.
async fn ensure_book(tx: &mut Tx<'_>, call: &Call<'_>) -> Result<(), PublishError> {
    let slug = call.intake.slug.as_str();
    let created = sqlx::query(
        "insert into books (id, slug, created_at, updated_at) values ($1, $2, $3, $3)
         on conflict (id) do nothing",
    )
    .bind(call.book_id)
    .bind(slug)
    .bind(call.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map_err(slug_conflict)?
    .rows_affected();
    if created == 0 {
        return Ok(());
    }
    sqlx::query("insert into book_slugs (slug, book_id, created_at) values ($1, $2, $3)")
        .bind(slug)
        .bind(call.book_id)
        .bind(call.now.to_offset_date_time())
        .execute(&mut **tx)
        .await
        .map(drop)
        .map_err(slug_conflict)
}

/// A unique violation on a slug means another book holds it, now or formerly (INV-CAT-005).
fn slug_conflict(error: sqlx::Error) -> PublishError {
    let taken = error.as_database_error().is_some_and(|db| {
        db.is_unique_violation()
            && matches!(
                db.constraint(),
                Some("books_slug_unique" | "book_slugs_pkey")
            )
    });
    if taken {
        PublishError::SlugTaken
    } else {
        PublishError::Database(error)
    }
}

/// Serializes publishes of one book and returns its current slug; a deleted book refuses.
async fn lock_book(tx: &mut Tx<'_>, book_id: Uuid) -> Result<String, PublishError> {
    let row = sqlx::query(
        "select slug, deleted_at is not null as deleted from books where id = $1 for update",
    )
    .bind(book_id)
    .fetch_one(&mut **tx)
    .await?;
    if row.try_get::<bool, _>("deleted")? {
        return Err(PublishError::BookDeleted);
    }
    Ok(row.try_get("slug")?)
}

/// The next value of a per-book counter; the book row lock makes it race free.
async fn next_number(tx: &mut Tx<'_>, counter: Counter, book_id: Uuid) -> Result<i32, sqlx::Error> {
    let sql = match counter {
        Counter::Version => {
            "select coalesce(max(version_no), 0) + 1 from book_versions where book_id = $1"
        }
        Counter::Revision => {
            "select coalesce(max(revision_no), 0) + 1 from metadata_revisions where book_id = $1"
        }
    };
    sqlx::query_scalar(sql)
        .bind(book_id)
        .fetch_one(&mut **tx)
        .await
}

/// The published version becomes `archived(superseded)` first: one published version per book.
async fn archive_published(tx: &mut Tx<'_>, call: &Call<'_>) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "update book_versions set state = 'archived', archived_reason = 'superseded',
             state_changed_at = $2
         where book_id = $1 and state = 'published' returning id",
    )
    .bind(call.book_id)
    .bind(call.now.to_offset_date_time())
    .fetch_optional(&mut **tx)
    .await
}

const INSERT_VERSION: &str = "insert into book_versions (id, book_id, version_no, state, title,
        subtitle, language, edition_label, summary, preview_chars, build_hash, source_hash,
        builder_version, ingestion_request_id, created_by, created_at, state_changed_at,
        title_exact_key, title_loose_key, key_version)
    values ($1, $2, $3, 'published', $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $15,
        $16, $17, $18)";

async fn insert_version(tx: &mut Tx<'_>, draft: &Draft<'_>) -> Result<(), sqlx::Error> {
    let Call { intake, .. } = draft.call;
    sqlx::query(INSERT_VERSION)
        .bind(draft.version_id)
        .bind(draft.call.book_id)
        .bind(draft.version_no)
        .bind(intake.title.as_str())
        .bind(intake.subtitle.as_ref().map(DisplayText::as_str))
        .bind(intake.language.as_str())
        .bind(intake.edition_label.as_ref().map(DisplayText::as_str))
        .bind(intake.summary.as_ref().map(DisplayText::as_str))
        .bind(intake.preview_chars)
        .bind(intake.build_hash.as_str())
        .bind(intake.source_hash.as_str())
        .bind(&intake.builder_version)
        .bind(intake.ingestion_request_id.as_deref())
        .bind(ACTOR)
        .bind(draft.call.now.to_offset_date_time())
        .bind(intake.title_key.as_str())
        .bind(intake.title_loose_key.as_str())
        .bind(KEY_VERSION)
        .execute(&mut **tx)
        .await
        .map(drop)
}

async fn insert_assets(tx: &mut Tx<'_>, draft: &Draft<'_>) -> Result<(), sqlx::Error> {
    for asset in draft.call.assets {
        insert_asset(tx, draft, asset).await?;
    }
    Ok(())
}

async fn insert_asset(
    tx: &mut Tx<'_>,
    draft: &Draft<'_>,
    asset: &Asset,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into assets (id, version_id, kind, sha256, size_bytes, media_type,
             storage_path, created_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(Uuid::now_v7())
    .bind(draft.version_id)
    .bind(asset.kind)
    .bind(asset.sha256.as_str())
    .bind(asset.size_bytes)
    .bind(asset.media_type)
    .bind(asset.sha256.storage_path())
    .bind(draft.call.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// Each name becomes an agent on publish, deduplicated by exact key; the sent name stays as
/// `raw_name`. Ordinals count within a role in the order sent.
pub(crate) async fn insert_credits(
    tx: &mut PgConnection,
    version_id: Uuid,
    credits: &[Credit],
) -> Result<(), sqlx::Error> {
    for (index, credit) in credits.iter().enumerate() {
        let agent = agent_for(tx, credit).await?;
        let ordinal = credits
            .iter()
            .take(index)
            .filter(|earlier| earlier.role == credit.role)
            .count();
        sqlx::query(
            "insert into credits (version_id, agent_id, raw_name, role, ordinal)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(version_id)
        .bind(agent)
        .bind(credit.name.as_str())
        .bind(credit.role.as_str())
        .bind(i16::try_from(ordinal).unwrap_or(i16::MAX))
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

async fn agent_for(tx: &mut PgConnection, credit: &Credit) -> Result<Uuid, sqlx::Error> {
    let found: Option<Uuid> = sqlx::query_scalar(
        "select id from agents where exact_key = $1 and merged_into is null order by id limit 1",
    )
    .bind(credit.key.as_str())
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(id) = found {
        return Ok(id);
    }
    let id = Uuid::now_v7();
    sqlx::query("insert into agents (id, kind, display_name, exact_key) values ($1, $2, $3, $4)")
        .bind(id)
        .bind(credit.role.agent_kind())
        .bind(credit.name.as_str())
        .bind(credit.key.as_str())
        .execute(&mut *tx)
        .await?;
    Ok(id)
}

/// The source-owned metadata as sent, for the history row.
fn snapshot(intake: &Intake) -> Value {
    let credits: Vec<Value> = intake
        .credits
        .iter()
        .map(|credit| json!({ "role": credit.role.as_str(), "name": credit.name.as_str() }))
        .collect();
    json!({
        "title": intake.title.as_str(),
        "subtitle": intake.subtitle.as_ref().map(DisplayText::as_str),
        "language": intake.language.as_str(),
        "edition_label": intake.edition_label.as_ref().map(DisplayText::as_str),
        "summary": intake.summary.as_ref().map(DisplayText::as_str),
        "credits": credits,
    })
}

/// One history row with source `ingestion`; a new book's first row has nothing to diff against,
/// so `changes` is the whole snapshot.
async fn insert_history(tx: &mut Tx<'_>, draft: &Draft<'_>) -> Result<(), sqlx::Error> {
    let revision_no = next_number(tx, Counter::Revision, draft.call.book_id).await?;
    sqlx::query(
        "insert into metadata_revisions (id, book_id, version_id, revision_no, source, changed_by,
             changed_at, changes, snapshot)
         values ($1, $2, $3, $4, 'ingestion', $5, $6, $7, $7)",
    )
    .bind(Uuid::now_v7())
    .bind(draft.call.book_id)
    .bind(draft.version_id)
    .bind(revision_no)
    .bind(ACTOR)
    .bind(draft.call.now.to_offset_date_time())
    .bind(snapshot(draft.call.intake))
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn switch_pointer(tx: &mut Tx<'_>, draft: &Draft<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update books set current_version_id = $2, latest_version_id = $2, updated_at = $3,
             revision = revision + 1
         where id = $1",
    )
    .bind(draft.call.book_id)
    .bind(draft.version_id)
    .bind(draft.call.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn insert_event(
    tx: &mut Tx<'_>,
    draft: &Draft<'_>,
    (kind, payload): (&'static str, Value),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into events (id, type, v, subject_id, request_id, payload, at)
         values ($1, $2, 1, $3, $4, $5, $6)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(draft.call.book_id)
    .bind(draft.call.intake.ingestion_request_id.as_deref())
    .bind(payload)
    .bind(draft.call.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn insert_audit(
    tx: &mut Tx<'_>,
    draft: &Draft<'_>,
    superseded: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    let details = json!({
        "book_id": draft.call.book_id, "version_no": draft.version_no,
        "build_hash": draft.call.intake.build_hash.as_str(), "superseded": superseded,
    });
    sqlx::query(
        "insert into audit_log (at, actor, action, target, details)
         values ($1, $2, 'book.publish', $3, $4)",
    )
    .bind(draft.call.now.to_offset_date_time())
    .bind(ACTOR)
    .bind(draft.version_id.to_string())
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    #[test]
    fn stored_key_version_is_the_normalizer_version() {
        assert_eq!(
            u32::try_from(super::KEY_VERSION).ok(),
            Some(domain_text::NORMALIZER_VERSION)
        );
    }
}
