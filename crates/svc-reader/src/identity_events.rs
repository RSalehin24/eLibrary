//! What identity's events do to the reader (D-138): the account status flag and the erasure of a
//! deleted account's reading data. Pulled like catalog's events: one page per transaction with
//! the cursor in it, idempotent handlers, so a repeated page changes nothing.

use platform_internal_http::Caller;
use platform_time::Instant;
use serde_json::Value;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::events::{Event, IDENTITY, PullError, advance, fetch, stored_cursor};

const MAX_PAGES: usize = 20;

/// What a pull needs: the database, the signed caller and identity's base URL.
#[derive(Clone, Copy)]
pub struct IdentityHub<'a> {
    pub pool: &'a PgPool,
    pub caller: &'a Caller,
    pub identity_base: &'a str,
}

/// An identity event the reader acts on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Disabled { user: Uuid, grant_version: i64 },
    GrantChanged { user: Uuid, grant_version: i64 },
    Deleted { user: Uuid },
}

/// The change an event carries; `None` for other events and for payloads we cannot use.
pub(crate) fn change_of(event: &Event) -> Option<Change> {
    if event.v != 1 {
        return None;
    }
    let user = uuid_field(&event.payload, "user_id")?;
    let version = || {
        event
            .payload
            .get("grant_version")?
            .as_i64()
            .filter(|v| *v >= 0)
    };
    match event.kind.as_str() {
        "user.disabled" => Some(Change::Disabled {
            user,
            grant_version: version()?,
        }),
        "grant.changed" => Some(Change::GrantChanged {
            user,
            grant_version: version()?,
        }),
        "user.deleted" => Some(Change::Deleted { user }),
        _ => None,
    }
}

fn uuid_field(payload: &Value, key: &str) -> Option<Uuid> {
    Uuid::parse_str(payload.get(key)?.as_str()?).ok()
}

/// Applies the change; true when it altered a row.
pub(crate) async fn apply(
    connection: &mut PgConnection,
    now: Instant,
    change: &Change,
) -> Result<bool, sqlx::Error> {
    match change {
        Change::Disabled {
            user,
            grant_version,
        } => set_status(connection, now, (*user, *grant_version, false)).await,
        Change::GrantChanged {
            user,
            grant_version,
        } => set_status(connection, now, (*user, *grant_version, true)).await,
        Change::Deleted { user } => erase(connection, now, *user).await,
    }
}

/// Records the status. A change with an older grant version than the stored one is stale and
/// changes nothing; a deleted account stays deleted.
async fn set_status(
    connection: &mut PgConnection,
    now: Instant,
    (user, version, active): (Uuid, i64, bool),
) -> Result<bool, sqlx::Error> {
    let changed = sqlx::query(
        "insert into reader_users (user_id, active, grant_version, updated_at) values ($1, $2, $3, $4)
         on conflict (user_id) do update
             set active = excluded.active, grant_version = excluded.grant_version,
                 updated_at = excluded.updated_at
             where reader_users.deleted_at is null
               and reader_users.grant_version < excluded.grant_version
               or (reader_users.deleted_at is null
                   and reader_users.grant_version = excluded.grant_version
                   and reader_users.active and not excluded.active)",
    )
    .bind(user)
    .bind(active)
    .bind(version)
    .bind(now.to_offset_date_time())
    .execute(connection)
    .await?
    .rows_affected();
    Ok(changed > 0)
}

/// The tables that hold a user's reading data, all with row-level security on `app.user_id`. A
/// table added for personal data must be listed here; a test finds any that is not.
pub const PERSONAL_TABLES: [&str; 4] = ["progress", "bookmarks", "preferences", "highlights"];

/// Tombstones the account and deletes its reading data in one transaction. The `opens` audit
/// rows stay until their one-year retention ends (they are insert-only, D-40); they name no
/// ticket secret and no text.
async fn erase(
    connection: &mut PgConnection,
    now: Instant,
    user: Uuid,
) -> Result<bool, sqlx::Error> {
    let first = sqlx::query(
        "insert into reader_users (user_id, active, deleted_at, updated_at) values ($1, false, $2, $2)
         on conflict (user_id) do update
             set active = false, deleted_at = excluded.deleted_at, updated_at = excluded.updated_at
             where reader_users.deleted_at is null",
    )
    .bind(user)
    .bind(now.to_offset_date_time())
    .execute(&mut *connection)
    .await?
    .rows_affected()
        > 0;
    sqlx::query("select set_config('app.user_id', $1, true)")
        .bind(user.to_string())
        .execute(&mut *connection)
        .await?;
    for table in PERSONAL_TABLES {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from {table} where user_id = $1"
        )))
        .bind(user)
        .execute(&mut *connection)
        .await?;
    }
    Ok(first)
}

/// Reads one page after the stored cursor and applies it.
///
/// # Errors
/// [`PullError`] when identity fails or answers badly, or the database fails.
pub async fn pull_once(hub: IdentityHub<'_>, now: Instant) -> Result<usize, PullError> {
    let cursor = stored_cursor(hub.pool, IDENTITY).await?;
    let page = fetch(hub.caller, (hub.identity_base, "identity"), (cursor, now)).await?;
    let mut transaction = hub.pool.begin().await?;
    let mut changed = 0;
    for event in &page.events {
        changed += usize::from(apply_event(&mut transaction, now, event).await?);
    }
    advance(&mut transaction, (IDENTITY, now), page.next).await?;
    transaction.commit().await?;
    Ok(changed)
}

async fn apply_event(
    connection: &mut PgConnection,
    now: Instant,
    event: &Event,
) -> Result<bool, sqlx::Error> {
    match change_of(event) {
        Some(change) => apply(connection, now, &change).await,
        None => Ok(false),
    }
}

/// Repeats [`pull_once`] until the cursor stops moving or 20 pages were read; returns the number
/// of events that changed something.
///
/// # Errors
/// The first [`PullError`]; pages already applied stay applied.
pub async fn pull_all(hub: IdentityHub<'_>, now: Instant) -> Result<usize, PullError> {
    let mut total = 0;
    let mut pages = 0;
    let mut more = true;
    while more && pages < MAX_PAGES {
        let before = stored_cursor(hub.pool, IDENTITY).await?;
        total += pull_once(hub, now).await?;
        more = stored_cursor(hub.pool, IDENTITY).await? > before;
        pages += 1;
    }
    Ok(total)
}
