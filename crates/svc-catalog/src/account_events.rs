//! Identity's events as catalog consumes them (D-138): `user.deleted` removes what the account
//! owned here: its shelf, its saved filters and its Kindle request history. One page per
//! transaction with the cursor in it; the handler is idempotent, so a repeated page changes
//! nothing. `download_log` and `audit_log` are insert-only audit and stay until their one-year
//! retention ends; they hold the user id and nothing a person wrote.

use std::time::Duration;

use platform_config::ConfigSource;
use platform_internal_http::{Caller, SignedCall};
use platform_time::{Clock, Instant, SystemClock};
use serde::Deserialize;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::identity_link::IdentityLink;

const PAGE_LIMIT: u32 = 100;
const MAX_PAGES: usize = 20;
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PAUSE: Duration = Duration::from_secs(5);
const SOURCE: &str = "identity";

/// The tables whose rows belong to a user and go with the account. A table with a `user_id`
/// column must be here or in [`KEPT_TABLES`]; a test finds any that is in neither.
pub const ERASED_TABLES: [&str; 3] = ["shelf_entries", "saved_filters", "kindle_requests"];
/// Tables that name a user and stay (audit, with their own retention).
pub const KEPT_TABLES: [&str; 1] = ["download_log"];

/// Where to pull from.
#[derive(Clone, Copy)]
pub struct Feed<'a> {
    pub pool: &'a PgPool,
    pub caller: &'a Caller,
    pub identity_base: &'a str,
}

/// Why a pull failed; nothing was changed.
#[derive(Debug, thiserror::Error)]
pub enum PullError {
    #[error("identity did not answer")]
    Unreachable,
    #[error("identity answered with status {0}")]
    Status(u16),
    #[error("the event page could not be read")]
    Malformed,
    #[error("the database failed")]
    Database(#[from] sqlx::Error),
}

#[derive(Deserialize)]
struct Page {
    events: Vec<Event>,
    next: i64,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    v: i64,
    payload: Value,
}

/// The user a `user.deleted` event names; `None` for any other event and for payloads we cannot
/// use.
fn deleted_user(event: &Event) -> Option<Uuid> {
    if event.v != 1 || event.kind != "user.deleted" {
        return None;
    }
    Uuid::parse_str(event.payload.get("user_id")?.as_str()?).ok()
}

/// Deletes the user's rows; true when any row went.
async fn erase(connection: &mut PgConnection, user: Uuid) -> Result<bool, sqlx::Error> {
    let mut removed = 0;
    for table in ERASED_TABLES {
        let sql = format!("delete from {table} where user_id = $1");
        let done = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(user)
            .execute(&mut *connection)
            .await?;
        removed += done.rows_affected();
    }
    Ok(removed > 0)
}

async fn stored_cursor(pool: &PgPool) -> Result<i64, sqlx::Error> {
    let found: Option<i64> =
        sqlx::query_scalar("select cursor from account_event_cursor where source = $1")
            .bind(SOURCE)
            .fetch_optional(pool)
            .await?;
    Ok(found.unwrap_or(0))
}

async fn fetch(feed: Feed<'_>, (cursor, now): (i64, Instant)) -> Result<Page, PullError> {
    let url = format!(
        "{}/internal/events?after={cursor}&limit={PAGE_LIMIT}",
        feed.identity_base
    );
    let reply = feed
        .caller
        .call(SignedCall {
            method: axum::http::Method::GET,
            url: &url,
            callee: SOURCE,
            timeout: CALL_TIMEOUT,
            now,
            body: None,
        })
        .await
        .map_err(|_| PullError::Unreachable)?;
    if reply.status.as_u16() != 200 {
        return Err(PullError::Status(reply.status.as_u16()));
    }
    serde_json::from_slice(&reply.body).map_err(|_| PullError::Malformed)
}

/// Reads one page after the stored cursor and applies it; the number of accounts whose rows
/// went.
///
/// # Errors
/// [`PullError`] when identity fails or answers badly or the database fails.
pub async fn pull_once(feed: Feed<'_>, now: Instant) -> Result<usize, PullError> {
    let page = fetch(feed, (stored_cursor(feed.pool).await?, now)).await?;
    let mut transaction = feed.pool.begin().await?;
    let mut erased = 0;
    for user in page.events.iter().filter_map(deleted_user) {
        erased += usize::from(erase(&mut transaction, user).await?);
    }
    sqlx::query(
        "insert into account_event_cursor (source, cursor, updated_at) values ($1, greatest($2, 0), $3)
         on conflict (source) do update
             set cursor = greatest(account_event_cursor.cursor, excluded.cursor),
                 updated_at = excluded.updated_at",
    )
    .bind(SOURCE)
    .bind(page.next)
    .bind(now.to_offset_date_time())
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(erased)
}

/// Repeats [`pull_once`] until the cursor stops moving or 20 pages were read.
///
/// # Errors
/// The first [`PullError`]; pages already applied stay applied.
pub async fn pull_all(feed: Feed<'_>, now: Instant) -> Result<usize, PullError> {
    let mut total = 0;
    let mut pages = 0;
    let mut more = true;
    while more && pages < MAX_PAGES {
        let before = stored_cursor(feed.pool).await?;
        total += pull_once(feed, now).await?;
        more = stored_cursor(feed.pool).await? > before;
        pages += 1;
    }
    Ok(total)
}

/// One round of the loop: pulls and logs the outcome by class.
async fn round(feed: Feed<'_>) {
    match pull_all(feed, SystemClock.now()).await {
        Ok(0) => {}
        Ok(accounts) => tracing::info!(accounts, "deleted accounts erased"),
        Err(error) => tracing::warn!(error = %error, "identity event pull failed"),
    }
}

/// Pulls forever, a few seconds apart; a failure is logged by class and the next round tries
/// again.
pub async fn run(pool: PgPool, caller: Caller, identity_base: String) {
    loop {
        let feed = Feed {
            pool: &pool,
            caller: &caller,
            identity_base: &identity_base,
        };
        round(feed).await;
        tokio::time::sleep(PAUSE).await;
    }
}

/// Starts the pull in the background with identity's address and catalog's own key from the
/// configuration.
///
/// # Errors
/// A missing or malformed identity address or key.
pub fn start(
    pool: PgPool,
    source: &impl ConfigSource,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let link = IdentityLink::from_config(source)?;
    tokio::spawn(run(pool, link.caller, link.base));
    Ok(())
}
