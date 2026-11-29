//! The last step of a build: the copy becomes Ready and replaces the previous Ready copy of the
//! book in one transaction (reading copy lifecycle; INV-RDR-001, 004). The per-book advisory lock
//! serializes two builds of one book, so the partial unique index is never the referee.

use crate::build::Claim;
use platform_time::Instant;
use sqlx::PgPool;

/// What a finished build stored on disk, ready to be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Done {
    pub path: String,
    pub bytes: i64,
    pub content_hash: String,
    pub title: String,
    pub language: String,
    pub section_count: i32,
    pub parser_version: i32,
}

/// What recording the build did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Finish {
    /// The copy is Ready; an older Ready copy of the book, if any, is Withdrawn.
    Ready,
    /// A newer copy of the book is already Ready, so this one was Withdrawn instead.
    Replaced,
    /// The copy was no longer Building (withdrawn or failed meanwhile); nothing changed.
    Gone,
}

/// Records the finished build.
pub(crate) async fn finish(
    pool: &PgPool,
    claim: Claim,
    (done, now): (&Done, Instant),
) -> Result<Finish, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1::text, 0))")
        .bind(claim.book.to_string())
        .execute(&mut *transaction)
        .await?;
    let state: Option<String> = sqlx::query_scalar(
        "select state from reading_copies where book_id = $1 and version_id = $2 for update",
    )
    .bind(claim.book)
    .bind(claim.version)
    .fetch_optional(&mut *transaction)
    .await?;
    let outcome = match state.as_deref() {
        Some("building") => record(&mut transaction, claim, (done, now)).await?,
        Some(_) | None => Finish::Gone,
    };
    transaction.commit().await?;
    Ok(outcome)
}

async fn record(
    connection: &mut sqlx::PgConnection,
    claim: Claim,
    (done, now): (&Done, Instant),
) -> Result<Finish, sqlx::Error> {
    let newer = newer_ready(connection, claim).await?;
    if newer {
        withdraw_this(connection, claim, now).await?;
    } else {
        withdraw_older(connection, claim, now).await?;
        mark_ready(connection, claim, (done, now)).await?;
    }
    sqlx::query("delete from copy_jobs where book_id = $1 and version_id = $2")
        .bind(claim.book)
        .bind(claim.version)
        .execute(connection)
        .await?;
    Ok(if newer {
        Finish::Replaced
    } else {
        Finish::Ready
    })
}

/// True when another copy of the book that is Ready was created after this one.
async fn newer_ready(
    connection: &mut sqlx::PgConnection,
    claim: Claim,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from reading_copies other
             where other.book_id = $1 and other.version_id <> $2 and other.state = 'ready'
               and other.created_at > (select created_at from reading_copies
                                       where book_id = $1 and version_id = $2))",
    )
    .bind(claim.book)
    .bind(claim.version)
    .fetch_one(connection)
    .await
}

async fn withdraw_this(
    connection: &mut sqlx::PgConnection,
    claim: Claim,
    now: Instant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update reading_copies set state = 'withdrawn', withdrawn_at = $3, updated_at = $3
         where book_id = $1 and version_id = $2",
    )
    .bind(claim.book)
    .bind(claim.version)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await
    .map(drop)
}

async fn withdraw_older(
    connection: &mut sqlx::PgConnection,
    claim: Claim,
    now: Instant,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update reading_copies set state = 'withdrawn', withdrawn_at = $3, updated_at = $3
         where book_id = $1 and version_id <> $2 and state = 'ready'",
    )
    .bind(claim.book)
    .bind(claim.version)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await
    .map(drop)
}

async fn mark_ready(
    connection: &mut sqlx::PgConnection,
    claim: Claim,
    (done, now): (&Done, Instant),
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update reading_copies set state = 'ready', title = $3, language = $4, parser_version = $5,
             package_path = $6, package_bytes = $7, section_count = $8, content_hash = $9,
             error_code = null, built_at = $10, updated_at = $10
         where book_id = $1 and version_id = $2",
    )
    .bind(claim.book)
    .bind(claim.version)
    .bind(&done.title)
    .bind(&done.language)
    .bind(done.parser_version)
    .bind(&done.path)
    .bind(done.bytes)
    .bind(done.section_count)
    .bind(&done.content_hash)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await
    .map(drop)
}
