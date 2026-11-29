//! SQL for the internal reads of other services: one book's facts, the resync listing of
//! published books and the EPUB of one version. Nothing here writes (REQ-CAT-032).

use serde::Serialize;
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

use crate::blobs::BlobId;

/// What identity, reader and notify need about one book (entitlement decisions, Kindle).
#[derive(Debug, Serialize)]
pub(crate) struct BookFacts {
    id: Uuid,
    slug: String,
    /// The current version's title, else the latest one's.
    title: Option<String>,
    /// `published` when the current version is published, else `archived`; a soft delete keeps
    /// the state and sets `deleted`.
    state: String,
    current_version_id: Option<Uuid>,
    deleted: bool,
}

/// One published book in the resync listing.
#[derive(Debug, Serialize)]
pub(crate) struct Listed {
    id: Uuid,
    slug: String,
    version_id: Uuid,
    epub_sha256: String,
}

/// A page of the listing and the book id it resumes after.
pub(crate) struct Listing {
    pub(crate) items: Vec<Listed>,
    pub(crate) next: Option<Uuid>,
}

/// The stored EPUB of a version that may be streamed.
pub(crate) struct StoredEpub {
    pub(crate) blob: BlobId,
    /// The verify job found a file of this version missing or altered.
    pub(crate) blocked: bool,
}

pub(crate) async fn book(pool: &PgPool, id: Uuid) -> Result<Option<BookFacts>, sqlx::Error> {
    let row = sqlx::query(
        "select b.id, b.slug, v.title, b.current_version_id, b.deleted_at is not null as deleted,
                case when v.state = 'published' and v.id = b.current_version_id
                     then 'published' else 'archived' end as state
         from books b
         left join book_versions v on v.id = coalesce(b.current_version_id, b.latest_version_id)
         where b.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(facts_of).transpose()
}

fn facts_of(row: &PgRow) -> Result<BookFacts, sqlx::Error> {
    Ok(BookFacts {
        id: row.try_get("id")?,
        slug: row.try_get("slug")?,
        title: row.try_get("title")?,
        state: row.try_get("state")?,
        current_version_id: row.try_get("current_version_id")?,
        deleted: row.try_get("deleted")?,
    })
}

/// Visible books by id, after `after`; one extra row tells whether more follow.
pub(crate) async fn listing(
    pool: &PgPool,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Listing, sqlx::Error> {
    let rows = sqlx::query(
        "select v.book_id, v.slug, v.version_id, a.sha256 from visible_books v
         join assets a on a.version_id = v.version_id and a.kind = 'epub'
         where $1::uuid is null or v.book_id > $1 order by v.book_id limit $2",
    )
    .bind(after)
    .bind(limit.saturating_add(1))
    .fetch_all(pool)
    .await?;
    let mut items = rows.iter().map(listed_of).collect::<Result<Vec<_>, _>>()?;
    let more = i64::try_from(items.len()).is_ok_and(|count| count > limit);
    items.truncate(usize::try_from(limit).unwrap_or(0));
    let next = more.then(|| items.last().map(|item| item.id)).flatten();
    Ok(Listing { items, next })
}

fn listed_of(row: &PgRow) -> Result<Listed, sqlx::Error> {
    Ok(Listed {
        id: row.try_get("book_id")?,
        slug: row.try_get("slug")?,
        version_id: row.try_get("version_id")?,
        epub_sha256: row.try_get("sha256")?,
    })
}

/// The EPUB of `version` of `book` when that version is published and the book not deleted.
pub(crate) async fn epub(
    pool: &PgPool,
    book: Uuid,
    version: Uuid,
) -> Result<Option<StoredEpub>, sqlx::Error> {
    let row = sqlx::query(
        "select a.sha256,
                exists (select 1 from blocked_versions x where x.version_id = v.id) as blocked
         from book_versions v
         join books b on b.id = v.book_id
         join assets a on a.version_id = v.id and a.kind = 'epub'
         where v.id = $1 and v.book_id = $2 and v.state = 'published' and b.deleted_at is null",
    )
    .bind(version)
    .bind(book)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let sha: String = row.try_get("sha256")?;
        Ok(StoredEpub {
            blob: BlobId::parse(&sha).ok_or_else(|| sqlx::Error::Decode("bad epub hash".into()))?,
            blocked: row.try_get("blocked")?,
        })
    })
    .transpose()
}
