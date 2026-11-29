//! SQL for the Files tab and the EPUB download (`GET /api/catalog/books/{slug}/files` and
//! `/files/epub`; INV-CAT-023, 031). A served download writes its `download_log` row and its audit
//! row in one transaction before the first byte leaves; these are the only writes on a GET.

use platform_time::Instant;
use serde_json::json;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgRow};
use uuid::Uuid;

use crate::blobs::BlobId;
use crate::facts::StoredEpub;
use crate::slug::SlugParam;

/// A visible book's current version and its stored EPUB.
pub(crate) struct Offered {
    pub(crate) book_id: Uuid,
    pub(crate) version_id: Uuid,
    pub(crate) slug: String,
    pub(crate) epub: StoredEpub,
    pub(crate) size_bytes: i64,
}

/// One download about to be served.
pub(crate) struct Served<'a> {
    pub(crate) user_id: Uuid,
    pub(crate) offered: &'a Offered,
    /// The served bytes as `first-last`; `None` for the whole file.
    pub(crate) range: Option<String>,
    pub(crate) now: Instant,
}

/// The visible book at its current slug with the current version's EPUB; an old slug, an
/// archived, deleted or unknown book is `None`.
pub(crate) async fn offered(
    pool: &PgPool,
    slug: &SlugParam,
) -> Result<Option<Offered>, sqlx::Error> {
    let row = sqlx::query(
        "select v.book_id, v.version_id, v.slug, a.sha256, a.size_bytes,
                exists (select 1 from blocked_versions x where x.version_id = v.version_id)
                    as blocked
         from visible_books v
         join assets a on a.version_id = v.version_id and a.kind = 'epub' where v.slug = $1",
    )
    .bind(slug.as_str())
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(offered_of).transpose()
}

fn offered_of(row: &PgRow) -> Result<Offered, sqlx::Error> {
    let sha: String = row.try_get("sha256")?;
    Ok(Offered {
        book_id: row.try_get("book_id")?,
        version_id: row.try_get("version_id")?,
        slug: row.try_get("slug")?,
        epub: StoredEpub {
            blob: BlobId::parse(&sha).ok_or_else(|| sqlx::Error::Decode("bad epub hash".into()))?,
            blocked: row.try_get("blocked")?,
        },
        size_bytes: row.try_get("size_bytes")?,
    })
}

/// Records the download and its audit row together; nothing is written on an error.
pub(crate) async fn record(pool: &PgPool, served: &Served<'_>) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    insert_log(&mut tx, served).await?;
    insert_audit(&mut tx, served).await?;
    tx.commit().await
}

async fn insert_log(
    tx: &mut Transaction<'_, Postgres>,
    served: &Served<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into download_log (user_id, book_id, version_id, at, kind)
         values ($1, $2, $3, $4, 'download')",
    )
    .bind(served.user_id)
    .bind(served.offered.book_id)
    .bind(served.offered.version_id)
    .bind(served.now.to_offset_date_time())
    .execute(&mut **tx)
    .await
    .map(drop)
}

async fn insert_audit(
    tx: &mut Transaction<'_, Postgres>,
    served: &Served<'_>,
) -> Result<(), sqlx::Error> {
    let details = json!({"version_id": served.offered.version_id, "range": served.range});
    sqlx::query(
        "insert into audit_log (at, actor, action, target, details)
         values ($1, $2, 'epub.download', $3, $4)",
    )
    .bind(served.now.to_offset_date_time())
    .bind(format!("user:{}", served.user_id))
    .bind(served.offered.book_id.to_string())
    .bind(details)
    .execute(&mut **tx)
    .await
    .map(drop)
}
