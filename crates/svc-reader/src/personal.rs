//! A user's own reading data: progress and bookmarks. Every function runs inside a [`scoped`]
//! transaction, which sets `app.user_id` so the row-level policies bind it (INV-RDR-016); the
//! queries also filter by user, so a handler bug alone cannot cross accounts either.

use platform_time::Instant;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Bookmarks one user may keep per book (limits table: provisional, assistant proposal).
pub const MAX_BOOKMARKS: i64 = 1000;
/// Longest locator (an encoded anchor plus slack).
pub const MAX_LOCATOR: usize = 2048;

/// A transaction in which every row policy sees `user` as the owner.
///
/// # Errors
/// The database refused.
pub async fn scoped(
    pool: &PgPool,
    user: Uuid,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    // why: a deleted account (D-138) gets no scope, so row-level security shows it nothing and
    // refuses every write: the tombstone fails closed even if a session were still alive.
    sqlx::query(
        "select set_config('app.user_id',
            case when exists (select 1 from reader_users where user_id = $1 and deleted_at is not null)
                 then '' else $1::text end, true)",
    )
    .bind(user)
    .execute(&mut *transaction)
    .await?;
    Ok(transaction)
}

/// The stored reading position of one book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Progress {
    pub section_id: Uuid,
    pub offset: i32,
    pub percent: f64,
    pub locator: String,
    pub revision: i64,
}

/// A position the client reports.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewProgress {
    pub section_id: Uuid,
    pub offset: i32,
    pub percent: f64,
    pub locator: String,
    pub revision: i64,
}

impl NewProgress {
    /// True when every field is inside its bound.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.offset >= 0
            && self.revision >= 1
            && self.percent.is_finite()
            && (0.0..=100.0).contains(&self.percent)
            && self.locator.chars().count() <= MAX_LOCATOR
    }
}

/// The stored position of one book, if any.
///
/// # Errors
/// The database refused.
pub async fn progress(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
) -> Result<Option<Progress>, sqlx::Error> {
    sqlx::query_as(
        "select section_id, \"offset\", percent::float8 as percent, locator, revision from progress where user_id = $1 and book_id = $2"
    )
    .bind(user)
    .bind(book)
    .fetch_optional(connection)
    .await
}

/// Stores the position when its revision is higher than the stored one; a stale or repeated
/// write changes nothing. Returns what is stored afterwards.
///
/// # Errors
/// The database refused.
pub async fn put_progress(
    connection: &mut PgConnection,
    (user, book, version): (Uuid, Uuid, Uuid),
    (new, now): (&NewProgress, Instant),
) -> Result<Progress, sqlx::Error> {
    let written: Option<Progress> = sqlx::query_as(
        "insert into progress (user_id, book_id, version_id, section_id, \"offset\", percent, locator, revision, updated_at)
         values ($1, $2, $3, $4, $5, $6::float8::numeric(5,2), $7, $8, $9)
         on conflict (user_id, book_id) do update
             set version_id = excluded.version_id, section_id = excluded.section_id,
                 \"offset\" = excluded.\"offset\", percent = excluded.percent,
                 locator = excluded.locator, revision = excluded.revision, updated_at = excluded.updated_at
             where progress.revision < excluded.revision
         returning section_id, \"offset\", percent::float8 as percent, locator, revision"
    )
    .bind(user)
    .bind(book)
    .bind(version)
    .bind(new.section_id)
    .bind(new.offset)
    .bind(new.percent)
    .bind(&new.locator)
    .bind(new.revision)
    .bind(now.to_offset_date_time())
    .fetch_optional(&mut *connection)
    .await?;
    match written {
        Some(stored) => Ok(stored),
        None => progress(connection, (user, book))
            .await?
            .ok_or(sqlx::Error::RowNotFound),
    }
}

/// One entry of the "continue reading" list.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Recent {
    pub book_id: Uuid,
    pub slug: String,
    pub title: String,
    pub section_id: Uuid,
    pub offset: i32,
    pub percent: f64,
    pub revision: i64,
    /// Microseconds since the epoch; the paging cursor is built from it.
    pub updated_micros: i64,
}

/// The user's progress across books, newest first, after the cursor `(micros, book)`.
///
/// # Errors
/// The database refused.
pub async fn recent(
    connection: &mut PgConnection,
    user: Uuid,
    (after, limit): (Option<(i64, Uuid)>, i64),
) -> Result<Vec<Recent>, sqlx::Error> {
    let (micros, book) = after.unwrap_or((i64::MAX, Uuid::max()));
    sqlx::query_as(
        "select p.book_id, c.slug, coalesce(c.title, c.slug) as title, p.section_id, p.\"offset\",
                p.percent::float8 as percent, p.revision,
                (extract(epoch from p.updated_at) * 1000000)::bigint as updated_micros
         from progress p
         join lateral (select slug, title from reading_copies
                       where book_id = p.book_id and state <> 'withdrawn'
                       order by (state = 'ready') desc, created_at desc limit 1) c on true
         where p.user_id = $1
           and ((extract(epoch from p.updated_at) * 1000000)::bigint, p.book_id) < ($2, $3)
         order by p.updated_at desc, p.book_id desc
         limit $4",
    )
    .bind(user)
    .bind(micros)
    .bind(book)
    .bind(limit)
    .fetch_all(connection)
    .await
}

/// Where a bookmark or highlight points (anchors.md); the text beyond the quote is never kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    pub section_id: Uuid,
    pub offset: i32,
    pub quote: Option<Quote>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Quote {
    pub exact: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
}

const MAX_EXACT: usize = 5000;
const MAX_CONTEXT: usize = 64;
/// Longest bookmark label.
pub const MAX_LABEL: usize = 200;

impl Anchor {
    /// True when the offset and the quote are inside their bounds.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.offset >= 0 && self.quote.as_ref().is_none_or(Quote::valid)
    }
}

impl Quote {
    fn valid(&self) -> bool {
        let exact = self.exact.chars().count();
        (1..=MAX_EXACT).contains(&exact)
            && self.prefix.chars().count() <= MAX_CONTEXT
            && self.suffix.chars().count() <= MAX_CONTEXT
    }
}

/// A stored bookmark.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Bookmark {
    pub id: Uuid,
    pub anchor: Value,
    pub anchored_version: Uuid,
    pub anchor_state: String,
    pub label: Option<String>,
}

/// What `create_bookmark` needs.
#[derive(Debug, Clone)]
pub struct NewBookmark<'a> {
    pub id: Uuid,
    pub anchor: &'a Anchor,
    pub version: Uuid,
    pub label: Option<&'a str>,
    pub now: Instant,
}

/// Why a bookmark was not created.
#[derive(Debug, thiserror::Error)]
pub enum BookmarkError {
    #[error("the book already has the most bookmarks allowed")]
    LimitExceeded,
    #[error("the anchor could not be stored")]
    Anchor(#[from] serde_json::Error),
    #[error("the database failed")]
    Database(#[from] sqlx::Error),
}

/// Creates the bookmark, or returns the one already at that place (`false`).
///
/// # Errors
/// [`BookmarkError::LimitExceeded`] when the book already has [`MAX_BOOKMARKS`].
pub async fn create_bookmark(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
    new: &NewBookmark<'_>,
) -> Result<(Bookmark, bool), BookmarkError> {
    let anchor = serde_json::to_value(new.anchor)?;
    let inserted: Option<Bookmark> = sqlx::query_as(
        "insert into bookmarks (id, user_id, book_id, anchor, anchored_version, anchor_state, label, created_at)
         select $1, $2, $3, $4, $5, 'placed', $6, $7
         where (select count(*) from bookmarks where user_id = $2 and book_id = $3) < $8
         on conflict (user_id, book_id, section_id, \"offset\") do nothing
         returning id, anchor, anchored_version, anchor_state, label"
    )
    .bind(new.id)
    .bind(user)
    .bind(book)
    .bind(&anchor)
    .bind(new.version)
    .bind(new.label)
    .bind(new.now.to_offset_date_time())
    .bind(MAX_BOOKMARKS)
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(created) = inserted {
        return Ok((created, true));
    }
    let existing = bookmark_at(connection, (user, book), new.anchor).await?;
    existing
        .map(|found| (found, false))
        .ok_or(BookmarkError::LimitExceeded)
}

async fn bookmark_at(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
    anchor: &Anchor,
) -> Result<Option<Bookmark>, sqlx::Error> {
    sqlx::query_as(
        "select id, anchor, anchored_version, anchor_state, label from bookmarks
         where user_id = $1 and book_id = $2 and section_id = $3 and \"offset\" = $4",
    )
    .bind(user)
    .bind(book)
    .bind(anchor.section_id)
    .bind(anchor.offset)
    .fetch_optional(connection)
    .await
}

/// The user's bookmarks of one book, oldest first.
///
/// # Errors
/// The database refused.
pub async fn bookmarks(
    connection: &mut PgConnection,
    (user, book): (Uuid, Uuid),
) -> Result<Vec<Bookmark>, sqlx::Error> {
    sqlx::query_as(
        "select id, anchor, anchored_version, anchor_state, label from bookmarks where user_id = $1 and book_id = $2
         order by created_at, id"
    )
    .bind(user)
    .bind(book)
    .fetch_all(connection)
    .await
}

/// Deletes one of the user's bookmarks; false when there is no such bookmark of theirs.
///
/// # Errors
/// The database refused.
pub async fn delete_bookmark(
    connection: &mut PgConnection,
    (user, id): (Uuid, Uuid),
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("delete from bookmarks where user_id = $1 and id = $2")
        .bind(user)
        .bind(id)
        .execute(connection)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// One progress row of the export: the slug is empty for a book the reader no longer has a copy of.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct ExportedProgress {
    pub book_id: Uuid,
    pub slug: Option<String>,
    pub section_id: Uuid,
    pub offset: i32,
    pub percent: f64,
    pub locator: String,
    pub revision: i64,
}

/// One bookmark of the export.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct ExportedBookmark {
    pub id: Uuid,
    pub book_id: Uuid,
    pub anchor: Value,
    pub anchored_version: Uuid,
    pub anchor_state: String,
    pub label: Option<String>,
}

/// Every progress row of the user.
///
/// # Errors
/// The database refused.
pub async fn export_progress(
    connection: &mut PgConnection,
    user: Uuid,
) -> Result<Vec<ExportedProgress>, sqlx::Error> {
    sqlx::query_as(
        "select p.book_id, c.slug, p.section_id, p.\"offset\", p.percent::float8 as percent,
                p.locator, p.revision
         from progress p
         left join lateral (select slug from reading_copies where book_id = p.book_id
                            order by (state = 'ready') desc, created_at desc limit 1) c on true
         where p.user_id = $1 order by p.book_id",
    )
    .bind(user)
    .fetch_all(connection)
    .await
}

/// Every bookmark of the user.
///
/// # Errors
/// The database refused.
pub async fn export_bookmarks(
    connection: &mut PgConnection,
    user: Uuid,
) -> Result<Vec<ExportedBookmark>, sqlx::Error> {
    sqlx::query_as(
        "select id, book_id, anchor, anchored_version, anchor_state, label
         from bookmarks where user_id = $1 order by book_id, created_at, id",
    )
    .bind(user)
    .fetch_all(connection)
    .await
}

/// The slug of each book's newest live copy, for the books named.
///
/// # Errors
/// The database refused.
pub async fn slugs_of(
    connection: &mut PgConnection,
    books: &[Uuid],
) -> Result<std::collections::BTreeMap<Uuid, String>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "select distinct on (book_id) book_id, slug from reading_copies
         where book_id = any($1) and state <> 'withdrawn'
         order by book_id, (state = 'ready') desc, created_at desc",
    )
    .bind(books)
    .fetch_all(connection)
    .await?;
    Ok(rows.into_iter().collect())
}
