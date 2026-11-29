//! What a catalog event does to the reading copies (state machine: reading copy lifecycle).
//! Every change is idempotent: a second delivery finds the state it would set and changes nothing.

use platform_time::Instant;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

/// The one catalog event type that queues a build, and the one that withdraws copies.
const PUBLISHED: &str = "book.published";
const UNPUBLISHED: &str = "book.unpublished";

/// A catalog event the reader acts on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Published {
        book: Uuid,
        version: Uuid,
        slug: String,
        epub_sha256: String,
    },
    Unpublished {
        book: Uuid,
        version: Option<Uuid>,
    },
}

/// The change an event carries; `None` for other events and for payloads we cannot use.
pub(crate) fn change_of(kind: &str, version: i64, payload: &Value) -> Option<Change> {
    if version != 1 {
        return None;
    }
    match kind {
        PUBLISHED => Some(Change::Published {
            book: uuid_field(payload, "book_id")?,
            version: uuid_field(payload, "version_id")?,
            slug: text(payload, "slug")?.to_owned(),
            epub_sha256: text(payload, "epub_sha256")?.to_owned(),
        }),
        UNPUBLISHED => Some(Change::Unpublished {
            book: uuid_field(payload, "book_id")?,
            version: payload
                .get("version_id")
                .and_then(|_| uuid_field(payload, "version_id")),
        }),
        _ => None,
    }
}

fn text<'a>(payload: &'a Value, key: &str) -> Option<&'a str> {
    payload.get(key)?.as_str()
}

fn uuid_field(payload: &Value, key: &str) -> Option<Uuid> {
    Uuid::parse_str(text(payload, key)?).ok()
}

/// Applies the change; true when it altered a row.
pub(crate) async fn apply(
    connection: &mut PgConnection,
    now: Instant,
    change: &Change,
) -> Result<bool, sqlx::Error> {
    match change {
        Change::Published {
            book,
            version,
            slug,
            epub_sha256,
        } => {
            let target = (*book, *version);
            queue_build(connection, now, (target, slug, epub_sha256)).await
        }
        Change::Unpublished { book, version } => withdraw(connection, now, (*book, *version)).await,
    }
}

/// Creates the Building copy and its job, or revives a Withdrawn copy; a copy in any other state
/// is left alone (Ready is served, Building already has its job, Failed waits for an operator).
async fn queue_build(
    connection: &mut PgConnection,
    now: Instant,
    build: ((Uuid, Uuid), &str, &str),
) -> Result<bool, sqlx::Error> {
    let ((book, version), slug, sha) = build;
    let at = now.to_offset_date_time();
    let changed = sqlx::query(
        "insert into reading_copies (book_id, version_id, slug, epub_sha256, state, created_at, updated_at)
         values ($1, $2, $3, $4, 'building', $5, $5)
         on conflict (book_id, version_id) do update
             set state = 'building', slug = excluded.slug, epub_sha256 = excluded.epub_sha256,
                 withdrawn_at = null, attempts = 0, error_code = null, updated_at = excluded.updated_at
             where reading_copies.state = 'withdrawn'",
    )
    .bind(book)
    .bind(version)
    .bind(slug)
    .bind(sha)
    .bind(at)
    .execute(&mut *connection)
    .await?
    .rows_affected()
        > 0;
    if changed {
        queue_job(connection, (book, version), now).await?;
    }
    Ok(changed)
}

async fn queue_job(
    connection: &mut PgConnection,
    (book, version): (Uuid, Uuid),
    now: Instant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into copy_jobs (book_id, version_id, reason, queued_at) values ($1, $2, 'published', $3)
         on conflict (book_id, version_id) do nothing",
    )
    .bind(book)
    .bind(version)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await
    .map(drop)
}

/// Withdraws the live copies of the book (or of one version) and drops their pending jobs.
async fn withdraw(
    connection: &mut PgConnection,
    now: Instant,
    target: (Uuid, Option<Uuid>),
) -> Result<bool, sqlx::Error> {
    let (book, version) = target;
    let at = now.to_offset_date_time();
    sqlx::query(
        "delete from copy_jobs where book_id = $1 and ($2::uuid is null or version_id = $2)",
    )
    .bind(book)
    .bind(version)
    .execute(&mut *connection)
    .await?;
    let done = sqlx::query(
        "update reading_copies set state = 'withdrawn', withdrawn_at = $3, updated_at = $3
         where book_id = $1 and ($2::uuid is null or version_id = $2)
           and state in ('building', 'ready', 'failed')",
    )
    .bind(book)
    .bind(version)
    .bind(at)
    .execute(connection)
    .await?;
    Ok(done.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: &str = "00000000-0000-7000-8000-000000000001";
    const SHA: &str = "aa";

    fn published() -> Value {
        json!({"book_id": ID, "slug": "s", "version_id": ID, "version_no": 1, "epub_sha256": SHA})
    }

    #[test]
    fn a_published_event_is_read() {
        assert!(matches!(
            change_of("book.published", 1, &published()),
            Some(Change::Published { .. })
        ));
    }

    #[test]
    fn an_unpublished_event_may_name_no_version() {
        let all = json!({"book_id": ID, "reason": "deleted"});
        let one = json!({"book_id": ID, "version_id": ID, "reason": "archived"});
        assert!(matches!(
            change_of("book.unpublished", 1, &all),
            Some(Change::Unpublished { version: None, .. })
        ));
        assert!(matches!(
            change_of("book.unpublished", 1, &one),
            Some(Change::Unpublished {
                version: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn other_types_versions_and_broken_payloads_are_skipped() {
        assert!(change_of("book.version_changed", 1, &published()).is_none());
        assert!(change_of("book.published", 2, &published()).is_none());
        assert!(change_of("book.published", 1, &json!({"book_id": "nope"})).is_none());
        assert!(change_of("book.published", 1, &json!({"book_id": ID})).is_none());
    }
}
